// 发布版不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tauri 壳：只做三件事 —— 解析数据目录、暴露 IPC、跑窗口。
//!
//! 硬约束（docs/01 §2）：这里**不写业务逻辑**。所有读写都走 `toolkit-store`
//! 的既有 API，和 CLI 用的是同一套，避免"界面行为与命令行不一致"。

use serde::Serialize;
use tauri::State;

use toolkit_core::model::{ReviewState, Tool, ToolSummary};
use toolkit_core::query::{self, SearchQuery};
use toolkit_platform::portable::{exe_dir, DataDir};
use toolkit_store::Store;

struct App {
    store: Store,
    data: DataDir,
}

type R<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ── 环境信息 ─────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct Counts {
    confirmed: i64,
    pending: i64,
    launches: i64,
}

#[derive(Serialize)]
struct EnvInfo {
    data_dir: String,
    mode: String,
    reason: String,
    journal: String,
    media: String,
    db_uuid: String,
    schema_version: String,
    db_bytes: u64,
    writable: bool,
    warnings: Vec<String>,
    counts: Counts,
}

#[tauri::command]
fn env_info(app: State<App>) -> R<EnvInfo> {
    let info = app.store.info().map_err(err)?;
    let stats = app.store.stats().map_err(err)?;
    Ok(EnvInfo {
        data_dir: app.data.root.display().to_string(),
        mode: app.data.mode.as_str().to_string(),
        reason: app.data.reason.clone(),
        journal: info.journal.clone(),
        media: info.media.clone(),
        db_uuid: info.db_uuid.clone(),
        schema_version: info.schema_version.clone(),
        db_bytes: info.bytes,
        writable: info.writable,
        warnings: info.warnings.clone(),
        counts: Counts {
            confirmed: stats.total,
            pending: stats.pending,
            launches: stats.launches,
        },
    })
}

// ── 检索与详情 ───────────────────────────────────────────────────────────

#[tauri::command]
fn search(app: State<App>, q: String, limit: usize, offset: usize) -> R<Vec<ToolSummary>> {
    let mut sq: SearchQuery = query::parse(&q);
    sq.limit = limit.clamp(1, 500);
    sq.offset = offset;
    app.store.search(&sq).map_err(err)
}

#[tauri::command]
fn pending(app: State<App>, limit: usize) -> R<Vec<ToolSummary>> {
    let tools = app.store.list_pending(limit.clamp(1, 500)).map_err(err)?;
    Ok(tools.into_iter().map(to_summary).collect())
}

#[tauri::command]
fn tool_detail(app: State<App>, id: i64) -> R<Option<Tool>> {
    app.store.get(id).map_err(err)
}

// ── 审核（受控导入）───────────────────────────────────────────────────────

#[tauri::command]
fn review(app: State<App>, ids: Vec<i64>, action: String) -> R<usize> {
    let state = match action.as_str() {
        "accept" => ReviewState::Confirmed,
        "reject" => ReviewState::Rejected,
        other => return Err(format!("未知审核动作: {other}")),
    };
    app.store
        .set_review(ids, state, Some("界面审核".into()))
        .map_err(err)
}

// ── 启动 ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct LaunchReport {
    command_line: String,
    cwd: Option<String>,
    pid: Option<u32>,
    exit_code: Option<i32>,
    duration_ms: Option<i64>,
    executed: bool,
}

#[tauri::command]
fn launch_tool(app: State<App>, id: i64, dry_run: bool) -> R<LaunchReport> {
    let tool = app
        .store
        .get(id)
        .map_err(err)?
        .ok_or_else(|| format!("工具 #{id} 不存在"))?;
    let line = toolkit_launch::preview(&tool.launch_spec, &[]);
    if dry_run {
        return Ok(LaunchReport {
            command_line: line,
            cwd: tool.launch_spec.cwd.clone(),
            pid: None,
            exit_code: None,
            duration_ms: None,
            executed: false,
        });
    }
    let out = toolkit_launch::run(Some(&app.store), &tool, &[], false).map_err(err)?;
    Ok(LaunchReport {
        command_line: out.command_line,
        cwd: out.cwd,
        pid: out.pid,
        exit_code: out.exit_code,
        duration_ms: out.duration_ms,
        executed: true,
    })
}

// ── 发现 ─────────────────────────────────────────────────────────────────

#[derive(Serialize, Default)]
struct DiscoverReport {
    registry: Option<String>,
    start_menu: Option<String>,
    apps: Option<String>,
    path_env: Option<String>,
    added: i64,
    pending_total: i64,
}

#[tauri::command]
fn discover(
    app: State<App>,
    registry: bool,
    start_menu: bool,
    apps: bool,
    path_env: bool,
    dry_run: bool,
) -> R<DiscoverReport> {
    let before = app
        .store
        .count_review(ReviewState::Pending)
        .map_err(err)?;
    let mut rep = DiscoverReport::default();

    if registry {
        let st = toolkit_discover::registry::scan_uninstall(&app.store, dry_run, |_| {}).map_err(err)?;
        rep.registry = Some(format!(
            "条目 {} → 工具 {}（跳过 {}，无路径 {}）",
            st.entries, st.tools, st.skipped, st.no_path
        ));
    }
    if start_menu {
        let st = toolkit_discover::start_menu::scan_start_menu(&app.store, dry_run, |_| {})
            .map_err(err)?;
        rep.start_menu = Some(format!(
            "快捷方式 {} → 解析 {} / 降级 {} → 工具 {}",
            st.links, st.resolved, st.fallback, st.tools
        ));
    }
    if apps {
        let st = toolkit_discover::appx::scan_start_apps(&app.store, dry_run, |_| {}).map_err(err)?;
        rep.apps = if st.available {
            Some(format!(
                "条目 {} → UWP {} / 桌面 {} / 打包 {} → 工具 {}",
                st.items, st.uwp, st.desktop, st.packaged, st.tools
            ))
        } else {
            Some("Get-StartApps 不可用，已跳过".to_string())
        };
    }
    if path_env {
        let opts = toolkit_discover::ScanOptions {
            dry_run,
            ..Default::default()
        };
        let st = toolkit_discover::scan_path_env(&app.store, &opts, dry_run, |_| {}).map_err(err)?;
        rep.path_env = Some(format!(
            "文件 {} → 工具 {}（跳缓存 {}）",
            st.seen, st.tools_found, st.skipped_cached
        ));
    }

    let after = app.store.count_review(ReviewState::Pending).map_err(err)?;
    rep.added = (after - before).max(0);
    rep.pending_total = after;
    Ok(rep)
}

fn to_summary(t: Tool) -> ToolSummary {
    ToolSummary {
        id: t.id.unwrap_or(0),
        name: t.name,
        kind: t.kind,
        version: t.version,
        path: t.path,
        desc_short: t.desc_short,
        icon_key: t.icon_key,
        favorite: t.favorite,
        use_score: t.use_score,
        status: t.status,
        last_launched: t.last_launched,
    }
}

fn main() {
    let data = DataDir::resolve(&exe_dir(), &[]);
    let store = match Store::open(&data) {
        Ok(s) => s,
        Err(e) => {
            // 打不开库就没有"部分可用"这种状态：直接弹错退出，别让界面显示假数据
            eprintln!("打开数据库失败（{}）: {e}", data.db_path().display());
            std::process::exit(1);
        }
    };

    tauri::Builder::default()
        .manage(App { store, data })
        .invoke_handler(tauri::generate_handler![
            env_info,
            search,
            pending,
            tool_detail,
            review,
            launch_tool,
            discover
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 启动失败");
}
