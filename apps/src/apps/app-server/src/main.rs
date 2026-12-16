//! tting-os 앱 서버: 데스크톱 `/agent/*` · MCP `/mcp` · `/mcp/work` · `/mcp/connect` · `/mcp/data` · 계정 연결 · 플러그인.

mod data;
mod find;
mod live;
mod today;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use tting_os_mcp::{ToolRegistry, mcp_router};
use tting_os_runtime::{Ctx, Needs};
use tting_os_server_kit::{Rpc, events_route, health_route, internal_route, local_only, rpc_route};

const APP_TOOL_SKILLS: [&str; 7] = [
    "app-sessions/app-mcp-tools-accounts",
    "app-sessions/app-mcp-tools-tasks",
    "app-sessions/app-mcp-tools-runs",
    "app-sessions/app-mcp-tools-chat",
    "app-sessions/app-mcp-tools-knowledge",
    "app-sessions/app-mcp-tools-outputs",
    "app-sessions/app-mcp-tools-calendar",
];
const WORK_TOOL_SKILLS: [&str; 1] = ["app-sessions/work-mcp-tools"];
const CONNECT_TOOL_SKILLS: [&str; 1] = ["app-sessions/connect-mcp-tools"];
const DATA_TOOL_SKILLS: [&str; 1] = ["app-sessions/data-mcp-tools"];
/// `import_rows` 묶음 하나(500행)를 싣는 크기. `/agent/call` 과 같다.
const DATA_BODY_MAX: usize = 30 * 1024 * 1024;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tting_os_platform::sandbox::run_launcher_if_requested();
    tting_os_server_kit::read_screen_token();
    tting_os_server_kit::init_tracing(
        "tting-os-app-server",
        Some(&tting_os_config::Paths::from_env().logs_dir()),
    );
    let ctx = Ctx::boot(Needs {
        app: true,
        memory: false,
        keyring: true,
    })
    .await?;

    tting_os_app::notices::install(&ctx);
    tting_os_accounts::boot(&ctx).await;
    tting_os_outputs::boot(&ctx).await;
    let rpc = Arc::new(build_rpc(&ctx));
    tting_os_plugins::bind_app_rpc(&ctx, &rpc);
    let (app_tools, work_tools) = build_tools(&ctx, &rpc)?;
    let mut connect_tools = ToolRegistry::new("tting-os-connect", &CONNECT_TOOL_SKILLS);
    tting_os_connect::tools(ctx.clone(), rpc.clone(), &mut connect_tools)?;
    let mut data_tools = ToolRegistry::new("tting-os-data", &DATA_TOOL_SKILLS);
    data::tools(ctx.clone(), &mut data_tools)?;
    spawn_loops(&ctx);

    let guarded = Router::new()
        .nest("/mcp/work", mcp_router(Arc::new(work_tools)))
        .nest("/mcp/connect", mcp_router(Arc::new(connect_tools)))
        .nest(
            "/mcp/data",
            mcp_router(Arc::new(data_tools)).layer(DefaultBodyLimit::max(DATA_BODY_MAX)),
        )
        .nest("/mcp", mcp_router(Arc::new(app_tools)))
        .merge(rpc_route(rpc))
        .merge(events_route(ctx.events.clone()))
        .merge(internal_route(Arc::new(internal_rpc(&ctx))))
        .merge(tting_os_accounts::router(ctx.clone()))
        .merge(tting_os_plugins::router(ctx.clone()))
        .layer(axum::middleware::from_fn(local_only));
    let router = Router::new()
        .merge(health_route("app", ctx.stores.app.is_some()))
        .merge(guarded);

    tting_os_server_kit::serve(router, ctx.config().ports.app_port()).await?;
    tting_os_plugins::shutdown(&ctx).await;
    Ok(())
}

fn build_rpc(ctx: &Arc<Ctx>) -> Rpc {
    let mut rpc = Rpc::new();
    rpc.merge(tting_os_settings::rpc(ctx.clone()))
        .merge(tting_os_accounts::rpc(ctx.clone()))
        .merge(tting_os_calendar::rpc(ctx.clone()))
        .merge(tting_os_tting::rpc(ctx.clone()))
        .merge(tting_os_market::rpc(ctx.clone()))
        .merge(tting_os_app::rpc(ctx.clone()))
        .merge(tting_os_app::notices::rpc(ctx.clone()))
        .merge(tting_os_chat::rpc(ctx.clone()))
        .merge(tting_os_runs::rpc(ctx.clone()))
        .merge(tting_os_knowledge::rpc(ctx.clone()))
        .merge(tting_os_vault::rpc(ctx.clone()))
        .merge(tting_os_note::rpc(ctx.clone()))
        .merge(tting_os_outputs::rpc(ctx.clone()))
        .merge(tting_os_watch::rpc(ctx.clone()))
        .merge(tting_os_doctor::rpc(ctx.clone()))
        .merge(tting_os_eval::rpc(ctx.clone()))
        .merge(tting_os_plugins::rpc(ctx.clone()))
        .merge(find::rpc(ctx.clone()))
        .merge(live::rpc(ctx.clone()))
        .merge(today::rpc(ctx.clone()));
    let catalog = ctx.i18n.clone();
    rpc.set_translator(Arc::new(move |lang, key, vars| {
        let vars: tting_os_i18n::Vars = vars.clone().into_iter().collect();
        catalog.t(lang, key, &vars)
    }));
    rpc
}

fn internal_rpc(ctx: &Arc<Ctx>) -> Rpc {
    let mut rpc = Rpc::new();
    rpc.merge(tting_os_accounts::internal_rpc(ctx.clone()))
        .merge(tting_os_plugins::internal_rpc(ctx.clone()));
    rpc
}

fn build_tools(ctx: &Arc<Ctx>, rpc: &Arc<Rpc>) -> anyhow::Result<(ToolRegistry, ToolRegistry)> {
    let mut work = ToolRegistry::new("tting-os-work", &WORK_TOOL_SKILLS);
    tting_os_runs::work_tools(ctx.clone(), rpc.clone(), &mut work)?;

    let mut app = ToolRegistry::new("tting-os", &APP_TOOL_SKILLS)
        .on_result(tting_os_accounts::names::hook(ctx));
    tting_os_accounts::tools(ctx.clone(), &mut app)?;
    tting_os_app::tools(ctx.clone(), &mut app)?;
    tting_os_chat::tools(ctx.clone(), &mut app)?;
    tting_os_runs::tools(ctx.clone(), &mut app)?;
    tting_os_knowledge::tools(ctx.clone(), &mut app)?;
    tting_os_outputs::tools(ctx.clone(), &mut app)?;
    tting_os_calendar::tools(ctx.clone(), &mut app)?;
    app.extend_from(&work)?;
    tracing::info!(
        app = app.tools().len(),
        work = work.tools().len(),
        "mcp tools"
    );
    Ok((app, work))
}

fn spawn_loops(ctx: &Arc<Ctx>) {
    tting_os_runtime::spawn_store_loops(ctx);
    tting_os_accounts::spawn_loops(ctx.clone());
    tting_os_market::spawn_loops(ctx.clone());
    tting_os_chat::spawn_loops(ctx.clone());
    tting_os_runs::spawn_loops(ctx.clone());
    tting_os_knowledge::spawn_loops(ctx.clone());
    tting_os_index::spawn_loops(
        ctx.clone(),
        tting_os_knowledge::embed::for_index(&ctx.config().embeddings),
    );
    tting_os_outputs::spawn_loops(ctx.clone());
    tting_os_watch::spawn_loops(ctx.clone());
    tting_os_plugins::spawn_loops(ctx.clone());
}
