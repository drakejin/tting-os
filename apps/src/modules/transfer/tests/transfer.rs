//! 데이터 옮기기 시험. app.sqlite · memory.sqlite 를 임시 폴더에 새로 만들어 돈다 (포트는 열지 않는다).

use serde_json::{Map, Value, json};
use tting_os_base::AppResult;
use tting_os_db::{DbFile, Op, Store, db_err};
use tting_os_testkit::TestCtx;
use tting_os_transfer::policy;
use tting_os_transfer::schema::{self, Table};
use tting_os_transfer::{Code, ExportArgs, ImportArgs, Imported, Mode, SchemaArgs};

async fn sql(store: &Store, s: &'static str) {
    store
        .write(move |tx| tx.execute_batch(s).map_err(db_err))
        .await
        .unwrap();
}

async fn page(
    store: &Store,
    table: &str,
    after: Option<String>,
    limit: usize,
) -> tting_os_transfer::Page {
    export(store, table, after, Some(limit), None).await
}

async fn export(
    store: &Store,
    table: &str,
    after: Option<String>,
    limit: Option<usize>,
    since: Option<i64>,
) -> tting_os_transfer::Page {
    tting_os_transfer::export_rows(
        store,
        ExportArgs {
            table: table.into(),
            after,
            limit,
            since,
        },
    )
    .await
    .unwrap()
}

/// 표 전체를 `limit` 쪽으로 넘겨 읽는다.
async fn dump(store: &Store, table: &str, limit: usize) -> Vec<Map<String, Value>> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let p = page(store, table, after, limit).await;
        out.extend(p.rows);
        match p.next_cursor {
            Some(c) => after = Some(c),
            None => return out,
        }
    }
}

async fn put(store: &Store, table: &str, rows: Vec<Value>, mode: Mode, dry_run: bool) -> Imported {
    tting_os_transfer::import_rows(
        store,
        ImportArgs {
            table: table.into(),
            rows,
            mode,
            dry_run,
        },
    )
    .await
    .unwrap()
}

async fn count(store: &Store, sql: &'static str) -> i64 {
    store
        .read(move |c| c.query_row(sql, [], |r| r.get(0)).map_err(db_err))
        .await
        .unwrap()
}

async fn outbox(store: &Store) -> Vec<(String, String, Op)> {
    store
        .outbox_since(0, 1000)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.table, r.key, r.op))
        .collect()
}

fn objects(rows: &[Map<String, Value>]) -> Vec<Value> {
    rows.iter().cloned().map(Value::Object).collect()
}

/// 줄 번호 열을 빼고 글 차례로 줄 세운 행 (줄 번호는 데이터 폴더마다 따로 매긴다).
fn without_row_numbers(rows: Vec<Map<String, Value>>, row_number: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = rows
        .into_iter()
        .map(|mut r| {
            if let Some(n) = row_number {
                r.remove(n);
            }
            Value::Object(r).to_string()
        })
        .collect();
    out.sort();
    out
}

const APP_ROWS: &str = r#"
INSERT INTO items (id, kind, title, body, source, source_id, workspace, status, tags, meta, created_at, updated_at, inserted_at) VALUES
  ('T1', 'task', 'Write spec', 'first body', 'app', 'T1', 'default', 'todo', '["a"]', '{"k":1}', 1765000000000, 1765000000100, 1765000000100),
  ('T2', 'task', 'Review', NULL, 'linear', 'L-2', 'default', 'done', '[]', '{}', 1765000000200, 1765000000300, 1765000000300),
  ('N1', 'note', 'memo', 'note body', 'app', 'N1', 'default', NULL, '[]', '{}', 1765000000400, 1765000000400, 1765000000400);
INSERT INTO item_decisions (item_id, action, until, decided_at) VALUES ('T1', 'date', '2026-12-20', 1765000000500);
INSERT INTO external_ref (item_id, rel, ref, url, created_at) VALUES ('T1', 'pr', 'gh#1', 'https://github.com/acme/web/pull/1', 1765000000600);
INSERT INTO item_activity (item_id, action, actor, detail, at) VALUES ('T1', 'create', 'app', '{}', 1765000000000), ('T1', 'update', 'agent', '{"f":"title"}', 1765000000100);
INSERT INTO task_tombstones (source, source_id, reason, created_at) VALUES ('linear', 'L-9', 'deleted', 1765000000700);
INSERT INTO chat_sessions (id, kind, claude_session_id, task_id, date, started_at, last_at, turns) VALUES
  ('S1', 'app', 'c-1', 'T1', '2026-12-16', 1765000001000, 1765000001200, 2),
  ('S2', 'run', 'c-2', 'T2', '2026-12-16', 1765000002000, 1765000002100, 1);
INSERT INTO chat_messages (session_id, seq, role, text, at) VALUES
  ('S1', 1, 'user', 'hi', 1765000001000), ('S1', 2, 'assistant', 'hello', 1765000001100),
  ('S1', 3, 'user', 'more', 1765000001200), ('S2', 1, 'user', 'go', 1765000002000);
INSERT INTO run_schedules (id, title, recur, created_at) VALUES ('R1', 'weekly', '{"every":{"minutes":60}}', 1765000003000);
INSERT INTO runs (id, task_id, session_id, state, schedule_id, started_at, updated_at) VALUES ('U1', 'T2', 'S2', 'done', 'R1', 1765000002000, 1765000002100);
INSERT INTO preview_comments (id, task_id, n, run_id, body, created_at) VALUES ('P1', 'T2', 1, 'U1', 'looks good', 1765000002200);
INSERT INTO outputs (id, target, kind, task_id, payload, state, idempotency_key, created_at, sent_at) VALUES ('O1', 'slack', 'slack_dm', 'T1', '{"text":"hi"}', 'sent', 'k1', 1765000003100, 1765000003200);
INSERT INTO knowledge_candidates (id, vault, type, title, content_hash, origin, created_at) VALUES ('K1', 'default', 'fact', 'A fact', 'h1', 'chat', 1765000004000);
INSERT INTO truth_judgments (subject, verdict, decided_by, at) VALUES ('cand:K1', 'candidate', 'agent', 1765000004100), ('cand:K1', 'confirmed', 'human', 1765000004200);
INSERT INTO knowledge_checks (id, a, b, verdict, stage, created_at) VALUES ('C1', 'cand:K1', 'cand:K2', 'pending', 1, 1765000004300);
INSERT INTO watches (id, task_id, created_at) VALUES ('W1', 'T1', 1765000005000);
INSERT INTO watch_refs (watch_id, url, kind, checksum) VALUES ('W1', 'https://example.com/a', 'web', 'abc');
INSERT INTO watch_checks (watch_id, checked_at, changed) VALUES ('W1', 1765000005100, 0);
INSERT INTO window_folders (id, workspace, name, created_at, updated_at) VALUES ('F1', 'default', 'Top', 1765000006000, 1765000006000);
INSERT INTO window_folders (id, workspace, parent_id, kind, name, created_at, updated_at) VALUES ('F2', 'default', 'F1', 'epic', 'Child', 1765000006100, 1765000006100);
INSERT INTO window_task_folders (task_id, folder_id) VALUES ('T1', 'F2');
INSERT INTO notices (id, kind, key, level, created_at) VALUES ('X1', 'info', 'server.notice.x', 'info', 1765000007000);
INSERT INTO files (id, task_id, name, mime, size, created_at) VALUES ('FL1', 'T1', 'a.txt', 'text/plain', 3, 1765000008000);
INSERT INTO batch_jobs (id, title, prompt, recur, created_at) VALUES ('B1', 'daily', 'summarize', '{"every":{"minutes":1440}}', 1765000009000);
INSERT INTO batch_job_runs (id, job_id, state, started_at) VALUES ('BR1', 'B1', 'done', 1765000009100);
INSERT INTO search_log (surface, query, hits, at) VALUES ('find', 'spec', 2, 1765000009200);
INSERT INTO trigger_cursors (feed, cursor, updated_at) VALUES ('activities', '7', 1765000009300);
"#;

const MEMORY_ROWS: &str = r#"
INSERT INTO items (id, kind, title, body, source, source_id, tags, meta, created_at, observed_at, inserted_at) VALUES
  ('M1', 'message', 'hello', 'text', 'slack', 'C1/1.0', '[]', '{"thread_key":"C1/1.0","channel_id":"C1"}', 1765000000000, 1765000000000, 1765000000000),
  ('M2', 'person', 'Kim', NULL, 'roster', 'kim', '[]', '{}', NULL, 1765000000000, 1765000000000),
  ('M3', 'issue', 'Bug', 'desc', 'linear', 'L-1', '["x"]', '{}', 1765000000100, 1765000000100, 1765000000100);
INSERT INTO activities (id, source, source_event_id, verb, actor_id, object_id, occurred_at, observed_at) VALUES
  ('A1', 'linear', 'e1', 'assigned', 'M2', 'M3', 1765000000200, 1765000000200),
  ('A2', 'slack', 'handoff:C1:1.0', 'handoff', 'M2', 'M1', 1765000000250, 1765000000250);
INSERT INTO handoff_push (activity_id, outcome, task_id, pushed_at) VALUES ('A2', 'queued', 'T1', 1765000000260);
INSERT INTO links (src, dst, rel, origin, created_at) VALUES ('M3', 'M2', 'assigned_to', 'collect', 1765000000300), ('M1', 'M2', 'from', 'collect', 1765000000310);
INSERT INTO identities (person_id, source, account_id, origin, created_at) VALUES ('M2', 'slack', 'U1', 'roster', 1765000000400);
INSERT INTO subscriptions (id, source, account, kind, scope_id, created_at) VALUES ('SB1', 'slack', 'work', 'channel', 'C1', 1765000000500);
INSERT INTO sync_state (subscription_id, cursor, synced_at) VALUES ('SB1', '1.0', 1765000000600);
INSERT INTO link_history (src, dst, rel, origin, invalid_at, reason) VALUES ('M3', 'M1', 'part_of', 'collect', 1765000000700, 'replaced');
"#;

#[tokio::test]
async fn every_table_has_a_rule() {
    let t = TestCtx::sqlite("").await;
    for store in [t.ctx.app_sqlite().unwrap(), t.ctx.memory_sqlite().unwrap()] {
        let db = store.file();
        let (names, tables): (Vec<String>, Vec<Table>) = store
            .read(move |c| {
                let names = schema::table_names(c)?;
                let tables = names
                    .iter()
                    .filter_map(|n| schema::read_table(c, db, n).transpose())
                    .collect::<AppResult<Vec<_>>>()?;
                Ok((names, tables))
            })
            .await
            .unwrap();
        for r in policy::rules(db) {
            assert!(
                names.contains(&r.table.to_string()),
                "{}.{}: rule without a table",
                db.name(),
                r.table
            );
        }
        for t in &tables {
            let r = t.rule;
            assert_eq!(
                r.table,
                t.name,
                "{}.{} has no rule in policy.rs",
                db.name(),
                t.name
            );
            if r.excluded.is_some() {
                continue;
            }
            let has = |c: &str| t.column(c).is_some();
            assert_eq!(
                t.row_number.is_some(),
                r.natural_key.is_some(),
                "{}.{}: only tables keyed by a row number name a natural key",
                db.name(),
                t.name
            );
            assert!(
                t.natural_key.iter().all(|c| has(c)),
                "{} natural key",
                t.name
            );
            if let Some(c) = r.change {
                let col = t.column(c).unwrap_or_else(|| panic!("{}.{c}", t.name));
                assert_eq!(
                    col.kind,
                    schema::Kind::Integer,
                    "{}.{c} is not a time",
                    t.name
                );
            }
            if let Some(o) = &r.outbox {
                assert!(o.key.iter().all(|c| has(c)), "{} outbox key", t.name);
                assert!(
                    o.delete_when.is_none_or(has),
                    "{} outbox delete_when",
                    t.name
                );
            }
            if let Some(a) = &r.adjust {
                let allowed = t.column(a.column).unwrap().values.clone().unwrap();
                for v in a.from.iter().chain([&a.to]) {
                    assert!(allowed.contains(&json!(v)), "{}.{} {v}", t.name, a.column);
                }
            }
            for s in r.scrub {
                let c = match s {
                    policy::Scrub::Text(c) | policy::Scrub::Json(c) => c,
                };
                assert!(has(c), "{}.{c} scrub", t.name);
            }
            // 줄 번호는 데이터 폴더마다 다시 매기므로 다른 표가 가리키면 안 된다.
            for fk in &t.fks {
                let parent = tables.iter().find(|p| p.name == fk.to_table).unwrap();
                for (_, to) in &fk.pairs {
                    assert!(
                        !parent.is_row_number(to),
                        "{}.{} points at the row number {}.{to}",
                        db.name(),
                        t.name,
                        fk.to_table
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn schema_comes_from_the_open_file() {
    let t = TestCtx::sqlite("").await;
    let app = tting_os_transfer::get_schema(t.ctx.app_sqlite().unwrap(), SchemaArgs::default())
        .await
        .unwrap();
    let mem = tting_os_transfer::get_schema(t.ctx.memory_sqlite().unwrap(), SchemaArgs::default())
        .await
        .unwrap();
    assert_eq!(
        app.schema.as_deref(),
        DbFile::App.migration_name(DbFile::App.schema_version())
    );
    let find = |s: &tting_os_transfer::DbSchema, n: &str| {
        s.tables.iter().find(|x| x.table == n).cloned().unwrap()
    };
    let names = |v: &[&str]| Some(v.iter().map(|s| s.to_string()).collect::<Vec<_>>());

    let items = find(&app, "items");
    assert_eq!(items.primary_key, ["seq"]);
    assert_eq!(items.natural_key, names(&["id"]));
    assert_eq!(items.change_column, None);
    let cols = &items.columns;
    let required: Vec<&str> = cols["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for c in ["id", "kind", "source", "source_id", "workspace"] {
        assert!(required.contains(&c), "{c}");
    }
    assert!(!required.contains(&"seq") && !required.contains(&"tags"));
    assert_eq!(cols["properties"]["tags"]["default"], "[]");
    assert_eq!(cols["properties"]["seq"]["type"], "integer");
    assert!(
        cols["properties"]["seq"]["description"]
            .as_str()
            .unwrap()
            .starts_with("Row number of this data folder")
    );
    assert_eq!(
        cols["properties"]["title"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        cols["properties"]["priority_level"]["enum"],
        json!(["urgent", "high", "medium", "low", "none", null])
    );
    assert!(cols["properties"]["inserted_at"].get("default").is_none());

    let checks = find(&app, "knowledge_checks");
    assert_eq!(
        checks.columns["properties"]["stage"]["enum"],
        json!([1, 2, 3])
    );
    assert_eq!(checks.natural_key, names(&["id"]), "주 키가 곧 자연 열쇠");
    let msgs = find(&app, "chat_messages");
    assert_eq!(msgs.primary_key, ["session_id", "seq"]);
    assert_eq!(
        msgs.refs,
        [json!({"column": "session_id", "to_table": "chat_sessions", "to_column": "id"})]
    );
    let judgments = find(&app, "truth_judgments");
    assert_eq!(judgments.primary_key, ["id"]);
    assert_eq!(
        judgments.natural_key,
        names(&["subject", "verdict", "decided_by", "at"])
    );
    assert_eq!(judgments.change_column, Some("at"));
    assert!(
        judgments.columns["required"]
            .as_array()
            .unwrap()
            .contains(&json!("at")),
        "기본값이 있어도 자연 열쇠 열은 꼭 준다"
    );
    let order = |n: &str| find(&app, n).import_order;
    assert!(
        order("items") < order("chat_sessions") && order("chat_sessions") < order("chat_messages")
    );
    assert!(order("runs") < order("preview_comments") && order("watches") < order("watch_refs"));
    let mut orders: Vec<usize> = app.tables.iter().map(|x| x.import_order).collect();
    orders.sort();
    assert_eq!(orders, (1..=app.tables.len()).collect::<Vec<_>>());

    let excluded: Vec<&str> = app.excluded.iter().map(|e| e.table.as_str()).collect();
    for n in [
        "outbox",
        "oauth_clients",
        "market_cache",
        "market_runs",
        "plugin_registry_cache",
        "trigger_cursors",
        "instance",
    ] {
        assert!(excluded.contains(&n), "{n}");
        assert!(app.tables.iter().all(|x| x.table != n));
    }
    assert!(app.excluded.iter().all(|e| !e.reason.is_empty()));
    assert_eq!(app.tables.len(), 32);
    assert_eq!(mem.tables.len(), 14);

    let mitems = find(&mem, "items");
    assert!(
        mitems.columns["properties"].get("thread_key").is_none(),
        "생성 열은 주고받지 않는다"
    );
    let identities = find(&mem, "identities");
    assert_eq!(identities.primary_key, ["id"]);
    assert_eq!(identities.natural_key, names(&["source", "account_id"]));
    let activities = find(&mem, "activities");
    assert_eq!(activities.primary_key, ["seq"]);
    assert_eq!(activities.natural_key, names(&["id"]));
    assert!(
        activities.columns["properties"]["seq"]["description"]
            .as_str()
            .unwrap()
            .contains("negative")
    );

    let one = tting_os_transfer::get_schema(
        t.ctx.app_sqlite().unwrap(),
        SchemaArgs {
            table: Some("runs".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(one.tables.len(), 1);
    assert_eq!(one.tables[0].import_order, order("runs"));
}

#[tokio::test]
async fn export_pages_by_primary_key_with_since() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    sql(app, APP_ROWS).await;
    let mut seen = Vec::new();
    let mut after = None;
    let mut pages = 0;
    loop {
        let p = page(app, "chat_messages", after, 3).await;
        pages += 1;
        seen.extend(
            p.rows
                .iter()
                .map(|r| (r["session_id"].clone(), r["seq"].clone())),
        );
        match p.next_cursor {
            Some(c) => after = Some(c),
            None => break,
        }
    }
    assert_eq!(pages, 2);
    assert_eq!(
        seen,
        [("S1", 1), ("S1", 2), ("S1", 3), ("S2", 1)].map(|(s, n)| (json!(s), json!(n)))
    );
    // 바뀐 시각 열이 없는 표는 since 와 상관없이 모두 준다
    let all = export(app, "chat_messages", None, None, Some(i64::MAX)).await;
    assert_eq!(all.rows.len(), 4);
    let since = export(app, "truth_judgments", None, None, Some(1765000004150)).await;
    assert_eq!(since.rows.len(), 1);
    assert_eq!(since.rows[0]["verdict"], "confirmed");
    assert!(since.next_cursor.is_none());
    // 줄 번호 주 키 표는 줄 번호 차례로, 줄 번호도 그대로 낸다
    let items = dump(app, "items", 1).await;
    let ids: Vec<(&Value, &Value)> = items.iter().map(|r| (&r["seq"], &r["id"])).collect();
    assert_eq!(
        ids,
        [
            (&json!(1), &json!("T1")),
            (&json!(2), &json!("T2")),
            (&json!(3), &json!("N1"))
        ]
    );

    let e = tting_os_transfer::export_rows(
        app,
        ExportArgs {
            table: "outbox".into(),
            after: None,
            limit: None,
            since: None,
        },
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("not transferred"), "{e}");
    let other = page(app, "items", None, 1).await.next_cursor.unwrap();
    let e = tting_os_transfer::export_rows(
        app,
        ExportArgs {
            table: "runs".into(),
            after: Some(other),
            limit: None,
            since: None,
        },
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("next_cursor"), "{e}");
}

#[tokio::test]
async fn insert_then_upsert_is_idempotent() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    let rows = vec![
        json!({"id": "T1", "kind": "task", "title": "One", "source": "app", "source_id": "T1", "workspace": "default", "status": "todo"}),
        json!({"id": "T2", "seq": 77, "kind": "task", "title": "Two", "source": "app", "source_id": "T2", "workspace": "default"}),
    ];
    let a = put(app, "items", rows.clone(), Mode::Insert, false).await;
    assert_eq!((a.inserted, a.updated, a.skipped.len()), (2, 0, 0));
    assert_eq!(a.last_key, Some(json!({"id": "T2"})));
    let again = put(app, "items", rows.clone(), Mode::Insert, false).await;
    assert_eq!((again.inserted, again.updated), (0, 0));
    assert_eq!(again.skipped, [json!({"id": "T1"}), json!({"id": "T2"})]);

    let mut changed = rows.clone();
    changed[0]["title"] = json!("One!");
    let up = put(app, "items", changed.clone(), Mode::Upsert, false).await;
    assert_eq!((up.inserted, up.updated, up.skipped.len()), (0, 2, 0));
    let again = put(app, "items", changed, Mode::Upsert, false).await;
    assert_eq!((again.inserted, again.updated), (0, 2));
    let stored = dump(app, "items", 10).await;
    assert_eq!(stored[0]["title"], "One!");
    assert_eq!(stored[1]["title"], "Two");
    assert_eq!(stored[1]["seq"], 2, "줄 번호는 받지 않고 새로 매긴다");
    assert_eq!(stored[1]["tags"], "[]", "기본값");
    // 바뀐 행만 색인 변경 기록을 남긴다: 넣은 2 + 고친 1
    let ob = outbox(app).await;
    assert_eq!(ob.len(), 3);
    assert!(
        ob.iter()
            .all(|(t, _, op)| t == "items" && *op == Op::Upsert)
    );
}

#[tokio::test]
async fn a_bad_row_rolls_back_the_whole_batch() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    sql(app, APP_ROWS).await;
    let before = count(app, "SELECT count(*) FROM chat_messages").await;
    let out = put(
        app,
        "chat_messages",
        vec![
            json!({"session_id": "S1", "seq": 9, "role": "user", "text": "ok", "at": 1765000009999_i64}),
            json!({"session_id": "S1", "seq": 10, "role": "robot", "at": "2026-12-16T00:00:00Z"}),
            json!({"session_id": "NOPE", "seq": 1, "role": "user", "at": 1}),
            json!({"session_id": "S1", "seq": 11, "role": "user", "at": 1, "colour": "red"}),
            json!("not a row"),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!((out.inserted, out.updated), (0, 0));
    assert!(out.last_key.is_none() && out.skipped.is_empty() && out.adjusted.is_empty());
    let err = |i: usize, c: &str| {
        out.errors
            .iter()
            .find(|e| e.index == Some(i) && e.column.as_deref() == Some(c))
            .unwrap_or_else(|| panic!("{i} {c}: {:?}", out.errors))
            .clone()
    };
    assert_eq!(err(1, "role").code, Code::CheckFailed);
    assert!(err(1, "role").message.contains("not one of"));
    assert_eq!(err(1, "at").code, Code::InvalidValue);
    assert!(err(1, "at").message.contains("UTC milliseconds"));
    assert_eq!(err(3, "colour").code, Code::UnknownColumn);
    assert!(
        out.errors
            .iter()
            .any(|e| e.index == Some(4) && e.column.is_none() && e.code == Code::InvalidValue)
    );
    assert_eq!(
        count(app, "SELECT count(*) FROM chat_messages").await,
        before
    );
    assert_eq!(count(app, "SELECT count(*) FROM outbox").await, 0);

    // 꼴은 맞고 가리키는 대화방이 없으면 외래 키로 막는다
    let fk = put(
        app,
        "chat_messages",
        vec![
            json!({"session_id": "S1", "seq": 9, "role": "user", "at": 1}),
            json!({"session_id": "NOPE", "seq": 1, "role": "user", "at": 1}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(fk.errors.len(), 1, "{:?}", fk.errors);
    let e = &fk.errors[0];
    assert_eq!(
        (e.index, e.column.as_deref(), e.code),
        (Some(1), Some("session_id"), Code::MissingParent)
    );
    assert!(e.message.contains("chat_sessions.id"));
    assert_eq!(
        count(app, "SELECT count(*) FROM chat_messages").await,
        before
    );
    // 되돌린 뒤에도 파일은 쓸 수 있다 (지연 외래 키 검사가 남지 않는다)
    let ok = put(
        app,
        "chat_messages",
        vec![json!({"session_id": "S1", "seq": 9, "role": "user", "at": 1})],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(ok.inserted, 1, "{:?}", ok.errors);

    // 같은 묶음 안에서는 부모가 뒤에 와도 된다
    let folders = put(
        app,
        "window_folders",
        vec![
            json!({"id": "F9", "workspace": "default", "parent_id": "F8", "name": "child"}),
            json!({"id": "F8", "workspace": "default", "name": "parent"}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(folders.inserted, 2, "{:?}", folders.errors);

    // 다른 행이 이미 쓰는 UNIQUE 값은 그 행의 키를 알려 준다
    let dup = put(
        app,
        "items",
        vec![json!({"id": "T9", "kind": "task", "source": "linear", "source_id": "L-2", "workspace": "default"})],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(dup.errors.len(), 1);
    let e = &dup.errors[0];
    assert_eq!(
        (e.code, e.column.as_deref()),
        (Code::UniqueConflict, Some("source"))
    );
    assert_eq!(e.key, Some(json!({"id": "T2"})));
    assert!(
        e.message.contains(r#"already used by {"id":"T2"}"#),
        "{}",
        e.message
    );

    // 부름 전체가 틀린 것은 줄 차례 없이 알린다
    for (table, n, code) in [
        ("nope", 1, Code::UnknownTable),
        ("outbox", 1, Code::UnknownTable),
        ("items", 501, Code::TooLarge),
    ] {
        let out = put(app, table, vec![json!({}); n], Mode::Insert, false).await;
        assert_eq!(out.errors.len(), 1, "{table}");
        assert_eq!(
            (out.errors[0].index, out.errors[0].code),
            (None, code),
            "{table}"
        );
    }
}

#[tokio::test]
async fn dry_run_checks_and_writes_nothing() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    sql(app, APP_ROWS).await;
    let rows = vec![
        json!({"id": "T3", "kind": "task", "source": "app", "source_id": "T3", "workspace": "default"}),
        json!({"id": "T1", "kind": "task", "title": "changed", "source": "app", "source_id": "T1", "workspace": "default"}),
    ];
    let dry = put(app, "items", rows.clone(), Mode::Upsert, true).await;
    assert_eq!((dry.inserted, dry.updated), (1, 1));
    assert!(dry.errors.is_empty());
    assert_eq!(dry.changed, 0);
    assert_eq!(count(app, "SELECT count(*) FROM items").await, 3);
    assert_eq!(count(app, "SELECT count(*) FROM outbox").await, 0);
    let bad = put(app, "items", vec![json!({"id": "T4"})], Mode::Insert, true).await;
    assert!(
        bad.errors
            .iter()
            .any(|e| e.column.as_deref() == Some("kind") && e.code == Code::MissingField)
    );
}

#[tokio::test]
async fn round_trip_into_a_new_file() {
    let src = TestCtx::sqlite("").await;
    let dst = TestCtx::sqlite("").await;
    sql(src.ctx.app_sqlite().unwrap(), APP_ROWS).await;
    sql(src.ctx.memory_sqlite().unwrap(), MEMORY_ROWS).await;
    for (from, to) in [
        (src.ctx.app_sqlite().unwrap(), dst.ctx.app_sqlite().unwrap()),
        (
            src.ctx.memory_sqlite().unwrap(),
            dst.ctx.memory_sqlite().unwrap(),
        ),
    ] {
        let mut tables = tting_os_transfer::get_schema(from, SchemaArgs::default())
            .await
            .unwrap()
            .tables;
        tables.sort_by_key(|t| t.import_order);
        let mut seen = 0;
        for t in &tables {
            let rows = dump(from, &t.table, 2).await;
            assert_eq!(rows.len() as i64, t.rows, "{}", t.table);
            seen += rows.len();
            for chunk in rows.chunks(3) {
                let out = put(to, &t.table, objects(chunk), Mode::Insert, false).await;
                assert!(out.errors.is_empty(), "{}: {:?}", t.table, out.errors);
            }
        }
        assert!(seen > 10, "{seen}");
        for t in &tables {
            // 줄 번호 표는 줄 번호만 다르다 (받는 쪽이 새로 매긴다)
            let row_number =
                (t.natural_key.as_ref() != Some(&t.primary_key)).then(|| t.primary_key[0].as_str());
            assert_eq!(
                without_row_numbers(dump(from, &t.table, 500).await, row_number),
                without_row_numbers(dump(to, &t.table, 500).await, row_number),
                "{}.{}",
                t.db,
                t.table
            );
        }
    }
    let m = dst.ctx.memory_sqlite().unwrap();
    // 옮긴 Slack 맡기기는 다시 넘기지 않고, 원래 넘김 기록을 그대로 받았다
    assert_eq!(
        count(
            m,
            "SELECT count(*) FROM handoff_push WHERE outcome = 'queued'"
        )
        .await,
        1
    );
    // 옮긴 활동은 자동 트리거 피드(seq > 커서 ≥ 0) 밖에 놓인다
    assert_eq!(
        count(m, "SELECT count(*) FROM activities WHERE seq > 0").await,
        0
    );
}

#[tokio::test]
async fn writes_the_same_side_records_as_the_write_path() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    sql(app, APP_ROWS).await;
    put(
        app,
        "chat_messages",
        vec![json!({"session_id": "S1", "seq": 4, "role": "user", "text": "x", "at": 1})],
        Mode::Insert,
        false,
    )
    .await;
    put(
        app,
        "runs",
        vec![json!({"id": "U2", "task_id": "T1", "state": "stopped", "started_at": 1, "updated_at": 2})],
        Mode::Insert,
        false,
    )
    .await;
    put(
        app,
        "item_decisions",
        vec![json!({"item_id": "T2", "action": "done"})],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(
        outbox(app).await,
        [
            ("chat_messages".to_string(), "S1/4".to_string(), Op::Upsert),
            ("runs".to_string(), "U2".to_string(), Op::Upsert),
        ]
    );
    assert_eq!(
        count(
            app,
            "SELECT count(*) FROM item_activity WHERE item_id = 'T2'"
        )
        .await,
        0,
        "활동 기록을 따로 만들지 않는다"
    );

    let mem = t.ctx.memory_sqlite().unwrap();
    sql(mem, MEMORY_ROWS).await;
    let out = put(
        mem,
        "items",
        vec![
            json!({"id": "M4", "kind": "doc", "source": "notion", "source_id": "n1", "invalid_at": 5}),
            json!({"id": "M5", "kind": "message", "source": "slack", "source_id": "C1/2.0"}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(out.inserted, 2);
    put(
        mem,
        "links",
        vec![json!({"src": "M5", "dst": "M1", "rel": "part_of", "origin": "import"})],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(
        outbox(mem).await,
        [
            ("items".to_string(), "M4".to_string(), Op::Delete),
            ("items".to_string(), "M5".to_string(), Op::Upsert),
            ("items".to_string(), "M5".to_string(), Op::Upsert),
        ]
    );

    // 옮겨 온 Slack 맡기기는 앱으로 다시 넘기지 않는다
    let h = put(
        mem,
        "activities",
        vec![
            json!({"id": "A3", "source": "slack", "source_event_id": "handoff:C1:2.0", "verb": "handoff", "occurred_at": 9}),
            json!({"id": "A4", "source": "linear", "source_event_id": "e4", "verb": "assigned", "occurred_at": 9}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(h.inserted, 2, "{:?}", h.errors);
    assert_eq!(
        count(
            mem,
            "SELECT count(*) FROM handoff_push WHERE activity_id = 'A3' AND outcome = 'imported'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            mem,
            "SELECT count(*) FROM handoff_push WHERE activity_id = 'A4'"
        )
        .await,
        0
    );
    let pending = tting_os_store::ops::pending_handoffs(mem, 10)
        .await
        .unwrap();
    assert!(pending.is_empty(), "{pending:?}");
}

#[tokio::test]
async fn adjusts_rows_the_app_would_run_or_send_again() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    sql(app, APP_ROWS).await;
    let run = put(
        app,
        "runs",
        vec![
            json!({"id": "U3", "task_id": "T1", "state": "working", "started_at": 1, "updated_at": 2}),
            json!({"id": "U4", "task_id": "T1", "state": "waiting", "started_at": 1, "updated_at": 2}),
            json!({"id": "U5", "task_id": "T1", "state": "failed", "started_at": 1, "updated_at": 2}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(run.inserted, 3, "{:?}", run.errors);
    assert_eq!(
        serde_json::to_value(&run.adjusted).unwrap(),
        json!([
            {"table": "runs", "key": {"id": "U3"}, "column": "state", "from": "working", "to": "stopped"},
            {"table": "runs", "key": {"id": "U4"}, "column": "state", "from": "waiting", "to": "stopped"},
        ])
    );
    assert_eq!(
        count(
            app,
            "SELECT count(*) FROM runs WHERE state IN ('queued', 'planning', 'working', 'waiting')"
        )
        .await,
        0
    );

    let queued = json!({"id": "O2", "target": "slack", "kind": "slack_dm", "payload": "{}", "state": "queued", "idempotency_key": "k2"});
    let dry = put(app, "outputs", vec![queued.clone()], Mode::Insert, true).await;
    assert_eq!((dry.inserted, dry.adjusted.len()), (1, 1));
    assert_eq!(
        count(app, "SELECT count(*) FROM outputs WHERE id = 'O2'").await,
        0
    );
    let out = put(app, "outputs", vec![queued], Mode::Insert, false).await;
    assert_eq!(out.adjusted[0].to, json!("held"));
    let resent = put(
        app,
        "outputs",
        vec![json!({"id": "O1", "target": "slack", "kind": "slack_dm", "payload": "{\"text\":\"hi\"}", "state": "sending", "idempotency_key": "k1"})],
        Mode::Upsert,
        false,
    )
    .await;
    assert_eq!((resent.updated, resent.adjusted.len()), (1, 1));
    assert_eq!(
        count(
            app,
            "SELECT count(*) FROM outputs WHERE state IN ('queued', 'sending')"
        )
        .await,
        0
    );
    assert_eq!(
        count(app, "SELECT count(*) FROM outputs WHERE state = 'held'").await,
        2
    );
}

#[tokio::test]
async fn row_number_tables_match_by_natural_key() {
    let t = TestCtx::sqlite("").await;
    let app = t.ctx.app_sqlite().unwrap();
    sql(app, APP_ROWS).await;
    let j = json!({"subject": "cand:K9", "verdict": "confirmed", "decided_by": "human", "at": 1765000009999_i64});
    let key = json!({"subject": "cand:K9", "verdict": "confirmed", "decided_by": "human", "at": 1765000009999_i64});
    let a = put(app, "truth_judgments", vec![j.clone()], Mode::Upsert, false).await;
    assert_eq!(a.inserted, 1);
    assert_eq!(a.last_key, Some(key.clone()));
    let b = put(app, "truth_judgments", vec![j], Mode::Upsert, false).await;
    assert_eq!((b.inserted, b.skipped.clone()), (0, vec![key]));
    // 준 줄 번호는 보지 않는다: 1 번 줄(cand:K1)이 아니라 자연 열쇠로 찾는다
    let c = put(
        app,
        "truth_judgments",
        vec![json!({"id": 1, "subject": "cand:K2", "verdict": "rejected", "decided_by": "x", "at": 5})],
        Mode::Upsert,
        false,
    )
    .await;
    assert_eq!(c.inserted, 1);
    let first = dump(app, "truth_judgments", 10).await;
    assert_eq!(
        (&first[0]["id"], &first[0]["subject"]),
        (&json!(1), &json!("cand:K1"))
    );
    // 덧붙이기만 하는 표는 upsert 여도 있는 행을 고치지 않는다
    let d = put(
        app,
        "truth_judgments",
        vec![json!({"subject": "cand:K1", "verdict": "candidate", "decided_by": "agent", "at": 1765000004100_i64, "reason": "changed"})],
        Mode::Upsert,
        false,
    )
    .await;
    assert_eq!((d.updated, d.skipped.len()), (0, 1));
    assert!(dump(app, "truth_judgments", 10).await[0]["reason"].is_null());
    let e = put(
        app,
        "truth_judgments",
        vec![json!({"subject": "x", "verdict": "confirmed", "decided_by": "h"})],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(
        (e.errors[0].column.as_deref(), e.errors[0].code),
        (Some("at"), Code::MissingField)
    );
    // 덧붙이기만 하는 표가 아니면 upsert 가 고친다
    let f = put(
        app,
        "item_activity",
        vec![json!({"item_id": "T1", "action": "create", "actor": "app", "detail": "{\"via\":\"import\"}", "at": 1765000000000_i64})],
        Mode::Upsert,
        false,
    )
    .await;
    assert_eq!((f.inserted, f.updated), (0, 1));

    let mem = t.ctx.memory_sqlite().unwrap();
    sql(mem, MEMORY_ROWS).await;
    // 새 줄 번호는 음수 칸에서 넣은 차례로 매긴다 (자동 트리거 피드 밖)
    put(
        mem,
        "activities",
        vec![
            json!({"id": "A7", "seq": 70, "source": "linear", "source_event_id": "e7", "verb": "commented", "occurred_at": 1}),
            json!({"id": "A8", "source": "linear", "source_event_id": "e8", "verb": "assigned", "occurred_at": 1}),
            json!({"id": "A9", "seq": 1, "source": "linear", "source_event_id": "e9", "verb": "assigned", "occurred_at": 1}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    let seqs: Vec<(String, i64)> = mem
        .read(|c| {
            tting_os_db::all(
                c,
                "SELECT id, seq FROM activities WHERE id IN ('A7','A8','A9') ORDER BY id",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .await
        .unwrap();
    let base = -(1_i64 << 52);
    assert_eq!(
        seqs,
        [
            ("A7".into(), base),
            ("A8".into(), base + 1),
            ("A9".into(), base + 2)
        ],
        "넣은 차례대로, 피드(seq > 0) 밖"
    );
    let up = put(
        mem,
        "activities",
        vec![json!({"id": "A1", "source": "linear", "source_event_id": "e1", "verb": "closed", "occurred_at": 1})],
        Mode::Upsert,
        false,
    )
    .await;
    assert_eq!((up.updated, up.skipped.len()), (0, 1));
    // 사람 계정은 (source, account_id) 로 찾는다
    let who = put(
        mem,
        "identities",
        vec![json!({"id": 99, "person_id": "M2", "source": "slack", "account_id": "U1", "origin": "roster", "handle": "kim"})],
        Mode::Upsert,
        false,
    )
    .await;
    assert_eq!(
        (who.updated, who.last_key.clone()),
        (1, Some(json!({"source": "slack", "account_id": "U1"})))
    );
    let ids: Vec<(i64, Option<String>)> = mem
        .read(|c| {
            tting_os_db::all(c, "SELECT id, handle FROM identities", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
        })
        .await
        .unwrap();
    assert_eq!(ids, [(1, Some("kim".to_string()))]);
}

#[tokio::test]
async fn follows_the_relation_contract_and_scrubs_like_the_write_path() {
    let t = TestCtx::sqlite("").await;
    let mem = t.ctx.memory_sqlite().unwrap();
    sql(mem, MEMORY_ROWS).await;
    let bad = put(
        mem,
        "links",
        vec![
            json!({"src": "M3", "dst": "M2", "rel": "likes", "origin": "import"}),
            json!({"src": "M1", "dst": "M3", "rel": "from", "origin": "import"}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(bad.errors.len(), 2, "{:?}", bad.errors);
    assert!(bad.errors[0].message.contains("unknown relation"));
    assert_eq!(
        (bad.errors[1].column.as_deref(), bad.errors[1].code),
        (Some("rel"), Code::CheckFailed)
    );
    put(
        mem,
        "items",
        vec![json!({"id": "M6", "kind": "person", "source": "roster", "source_id": "lee"})],
        Mode::Insert,
        false,
    )
    .await;
    let one = put(
        mem,
        "links",
        vec![json!({"src": "M1", "dst": "M6", "rel": "from", "origin": "import"})],
        Mode::Insert,
        false,
    )
    .await;
    let e = &one.errors[0];
    assert_eq!(e.code, Code::UniqueConflict);
    assert_eq!(
        e.key,
        Some(json!({"src": "M1", "dst": "M2", "rel": "from"}))
    );
    assert!(
        e.message.contains("already has a `from` link to M2"),
        "{:?}",
        one.errors
    );

    // 시험용 가짜 토큰은 레포 비밀 검사에 걸리지 않게 실행 중에 조립한다.
    let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
    let out = put(
        mem,
        "items",
        vec![
            json!({"id": "M7", "kind": "message", "source": "slack", "source_id": "C1/7.0", "body": format!("token {secret}"), "meta": format!("{{\"note\":\"{secret}\"}}")}),
            json!({"id": "M8", "kind": "message", "source": "slack", "source_id": "C1/8.0", "body": "plain", "meta": "{\"b\": 1, \"a\": [1.50]}"}),
        ],
        Mode::Insert,
        false,
    )
    .await;
    assert_eq!(out.inserted, 2);
    let rows = dump(mem, "items", 100).await;
    let row = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap().clone();
    assert_eq!(row("M7")["body"], "token [REDACTED]");
    assert_eq!(row("M7")["meta"], r#"{"note":"[REDACTED]"}"#);
    assert_eq!(
        row("M8")["meta"],
        "{\"b\": 1, \"a\": [1.50]}",
        "가릴 것이 없으면 글을 그대로 둔다"
    );
}

#[tokio::test]
async fn memory_rpc_moves_memory_rows_and_tells_the_screen() {
    let t = TestCtx::sqlite("").await;
    let rpc = tting_os_transfer::memory_rpc(t.ctx.clone());
    let mut events = t.ctx.events.subscribe();
    let s = rpc
        .call("memory.data_schema", json!({"table": "items"}))
        .await
        .unwrap();
    assert_eq!(s["tables"][0]["primary_key"], json!(["seq"]));
    assert_eq!(s["tables"][0]["natural_key"], json!(["id"]));
    assert_eq!(
        s["schema"],
        DbFile::Memory
            .migration_name(DbFile::Memory.schema_version())
            .unwrap()
    );
    let rows = json!([{"id": "M1", "kind": "person", "source": "roster", "source_id": "kim"}]);
    let dry = rpc
        .call(
            "memory.import_rows",
            json!({"table": "items", "rows": rows, "mode": "insert", "dry_run": true}),
        )
        .await
        .unwrap();
    assert_eq!(dry["inserted"], 1);
    assert!(
        events.try_recv().is_err(),
        "dry run 은 화면에 알리지 않는다"
    );
    let done = rpc
        .call(
            "memory.import_rows",
            json!({"table": "items", "rows": rows, "mode": "insert"}),
        )
        .await
        .unwrap();
    assert_eq!(
        done,
        json!({"inserted": 1, "updated": 0, "skipped": [], "adjusted": [], "errors": [], "last_key": {"id": "M1"}})
    );
    let ev = events.try_recv().unwrap();
    assert_eq!(
        (ev.kind.as_str(), &ev.data),
        ("changed", &json!({"scope": "memory", "count": 1}))
    );
    assert!(events.try_recv().is_err(), "부름 끝에 한 번");
    let p = rpc
        .call("memory.export_rows", json!({"table": "items"}))
        .await
        .unwrap();
    assert_eq!(p["rows"][0]["id"], "M1");
    assert!(p["next_cursor"].is_null());
    let e = rpc
        .call(
            "memory.import_rows",
            json!({"table": "outbox", "rows": [], "mode": "insert"}),
        )
        .await
        .unwrap();
    assert_eq!(e["errors"][0]["code"], "unknown_table");
    assert!(e["errors"][0]["index"].is_null());
}

#[tokio::test]
async fn instance_is_fixed_per_data_folder() {
    let a = TestCtx::sqlite("").await;
    let b = TestCtx::sqlite("").await;
    let app = a.ctx.app_sqlite().unwrap();
    let id = tting_os_transfer::instance(app).await.unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(tting_os_transfer::instance(app).await.unwrap(), id);
    assert_ne!(
        tting_os_transfer::instance(b.ctx.app_sqlite().unwrap())
            .await
            .unwrap(),
        id
    );
    // 지워졌으면 한 번 다시 만들고 그 뒤로는 그대로 둔다
    sql(app, "DELETE FROM instance").await;
    let again = tting_os_transfer::instance(app).await.unwrap();
    assert_ne!(again, id);
    assert_eq!(tting_os_transfer::instance(app).await.unwrap(), again);
}
