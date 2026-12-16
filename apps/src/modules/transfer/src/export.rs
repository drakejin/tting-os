//! 내보내기: 주 키 차례 keyset 쪽. 복합 키는 행 값 비교(`(a, b) > (?, ?)`), 주 키가 없는 표는 `rowid`.
//! 줄 번호 열도 그대로 낸다 (넣을 때는 받지 않는다).

use serde::Serialize;
use serde_json::{Map, Value, json};
use tting_os_base::{AppError, AppResult};
use tting_os_db::db_err;
use tting_os_db::rusqlite::types::Value as Sql;
use tting_os_db::rusqlite::{Connection, params_from_iter};

use crate::schema::{Table, quote};
use crate::value::{key_sql, to_json};

/// 한 쪽의 행 JSON 이 이만큼을 넘으면 거기서 끊고 다음 커서를 준다 (적어도 한 행).
const PAGE_BYTES: usize = 1024 * 1024;
const CURSOR_VERSION: u64 = 1;

#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub rows: Vec<Map<String, Value>>,
    pub next_cursor: Option<String>,
}

pub fn export_rows(
    c: &Connection,
    t: &Table,
    after: Option<&str>,
    limit: usize,
    since: Option<i64>,
) -> AppResult<Page> {
    let keys = t.keyset();
    let key_list = keys.iter().map(|k| quote(k)).collect::<Vec<_>>().join(", ");
    let cols = t
        .columns
        .iter()
        .map(|c| quote(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let rowid = t.primary_key.is_empty();
    let mut conds = Vec::new();
    let mut args: Vec<Sql> = Vec::new();
    if let Some(cursor) = after {
        let vals = decode(cursor, t, keys.len())?;
        let marks = vec!["?"; vals.len()].join(", ");
        conds.push(format!("({key_list}) > ({marks})"));
        args.extend(vals);
    }
    if let (Some(s), Some(change)) = (since, t.rule.change) {
        conds.push(format!("{} >= ?", quote(change)));
        args.push(Sql::Integer(s));
    }
    let filter = if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    };
    args.push(Sql::Integer(limit as i64 + 1));
    let sql = format!(
        "SELECT {}{cols} FROM {}{filter} ORDER BY {key_list} LIMIT ?",
        if rowid { "rowid, " } else { "" },
        quote(&t.name),
    );
    let mut st = c.prepare(&sql).map_err(db_err)?;
    let mut q = st.query(params_from_iter(args)).map_err(db_err)?;
    let mut rows = Vec::new();
    let mut last_key: Vec<Value> = Vec::new();
    let mut bytes = 0;
    let mut more = false;
    while let Some(r) = q.next().map_err(db_err)? {
        if rows.len() == limit || (bytes >= PAGE_BYTES && !rows.is_empty()) {
            more = true;
            break;
        }
        let off = usize::from(rowid);
        let mut row = Map::new();
        for (i, col) in t.columns.iter().enumerate() {
            row.insert(
                col.name.clone(),
                to_json(r.get_ref(i + off).map_err(db_err)?),
            );
        }
        last_key = if rowid {
            vec![to_json(r.get_ref(0).map_err(db_err)?)]
        } else {
            keys.iter()
                .map(|k| row.get(k).cloned().unwrap_or(Value::Null))
                .collect()
        };
        bytes += serde_json::to_string(&row).map_or(0, |s| s.len());
        rows.push(row);
    }
    let next_cursor = more.then(|| encode(t, &last_key));
    Ok(Page { rows, next_cursor })
}

/// 불투명 커서: 판 · 파일 · 표 · 마지막 키를 담은 JSON 의 16진 글.
fn encode(t: &Table, key: &[Value]) -> String {
    let v = json!({"v": CURSOR_VERSION, "db": t.db.name(), "t": t.name, "k": key});
    hex::encode(v.to_string())
}

fn decode(cursor: &str, t: &Table, n: usize) -> AppResult<Vec<Sql>> {
    let bad = || {
        AppError::invalid(format!(
            "`after` is not a next_cursor from export_rows for {}.{}",
            t.db.name(),
            t.name
        ))
    };
    let v: Value = hex::decode(cursor.trim())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(bad)?;
    if v["v"] != CURSOR_VERSION || v["db"] != t.db.name() || v["t"] != t.name.as_str() {
        return Err(bad());
    }
    let key = v["k"].as_array().filter(|k| k.len() == n).ok_or_else(bad)?;
    key.iter().map(|k| key_sql(k).ok_or_else(bad)).collect()
}
