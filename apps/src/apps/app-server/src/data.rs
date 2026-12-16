//! 데이터 옮기기 MCP(`/mcp/data`): `get_data_schema` · `export_rows` · `import_rows`.
//! 설명은 `skills/app-sessions/data-mcp-tools/SKILL.md`. 대화 · Run 세션의 MCP(`/mcp`)에는 두지 않는다.
//!
//! app 표는 여기서 앱 쓰기 연결로, memory 표는 memory 서버 `/agent/call` 로 넘긴다(`memory.record_sent` 와 같은 길).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tting_os_base::{AppError, AppResult};
use tting_os_db::{DbFile, from_ms};
use tting_os_mcp::{
    ToolOutput, ToolRegistry, arg, boolean, enumeration, integer, object, req, str_arg, string,
};
use tting_os_runtime::Ctx;
use tting_os_server_kit::AgentClient;
use tting_os_transfer::{ExportArgs, ImportArgs, SchemaArgs};

/// 묶음 하나(500행)를 memory 서버가 넣고 답할 때까지.
const MEMORY_TIMEOUT: Duration = Duration::from_secs(120);
const DBS: [&str; 2] = ["app", "memory"];

pub(crate) fn tools(ctx: Arc<Ctx>, reg: &mut ToolRegistry) -> AppResult<()> {
    let skills = ctx.skills.get();
    reg.define_with(
        &ctx,
        &skills,
        "get_data_schema",
        vec![arg("db", enumeration(&DBS)), arg("table", string())],
        |c, a, _| async move {
            let v = get_schema(&c, str_arg(&a, "db"), str_arg(&a, "table")).await?;
            let tables = v["tables"].as_array().map_or(0, Vec::len);
            let excluded = v["excluded"].as_array().map_or(0, Vec::len);
            Ok(ToolOutput::new(
                format!("{tables} tables to transfer, {excluded} excluded"),
                v,
            ))
        },
    )?;
    reg.define_with(
        &ctx,
        &skills,
        "export_rows",
        vec![
            req("db", enumeration(&DBS)),
            req("table", string()),
            arg("after", string()),
            arg(
                "limit",
                json!({"type": "integer", "minimum": 1, "maximum": tting_os_transfer::EXPORT_LIMIT_MAX}),
            ),
            arg("since", integer()),
        ],
        |c, a, _| async move {
            let db = tting_os_transfer::db_file(str_arg(&a, "db").unwrap_or_default())?;
            let ea: ExportArgs = serde_json::from_value(a.clone())
                .map_err(|e| AppError::invalid(format!("bad arguments: {e}")))?;
            let table = ea.table.clone();
            let v = match db {
                DbFile::App => {
                    serde_json::to_value(tting_os_transfer::export_rows(c.app_sqlite()?, ea).await?)?
                }
                DbFile::Memory => memory(&c, "memory.export_rows", without_db(&a)).await?,
            };
            let n = v["rows"].as_array().map_or(0, Vec::len);
            let more = if v["next_cursor"].is_string() {
                "more with next_cursor"
            } else {
                "end of table"
            };
            Ok(ToolOutput::new(
                format!("{n} rows of {}.{table}; {more}", db.name()),
                v,
            ))
        },
    )?;
    reg.define_with(
        &ctx,
        &skills,
        "import_rows",
        vec![
            req("db", enumeration(&DBS)),
            req("table", string()),
            req(
                "rows",
                json!({"type": "array", "items": object(), "maxItems": tting_os_transfer::IMPORT_MAX}),
            ),
            req("mode", enumeration(&["insert", "upsert"])),
            arg("dry_run", boolean()),
        ],
        |c, a, _| async move {
            let db = tting_os_transfer::db_file(str_arg(&a, "db").unwrap_or_default())?;
            let ia: ImportArgs = serde_json::from_value(a.clone())
                .map_err(|e| AppError::invalid(format!("bad arguments: {e}")))?;
            let (table, dry_run) = (ia.table.clone(), ia.dry_run);
            let v = match db {
                DbFile::App => import_app(&c, ia).await?,
                DbFile::Memory => memory(&c, "memory.import_rows", without_db(&a)).await?,
            };
            Ok(ToolOutput::new(import_summary(db, &table, dry_run, &v), v))
        },
    )?;
    Ok(())
}

async fn get_schema(ctx: &Ctx, db: Option<&str>, table: Option<&str>) -> AppResult<Value> {
    let want = db.map(tting_os_transfer::db_file).transpose()?;
    let mut names = Map::new();
    let mut tables = Vec::new();
    let mut excluded = Vec::new();
    for file in [DbFile::App, DbFile::Memory] {
        if want.is_some_and(|w| w != file) {
            names.insert(file.name().into(), Value::Null);
            continue;
        }
        let s = match file {
            DbFile::App => serde_json::to_value(
                tting_os_transfer::get_schema(
                    ctx.app_sqlite()?,
                    SchemaArgs {
                        table: table.map(str::to_string),
                    },
                )
                .await?,
            )?,
            DbFile::Memory => memory(ctx, "memory.data_schema", json!({"table": table})).await?,
        };
        names.insert(file.name().into(), s["schema"].clone());
        tables.extend(s["tables"].as_array().cloned().unwrap_or_default());
        excluded.extend(s["excluded"].as_array().cloned().unwrap_or_default());
    }
    if let Some(t) = table
        && tables.is_empty()
        && excluded.is_empty()
    {
        return Err(AppError::not_found(format!("table {t}")));
    }
    Ok(json!({
        "format": tting_os_transfer::FORMAT,
        "format_version": tting_os_transfer::FORMAT_VERSION,
        "schema": names,
        "instance": tting_os_transfer::instance(ctx.app_sqlite()?).await?,
        "tables": tables,
        "excluded": excluded,
    }))
}

/// app 표를 넣고, 커밋 뒤에 평소 쓰기처럼 판정 사본 파일과 화면 갱신을 남긴다.
async fn import_app(ctx: &Ctx, a: ImportArgs) -> AppResult<Value> {
    let table = a.table.clone();
    let out = tting_os_transfer::import_rows(ctx.app_sqlite()?, a).await?;
    let rule = tting_os_transfer::policy::rule(DbFile::App, &table);
    if rule.has(tting_os_transfer::policy::Extra::JudgmentsLog) {
        let dir = ctx.paths.runtime_dir();
        for row in &out.written {
            tting_os_knowledge::meta::append_judgment(&dir, &judgment_line(row));
        }
    }
    if out.changed > 0 {
        for scope in rule.scopes {
            ctx.events.changed(scope);
        }
    }
    Ok(serde_json::to_value(out)?)
}

/// `runtime/judgments.jsonl` 한 줄. 판정을 남기는 평소 쓰기(`knowledge::memory::record_truth`)와 같은 모양이다.
fn judgment_line(row: &Map<String, Value>) -> Value {
    let mut line = json!({
        "subject": row.get("subject"), "verdict": row.get("verdict"), "decided_by": row.get("decided_by"),
        "reason": row.get("reason"), "other": row.get("other"),
    });
    line["id"] = row.get("id").cloned().unwrap_or(Value::Null);
    line["at"] = row
        .get("at")
        .and_then(Value::as_i64)
        .and_then(from_ms)
        .map_or(Value::Null, |t| json!(t));
    line
}

fn import_summary(db: DbFile, table: &str, dry_run: bool, v: &Value) -> String {
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let errors = v["errors"].as_array().map_or(0, Vec::len);
    let skipped = v["skipped"].as_array().map_or(0, Vec::len);
    let place = format!("{}.{table}", db.name());
    if errors > 0 {
        return format!("{place}: nothing written, {errors} errors (rolled back)");
    }
    let adjusted = v["adjusted"].as_array().map_or(0, Vec::len);
    let mut counts = format!(
        "{} inserted, {} updated, {skipped} skipped",
        n("inserted"),
        n("updated")
    );
    if adjusted > 0 {
        counts.push_str(&format!(", {adjusted} adjusted to start nothing"));
    }
    if dry_run {
        format!("{place}: dry run, rolled back ({counts})")
    } else {
        format!("{place}: {counts}")
    }
}

fn without_db(a: &Value) -> Value {
    let mut a = a.clone();
    if let Value::Object(m) = &mut a {
        m.remove("db");
    }
    a
}

async fn memory(ctx: &Ctx, method: &str, args: Value) -> AppResult<Value> {
    AgentClient::new(&ctx.config().ports.memory_url(), MEMORY_TIMEOUT)
        .call(None, method, args)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tting_os_mcp::ToolCtx;
    use tting_os_server_kit::rpc_route;
    use tting_os_testkit::{TestCtx, serve};

    /// memory 서버(임시 memory.sqlite)를 띄우고, 그 주소를 가리키는 앱 쪽 맥락과 도구를 만든다.
    async fn setup() -> (TestCtx, TestCtx, ToolRegistry) {
        let memory = TestCtx::sqlite("").await;
        let base = serve(rpc_route(Arc::new(tting_os_transfer::memory_rpc(
            memory.ctx.clone(),
        ))))
        .await;
        let port = base.rsplit(':').next().unwrap();
        let app = TestCtx::sqlite(&format!("ports: {{memory: {port}}}\n")).await;
        let mut reg = ToolRegistry::new("tting-os-data", &crate::DATA_TOOL_SKILLS);
        tools(app.ctx.clone(), &mut reg).unwrap();
        (app, memory, reg)
    }

    async fn call(reg: &ToolRegistry, name: &str, args: Value) -> ToolOutput {
        reg.call(name, args, ToolCtx::default()).await.unwrap()
    }

    #[tokio::test]
    async fn schema_covers_both_files_and_tools_are_described() {
        let (_app, _memory, reg) = setup().await;
        assert_eq!(
            reg.names(),
            ["get_data_schema", "export_rows", "import_rows"]
        );
        assert!(reg.tools().iter().all(|t| !t.description.is_empty()));
        let s = call(&reg, "get_data_schema", json!({})).await.result;
        assert_eq!(s["format"], "tting-os-rows");
        assert_eq!(s["format_version"], 1);
        assert_eq!(
            s["schema"],
            json!({
                "app": DbFile::App.migration_name(DbFile::App.schema_version()),
                "memory": DbFile::Memory.migration_name(DbFile::Memory.schema_version()),
            })
        );
        let instance = s["instance"].as_str().unwrap();
        assert_eq!(instance.len(), 32);
        assert_eq!(
            call(&reg, "get_data_schema", json!({"db": "memory"}))
                .await
                .result["instance"],
            instance,
            "데이터 폴더마다 하나"
        );
        let tables = s["tables"].as_array().unwrap();
        assert_eq!(tables.len(), 32 + 14);
        let items = tables
            .iter()
            .find(|t| t["db"] == "app" && t["table"] == "items")
            .unwrap();
        assert_eq!(
            (&items["primary_key"], &items["natural_key"]),
            (&json!(["seq"]), &json!(["id"]))
        );
        assert!(
            tables
                .iter()
                .any(|t| t["db"] == "memory" && t["table"] == "links")
        );
        let only = call(
            &reg,
            "get_data_schema",
            json!({"db": "app", "table": "runs"}),
        )
        .await;
        assert_eq!(only.result["tables"].as_array().unwrap().len(), 1);
        assert!(only.result["schema"]["memory"].is_null());
        let e = reg
            .call(
                "get_data_schema",
                json!({"table": "nope"}),
                ToolCtx::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "not_found");
    }

    #[tokio::test]
    async fn memory_rows_go_through_the_memory_server() {
        let (_app, memory, reg) = setup().await;
        let rows = json!([
            {"id": "M1", "kind": "person", "source": "roster", "source_id": "kim"},
            {"id": "M2", "kind": "message", "source": "slack", "source_id": "C1/1.0", "body": "hi"},
        ]);
        let dry = call(
            &reg,
            "import_rows",
            json!({"db": "memory", "table": "items", "rows": rows, "mode": "insert", "dry_run": true}),
        )
        .await;
        assert_eq!(
            dry.summary,
            "memory.items: dry run, rolled back (2 inserted, 0 updated, 0 skipped)"
        );
        let out = call(
            &reg,
            "import_rows",
            json!({"db": "memory", "table": "items", "rows": rows, "mode": "insert"}),
        )
        .await;
        assert_eq!(out.result["inserted"], 2);
        assert_eq!(out.result["last_key"], json!({"id": "M2"}));
        let n: i64 = memory
            .ctx
            .memory_sqlite()
            .unwrap()
            .read(|c| tting_os_db::scalar(c, "SELECT count(*) FROM items", []))
            .await
            .unwrap();
        assert_eq!(n, 2);
        let p = call(
            &reg,
            "export_rows",
            json!({"db": "memory", "table": "items", "limit": 1}),
        )
        .await;
        assert_eq!(p.summary, "1 rows of memory.items; more with next_cursor");
        let next = p.result["next_cursor"].as_str().unwrap();
        let p2 = call(
            &reg,
            "export_rows",
            json!({"db": "memory", "table": "items", "after": next}),
        )
        .await;
        assert_eq!(p2.result["rows"][0]["id"], "M2");
        assert!(p2.result["next_cursor"].is_null());
    }

    #[tokio::test]
    async fn app_rows_write_judgment_copies_and_tell_the_screen() {
        let (app, _memory, reg) = setup().await;
        let mut events = app.ctx.events.subscribe();
        let rows = json!([
            {"subject": "cand:K1", "verdict": "candidate", "decided_by": "agent", "at": 1765000004100_i64},
            {"subject": "cand:K1", "verdict": "confirmed", "decided_by": "human", "reason": "checked", "at": 1765000004200_i64},
        ]);
        let out = call(
            &reg,
            "import_rows",
            json!({"db": "app", "table": "truth_judgments", "rows": rows, "mode": "insert"}),
        )
        .await;
        assert_eq!(
            out.summary,
            "app.truth_judgments: 2 inserted, 0 updated, 0 skipped"
        );
        let path = tting_os_knowledge::meta::judgments_path(&app.ctx.paths.runtime_dir());
        let lines = tting_os_knowledge::meta::read_lines(&path);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[1],
            json!({"subject": "cand:K1", "verdict": "confirmed", "decided_by": "human", "reason": "checked", "other": null, "id": 2, "at": "2025-12-06T05:46:44.200Z"})
        );
        let ev = events.try_recv().unwrap();
        assert_eq!(
            (ev.kind.as_str(), &ev.data),
            ("changed", &json!({"scope": "knowledge"}))
        );
        // 같은 묶음을 다시 보내면 쓰지 않으니 사본 · 화면 알림도 없다
        let again = call(
            &reg,
            "import_rows",
            json!({"db": "app", "table": "truth_judgments", "rows": rows, "mode": "insert"}),
        )
        .await;
        assert_eq!(
            again.result["skipped"],
            json!([
                {"subject": "cand:K1", "verdict": "candidate", "decided_by": "agent", "at": 1765000004100_i64},
                {"subject": "cand:K1", "verdict": "confirmed", "decided_by": "human", "at": 1765000004200_i64},
            ])
        );
        assert_eq!(tting_os_knowledge::meta::read_lines(&path).len(), 2);
        assert!(events.try_recv().is_err());
        // 사본 파일로 되살리는 길(`restore_judgments`)이 같은 줄을 읽는다
        let fresh = TestCtx::sqlite("").await;
        let n = tting_os_knowledge::meta::restore_judgments(
            fresh.ctx.app_sqlite().unwrap(),
            &app.ctx.paths.runtime_dir(),
        )
        .await
        .unwrap();
        assert_eq!(n, 2);

        // 보내던 출력은 보내지 않게 held 로 넣고 알린다
        let held = call(
            &reg,
            "import_rows",
            json!({"db": "app", "table": "outputs", "mode": "insert",
                   "rows": [{"id": "O1", "target": "slack", "kind": "slack_dm", "payload": "{}", "state": "sending", "idempotency_key": "k"}]}),
        )
        .await;
        assert_eq!(
            held.summary,
            "app.outputs: 1 inserted, 0 updated, 0 skipped, 1 adjusted to start nothing"
        );
        assert_eq!(
            held.result["adjusted"],
            json!([{"table": "outputs", "key": {"id": "O1"}, "column": "state", "from": "sending", "to": "held"}])
        );
        let bad = call(
            &reg,
            "import_rows",
            json!({"db": "app", "table": "nope", "mode": "insert", "rows": [{}]}),
        )
        .await;
        assert_eq!(
            bad.summary,
            "app.nope: nothing written, 1 errors (rolled back)"
        );
        assert_eq!(bad.result["errors"][0]["code"], "unknown_table");
    }
}
