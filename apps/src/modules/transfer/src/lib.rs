//! 범용 데이터 옮기기 (백업 · 되살리기 · 다른 컴퓨터로 옮기기 · 다른 앱에서 옮겨 오기).
//!
//! - 행은 SQLite 저장 꼴 그대로 주고받는다: 열 이름 그대로, 시각은 ms 정수, JSON 은 글, 참거짓은 0 · 1.
//!   내보낸 행을 넣으면 같은 행이 된다. 줄 번호(`INTEGER PRIMARY KEY`)만은 데이터 폴더마다 새로 매기고,
//!   같은 행은 자연 열쇠로 찾는다.
//! - 표 모양은 열린 SQLite 에서 그때그때 읽는다([`schema`]). 표마다의 규칙은 [`policy`] 한 곳에 둔다.
//! - app 표는 앱 서버가, memory 표는 memory 서버가 자기 쓰기 연결로 넣는다. 앱 서버 MCP(`/mcp/data`)가
//!   memory 표를 memory 서버 `memory.data_schema` · `memory.export_rows` · `memory.import_rows` 로 넘긴다.

mod export;
mod import;
pub mod policy;
pub mod schema;
mod value;

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tting_os_base::{AppError, AppResult};
use tting_os_db::{DbFile, Store, first};
use tting_os_runtime::Ctx;
use tting_os_server_kit::Rpc;

pub use export::Page;
pub use import::{Adjusted, Code, IMPORT_MAX, Imported, Mode, RowError};
pub use schema::DbSchema;

pub const FORMAT: &str = "tting-os-rows";
pub const FORMAT_VERSION: u32 = 1;
pub const EXPORT_LIMIT_DEFAULT: usize = 200;
pub const EXPORT_LIMIT_MAX: usize = 500;

/// `app` · `memory`.
pub fn db_file(name: &str) -> AppResult<DbFile> {
    match name {
        "app" => Ok(DbFile::App),
        "memory" => Ok(DbFile::Memory),
        other => Err(AppError::invalid(format!(
            "db must be \"app\" or \"memory\", got {other:?}"
        ))),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct SchemaArgs {
    pub table: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ExportArgs {
    pub table: String,
    pub after: Option<String>,
    pub limit: Option<usize>,
    pub since: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ImportArgs {
    pub table: String,
    pub rows: Vec<Value>,
    pub mode: Mode,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn get_schema(store: &Store, a: SchemaArgs) -> AppResult<DbSchema> {
    let db = store.file();
    store
        .read(move |c| schema::schema(c, db, a.table.as_deref()))
        .await
}

pub async fn export_rows(store: &Store, a: ExportArgs) -> AppResult<Page> {
    let db = store.file();
    let limit = a
        .limit
        .unwrap_or(EXPORT_LIMIT_DEFAULT)
        .clamp(1, EXPORT_LIMIT_MAX);
    store
        .read(move |c| {
            let t = schema::table(c, db, &a.table)?;
            export::export_rows(c, &t, a.after.as_deref(), limit, a.since)
        })
        .await
}

/// 묶음 하나를 트랜잭션 하나로 넣는다. 다른 쓰기와 같은 쓰기 연결 · 잠금(`BEGIN IMMEDIATE`, busy 5초)을 쓴다.
/// 없는 표 · 옮기지 않는 표 · 너무 큰 묶음은 오류(`unknown_table` · `too_large`)로 답하고 아무것도 쓰지 않는다.
pub async fn import_rows(store: &Store, a: ImportArgs) -> AppResult<Imported> {
    let db = store.file();
    if a.rows.len() > IMPORT_MAX {
        return Ok(Imported::refused(
            Code::TooLarge,
            format!("at most {IMPORT_MAX} rows per call (got {})", a.rows.len()),
        ));
    }
    store
        .write(move |tx| match schema::transferable(tx, db, &a.table)? {
            Ok(t) => import::import_rows(tx, &t, &a.rows, a.mode, a.dry_run),
            Err(why) => Ok(Imported::refused(Code::UnknownTable, why)),
        })
        .await
}

/// 이 데이터 폴더의 고정 id (app.sqlite `instance`). 마이그레이션이 처음 한 번 만들고, 없으면 여기서 만든다.
pub async fn instance(app: &Store) -> AppResult<String> {
    const READ: &str = "SELECT id FROM instance ORDER BY created_at, id LIMIT 1";
    if let Some(id) = app.read(|c| first(c, READ, [], |r| r.get(0))).await? {
        return Ok(id);
    }
    app.write(|tx| {
        tx.execute(
            "INSERT INTO instance (id) SELECT lower(hex(randomblob(16))) WHERE NOT EXISTS (SELECT 1 FROM instance)",
            [],
        )
        .map_err(tting_os_db::db_err)?;
        first(tx, READ, [], |r| r.get(0))?
            .ok_or_else(|| AppError::internal("instance id was not written"))
    })
    .await
}

/// 넣은 뒤 화면이 다시 읽을 범위.
pub fn scopes(db: DbFile, table: &str) -> &'static [&'static str] {
    policy::rule(db, table).scopes
}

/// memory 서버 RPC. memory MCP 는 읽기 전용 그대로 두고, 앱 서버만 이 길로 넣는다.
pub fn memory_rpc(ctx: Arc<Ctx>) -> Rpc {
    let mut r = Rpc::new();
    r.handle(&ctx, "memory.data_schema", |c, a: SchemaArgs| async move {
        get_schema(c.memory_sqlite()?, a).await
    });
    r.handle(&ctx, "memory.export_rows", |c, a: ExportArgs| async move {
        export_rows(c.memory_sqlite()?, a).await
    });
    r.handle(&ctx, "memory.import_rows", |c, a: ImportArgs| async move {
        let out = import_rows(c.memory_sqlite()?, a).await?;
        if out.changed > 0 {
            c.events
                .changed_with("memory", json!({"count": out.changed}));
        }
        Ok(out)
    });
    r
}
