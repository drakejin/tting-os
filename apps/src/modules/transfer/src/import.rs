//! 넣기: 묶음 하나 = 트랜잭션 하나. 한 행이라도 틀리면 모두 되돌리고, `dry_run` 이면 검사만 하고 되돌린다.
//!
//! 키로 겹침을 본다 — `insert` 는 있는 행을 건너뛰고 `upsert` 는 준 열로 덮는다. 그래서 같은 묶음을 다시 보내도 결과가 같다.
//! 평소 쓰기가 같은 트랜잭션에 남기는 부속 기록(검색 색인 `outbox`)을 같이 쓰고, 넣은 행으로 다른 일을 일으키지 않는다.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tting_os_base::{AppError, AppResult};
use tting_os_db::rusqlite::types::Value as Sql;
use tting_os_db::rusqlite::{self, Connection, OptionalExtension, Transaction, params_from_iter};
use tting_os_db::{Ms, Op, db_err, outbox};

use crate::policy::Extra;
use crate::schema::{Key, Table, quote};
use crate::value::{scrubbed, to_json, to_sql};

/// 한 번에 넣는 행 수.
pub const IMPORT_MAX: usize = 500;
/// 이보다 많은 오류는 세지 않고 멈춘다.
const ERRORS_MAX: usize = 200;
const SAVEPOINT: &str = "tting_os_transfer";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Insert,
    Upsert,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowError {
    pub index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Imported {
    pub inserted: usize,
    pub updated: usize,
    /// 쓰지 않은 행의 키: `insert` 에서 이미 있던 행, 덧붙이기만 하는 표에서 이미 있던 행, 같은 값의 행이 있는 키 없는 행.
    pub skipped: Vec<Value>,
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

/// 행 하나를 쓰지 못한 까닭. `Fatal` 은 묶음 전체를 멈춘다 (디스크 · 입출력).
enum Fail {
    Row(Option<String>, String),
    Fatal(AppError),
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::ConstraintViolation) => Fail::Row(None, e.to_string()),
            _ => Fail::Fatal(db_err(e)),
        }
    }
}

impl From<AppError> for Fail {
    fn from(e: AppError) -> Self {
        Fail::Fatal(e)
    }
}

/// 열 순번과 저장할 값.
type Cells = Vec<(usize, Sql)>;

pub fn import_rows(
    tx: &Transaction<'_>,
    t: &Table,
    rows: &[Value],
    mode: Mode,
    dry_run: bool,
) -> AppResult<Imported> {
    if rows.len() > IMPORT_MAX {
        return Err(AppError::invalid(format!(
            "at most {IMPORT_MAX} rows per call (got {})",
            rows.len()
        )));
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
    for (index, row) in rows.iter().enumerate() {
        if out.errors.len() >= ERRORS_MAX {
            break;
        }
        let cells = match prepare(t, row) {
            Ok(c) => c,
            Err(errs) => {
                out.errors
                    .extend(errs.into_iter().map(|(column, message)| RowError {
                        index,
                        column,
                        message,
                    }));
                continue;
            }
        };
        match write(tx, t, &cells, mode) {
            Ok(w) => {
                out.last_key = Some(key_of(tx, t, w.rowid)?);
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
                    Outcome::Skipped => out.skipped.push(out.last_key.clone().unwrap_or_default()),
                }
                if w.outcome != Outcome::Skipped {
                    placed.push((index, w.rowid));
                }
            }
            Err(Fail::Row(column, message)) => {
                let message = explain(tx, t, &cells, message);
                out.errors.push(RowError {
                    index,
                    column: column.or_else(|| failed_column(t, &message)),
                    message,
                })
            }
            Err(Fail::Fatal(e)) => return Err(e),
        }
    }
    if out.errors.is_empty() {
        for (index, rowid) in placed {
            for (column, message) in missing_parents(tx, t, rowid)? {
                out.errors.push(RowError {
                    index,
                    column: Some(column),
                    message,
                });
            }
        }
    }
    Ok(out)
}

/// 행을 검사해 저장할 값으로 바꾼다. 틀린 열마다 (열, 까닭).
fn prepare(t: &Table, row: &Value) -> Result<Cells, Vec<(Option<String>, String)>> {
    let Some(obj) = row.as_object() else {
        return Err(vec![(None, "a row must be an object of columns".into())]);
    };
    let mut errs = Vec::new();
    let mut cells = Vec::new();
    for (name, v) in obj {
        let Some(ci) = t.columns.iter().position(|c| &c.name == name) else {
            let why = if t.generated.contains(name) {
                "generated column: leave it out"
            } else {
                "unknown column"
            };
            errs.push((Some(name.clone()), why.to_string()));
            continue;
        };
        if v.is_null() && t.row_number.as_deref() == Some(name.as_str()) {
            continue;
        }
        if let Some(r) = &t.rule.refuse
            && r.column == name
            && v.as_str().is_some_and(|s| r.values.contains(&s))
        {
            errs.push((
                Some(name.clone()),
                format!("{v}: {}; import it as \"{}\" instead", r.why, r.instead),
            ));
            continue;
        }
        match to_sql(&t.columns[ci], &scrubbed(t.rule, name, v)) {
            Ok(s) => cells.push((ci, s)),
            Err(m) => errs.push((Some(name.clone()), m)),
        }
    }
    for c in &t.columns {
        if t.required(c) && !obj.contains_key(&c.name) {
            errs.push((Some(c.name.clone()), "required".into()));
        }
    }
    if errs.is_empty() {
        Ok(cells)
    } else {
        Err(errs)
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
    let key: Option<Vec<String>> = match &t.key {
        Key::Columns(k) => Some(k.clone()),
        Key::RowNumber(c) => cells
            .iter()
            .any(|(ci, _)| t.columns[*ci].name == *c)
            .then(|| vec![c.clone()]),
        Key::Rowid => None,
    };
    let found = match &key {
        Some(k) => find_by(tx, t, cells, k)?,
        // 키 없는 행: 준 값이 모두 같은 행이 있으면 그 행이다.
        None => find_by(tx, t, cells, &given_names(t, cells))?,
    };
    let Some(rowid) = found else {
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
    let keep =
        mode == Mode::Insert && !(t.rule.has(Extra::ImportedYields) && placeholder(tx, rowid)?);
    if key.is_none() || keep || t.rule.append_only {
        return Ok(Written {
            rowid,
            outcome: Outcome::Skipped,
        });
    }
    let changed = update(tx, t, rowid, cells, key.as_deref().unwrap_or_default())?;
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

fn given_names(t: &Table, cells: &Cells) -> Vec<String> {
    cells
        .iter()
        .map(|(ci, _)| t.columns[*ci].name.clone())
        .collect()
}

fn cell<'a>(t: &Table, cells: &'a Cells, name: &str) -> Option<&'a Sql> {
    cells
        .iter()
        .find(|(ci, _)| t.columns[*ci].name == name)
        .map(|(_, v)| v)
}

/// `cols` 값이 모두 같은(`IS`) 행의 rowid.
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

fn insert(tx: &Transaction<'_>, t: &Table, cells: &Cells) -> Result<i64, Fail> {
    let mut cells = cells.clone();
    let key_number = matches!(&t.key, Key::RowNumber(_));
    if let Some(rn) = t.row_number.as_deref().filter(|_| !key_number) {
        // 행 번호는 빈 번호면 지키고, 다른 행이 쓰고 있으면 새로 받는다.
        if let Some(pos) = cells.iter().position(|(ci, _)| t.columns[*ci].name == rn) {
            let taken: bool = tx
                .prepare_cached(&format!(
                    "SELECT EXISTS (SELECT 1 FROM {} WHERE rowid = ?1)",
                    quote(&t.name)
                ))?
                .query_row([&cells[pos].1], |r| r.get(0))?;
            if taken {
                cells.remove(pos);
            }
        }
        let has = cells.iter().any(|(ci, _)| t.columns[*ci].name == rn);
        if !has && t.rule.has(Extra::SeqBelowFeed) {
            let low: i64 = tx.query_row(
                &format!(
                    "SELECT min(coalesce(min(rowid), 1), 1) - 1 FROM {}",
                    quote(&t.name)
                ),
                [],
                |r| r.get(0),
            )?;
            let ci = t
                .columns
                .iter()
                .position(|c| c.name == rn)
                .ok_or_else(|| AppError::internal("row number column"))?;
            cells.push((ci, Sql::Integer(low)));
        }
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

/// 준 열로 덮는다. 키 열과 행 번호 열은 고치지 않는다. 이미 같은 값이면 쓰지 않고 `false`.
fn update(
    tx: &Transaction<'_>,
    t: &Table,
    rowid: i64,
    cells: &Cells,
    key: &[String],
) -> Result<bool, Fail> {
    let set: Vec<&(usize, Sql)> = cells
        .iter()
        .filter(|(ci, _)| {
            let n = &t.columns[*ci].name;
            !key.contains(n) && t.row_number.as_deref() != Some(n.as_str())
        })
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
        .map_err(|e| Fail::Row(Some("rel".into()), e.text().to_string()))?;
    if spec.one {
        let other: Option<String> = tx
            .prepare_cached(
                "SELECT dst FROM links WHERE src = ?1 AND rel = ?2 AND dst <> ?3 LIMIT 1",
            )?
            .query_row([&src, &rel, &dst], |r| r.get(0))
            .optional()?;
        if let Some(o) = other {
            return Err(Fail::Row(
                Some("dst".into()),
                format!("{src} already has a `{rel}` link to {o}; a src has only one"),
            ));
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

/// 행의 키 `{열: 값}` (주 키가 없는 표는 `{"rowid": n}`).
fn key_of(c: &Connection, t: &Table, rowid: i64) -> AppResult<Value> {
    if t.key == Key::Rowid {
        return Ok(serde_json::json!({ "rowid": rowid }));
    }
    let row = read_row(c, t, rowid)?;
    Ok(Value::Object(
        t.key_columns()
            .into_iter()
            .map(|k| {
                let v = row.get(&k).cloned().unwrap_or(Value::Null);
                (k, v)
            })
            .collect(),
    ))
}

/// 가리키는 행이 없는 외래 키 (열, 까닭). 묶음을 다 쓴 뒤에 보므로 같은 묶음의 부모는 앞뒤 상관없다.
fn missing_parents(c: &Connection, t: &Table, rowid: i64) -> AppResult<Vec<(String, String)>> {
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
        let args: Vec<Sql> = vals
            .iter()
            .filter_map(|v| crate::value::key_sql(v))
            .collect();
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
            out.push((
                from.clone(),
                format!(
                    "no {}.{to} {shown} (import that table first or in the same call)",
                    fk.to_table
                ),
            ));
        }
    }
    Ok(out)
}

/// 제약 오류에 붙일 말: UNIQUE 면 그 값을 이미 쓰는 행의 키.
fn explain(tx: &Connection, t: &Table, cells: &Cells, message: String) -> String {
    let Some(list) = message.strip_prefix("UNIQUE constraint failed: ") else {
        return message;
    };
    let cols: Vec<String> = list
        .split(", ")
        .filter_map(|c| c.strip_prefix(&format!("{}.", t.name)))
        .map(str::to_string)
        .collect();
    if cols.is_empty() || cols.iter().any(|c| cell(t, cells, c).is_none()) {
        return message;
    }
    match find_by(tx, t, cells, &cols) {
        Ok(Some(rowid)) => match key_of(tx, t, rowid) {
            Ok(k) => format!("{message}: already used by {k}"),
            Err(_) => message,
        },
        _ => message,
    }
}

/// `NOT NULL constraint failed: items.kind` · `UNIQUE constraint failed: items.source, ...` 의 첫 열.
fn failed_column(t: &Table, message: &str) -> Option<String> {
    let rest = message.split("failed: ").nth(1)?;
    let first = rest.split([',', ':']).next()?.trim();
    first
        .strip_prefix(&format!("{}.", t.name))
        .map(str::to_string)
}
