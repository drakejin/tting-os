//! tting-os memory 서버: 읽기 전용 Memory MCP(`/mcp`) · 수집 · 보강 루프 · `/agent/call`.

use std::sync::Arc;

use axum::Router;
use tting_os_mcp::{ToolRegistry, mcp_router};
use tting_os_runtime::{Ctx, Needs};
use tting_os_server_kit::{Rpc, events_route, health_route, local_only, rpc_route};

const MEMORY_TOOL_SKILLS: [&str; 1] = ["app-sessions/memory-mcp-tools"];
/// 설정은 앱 서버가 고친다 — 배치 주기 · 모델을 1분 안에 따라간다.
const CONFIG_RELOAD_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tting_os_server_kit::init_tracing(
        "tting-os-memory-server",
        Some(&tting_os_config::Paths::from_env().logs_dir()),
    );
    let ctx = Ctx::boot(Needs {
        app: false,
        memory: true,
        keyring: false,
    })
    .await?;

    let mut tools = ToolRegistry::new("tting-os-memory", &MEMORY_TOOL_SKILLS)
        .read_only()
        .on_result(tting_os_accounts::names::hook(&ctx));
    tting_os_store::memory_tools(ctx.clone(), &mut tools)?;
    tracing::info!(tools = tools.tools().len(), "memory mcp tools");

    let mut rpc = Rpc::new();
    rpc.merge(tting_os_store::memory_rpc(ctx.clone()))
        .merge(tting_os_collect::rpc(ctx.clone()))
        .merge(tting_os_enrich::rpc(ctx.clone()))
        .merge(tting_os_transfer::memory_rpc(ctx.clone()));

    let c = ctx.clone();
    tting_os_runtime::every("memory.config_reload", CONFIG_RELOAD_EVERY, move || {
        let c = c.clone();
        async move { c.reload_config() }
    });
    tting_os_runtime::spawn_store_loops(&ctx);
    tting_os_collect::spawn_loops(ctx.clone());
    tting_os_enrich::spawn_loops(ctx.clone());
    tting_os_index::memory_spawn_loops(ctx.clone());

    let guarded = Router::new()
        .nest("/mcp", mcp_router(Arc::new(tools)))
        .merge(rpc_route(Arc::new(rpc)))
        .merge(events_route(ctx.events.clone()))
        .layer(axum::middleware::from_fn(local_only));
    let router = Router::new()
        .merge(health_route("memory", ctx.stores.memory.is_some()))
        .merge(guarded);

    tting_os_server_kit::serve(router, ctx.config().ports.memory_port()).await?;
    Ok(())
}
