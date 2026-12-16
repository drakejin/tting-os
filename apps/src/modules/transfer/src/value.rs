//! JSON ↔ SQLite 저장 꼴. 열 타입은 STRICT 표의 선언대로 받는다: 시각은 ms 정수, JSON 은 글, 참거짓은 0 · 1.

use serde_json::Value;
use tting_os_db::rusqlite::types::{Value as Sql, ValueRef};

use crate::policy::{Rule, Scrub};
use crate::schema::{Column, Kind};

pub(crate) fn to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::String(hex::encode(b)),
    }
}

/// `CHECK (열 IN (…))` 값 목록 밖이면 까닭.
pub(crate) fn allowed(c: &Column, v: &Value) -> Result<(), String> {
    match &c.values {
        Some(values) if !v.is_null() && !values.contains(v) => {
            let list: Vec<String> = values.iter().map(Value::to_string).collect();
            Err(format!("{v} is not one of {}", list.join(", ")))
        }
        _ => Ok(()),
    }
}

/// 열 하나의 값을 저장 꼴로. 꼴이 틀리면 까닭.
pub(crate) fn to_sql(c: &Column, v: &Value) -> Result<Sql, String> {
    if v.is_null() {
        return if c.not_null {
            Err("cannot be null".into())
        } else {
            Ok(Sql::Null)
        };
    }
    match (c.kind, v) {
        (Kind::Integer, Value::Number(n)) => n
            .as_i64()
            .map(Sql::Integer)
            .ok_or_else(|| format!("expected an integer, got {n}")),
        (Kind::Integer, Value::Bool(_)) => {
            Err("expected an integer (0 or 1 for false or true)".into())
        }
        (Kind::Integer, _) => Err("expected an integer (times are UTC milliseconds)".into()),
        (Kind::Real, Value::Number(n)) => n
            .as_f64()
            .map(Sql::Real)
            .ok_or_else(|| format!("expected a number, got {n}")),
        (Kind::Real, _) => Err("expected a number".into()),
        (Kind::Text, Value::String(s)) => Ok(Sql::Text(s.clone())),
        (Kind::Text, _) => {
            Err("expected text (JSON columns take JSON text, for example \"{}\")".into())
        }
        (Kind::Blob, Value::String(s)) => hex::decode(s)
            .map(Sql::Blob)
            .map_err(|_| "expected hex text".to_string()),
        (Kind::Blob, _) => Err("expected hex text".into()),
        (Kind::Any, Value::Number(n)) => Ok(n
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or_default()))),
        (Kind::Any, Value::String(s)) => Ok(Sql::Text(s.clone())),
        (Kind::Any, _) => Err("expected a number or text".into()),
    }
}

/// 커서 · 키 값 (글 · 수).
pub(crate) fn key_sql(v: &Value) -> Option<Sql> {
    match v {
        Value::String(s) => Some(Sql::Text(s.clone())),
        Value::Number(n) => n
            .as_i64()
            .map(Sql::Integer)
            .or_else(|| n.as_f64().map(Sql::Real)),
        _ => None,
    }
}

/// 평소 쓰기가 가리는 열이면 비밀을 가린다. 가릴 것이 없으면 값을 그대로 둔다 (같은 행으로 왕복한다).
pub(crate) fn scrubbed(rule: &Rule, column: &str, v: &Value) -> Value {
    let Value::String(s) = v else {
        return v.clone();
    };
    for sc in rule.scrub {
        match sc {
            Scrub::Text(c) if *c == column => return Value::String(tting_os_scrub::scrub(s)),
            Scrub::Json(c) if *c == column => {
                let Ok(parsed) = serde_json::from_str::<Value>(s) else {
                    return Value::String(tting_os_scrub::scrub(s));
                };
                let clean = tting_os_scrub::scrub_value(&parsed);
                if clean == parsed {
                    return v.clone();
                }
                return Value::String(serde_json::to_string(&clean).unwrap_or_default());
            }
            _ => {}
        }
    }
    v.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn col(kind: Kind, not_null: bool) -> Column {
        Column {
            name: "c".into(),
            kind,
            not_null,
            default: None,
            values: None,
        }
    }

    #[test]
    fn storage_shapes_only() {
        assert_eq!(
            to_sql(&col(Kind::Integer, true), &json!(1765000000123_i64)),
            Ok(Sql::Integer(1765000000123))
        );
        assert!(to_sql(&col(Kind::Integer, true), &json!("2026-12-16T00:00:00Z")).is_err());
        assert!(to_sql(&col(Kind::Integer, true), &json!(true)).is_err());
        assert!(to_sql(&col(Kind::Integer, true), &json!(1.5)).is_err());
        assert!(to_sql(&col(Kind::Integer, true), &Value::Null).is_err());
        assert_eq!(
            to_sql(&col(Kind::Integer, false), &Value::Null),
            Ok(Sql::Null)
        );
        assert_eq!(
            to_sql(&col(Kind::Real, true), &json!(2)),
            Ok(Sql::Real(2.0))
        );
        assert!(to_sql(&col(Kind::Text, true), &json!({"a": 1})).is_err());
        let mut e = col(Kind::Text, true);
        e.values = Some(vec![json!("held"), json!("sent")]);
        assert!(
            allowed(&e, &json!("lost"))
                .unwrap_err()
                .contains("\"held\"")
        );
        assert_eq!(allowed(&e, &json!("sent")), Ok(()));
        assert_eq!(allowed(&e, &Value::Null), Ok(()));
    }
}
