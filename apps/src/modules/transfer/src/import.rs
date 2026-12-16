//! 넣기: 묶음 하나 = 트랜잭션 하나. 한 행이라도 틀리면 모두 되돌리고, `dry_run` 이면 검사만 하고 되돌린다.
//!
//! 같은 행은 자연 열쇠로 찾는다(주 키, 줄 번호 표는 규칙의 열쇠, `NULL` 끼리는 같다). `insert` 는 있는 행을 건너뛰고
//! `upsert` 는 준 열로 덮어서, 같은 묶음을 다시 보내도 결과가 같다. 줄 번호 열은 받지 않고 새로 매긴다.
//! 평소 쓰기가 같은 트랜잭션에 남기는 부속 기록(검색 색인 `outbox`)을 같이 쓰고, 넣은 행으로 다른 일을 일으키지 않는다.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tting_os_base::{AppError, AppResult};
use tting_os_db::rusqlite::types::Value as Sql;
use tting_os_db::rusqlite::{self, Connection, OptionalExtension, Transaction, params_from_iter};
use tting_os_db::{Ms, Op, db_err, outbox};

use crate::policy::Extra;
use crate::schema::{Table, quote};
use crate::value::{allowed, key_sql, scrubbed, to_json, to_sql};

/// 한 번에 넣는 행 수.
pub const IMPORT_MAX: usize = 500;
/// 이보다 많은 오류는 세지 않고 멈춘다.
const ERRORS_MAX: usize = 200;
const SAVEPOINT: &str = "tting_os_transfer";
/// `Extra::SeqBelowFeed` 표의 첫 새 줄 번호. 여기서부터 넣은 차례로 올라가 0 에 닿지 않는다(JS 정수 안).
const BELOW_FEED_FROM: i64 = -(1 << 52);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Insert,
    Upsert,
}

/// 오류 종류 (`errors[].code`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    UnknownTable,
    UnknownColumn,
    MissingField,
    InvalidValue,
    CheckFailed,
    UniqueConflict,
    MissingParent,
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowError {
    /// `rows` 안의 차례 (0 부터). 부름 전체가 틀렸으면(`unknown_table` · `too_large`) `null`.
    pub index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub code: Code,
    pub message: String,
    /// `unique_conflict` 면 그 값을 이미 쓰는 행의 키.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<Value>,
}

/// 넣은 행이 다른 일을 일으키지 않게 바꿔 넣은 값 (출력 `queued` → `held`, 살아 있던 Run → `stopped`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Adjusted {
    pub table: String,
    pub key: Value,
    pub column: String,
    pub from: Value,
    pub to: Value,
}

#[derive(Debug, Default, Serialize)]
pub struct Imported {
    pub inserted: usize,
    pub updated: usize,
    /// 쓰지 않은 행의 키: `insert` 에서 이미 있던 행, 덧붙이기만 하는 표에서 이미 있던 행.
    pub skipped: Vec<Value>,
    pub adjusted: Vec<Adjusted>,
    pub errors: Vec<RowError>,
    /// 묶음의 마지막 행의 키. 오류로 되돌렸으면 `null`.
    pub last_key: Option<Value>,
    /// 실제로 바뀐 행 수 (같은 값으로 덮은 행은 세지 않는다). 커밋 뒤 화면 갱신에 쓴다.
    #[serde(skip)]
    pub changed: usize,
    /// 새로 넣은 행 (`Extra::JudgmentsLog` 표만). 커밋 뒤 파일 기록에 쓴다.
    #[serde(skip)]
    pub written: Vec<Map<String, Value>>,
}

impl Imported {
    /// 부름 전체가 틀렸다. 아무것도 쓰지 않는다.
    pub fn refused(code: Code, message: String) -> Self {
        Imported {
            errors: vec![RowError {
                index: None,
                column: None,
                code,
                message,
                key: None,
            }],
            ..Default::default()
        }
    }
}

/// 행 하나가 틀린 까닭.
struct Bad {
    column: Option<String>,
    code: Code,
    message: String,
    key: Option<Value>,
}

impl Bad {
    fn new(column: Option<&str>, code: Code, message: impl Into<String>) -> Self {
        Self {
            column: column.map(str::to_string),
            code,
            message: message.into(),
            key: None,
        }
    }
}

/// 행 하나를 쓰지 못한 까닭. `Fatal` 은 묶음 전체를 멈춘다 (디스크 · 입출력).
enum Fail {
    Row(Box<Bad>),
    Fatal(AppError),
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        if e.sqlite_error_code() != Some(rusqlite::ErrorCode::ConstraintViolation) {
            return Fail::Fatal(db_err(e));
        }
        let message = e.to_string();
        let code = if message.starts_with("UNIQUE") {
            Code::UniqueConflict
        } else if message.starts_with("CHECK") {
            Code::CheckFailed
        } else if message.starts_with("FOREIGN KEY") {
            Code::MissingParent
        } else {
            Code::InvalidValue
        };
        Fail::Row(Box::new(Bad::new(None, code, message)))
    }
}

impl From<AppError> for Fail {
    fn from(e: AppError) -> Self {
        Fail::Fatal(e)
    }
}

/// 열 순번과 저장할 값.
type Cells = Vec<(usize, Sql)>;

/// 검사를 지난 행: 저장할 값과 바꿔 넣은 값 (열, 준 값, 넣을 값).
struct Prepared {
    cells: Cells,
    adjusts: Vec<(String, Value, Value)>,
}

pub fn import_rows(
    tx: &Transaction<'_>,
    t: &Table,
    rows: &[Value],
    mode: Mode,
    dry_run: bool,
) -> AppResult<Imported> {
    if rows.len() > IMPORT_MAX {
        return Ok(Imported::refused(
            Code::TooLarge,
            format!("at most {IMPORT_MAX} rows per call (got {})", rows.len()),
        ));
    }
    // 한 묶음 안에서는 부모 · 자식 차례를 따지지 않게 외래 키 검사를 커밋까지 미룬다 (트랜잭션이 끝나면 저절로 꺼진다).
    tx.execute_batch(&format!(
        "PRAGMA defer_foreign_keys = ON; SAVEPOINT {SAVEPOINT}"
    ))
    .map_err(db_err)?;
    let out = apply(tx, t, rows, mode);
    let keep = !dry_run && out.as_ref().is_ok_and(|o| o.errors.is_empty());
    let end = if keep {
        format!("RELEASE {SAVEPOINT}")
    } else {
        format!("ROLLBACK TO {SAVEPOINT}; RELEASE {SAVEPOINT}")
    };
    tx.execute_batch(&end).map_err(db_err)?;
    let mut out = out?;
    if !out.errors.is_empty() {
        return Ok(Imported {
            errors: out.errors,
            ..Default::default()
        });
    }
    if dry_run {
        out.changed = 0;
        out.written.clear();
    }
    Ok(out)
}

fn apply(tx: &Transaction<'_>, t: &Table, rows: &[Value], mode: Mode) -> AppResult<Imported> {
    let mut out = Imported::default();
    let mut placed: Vec<(usize, i64)> = Vec::new();
    let push = |out: &mut Imported, index: usize, b: Bad| {
        out.errors.push(RowError {
            index: Some(index),
            column: b.column,
            code: b.code,
            message: b.message,
            key: b.key,
        })
    };
    for (index, row) in rows.iter().enumerate() {
        if out.errors.len() >= ERRORS_MAX {
            break;
        }
        let p = match prepare(t, row) {
            Ok(p) => p,
            Err(bad) => {
                for b in bad {
                    push(&mut out, index, b);
                }
                continue;
            }
        };
        match write(tx, t, &p.cells, mode) {
            Ok(w) => {
                let key = key_of(tx, t, w.rowid)?;
                out.last_key = Some(key.clone());
                match w.outcome {
                    Outcome::Inserted => {
                        out.inserted += 1;
                        out.changed += 1;
                        if t.rule.has(Extra::JudgmentsLog) {
                            out.written.push(read_row(tx, t, w.rowid)?);
                        }
                    }
                    Outcome::Updated { changed } => {
                        out.updated += 1;
                        out.changed += usize::from(changed);
                    }
                    Outcome::Skipped => out.skipped.push(key.clone()),
                }
                if w.outcome != Outcome::Skipped {
                    placed.push((index, w.rowid));
                    out.adjusted
                        .extend(p.adjusts.into_iter().map(|(column, from, to)| Adjusted {
                            table: t.name.clone(),
                            key: key.clone(),
                            column,
                            from,
                            to,
                        }));
                }
            }
            Err(Fail::Row(b)) => {
                let b = explain(tx, t, &p.cells, *b);
                push(&mut out, index, b);
            }
            Err(Fail::Fatal(e)) => return Err(e),
        }
    }
    if out.errors.is_empty() {
        for (index, rowid) in placed {
            for b in missing_parents(tx, t, rowid)? {
                push(&mut out, index, b);
            }
        }
    }
    Ok(out)
}

/// 행을 검사해 저장할 값으로 바꾼다. 줄 번호 열은 받지 않는다(버린다).
fn prepare(t: &Table, row: &Value) -> Result<Prepared, Vec<Bad>> {
    let Some(obj) = row.as_object() else {
        return Err(vec![Bad::new(
            None,
            Code::InvalidValue,
            "a row must be an object of columns",
        )]);
    };
    let mut bad = Vec::new();
    let mut cells = Vec::new();
    let mut adjusts = Vec::new();
    for (name, given) in obj {
        let Some(ci) = t.columns.iter().position(|c| &c.name == name) else {
            let why = if t.generated.contains(name) {
                "generated column: leave it out"
            } else {
                "unknown column"
            };
            bad.push(Bad::new(Some(name.as_str()), Code::UnknownColumn, why));
            continue;
        };
        if t.is_row_number(name) {
            continue;
        }
        let mut v = scrubbed(t.rule, name, given);
        if let Some(a) = &t.rule.adjust
            && a.column == name
            && v.as_str().is_some_and(|s| a.from.contains(&s))
        {
            adjusts.push((name.clone(), v.clone(), json!(a.to)));
            v = json!(a.to);
        }
        let col = &t.columns[ci];
        if let Err(m) = allowed(col, &v) {
            bad.push(Bad::new(Some(name.as_str()), Code::CheckFailed, m));
            continue;
        }
        match to_sql(col, &v) {
            Ok(s) => cells.push((ci, s)),
            Err(m) => bad.push(Bad::new(Some(name.as_str()), Code::InvalidValue, m)),
        }
    }
    for c in t
        .columns
        .iter()
        .filter(|c| t.required(c) && !obj.contains_key(&c.name))
    {
        let why = if c.default.is_some() {
            "required: part of natural_key, so the same row is found again"
        } else {
            "required"
        };
        bad.push(Bad::new(Some(c.name.as_str()), Code::MissingField, why));
    }
    if bad.is_empty() {
        Ok(Prepared { cells, adjusts })
    } else {
        Err(bad)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Inserted,
    Updated { changed: bool },
    Skipped,
}

struct Written {
    rowid: i64,
    outcome: Outcome,
}

fn write(tx: &Transaction<'_>, t: &Table, cells: &Cells, mode: Mode) -> Result<Written, Fail> {
    // 찾는 열이 없는 표(주 키도 자연 열쇠도 없음)는 준 값이 모두 같은 행을 같은 행으로 본다.
    let key: Vec<String> = if t.natural_key.is_empty() {
        cells
            .iter()
            .map(|(ci, _)| t.columns[*ci].name.clone())
            .collect()
    } else {
        t.natural_key.clone()
    };
    let Some(rowid) = find_by(tx, t, cells, &key)? else {
        if t.rule.has(Extra::RelContract) {
            check_link(tx, t, cells)?;
        }
        let rowid = insert(tx, t, cells)?;
        after_write(tx, t, rowid, true)?;
        return Ok(Written {
            rowid,
            outcome: Outcome::Inserted,
        });
    };
    let yields = t.rule.has(Extra::ImportedYields) && placeholder(tx, rowid)?;
    if t.natural_key.is_empty() || t.rule.append_only || (mode == Mode::Insert && !yields) {
        return Ok(Written {
            rowid,
            outcome: Outcome::Skipped,
        });
    }
    let changed = update(tx, t, rowid, cells, &key)?;
    if changed {
        after_write(tx, t, rowid, false)?;
    }
    Ok(Written {
        rowid,
        outcome: Outcome::Updated { changed },
    })
}

/// 활동을 넣을 때 쓴 `handoff_push` 자리 줄인가 (`Extra::HandoffImported`).
fn placeholder(tx: &Connection, rowid: i64) -> Result<bool, Fail> {
    Ok(tx
        .prepare_cached("SELECT outcome = 'imported' FROM handoff_push WHERE rowid = ?1")?
        .query_row([rowid], |r| r.get(0))?)
}

fn cell<'a>(t: &Table, cells: &'a Cells, name: &str) -> Option<&'a Sql> {
    cells
        .iter()
        .find(|(ci, _)| t.columns[*ci].name == name)
        .map(|(_, v)| v)
}

/// `cols` 값이 모두 같은(`IS`, `NULL` 끼리도 같다) 행의 rowid. 주지 않은 열은 `NULL` 로 본다.
fn find_by(
    tx: &Connection,
    t: &Table,
    cells: &Cells,
    cols: &[String],
) -> Result<Option<i64>, Fail> {
    let mut conds = Vec::new();
    let mut args = Vec::new();
    for c in cols {
        conds.push(format!("{} IS ?", quote(c)));
        args.push(cell(t, cells, c).cloned().unwrap_or(Sql::Null));
    }
    let filter = if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    };
    let sql = format!("SELECT rowid FROM {}{filter} LIMIT 1", quote(&t.name));
    Ok(tx
        .prepare_cached(&sql)?
        .query_row(params_from_iter(args), |r| r.get(0))
        .optional()?)
}

/// 새 행. 줄 번호는 SQLite 가 매기고, `Extra::SeqBelowFeed` 표는 음수 칸에서 넣은 차례로 매긴다.
fn insert(tx: &Transaction<'_>, t: &Table, cells: &Cells) -> Result<i64, Fail> {
    let mut cells = cells.clone();
    if let Some(rn) = t.row_number.as_deref()
        && t.rule.has(Extra::SeqBelowFeed)
    {
        let low: i64 = tx.query_row(
            &format!(
                "SELECT coalesce(max(rowid) + 1, ?1) FROM {} WHERE rowid < 0",
                quote(&t.name)
            ),
            [BELOW_FEED_FROM],
            |r| r.get(0),
        )?;
        let ci = t
            .columns
            .iter()
            .position(|c| c.name == rn)
            .ok_or_else(|| AppError::internal("row number column"))?;
        cells.push((ci, Sql::Integer(low)));
    }
    let names: Vec<String> = cells
        .iter()
        .map(|(ci, _)| quote(&t.columns[*ci].name))
        .collect();
    let sql = if names.is_empty() {
        format!("INSERT INTO {} DEFAULT VALUES", quote(&t.name))
    } else {
        format!(
            "INSERT INTO {} ({}) VALUES ({})",
            quote(&t.name),
            names.join(", "),
            vec!["?"; names.len()].join(", ")
        )
    };
    tx.prepare_cached(&sql)?
        .execute(params_from_iter(cells.iter().map(|(_, v)| v)))?;
    Ok(tx.last_insert_rowid())
}

/// 준 열로 덮는다. 자연 열쇠 열은 고치지 않는다. 이미 같은 값이면 쓰지 않고 `false`.
fn update(
    tx: &Transaction<'_>,
    t: &Table,
    rowid: i64,
    cells: &Cells,
    key: &[String],
) -> Result<bool, Fail> {
    let set: Vec<&(usize, Sql)> = cells
        .iter()
        .filter(|(ci, _)| !key.contains(&t.columns[*ci].name))
        .collect();
    if set.is_empty() {
        return Ok(false);
    }
    let table = quote(&t.name);
    let same = set
        .iter()
        .map(|(ci, _)| format!("{} IS ?", quote(&t.columns[*ci].name)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let mut args: Vec<&Sql> = set.iter().map(|(_, v)| v).collect();
    let rid = Sql::Integer(rowid);
    args.push(&rid);
    let unchanged: bool = tx
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM {table} WHERE {same} AND rowid = ?)"
        ))?
        .query_row(params_from_iter(args.iter()), |r| r.get(0))?;
    if unchanged {
        return Ok(false);
    }
    let assign = set
        .iter()
        .map(|(ci, _)| format!("{} = ?", quote(&t.columns[*ci].name)))
        .collect::<Vec<_>>()
        .join(", ");
    tx.prepare_cached(&format!("UPDATE {table} SET {assign} WHERE rowid = ?"))?
        .execute(params_from_iter(args.iter()))?;
    Ok(true)
}

/// 관계 이름 · 양 끝 종류를 계약대로 보고, src 하나에 하나뿐인 관계가 이미 다른 곳을 가리키면 막는다.
/// 양 끝이 없으면 여기서는 넘기고 외래 키 검사가 알린다.
fn check_link(tx: &Connection, t: &Table, cells: &Cells) -> Result<(), Fail> {
    let text = |c: &str| match cell(t, cells, c) {
        Some(Sql::Text(s)) => Some(s.clone()),
        _ => None,
    };
    let (Some(src), Some(dst), Some(rel)) = (text("src"), text("dst"), text("rel")) else {
        return Ok(());
    };
    let kind = |id: &str| -> Result<Option<String>, Fail> {
        Ok(tx
            .prepare_cached("SELECT kind FROM items WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?)
    };
    let (Some(sk), Some(dk)) = (kind(&src)?, kind(&dst)?) else {
        return Ok(());
    };
    let spec = tting_os_store::check_rel(&rel, &sk, &dk)
        .map_err(|e| Fail::Row(Box::new(Bad::new(Some("rel"), Code::CheckFailed, e.text()))))?;
    if spec.one {
        let other: Option<String> = tx
            .prepare_cached(
                "SELECT dst FROM links WHERE src = ?1 AND rel = ?2 AND dst <> ?3 LIMIT 1",
            )?
            .query_row([&src, &rel, &dst], |r| r.get(0))
            .optional()?;
        if let Some(o) = other {
            let mut b = Bad::new(
                Some("dst"),
                Code::UniqueConflict,
                format!("{src} already has a `{rel}` link to {o}; a src has only one"),
            );
            b.key = Some(json!({"src": src, "dst": o, "rel": rel}));
            return Err(Fail::Row(Box::new(b)));
        }
    }
    Ok(())
}

/// 평소 쓰기가 같은 트랜잭션에 남기는 것: 검색 색인 변경 기록, (Slack 맡기기 활동이면) 넘김 기록.
fn after_write(tx: &Transaction<'_>, t: &Table, rowid: i64, inserted: bool) -> Result<(), Fail> {
    if let Some(o) = &t.rule.outbox {
        let row = read_row(tx, t, rowid)?;
        let key = o
            .key
            .iter()
            .map(|k| match row.get(*k) {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => String::new(),
            })
            .collect::<Vec<_>>()
            .join("/");
        let gone = o
            .delete_when
            .is_some_and(|c| row.get(c).is_some_and(|v| !v.is_null()));
        outbox(
            tx,
            o.table,
            &key,
            if gone { Op::Delete } else { Op::Upsert },
        )?;
    }
    if inserted && t.rule.has(Extra::HandoffImported) {
        tx.prepare_cached(
            "INSERT INTO handoff_push (activity_id, outcome, pushed_at)
             SELECT id, 'imported', ?2 FROM activities WHERE rowid = ?1 AND verb = 'handoff' AND source = 'slack'
             ON CONFLICT DO NOTHING",
        )?
        .execute((rowid, Ms::now()))?;
    }
    Ok(())
}

fn read_row(c: &Connection, t: &Table, rowid: i64) -> AppResult<Map<String, Value>> {
    let cols = t
        .columns
        .iter()
        .map(|c| quote(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut st = c
        .prepare_cached(&format!(
            "SELECT {cols} FROM {} WHERE rowid = ?1",
            quote(&t.name)
        ))
        .map_err(db_err)?;
    st.query_row([rowid], |r| {
        let mut m = Map::new();
        for (i, col) in t.columns.iter().enumerate() {
            m.insert(col.name.clone(), to_json(r.get_ref(i)?));
        }
        Ok(m)
    })
    .map_err(db_err)
}

/// 행의 키 `{열: 값}`: 자연 열쇠. 찾는 열이 없는 표는 줄 번호(`rowid`).
fn key_of(c: &Connection, t: &Table, rowid: i64) -> AppResult<Value> {
    if t.natural_key.is_empty() {
        let name = t.row_number.as_deref().unwrap_or("rowid");
        return Ok(Value::Object(Map::from_iter([(
            name.to_string(),
            json!(rowid),
        )])));
    }
    let row = read_row(c, t, rowid)?;
    Ok(Value::Object(
        t.natural_key
            .iter()
            .map(|k| (k.clone(), row.get(k).cloned().unwrap_or(Value::Null)))
            .collect(),
    ))
}

/// 가리키는 행이 없는 외래 키. 묶음을 다 쓴 뒤에 보므로 같은 묶음의 부모는 앞뒤 상관없다.
fn missing_parents(c: &Connection, t: &Table, rowid: i64) -> AppResult<Vec<Bad>> {
    let row = read_row(c, t, rowid)?;
    let mut out = Vec::new();
    for fk in &t.fks {
        let vals: Vec<&Value> = fk
            .pairs
            .iter()
            .map(|(from, _)| row.get(from).unwrap_or(&Value::Null))
            .collect();
        if vals.iter().any(|v| v.is_null()) {
            continue;
        }
        let conds = fk
            .pairs
            .iter()
            .map(|(_, to)| format!("{} = ?", quote(to)))
            .collect::<Vec<_>>()
            .join(" AND ");
        let args: Vec<Sql> = vals.iter().filter_map(|v| key_sql(v)).collect();
        let found: bool = c
            .prepare_cached(&format!(
                "SELECT EXISTS (SELECT 1 FROM {} WHERE {conds})",
                quote(&fk.to_table)
            ))
            .and_then(|mut s| s.query_row(params_from_iter(args), |r| r.get(0)))
            .map_err(db_err)?;
        if !found {
            let (from, to) = &fk.pairs[0];
            let shown = vals
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            out.push(Bad::new(
                Some(from.as_str()),
                Code::MissingParent,
                format!(
                    "no {}.{to} {shown} (import that table first or in the same call)",
                    fk.to_table
                ),
            ));
        }
    }
    Ok(out)
}

/// 제약 오류에 열 이름과, UNIQUE 면 그 값을 이미 쓰는 행의 키를 붙인다.
fn explain(tx: &Connection, t: &Table, cells: &Cells, mut b: Bad) -> Bad {
    let prefix = format!("{}.", t.name);
    let failed: Vec<String> = b
        .message
        .split("failed: ")
        .nth(1)
        .map(|rest| {
            rest.split(", ")
                .filter_map(|c| c.strip_prefix(&prefix))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if b.column.is_none() {
        b.column = failed.first().cloned();
    }
    if b.code != Code::UniqueConflict
        || b.key.is_some()
        || failed.is_empty()
        || failed.iter().any(|c| cell(t, cells, c).is_none())
    {
        return b;
    }
    if let Ok(Some(rowid)) = find_by(tx, t, cells, &failed)
        && let Ok(k) = key_of(tx, t, rowid)
    {
        b.message = format!("{}: already used by {k}", b.message);
        b.key = Some(k);
    }
    b
}
