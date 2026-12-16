//! 표 모양을 열린 SQLite 에서 읽는다: `PRAGMA table_xinfo` · `index_list` · `foreign_key_list` 와 표 SQL 의 `CHECK (열 IN (…))`.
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

/// 행을 가리는 키.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// 주 키. 주 키가 행 번호 열뿐이고 빈칸 없는 UNIQUE 열이 있으면 그 열들 (`items.id`).
    Columns(Vec<String>),
    /// 주 키가 행 번호 열(`INTEGER PRIMARY KEY`) 하나뿐이다. 비우면 새 번호를 받는다.
    RowNumber(String),
    /// 주 키가 없다. 숨은 `rowid` 차례로 내보낸다.
    Rowid,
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
    pub key: Key,
    /// `rowid` 와 같은 열 (`INTEGER PRIMARY KEY`).
    pub row_number: Option<String>,
    pub fks: Vec<Fk>,
    pub rule: &'static Rule,
}

impl Table {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// 키 열 이름 (`Rowid` 면 `rowid`).
    pub fn key_columns(&self) -> Vec<String> {
        match &self.key {
            Key::Columns(k) => k.clone(),
            Key::RowNumber(c) => vec![c.clone()],
            Key::Rowid => vec!["rowid".into()],
        }
    }

    /// 빠지면 넣을 수 없는 열: 빈칸이 안 되고 기본값이 없다 (행 번호 열은 비우면 새 번호를 받는다).
    pub fn required(&self, c: &Column) -> bool {
        c.not_null && c.default.is_none() && self.row_number.as_deref() != Some(c.name.as_str())
    }

    fn nullable(&self, c: &Column) -> bool {
        !c.not_null && self.row_number.as_deref() != Some(c.name.as_str())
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
        if self.row_number.as_deref() != Some(c.name.as_str()) {
            return None;
        }
        if self.key == Key::RowNumber(c.name.clone()) {
            return Some("Row number key, valid only inside one database. Leave it out when moving rows from elsewhere: the row gets a new number, and a row whose given values all match an existing row is skipped.".into());
        }
        let mut s = String::from(
            "Row number. Kept when that number is free, otherwise a new one is given.",
        );
        if self.rule.has(Extra::SeqBelowFeed) {
            s.push_str(" New numbers are 0 or below, so the auto-trigger feed does not read imported rows as new.");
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
    let key = match (&row_number, pk.is_empty()) {
        (Some(rn), _) => match unique_key(c, name, &columns)? {
            Some(k) => Key::Columns(k),
            None => Key::RowNumber(rn.clone()),
        },
        (None, true) => Key::Rowid,
        (None, false) => Key::Columns(pk.into_iter().map(|(_, c, _)| c).collect()),
    };
    let fks = foreign_keys(c, name)?;
    Ok(Some(Table {
        db,
        name: name.to_string(),
        columns,
        generated,
        key,
        row_number,
        fks,
        rule,
    }))
}

/// 옮기는 표 하나. 없거나 빼는 표면 오류.
pub fn table(c: &Connection, db: DbFile, name: &str) -> AppResult<Table> {
    let t = read_table(c, db, name)?
        .ok_or_else(|| AppError::not_found(format!("table {}.{name}", db.name())))?;
    if let Some(why) = t.rule.excluded {
        return Err(AppError::invalid(format!(
            "{}.{name} is not transferred ({why})",
            db.name()
        )));
    }
    Ok(t)
}

/// 행 번호 주 키를 대신할 빈칸 없는 UNIQUE 제약(표 정의의 `UNIQUE`). 열이 가장 적은 것.
fn unique_key(c: &Connection, table: &str, columns: &[Column]) -> AppResult<Option<Vec<String>>> {
    let indexes: Vec<String> = all(
        c,
        "SELECT name FROM pragma_index_list(?1) WHERE origin = 'u' AND partial = 0 ORDER BY name",
        [table],
        |r| r.get(0),
    )?;
    let mut best: Option<Vec<String>> = None;
    for ix in indexes {
        let cols: Vec<Option<String>> = all(
            c,
            "SELECT name FROM pragma_index_info(?1) ORDER BY seqno",
            [&ix],
            |r| r.get(0),
        )?;
        let Some(cols) = cols.into_iter().collect::<Option<Vec<String>>>() else {
            continue;
        };
        let all_set = cols
            .iter()
            .all(|n| columns.iter().any(|c| &c.name == n && c.not_null));
        if all_set && best.as_ref().is_none_or(|b| cols.len() < b.len()) {
            best = Some(cols);
        }
    }
    Ok(best)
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
            primary_key: match &t.key {
                Key::Rowid => Vec::new(),
                _ => t.key_columns(),
            },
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
