//! 표 모양을 열린 SQLite 에서 읽는다: `PRAGMA table_xinfo` · `foreign_key_list` 와 표 SQL 의 `CHECK (열 IN (…))`.
//! 넣기 검사 · 내보내기 · `get_data_schema` 가 모두 이것 하나를 쓴다. 손으로 쓴 사본은 두지 않는다.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tting_os_base::{AppError, AppResult};
use tting_os_db::rusqlite::Connection;
use tting_os_db::{DbFile, all, first, scalar};

use crate::policy::{self, Extra, Rule};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Integer,
    Real,
    Text,
    Blob,
    Any,
}

impl Kind {
    fn parse(decl: &str) -> Kind {
        match decl.to_ascii_uppercase().as_str() {
            "INTEGER" | "INT" => Kind::Integer,
            "REAL" => Kind::Real,
            "TEXT" => Kind::Text,
            "BLOB" => Kind::Blob,
            _ => Kind::Any,
        }
    }

    fn json_type(self) -> Option<&'static str> {
        match self {
            Kind::Integer => Some("integer"),
            Kind::Real => Some("number"),
            Kind::Text | Kind::Blob => Some("string"),
            Kind::Any => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub kind: Kind,
    pub not_null: bool,
    /// 기본값의 SQL 글 (`'[]'` · `0` · `(CAST(unixepoch('subsec') * 1000 AS INTEGER))`).
    pub default: Option<String>,
    /// `CHECK (열 IN (…))` 의 값 목록.
    pub values: Option<Vec<Value>>,
}

#[derive(Debug, Clone)]
pub struct Fk {
    pub to_table: String,
    /// (이 표의 열, 가리키는 표의 열)
    pub pairs: Vec<(String, String)>,
}

pub struct Table {
    pub db: DbFile,
    pub name: String,
    /// 생성 열을 뺀 열, 표에 적힌 차례.
    pub columns: Vec<Column>,
    /// 생성 열. 저장하지 않는 값이라 주고받지 않는다.
    pub generated: Vec<String>,
    /// 선언된 주 키. 내보내기는 이 차례로 넘긴다. 없으면 숨은 `rowid` 차례다.
    pub primary_key: Vec<String>,
    /// `rowid` 와 같은 열 (`INTEGER PRIMARY KEY`). 데이터 폴더마다 따로 매기는 줄 번호라 넣을 때 받지 않는다.
    pub row_number: Option<String>,
    /// 넣을 때 같은 행을 찾는 열: 줄 번호 표는 규칙의 자연 열쇠, 다른 표는 주 키.
    /// 비면 준 값이 모두 같은 행을 같은 행으로 본다.
    pub natural_key: Vec<String>,
    pub fks: Vec<Fk>,
    pub rule: &'static Rule,
}

impl Table {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// 내보내기 keyset 열 (주 키가 없으면 `rowid`).
    pub fn keyset(&self) -> Vec<String> {
        if self.primary_key.is_empty() {
            vec!["rowid".into()]
        } else {
            self.primary_key.clone()
        }
    }

    pub fn is_row_number(&self, column: &str) -> bool {
        self.row_number.as_deref() == Some(column)
    }

    /// 넣을 때 꼭 주어야 하는 열: 빈칸이 안 되고 기본값이 없는 열, 그리고 기본값이 있어도 같은 행을 찾는 자연 열쇠 열.
    /// 줄 번호 열은 넣을 때 새로 매긴다.
    pub fn required(&self, c: &Column) -> bool {
        !self.is_row_number(&c.name)
            && ((c.not_null && c.default.is_none())
                || (c.default.is_some() && self.natural_key.contains(&c.name)))
    }

    fn nullable(&self, c: &Column) -> bool {
        !c.not_null && !self.is_row_number(&c.name)
    }

    /// 열마다의 JSON Schema.
    pub fn columns_schema(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for c in &self.columns {
            let nullable = self.nullable(c);
            let mut s = Map::new();
            if let Some(t) = c.kind.json_type() {
                s.insert(
                    "type".into(),
                    if nullable {
                        json!([t, "null"])
                    } else {
                        json!(t)
                    },
                );
            }
            if let Some(values) = &c.values {
                let mut v = values.clone();
                if nullable {
                    v.push(Value::Null);
                }
                s.insert("enum".into(), Value::Array(v));
            }
            if let Some(d) = c.default.as_deref().and_then(literal) {
                s.insert("default".into(), d);
            }
            if let Some(d) = self.row_number_note(c) {
                s.insert("description".into(), json!(d));
            }
            if self.required(c) {
                required.push(json!(c.name));
            }
            props.insert(c.name.clone(), Value::Object(s));
        }
        json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
    }

    fn row_number_note(&self, c: &Column) -> Option<String> {
        if !self.is_row_number(&c.name) {
            return None;
        }
        let mut s = String::from(
            "Row number of this data folder, exported for paging. Ignored on import: rows are matched by natural_key and new rows get a new number.",
        );
        if self.rule.has(Extra::SeqBelowFeed) {
            s.push_str(" New numbers are negative, in import order, so the auto-trigger feed does not read imported rows as new.");
        }
        Some(s)
    }

    pub fn refs(&self) -> Vec<Value> {
        self.fks
            .iter()
            .flat_map(|f| {
                f.pairs.iter().map(
                    |(from, to)| json!({"column": from, "to_table": f.to_table, "to_column": to}),
                )
            })
            .collect()
    }
}

/// `get_data_schema` 의 표 하나.
#[derive(Debug, Clone, Serialize)]
pub struct TableInfo {
    pub db: &'static str,
    pub table: String,
    pub primary_key: Vec<String>,
    /// 넣을 때 같은 행을 찾는 열. 줄 번호 표만 주 키와 다르다.
    pub natural_key: Option<Vec<String>>,
    pub import_order: usize,
    pub rows: i64,
    pub change_column: Option<&'static str>,
    pub columns: Value,
    pub refs: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Excluded {
    pub db: &'static str,
    pub table: String,
    pub reason: &'static str,
}

/// 파일 하나의 모양. `schema` 는 마지막으로 적용된 마이그레이션 이름이다.
#[derive(Debug, Clone, Serialize)]
pub struct DbSchema {
    pub schema: Option<String>,
    pub tables: Vec<TableInfo>,
    pub excluded: Vec<Excluded>,
}

/// 이 파일의 표 이름 (SQLite 내부 표 빼고), 이름 차례.
pub fn table_names(c: &Connection) -> AppResult<Vec<String>> {
    all(
        c,
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
        [],
        |r| r.get(0),
    )
}

/// 표 하나를 읽는다. 없으면 `None`.
pub fn read_table(c: &Connection, db: DbFile, name: &str) -> AppResult<Option<Table>> {
    let sql: Option<String> = first(
        c,
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?1",
        [name],
        |r| r.get(0),
    )?;
    let Some(sql) = sql else {
        return Ok(None);
    };
    let rule = policy::rule(db, name);
    let raw: Vec<(String, String, bool, Option<String>, i64, i64)> = all(
        c,
        "SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1) ORDER BY cid",
        [name],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )?;
    let checks = check_values(&sql);
    let mut columns = Vec::new();
    let mut generated = Vec::new();
    let mut pk: Vec<(i64, String, String)> = Vec::new();
    for (col, decl, not_null, default, pk_pos, hidden) in raw {
        if hidden != 0 {
            generated.push(col);
            continue;
        }
        if pk_pos > 0 {
            pk.push((pk_pos, col.clone(), decl.clone()));
        }
        columns.push(Column {
            values: checks.get(&col).cloned(),
            name: col,
            kind: Kind::parse(&decl),
            not_null,
            default,
        });
    }
    pk.sort();
    if sql.to_ascii_uppercase().contains("WITHOUT ROWID") {
        return Err(AppError::internal(format!(
            "{}.{name}: WITHOUT ROWID tables are not supported",
            db.name()
        )));
    }
    let row_number = match pk.as_slice() {
        [(_, col, decl)] if decl.eq_ignore_ascii_case("INTEGER") => Some(col.clone()),
        _ => None,
    };
    let primary_key: Vec<String> = pk.into_iter().map(|(_, c, _)| c).collect();
    let natural_key = match (&row_number, rule.natural_key) {
        (Some(_), Some(k)) => k.iter().map(|c| c.to_string()).collect(),
        (Some(_), None) => Vec::new(),
        (None, _) => primary_key.clone(),
    };
    let fks = foreign_keys(c, name)?;
    Ok(Some(Table {
        db,
        name: name.to_string(),
        columns,
        generated,
        primary_key,
        row_number,
        natural_key,
        fks,
        rule,
    }))
}

/// 옮기는 표 하나. 없거나 빼는 표면 `Err(까닭)`.
pub fn transferable(c: &Connection, db: DbFile, name: &str) -> AppResult<Result<Table, String>> {
    let Some(t) = read_table(c, db, name)? else {
        return Ok(Err(format!("no table {}.{name}", db.name())));
    };
    if let Some(why) = t.rule.excluded {
        return Ok(Err(format!(
            "{}.{name} is not transferred ({why})",
            db.name()
        )));
    }
    Ok(Ok(t))
}

/// 옮기는 표 하나. 없거나 빼는 표면 오류.
pub fn table(c: &Connection, db: DbFile, name: &str) -> AppResult<Table> {
    transferable(c, db, name)?.map_err(AppError::invalid)
}

fn foreign_keys(c: &Connection, table: &str) -> AppResult<Vec<Fk>> {
    let raw: Vec<(i64, String, String, Option<String>)> = all(
        c,
        "SELECT id, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
        [table],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let mut by_id: BTreeMap<i64, Fk> = BTreeMap::new();
    for (id, to_table, from, to) in raw {
        let to = match to {
            Some(t) => t,
            None => primary_key_of(c, &to_table)?
                .into_iter()
                .nth(by_id.get(&id).map_or(0, |f| f.pairs.len()))
                .unwrap_or_else(|| "rowid".into()),
        };
        by_id
            .entry(id)
            .or_insert_with(|| Fk {
                to_table,
                pairs: Vec::new(),
            })
            .pairs
            .push((from, to));
    }
    Ok(by_id.into_values().collect())
}

fn primary_key_of(c: &Connection, table: &str) -> AppResult<Vec<String>> {
    all(
        c,
        "SELECT name FROM pragma_table_xinfo(?1) WHERE pk > 0 ORDER BY pk",
        [table],
        |r| r.get(0),
    )
}

static CHECK_IN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)CHECK\s*\(\s*(?:"?(\w+)"?\s+IS\s+NULL\s+OR\s+)?"?(\w+)"?\s+IN\s*\(([^()]*)\)\s*\)"#,
    )
    .expect("check pattern")
});

/// `CHECK (열 IN ('a', 'b'))` · `CHECK (열 IS NULL OR 열 IN (…))` · `CHECK (열 IN (1, 2))` 의 값 목록.
fn check_values(sql: &str) -> BTreeMap<String, Vec<Value>> {
    let mut out = BTreeMap::new();
    for m in CHECK_IN.captures_iter(sql) {
        let col = m[2].to_string();
        if m.get(1).is_some_and(|n| n.as_str() != col) {
            continue;
        }
        if let Some(values) = list(&m[3]) {
            out.insert(col, values);
        }
    }
    out
}

/// `'a', 'b''c', 3` → 값들. 글 · 수가 아닌 것이 있으면 `None`.
fn list(s: &str) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
            chars.next();
        }
        let Some(&c) = chars.peek() else {
            break;
        };
        if c == '\'' {
            chars.next();
            let mut v = String::new();
            loop {
                match chars.next()? {
                    '\'' if chars.peek() == Some(&'\'') => {
                        chars.next();
                        v.push('\'');
                    }
                    '\'' => break,
                    ch => v.push(ch),
                }
            }
            out.push(Value::String(v));
        } else {
            let mut tok = String::new();
            while chars.peek().is_some_and(|c| *c != ',') {
                tok.push(chars.next()?);
            }
            out.push(json!(tok.trim().parse::<i64>().ok()?));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// 기본값 SQL 이 글자 그대로의 값이면 그 값. 식(지금 시각 등)이면 `None`.
pub(crate) fn literal(sql: &str) -> Option<Value> {
    let s = sql.trim();
    if let Some(inner) = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
        return Some(Value::String(inner.replace("''", "'")));
    }
    if s.eq_ignore_ascii_case("NULL") {
        return Some(Value::Null);
    }
    if let Ok(i) = s.parse::<i64>() {
        return Some(json!(i));
    }
    s.parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
}

/// 파일 하나의 모양. `only` 면 그 표만 (없으면 빈 목록).
pub fn schema(c: &Connection, db: DbFile, only: Option<&str>) -> AppResult<DbSchema> {
    let version: u32 = scalar(c, "PRAGMA user_version", [])?;
    let mut kept = Vec::new();
    let mut excluded = Vec::new();
    for name in table_names(c)? {
        let rule = policy::rule(db, &name);
        if let Some(reason) = rule.excluded {
            excluded.push(Excluded {
                db: db.name(),
                table: name,
                reason,
            });
            continue;
        }
        if let Some(t) = read_table(c, db, &name)? {
            kept.push(t);
        }
    }
    let order = import_order(&kept);
    let mut tables = Vec::new();
    for t in &kept {
        if only.is_some_and(|o| o != t.name) {
            continue;
        }
        let rows: i64 = scalar(c, &format!("SELECT count(*) FROM {}", quote(&t.name)), [])?;
        tables.push(TableInfo {
            db: db.name(),
            table: t.name.clone(),
            primary_key: t.primary_key.clone(),
            natural_key: (!t.natural_key.is_empty()).then(|| t.natural_key.clone()),
            import_order: order[&t.name],
            rows,
            change_column: t.rule.change,
            columns: t.columns_schema(),
            refs: t.refs(),
        });
    }
    excluded.retain(|e| only.is_none_or(|o| o == e.table));
    Ok(DbSchema {
        schema: db.migration_name(version).map(str::to_string),
        tables,
        excluded,
    })
}

/// 가리키는 표를 먼저 넣는 차례 (1 부터). 같은 표를 가리키는 것 · 옮기지 않는 표를 가리키는 것은 묶지 않는다.
fn import_order(tables: &[Table]) -> BTreeMap<String, usize> {
    let names: BTreeSet<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    let mut deps: BTreeMap<&str, BTreeSet<&str>> = tables
        .iter()
        .map(|t| {
            let d = t
                .fks
                .iter()
                .map(|f| f.to_table.as_str())
                .filter(|to| *to != t.name && names.contains(to))
                .collect();
            (t.name.as_str(), d)
        })
        .collect();
    let mut order = BTreeMap::new();
    while !deps.is_empty() {
        let ready: Vec<&str> = deps
            .iter()
            .filter(|(_, d)| d.is_empty())
            .map(|(n, _)| *n)
            .collect();
        // 고리가 있으면 남은 것을 이름 차례로 둔다 (지연된 외래 키 검사가 한 묶음 안은 받아 준다).
        let ready = if ready.is_empty() {
            deps.keys().copied().collect()
        } else {
            ready
        };
        for n in ready {
            deps.remove(n);
            order.insert(n.to_string(), order.len() + 1);
            for d in deps.values_mut() {
                d.remove(n);
            }
        }
    }
    order
}

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_check_lists() {
        let v = check_values(
            "CREATE TABLE t (a TEXT CHECK (a IN ('x', 'y''z')), b TEXT CHECK (b IS NULL OR b IN ('p')), s INTEGER NOT NULL CHECK (s IN (1, 2, 3)), c TEXT CHECK (other IS NULL OR c IN ('q')))",
        );
        assert_eq!(v["a"], vec![json!("x"), json!("y'z")]);
        assert_eq!(v["b"], vec![json!("p")]);
        assert_eq!(v["s"], vec![json!(1), json!(2), json!(3)]);
        assert!(!v.contains_key("c"));
    }

    #[test]
    fn literal_defaults_only() {
        assert_eq!(literal("'[]'"), Some(json!("[]")));
        assert_eq!(literal("'it''s'"), Some(json!("it's")));
        assert_eq!(literal("0"), Some(json!(0)));
        assert_eq!(literal("NULL"), Some(Value::Null));
        assert_eq!(
            literal("(CAST(unixepoch('subsec') * 1000 AS INTEGER))"),
            None
        );
    }
}
