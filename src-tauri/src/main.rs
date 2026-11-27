// 发布版不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tauri 壳：解析数据目录、暴露 IPC、跑窗口。
//!
//! 两条硬约束：
//! 1. 这里**不写业务逻辑** —— 所有读写都走 `toolkit-store` 等既有 API，
//!    保证界面行为与 CLI 完全一致
//! 2. 耗时的扫描/发现**不阻塞 UI 线程** —— 起后台线程，用事件把进度推给前端

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use toolkit_core::model::{ReviewState, Tool, ToolSummary};
use toolkit_core::query::{self, SearchQuery};
use toolkit_platform::portable::{exe_dir, DataDir};
use toolkit_store::Store;

struct App {
    store: Arc<Store>,
    data: DataDir,
}

type R<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ── 进度事件 ─────────────────────────────────────────────────────────────

#[derive(Clone, Serialize)]
struct Progress {
    /// 阶段标识：registry / start_menu / apps / path_env / dir / done
    stage: String,
    /// 给人看的说明
    label: String,
    done: u64,
    total: u64,
    /// 该阶段（或整轮）是否已结束
    finished: bool,
    /// 结束时的简短结论
    message: String,
}

const PROGRESS_EVENT: &str = "tk://progress";

fn emit_progress(handle: &AppHandle, stage: &str, label: &str, done: u64, total: u64, finished: bool, message: &str) {
    let _ = handle.emit(
        PROGRESS_EVENT,
        Progress {
            stage: stage.to_string(),
            label: label.to_string(),
            done,
            total,
            finished,
            message: message.to_string(),
        },
    );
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
    icons: usize,
}

#[tauri::command]
fn env_info(app: State<App>) -> R<EnvInfo> {
    let info = app.store.info().map_err(err)?;
    let stats = app.store.stats().map_err(err)?;
    let icons = std::fs::read_dir(app.data.icons_dir())
        .map(|rd| rd.filter_map(|e| e.ok()).count())
        .unwrap_or(0);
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
        icons,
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

// ── 图标 ─────────────────────────────────────────────────────────────────

/// 取图标 BMP 字节。首次调用会提取并缓存到 `data/icons/<uid>.bmp`，
/// 之后再问就是直接读文件 —— 列表滚动时不会有 GDI 开销。
#[tauri::command]
fn icon_for(app: State<App>, id: i64) -> R<tauri::ipc::Response> {
    // 没有图标时返回空字节（前端按 byteLength === 0 判定），
    // 因为 tauri 的宏不接受 Option<Response>
    let empty = || tauri::ipc::Response::new(Vec::new());
    let Some(tool) = app.store.get(id).map_err(err)? else {
        return Ok(empty());
    };
    // shell:AppsFolder\... 这类没有真实文件，提不出图标
    let Some(path) = tool.path.clone().map(PathBuf::from) else {
        return Ok(empty());
    };
    if !path.is_file() {
        return Ok(empty());
    }
    let cache = app.data.icons_dir().join(format!("{}.bmp", tool.uid));
    let bytes = if cache.is_file() {
        std::fs::read(&cache).ok()
    } else {
        match toolkit_platform::icon::extract_bmp(&path, 32) {
            Some(b) => {
                let _ = std::fs::write(&cache, &b);
                Some(b)
            }
            None => None,
        }
    };
    Ok(match bytes {
        Some(b) => tauri::ipc::Response::new(b),
        None => empty(),
    })
}

/// 批量预取图标（列表首屏用，避免每行一次 IPC）
#[tauri::command]
fn icons_available(app: State<App>, ids: Vec<i64>) -> R<Vec<i64>> {
    let mut have = Vec::with_capacity(ids.len());
    for id in ids {
        if let Ok(Some(tool)) = app.store.get(id) {
            let cache = app.data.icons_dir().join(format!("{}.bmp", tool.uid));
            if cache.is_file() {
                have.push(id);
            }
        }
    }
    Ok(have)
}

// ── 审核 ─────────────────────────────────────────────────────────────────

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

// ── 发现（后台线程 + 事件推进度）─────────────────────────────────────────

/// 启动一轮发现，立刻返回；进度通过 `tk://progress` 事件推送。
/// 返回值只是"已接受"，真正的结果看事件里的 message。
#[tauri::command]
fn start_discover(
    handle: AppHandle,
    app: State<App>,
    registry: bool,
    start_menu: bool,
    apps: bool,
    path_env: bool,
) -> R<()> {
    let store = app.store.clone();
    std::thread::spawn(move || {
        run_discover(&handle, &store, registry, start_menu, apps, path_env);
    });
    Ok(())
}

fn run_discover(
    handle: &AppHandle,
    store: &Store,
    registry: bool,
    start_menu: bool,
    apps: bool,
    path_env: bool,
) {
    let before = store.count_review(ReviewState::Pending).unwrap_or(0);

    if registry {
        emit_progress(handle, "registry", "扫描卸载信息表…", 0, 0, false, "");
        let msg = match toolkit_discover::registry::scan_uninstall(store, false, |_| {}) {
            Ok(st) => format!(
                "卸载表：条目 {} → 工具 {}（跳过 {}，无路径 {}）",
                st.entries, st.tools, st.skipped, st.no_path
            ),
            Err(e) => format!("卸载表扫描失败：{e}"),
        };
        emit_progress(handle, "registry", "扫描卸载信息表…", 1, 1, true, &msg);
    }
    if start_menu {
        emit_progress(handle, "start_menu", "解析开始菜单快捷方式…", 0, 0, false, "");
        let msg = match toolkit_discover::start_menu::scan_start_menu(store, false, |_| {}) {
            Ok(st) => format!(
                "快捷方式：{} 个 → 解析出目标 {} / 降级启动 {}",
                st.links, st.resolved, st.fallback
            ),
            Err(e) => format!("开始菜单扫描失败：{e}"),
        };
        emit_progress(handle, "start_menu", "解析开始菜单快捷方式…", 1, 1, true, &msg);
    }
    if apps {
        emit_progress(handle, "apps", "读取开始菜单 App 列表（含 UWP）…", 0, 0, false, "");
        let msg = match toolkit_discover::appx::scan_start_apps(store, false, |_| {}) {
            Ok(st) => {
                if st.available {
                    format!(
                        "App 列表：{} 项 → UWP {} / 桌面 {} / 打包 {}",
                        st.items, st.uwp, st.desktop, st.packaged
                    )
                } else {
                    "App 列表：Get-StartApps 不可用，已跳过".to_string()
                }
            }
            Err(e) => format!("App 列表读取失败：{e}"),
        };
        emit_progress(handle, "apps", "读取开始菜单 App 列表（含 UWP）…", 1, 1, true, &msg);
    }
    if path_env {
        emit_progress(handle, "path_env", "扫描 %PATH% 目录…", 0, 0, false, "");
        let opts = toolkit_discover::ScanOptions::default();
        let msg = match toolkit_discover::scan_path_env(store, &opts, false, |s| {
            emit_progress(
                handle,
                "path_env",
                "扫描 %PATH% 目录…",
                s.seen,
                0,
                false,
                "",
            );
        }) {
            Ok(st) => format!(
                "%PATH%：文件 {} → 工具 {}（跳缓存 {}）",
                st.seen, st.tools_found, st.skipped_cached
            ),
            Err(e) => format!("%PATH% 扫描失败：{e}"),
        };
        emit_progress(handle, "path_env", "扫描 %PATH% 目录…", 1, 1, true, &msg);
    }

    let after = store.count_review(ReviewState::Pending).unwrap_or(before);
    let added = (after - before).max(0);
    emit_progress(
        handle,
        "done",
        "发现完成",
        added.max(0) as u64,
        after.max(0) as u64,
        true,
        &format!("新增草稿 {added} 条，待确认共 {after} 条"),
    );
}

// ── 目录扫描（同样后台 + 进度）───────────────────────────────────────────

#[tauri::command]
fn start_scan(handle: AppHandle, app: State<App>, path: String, force: bool) -> R<()> {
    let store = app.store.clone();
    let root = PathBuf::from(path);
    if !root.is_dir() {
        return Err(format!("不是目录：{}", root.display()));
    }
    std::thread::spawn(move || {
        emit_progress(&handle, "dir", "扫描目录…", 0, 0, false, "");
        let opts = toolkit_discover::ScanOptions {
            force,
            ..Default::default()
        };
        let mut last_emit = std::time::Instant::now();
        let result = toolkit_discover::scan_path(
            &store,
            &root,
            toolkit_discover::RootKind::Dir,
            &opts,
            |s| {
                // 限流：最多每 200ms 推一次，避免事件把前端刷爆
                if last_emit.elapsed().as_millis() >= 200 {
                    emit_progress(
                        &handle,
                        "dir",
                        "扫描目录…",
                        s.seen,
                        s.probed,
                        false,
                        &format!("已探测 {}，命中工具 {}", s.probed, s.tools_found),
                    );
                    last_emit = std::time::Instant::now();
                }
            },
        );
        let msg = match result {
            Ok(st) => format!(
                "目录扫描：文件 {} → 工具 {}（跳缓存 {}，失败 {}）",
                st.seen, st.tools_found, st.skipped_cached, st.errors
            ),
            Err(e) => format!("目录扫描失败：{e}"),
        };
        emit_progress(&handle, "dir", "扫描目录…", 1, 1, true, &msg);
        emit_progress(&handle, "done", "扫描结束", 0, 0, true, &msg);
    });
    Ok(())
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
            eprintln!("打开数据库失败（{}）: {e}", data.db_path().display());
            std::process::exit(1);
        }
    };

    tauri::Builder::default()
        .manage(App {
            store: Arc::new(store),
            data,
        })
        .invoke_handler(tauri::generate_handler![
            env_info,
            search,
            pending,
            tool_detail,
            icon_for,
            icons_available,
            review,
            launch_tool,
            start_discover,
            start_scan
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 启动失败");
}
