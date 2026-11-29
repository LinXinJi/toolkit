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

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use toolkit_ai as ai;
use toolkit_core::model::{ReviewState, ShellKind, Tool, ToolKind, ToolSummary};
use toolkit_core::query::{self, SearchQuery};
use toolkit_platform::portable::{exe_dir, DataDir};
use toolkit_store::Store;

struct App {
    store: Arc<Store>,
    data: DataDir,
    /// 当前扫描的取消令牌（同一时刻只允许一个目录扫描）
    scan_cancel: std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
}

type R<T> = Result<T, String>;

/// 原生消息框（只在 debug 构建里用得到）。直接 FFI 调 user32，
/// 不引额外依赖——和 platform::registry 里的 kernel32 声明同一个路子。
#[cfg(debug_assertions)]
fn debug_message_box(title: &str, body: &str) {
    use std::os::windows::ffi::OsStrExt;
    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, caption: *const u16, ty: u32)
            -> i32;
    }
    let t = wide(body);
    let c = wide(title);
    // MB_OK | MB_ICONWARNING | MB_SETFOREGROUND
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x0000_0000 | 0x30 | 0x10000);
    }
}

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
    /// 本阶段新增的草稿数（前端据此决定是否自动切到"待确认"）
    added: u64,
}

const PROGRESS_EVENT: &str = "tk://progress";

fn emit_progress(
    handle: &AppHandle,
    stage: &str,
    label: &str,
    done: u64,
    total: u64,
    finished: bool,
    message: &str,
) {
    emit_progress_added(handle, stage, label, done, total, finished, message, 0);
}

#[allow(clippy::too_many_arguments)]
fn emit_progress_added(
    handle: &AppHandle,
    stage: &str,
    label: &str,
    done: u64,
    total: u64,
    finished: bool,
    message: &str,
    added: u64,
) {
    let _ = handle.emit(
        PROGRESS_EVENT,
        Progress {
            stage: stage.to_string(),
            label: label.to_string(),
            done,
            total,
            finished,
            message: message.to_string(),
            added,
        },
    );
}

// ── 环境信息 ─────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct KindCount {
    kind: String,
    n: i64,
}

/// 左栏「按类型」的计数：走 SQL GROUP BY，**不受列表分页影响**。
///
/// 以前前端拿 `search(limit=500)` 的返回按 kind 累加，脚本类因为 use_score 低
/// 挤不进前 500，于是显示 1 条、点进去 142 条。计数必须由后端算。
#[tauri::command]
fn kind_counts(app: State<App>, q: String) -> R<Vec<KindCount>> {
    let mut query = query::parse(&q);
    query.limit = 1; // 计数用不到行，限制一下纯粹防手滑
    let rows = app.store.count_by_kind(&query).map_err(err)?;
    Ok(rows
        .into_iter()
        .map(|(kind, n)| KindCount { kind, n })
        .collect())
}

#[derive(Serialize)]
struct Counts {
    confirmed: i64,
    /// 星标数（左栏「星标」视图的角标）
    favorites: i64,
    pending: i64,
    rejected: i64,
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
            favorites: stats.favorites,
            confirmed: stats.total,
            pending: stats.pending,
            rejected: app.store.count_review(ReviewState::Rejected).unwrap_or(0),
            launches: stats.launches,
        },
        icons,
    })
}

// ── 检索与详情 ───────────────────────────────────────────────────────────

#[tauri::command]
fn search(app: State<App>, q: String, limit: usize, offset: usize) -> R<Vec<ToolSummary>> {
    let mut sq: SearchQuery = query::parse(&q);
    sq.limit = limit.clamp(1, 4000);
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
        // 从墓碑捞回待确认队列（rejected 是保留记录，随时可反悔）
        "pending" => ReviewState::Pending,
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

/// 星标开关（GUI 详情区那颗星 / 快捷键）
#[tauri::command]
fn set_favorite(app: State<App>, id: i64, on: bool) -> R<()> {
    let n = app.store.set_favorite(id, on).map_err(err)?;
    if n == 0 {
        return Err(format!("工具 #{id} 不存在"));
    }
    Ok(())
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

// ── 手动导入（CLI 的 7 步向导在 GUI 的对应物）───────────────────────────
//
// 业务逻辑全在 toolkit-manual 里（壳的硬约束：这里不写业务逻辑）。
// 这里只做两件事：把 IPC 参数翻译成 Draft，把返回值翻译回前端类型。

/// 表单提交的草稿：每一项都是用户能改的
#[derive(Deserialize)]
struct ImportDraft {
    path: String,
    #[serde(default)]
    name: String,
    /// 空 = 用探测器判定
    #[serde(default)]
    kind: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    shell: String,
    #[serde(default)]
    elevate: bool,
    #[serde(default)]
    desc_short: Option<String>,
    #[serde(default)]
    desc_long: Option<String>,
    /// 用户在表单里显式改过版本号（否则用 PE 读到的）
    #[serde(default)]
    version: Option<String>,
}

/// 识别一个路径：只读文件头，**不执行、不写库**
#[tauri::command]
fn probe_import(app: State<App>, path: String) -> R<toolkit_manual::Preview> {
    toolkit_manual::preview(&app.store, &path).map_err(err)
}

/// 真正写入：写进去就是 `confirmed`（你亲手确认过）
#[tauri::command]
fn import_tool(app: State<App>, draft: ImportDraft) -> R<ToolSummary> {
    let kind = draft.kind.trim();
    let d = toolkit_manual::Draft {
        path: draft.path,
        name: draft.name,
        kind: if kind.is_empty() {
            None
        } else {
            Some(ToolKind::parse(kind))
        },
        args: draft.args,
        cwd: draft.cwd,
        shell: Some(ShellKind::parse(draft.shell.trim())),
        elevate: draft.elevate,
        desc_short: draft.desc_short,
        desc_long: draft.desc_long,
        version: draft.version,
    };
    let saved = toolkit_manual::import(&app.store, &d, toolkit_platform::now_ms()).map_err(err)?;
    Ok(ToolSummary {
        id: saved.id.unwrap_or(0),
        name: saved.name,
        kind: saved.kind,
        version: saved.version,
        path: saved.path,
        desc_short: saved.desc_short,
        icon_key: saved.icon_key,
        favorite: saved.favorite,
        use_score: saved.use_score,
        status: saved.status,
        last_launched: saved.last_launched,
    })
}

// ── 噪音规则（可编辑）──────────────────────────────────────────────

#[derive(Serialize)]
struct IgnorePayload {
    /// 当前生效规则（没存过就是默认值）
    rules: toolkit_discover::ignore::IgnoreRules,
    /// 内置默认，前端"恢复默认"用
    defaults: toolkit_discover::ignore::IgnoreRules,
    /// 待确认队列里被现有规则命中的条数（清理前先给个数）
    matched: i64,
    pending: i64,
}

fn count_rules_hit(app: &App) -> R<(i64, i64)> {
    let rules = toolkit_discover::ignore::load(&app.store);
    let all = app.store.list_pending(1_000_000).map_err(err)?;
    let matched = all
        .iter()
        .filter(|t| {
            t.path
                .as_deref()
                .map(|p| rules.matches_path(std::path::Path::new(p)))
                .unwrap_or(false)
        })
        .count() as i64;
    Ok((matched, all.len() as i64))
}

#[tauri::command]
fn ignore_rules(app: State<App>) -> R<IgnorePayload> {
    let (matched, pending) = count_rules_hit(&app)?;
    Ok(IgnorePayload {
        rules: toolkit_discover::ignore::load(&app.store),
        defaults: toolkit_discover::ignore::IgnoreRules::default(),
        matched,
        pending,
    })
}

#[tauri::command]
fn set_ignore_rules(
    app: State<App>,
    dirs: Vec<String>,
    names: Vec<String>,
    paths: Vec<String>,
) -> R<IgnorePayload> {
    let rules = toolkit_discover::ignore::IgnoreRules { dirs, names, paths };
    toolkit_discover::ignore::save(&app.store, &rules).map_err(err)?;
    ignore_rules(app)
}

/// 按当前规则把待确认里的噪音打成墓碑（可恢复，不是真删除）
#[tauri::command]
fn purge_pending_noise(app: State<App>) -> R<IgnorePayload> {
    let rules = toolkit_discover::ignore::load(&app.store);
    let all = app.store.list_pending(1_000_000).map_err(err)?;
    let ids: Vec<i64> = all
        .iter()
        .filter(|t| {
            t.path
                .as_deref()
                .map(|p| rules.matches_path(std::path::Path::new(p)))
                .unwrap_or(false)
        })
        .filter_map(|t| t.id)
        .collect();
    if !ids.is_empty() {
        app.store
            .set_review(ids, ReviewState::Rejected, Some("忽略规则".to_string()))
            .map_err(err)?;
    }
    ignore_rules(app)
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
        emit_progress(
            handle,
            "start_menu",
            "解析开始菜单快捷方式…",
            0,
            0,
            false,
            "",
        );
        let msg = match toolkit_discover::start_menu::scan_start_menu(store, false, |_| {}) {
            Ok(st) => format!(
                "快捷方式：{} 个 → 解析出目标 {} / 降级启动 {}",
                st.links, st.resolved, st.fallback
            ),
            Err(e) => format!("开始菜单扫描失败：{e}"),
        };
        emit_progress(
            handle,
            "start_menu",
            "解析开始菜单快捷方式…",
            1,
            1,
            true,
            &msg,
        );
    }
    if apps {
        emit_progress(
            handle,
            "apps",
            "读取开始菜单 App 列表（含 UWP）…",
            0,
            0,
            false,
            "",
        );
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
        emit_progress(
            handle,
            "apps",
            "读取开始菜单 App 列表（含 UWP）…",
            1,
            1,
            true,
            &msg,
        );
    }
    if path_env {
        emit_progress(handle, "path_env", "扫描 %PATH% 目录…", 0, 0, false, "");
        let opts = toolkit_discover::ScanOptions {
            ignore: toolkit_discover::ignore::load(store),
            ..Default::default()
        };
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
                "%PATH%：文件 {} → 工具 {}（清音 {}，跳缓存 {}）",
                st.seen, st.tools_found, st.noise, st.skipped_cached
            ),
            Err(e) => format!("%PATH% 扫描失败：{e}"),
        };
        emit_progress(handle, "path_env", "扫描 %PATH% 目录…", 1, 1, true, &msg);
    }

    let after = store.count_review(ReviewState::Pending).unwrap_or(before);
    let added = (after - before).max(0);
    emit_progress_added(
        handle,
        "done",
        "发现完成",
        added.max(0) as u64,
        after.max(0) as u64,
        true,
        &format!("新增草稿 {added} 条，待确认共 {after} 条"),
        added.max(0) as u64,
    );
}

// ── 目录扫描（同样后台 + 进度）───────────────────────────────────────────

/// 清洗用户输入的路径：引号、首尾空白、结尾分隔符、%VAR%。
/// 实现在 toolkit-platform::paths（CLI 与 GUI 共用同一份，别在这儿长第二份）
fn clean_scan_path(raw: &str) -> PathBuf {
    toolkit_platform::paths::clean_input_path(raw)
}

#[tauri::command]
fn start_scan(handle: AppHandle, app: State<App>, path: String, force: bool) -> R<()> {
    let root = clean_scan_path(&path);
    if !root.is_dir() {
        return Err(format!(
            "不是目录：{}（可粘贴资源管理器地址栏里的路径）",
            root.display()
        ));
    }

    let store = app.store.clone();
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Ok(mut slot) = app.scan_cancel.lock() {
        if let Some(prev) = slot.take() {
            prev.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        *slot = Some(cancel.clone());
    }

    std::thread::spawn(move || {
        let before = store.count_review(ReviewState::Pending).unwrap_or(0);
        let display = root.display().to_string();
        emit_progress(&handle, "dir", &format!("扫描 {display}…"), 0, 0, false, "");

        let opts = toolkit_discover::ScanOptions {
            force,
            cancel: Some(cancel.clone()),
            // 忽略规则存在 settings 里，界面可编辑；扫描与“清理噪音”共用同一份
            ignore: toolkit_discover::ignore::load(&store),
            ..Default::default()
        };

        // 用 catch_unwind 兜住 panic：否则线程挂了就永远不发 done 事件，
        // 前端会一直停在"正在扫描"，两个按钮全灰（实测踩过）
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            toolkit_discover::scan_path(
                &store,
                &root,
                toolkit_discover::RootKind::Dir,
                &opts,
                |s| {
                    emit_progress(
                        &handle,
                        "dir",
                        &format!("扫描 {display}…"),
                        s.seen,
                        s.probed,
                        false,
                        &format!(
                            "已看 {} 个文件 · 探测 {} · 命中工具 {} · 清音 {} · 跳缓存 {}",
                            s.seen, s.probed, s.tools_found, s.noise, s.skipped_cached
                        ),
                    );
                },
            )
        }));

        let cancelled = cancel.load(std::sync::atomic::Ordering::Relaxed);
        let msg = match result {
            Ok(Ok(st)) if st.cancelled || cancelled => format!(
                "已取消：看了 {} 个文件，命中工具 {}（未完成的部分下次扫描会继续）",
                st.seen, st.tools_found
            ),
            Ok(Ok(st)) => {
                if st.tools_found == 0 && st.skipped_cached > 0 {
                    format!(
                        "扫描完成：{} 个文件都已在库中（跳缓存 {}），没有新增",
                        st.seen, st.skipped_cached
                    )
                } else if st.tools_found == 0 {
                    format!("扫描完成：{} 个文件里没有可识别的工具", st.seen)
                } else {
                    format!(
                        "扫描完成：文件 {} → 工具 {}（清音 {}，跳缓存 {}，失败 {}）",
                        st.seen, st.tools_found, st.noise, st.skipped_cached, st.errors
                    )
                }
            }
            Ok(Err(e)) => format!("扫描失败：{e}"),
            Err(_) => "扫描线程异常终止（已记录，可重试）".to_string(),
        };
        let after = store.count_review(ReviewState::Pending).unwrap_or(before);
        let added = (after - before).max(0) as u64;
        emit_progress(
            &handle,
            "dir",
            &format!("扫描 {display}…"),
            1,
            1,
            true,
            &msg,
        );
        emit_progress_added(
            &handle,
            "done",
            "扫描结束",
            added,
            after.max(0) as u64,
            true,
            &msg,
            added,
        );
    });
    Ok(())
}

/// 取消正在进行的目录扫描
#[tauri::command]
fn cancel_scan(app: State<App>) -> R<bool> {
    match app.scan_cancel.lock() {
        Ok(slot) => {
            if let Some(flag) = slot.as_ref() {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                return Ok(true);
            }
            Ok(false)
        }
        Err(_) => Err("取消令牌被污染".to_string()),
    }
}

// ── 配置文件管理（docs/04 §5）──────────────────────────────────────────
//
// 铁律不变：配置里常含密钥，所以 **登记是你点名的结果**，扫描不会自动加；
// 预览默认掩码，看明文必须显式点一次（`config_preview(..., raw=true)`）。

#[derive(Serialize)]
struct ConfigRow {
    id: i64,
    path: String,
    kind: String,
    fmt: Option<String>,
    label: Option<String>,
    sensitive: bool,
    exists: bool,
    size_bytes: Option<i64>,
    mtime: Option<i64>,
    sha256: Option<String>,
    /// 已存快照数
    snapshots: usize,
    added_at: i64,
    /// 相对程序目录/用户目录的展示名（前端用来做主标签，路径放副标题）
    name: String,
}

#[derive(Serialize)]
struct CandidateRow {
    path: String,
    kind: String,
    reason: String,
    sensitive: bool,
    exists: bool,
    /// 已经登记过（前端置灰，不重复显示"登记"按钮）
    registered: bool,
}

#[derive(Serialize)]
struct SnapshotRow {
    id: i64,
    taken_at: i64,
    reason: String,
    bytes: Option<i64>,
    note: Option<String>,
}

#[derive(Serialize)]
struct ConfigPreview {
    path: String,
    /// 掩码后的正文（默认显示这个）
    masked: String,
    /// 原文（仅当调用方显式要明文时填充，否则 None）
    raw: Option<String>,
    sensitive: bool,
    is_dir: bool,
}

fn file_name_of(p: &str) -> String {
    std::path::Path::new(p)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| p.to_string())
}

fn config_row(store: &Store, cfg: toolkit_core::ConfigFile) -> R<ConfigRow> {
    let id = cfg.id.unwrap_or(0);
    let snapshots = store.list_snapshots(id).map_err(err)?.len();
    Ok(ConfigRow {
        id,
        path: cfg.path.clone(),
        kind: cfg.kind.as_str().to_string(),
        fmt: cfg.fmt.clone(),
        label: cfg.label.clone(),
        sensitive: cfg.sensitive,
        exists: cfg.exists,
        size_bytes: cfg.size_bytes,
        mtime: cfg.mtime,
        sha256: cfg.sha256.clone(),
        snapshots,
        added_at: cfg.added_at,
        name: cfg.label.clone().unwrap_or_else(|| file_name_of(&cfg.path)),
    })
}

fn snapshot_rows(store: &Store, config_id: i64) -> R<Vec<SnapshotRow>> {
    Ok(store
        .list_snapshots(config_id)
        .map_err(err)?
        .into_iter()
        .map(|s| SnapshotRow {
            id: s.id.unwrap_or(0),
            taken_at: s.taken_at,
            reason: s.reason.as_str().to_string(),
            bytes: s.bytes,
            note: s.note.clone(),
        })
        .collect())
}

/// 某个工具已登记的配置（含快照数）
#[tauri::command]
fn tool_configs(app: State<App>, tool_id: i64) -> R<Vec<ConfigRow>> {
    let list = app.store.list_configs(tool_id).map_err(err)?;
    list.into_iter().map(|c| config_row(&app.store, c)).collect()
}

/// 候选探测：同目录配置文件 + 用户目录约定位置（只读，不写库）
#[tauri::command]
fn config_candidates(app: State<App>, tool_id: i64) -> R<Vec<CandidateRow>> {
    let tool = app
        .store
        .get(tool_id)
        .map_err(err)?
        .ok_or_else(|| format!("工具 #{tool_id} 不存在"))?;
    let registered: std::collections::HashSet<String> = app
        .store
        .list_configs(tool_id)
        .map_err(err)?
        .into_iter()
        .map(|c| c.path_key)
        .collect();
    Ok(toolkit_config::candidates(&tool)
        .into_iter()
        .map(|c| {
            let key = toolkit_core::path_key(&c.path);
            CandidateRow {
                path: c.path.display().to_string(),
                kind: if c.kind == toolkit_core::ConfigKind::Dir {
                    "dir".to_string()
                } else {
                    "file".to_string()
                },
                reason: c.reason,
                sensitive: c.sensitive,
                exists: c.path.exists(),
                registered: registered.contains(&key),
            }
        })
        .collect())
}

/// 登记一个配置 + 立即拍首张快照（与 CLI 向导"第 6 步"的行为一致）
#[tauri::command]
fn config_register(
    app: State<App>,
    tool_id: i64,
    path: String,
    label: Option<String>,
) -> R<ConfigRow> {
    let cleaned = toolkit_platform::paths::clean_input_path(&path);
    if cleaned.as_os_str().is_empty() {
        return Err("路径不能为空".to_string());
    }
    if !cleaned.exists() {
        return Err(format!("路径不存在：{}", cleaned.display()));
    }
    let pkey = toolkit_core::path_key(&cleaned);
    if let Some(dup) = app
        .store
        .list_configs(tool_id)
        .map_err(err)?
        .into_iter()
        .find(|c| c.path_key == pkey)
    {
        return Err(format!("这个路径已经登记过了（配置 #{}）", dup.id.unwrap_or(0)));
    }

    let mut cfg = toolkit_core::ConfigFile::new(tool_id, &cleaned, toolkit_platform::now_ms());
    toolkit_config::sniff_sensitive(&mut cfg);
    if let Some(l) = label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        cfg.label = Some(l);
    }
    let id = app.store.add_config(cfg.clone()).map_err(err)?;
    cfg.id = Some(id);
    // 首拍失败不该让"登记"整个失败：文件可能刚被占用
    let _ = toolkit_config::take_snapshot(
        &app.store,
        &cfg,
        toolkit_core::SnapshotReason::Manual,
        Some("登记时首拍"),
    );
    config_row(&app.store, cfg)
}

/// 预览正文：默认掩码；`raw=true` 才返回明文（前端必须先让用户确认）
#[tauri::command]
fn config_preview(app: State<App>, config_id: i64, raw: bool) -> R<ConfigPreview> {
    let cfg = app
        .store
        .get_config(config_id)
        .map_err(err)?
        .ok_or_else(|| format!("配置 #{config_id} 不存在"))?;
    let masked = toolkit_config::preview(&cfg).map_err(err)?;
    let plain = if raw {
        Some(toolkit_config::preview_raw(&cfg).map_err(err)?)
    } else {
        None
    };
    Ok(ConfigPreview {
        path: cfg.path.clone(),
        masked,
        raw: plain,
        sensitive: cfg.sensitive,
        is_dir: cfg.kind == toolkit_core::ConfigKind::Dir,
    })
}

/// 拍一张快照
#[tauri::command]
fn config_snapshot(app: State<App>, config_id: i64, note: Option<String>) -> R<Vec<SnapshotRow>> {
    let cfg = app
        .store
        .get_config(config_id)
        .map_err(err)?
        .ok_or_else(|| format!("配置 #{config_id} 不存在"))?;
    toolkit_config::take_snapshot(
        &app.store,
        &cfg,
        toolkit_core::SnapshotReason::Manual,
        note.as_deref().filter(|s| !s.trim().is_empty()),
    )
    .map_err(err)?;
    snapshot_rows(&app.store, config_id)
}

#[tauri::command]
fn config_snapshots(app: State<App>, config_id: i64) -> R<Vec<SnapshotRow>> {
    snapshot_rows(&app.store, config_id)
}

/// 最近快照 → 当前状态的 diff（和 CLI `config diff <id>` 同一实现）
#[tauri::command]
fn config_diff(app: State<App>, config_id: i64) -> R<String> {
    let cfg = app
        .store
        .get_config(config_id)
        .map_err(err)?
        .ok_or_else(|| format!("配置 #{config_id} 不存在"))?;
    let text = toolkit_config::diff(&app.store, &cfg, None, None).map_err(err)?;
    // 面板只有 430px 宽，diff 太长会卡；截断并说明
    const MAX: usize = 400;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > MAX {
        Ok(format!(
            "{}\n…（共 {} 行，只显示前 {MAX} 行）",
            lines[..MAX].join("\n"),
            lines.len()
        ))
    } else {
        Ok(text)
    }
}

/// 还原到某个快照（内部会先给当前状态兜底快照）
#[tauri::command]
fn config_restore(app: State<App>, config_id: i64, snapshot_id: i64) -> R<String> {
    let cfg = app
        .store
        .get_config(config_id)
        .map_err(err)?
        .ok_or_else(|| format!("配置 #{config_id} 不存在"))?;
    let rep = toolkit_config::restore(&app.store, &cfg, snapshot_id).map_err(err)?;
    Ok(format!(
        "已还原 {} 个文件；还原前的状态存在快照 #{}{}",
        rep.files_written,
        rep.safety_snapshot.unwrap_or(0),
        if rep.note.is_empty() {
            String::new()
        } else {
            format!("（{}）", rep.note)
        }
    ))
}

/// 用系统默认程序打开（目录用资源管理器）
#[tauri::command]
fn config_open(app: State<App>, config_id: i64) -> R<()> {
    let cfg = app
        .store
        .get_config(config_id)
        .map_err(err)?
        .ok_or_else(|| format!("配置 #{config_id} 不存在"))?;
    if !std::path::Path::new(&cfg.path).exists() {
        return Err(format!("路径不存在：{}", cfg.path));
    }
    std::process::Command::new("cmd")
        .args(["/c", "start", "", &cfg.path])
        .spawn()
        .map_err(|e| format!("打开失败: {e}"))?;
    Ok(())
}

// ── 文档（M3b）────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct DocSummary {
    id: i64,
    title: String,
    kind: String,
    has_text: bool,
    bytes: i64,
}

#[tauri::command]
fn tool_docs(app: State<App>, tool_id: i64) -> R<Vec<DocSummary>> {
    let rows = app.store.list_docs(Some(tool_id), 100).map_err(err)?;
    Ok(rows
        .into_iter()
        .map(|d| DocSummary {
            has_text: app.store.read_doc_text(d.id).is_some(),
            id: d.id,
            title: d.title,
            kind: d.kind,
            bytes: d.bytes.unwrap_or(0),
        })
        .collect())
}

#[derive(Serialize)]
struct DocText {
    text: String,
    total_lines: usize,
    truncated: bool,
    has_text: bool,
}

/// 预览正文：最多返回 400 行，避免把几十 MB 的手册塞进 WebView
#[tauri::command]
fn doc_text(app: State<App>, doc_id: i64) -> R<DocText> {
    match app.store.read_doc_text(doc_id) {
        Some(text) => {
            let total = text.lines().count();
            let limit = 400;
            let shown: String = text.lines().take(limit).collect::<Vec<_>>().join("\n");
            Ok(DocText {
                truncated: total > limit,
                total_lines: total,
                has_text: true,
                text: shown,
            })
        }
        None => Ok(DocText {
            text: String::new(),
            total_lines: 0,
            truncated: false,
            has_text: false,
        }),
    }
}

#[tauri::command]
fn doc_open(app: State<App>, doc_id: i64) -> R<()> {
    let d = app
        .store
        .get_doc(doc_id)
        .map_err(err)?
        .ok_or_else(|| format!("文档 #{doc_id} 不存在"))?;
    if d.uri.starts_with("help://") {
        return Err("这是抓取的 --help 文本，直接看预览即可".to_string());
    }
    std::process::Command::new("cmd")
        .args(["/c", "start", "", &d.uri])
        .spawn()
        .map_err(|e| format!("打开失败: {e}"))?;
    Ok(())
}

/// 手动登记一篇文档（自动发现覆盖不到的手册 / 笔记）
#[tauri::command]
fn doc_add(app: State<App>, tool_id: i64, path: String, title: Option<String>) -> R<String> {
    let tool = app
        .store
        .get(tool_id)
        .map_err(err)?
        .ok_or_else(|| format!("工具 #{tool_id} 不存在"))?;
    let p = toolkit_platform::paths::clean_input_path(&path);
    if p.as_os_str().is_empty() {
        return Err("路径不能为空".to_string());
    }
    if !p.exists() {
        return Err(format!("文件不存在：{}", p.display()));
    }
    let data_root = app.store.data_root().map_err(err)?;
    let id = toolkit_discover::docs::add_doc(&app.store, &data_root, &tool, &p, title.as_deref())
        .map_err(err)?;
    let has_text = app.store.read_doc_text(id).is_some();
    Ok(format!(
        "已登记文档 #{id}（{}）",
        if has_text {
            "可全文检索"
        } else {
            "仅登记，无正文可检索"
        }
    ))
}

/// 为一个工具建立文档索引（面板上的"建立索引"按钮）
#[tauri::command]
fn doc_index_tool(app: State<App>, tool_id: i64) -> R<String> {
    let tool = app
        .store
        .get(tool_id)
        .map_err(err)?
        .ok_or_else(|| format!("工具 #{tool_id} 不存在"))?;
    let data_root = app.store.data_root().map_err(err)?;
    let st = toolkit_discover::docs::index_tool_docs(&app.store, &data_root, &tool, false)
        .map_err(err)?;
    // 顺便抓一次 --help（CLI 工具最有用）
    let help =
        toolkit_discover::docs::index_help_text(&app.store, &data_root, &tool).map_err(err)?;
    Ok(format!(
        "索引 {} 篇（可全文检索 {} 篇）{}",
        st.indexed,
        st.text_docs,
        if help.is_some() {
            "，已抓取 --help"
        } else {
            ""
        }
    ))
}

// ── AI（M4b）──────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct AiState {
    configured: bool,
    model: String,
    base_url: String,
    tokens_today: i64,
    daily_budget: i64,
    cache_entries: i64,
}

#[tauri::command]
fn ai_state(app: State<App>) -> R<AiState> {
    let st = ai::status(&app.store).map_err(err)?;
    Ok(AiState {
        configured: st.configured,
        model: st.model,
        base_url: st.base_url,
        tokens_today: st.tokens_today,
        daily_budget: st.daily_budget,
        cache_entries: st.cache_entries,
    })
}

#[derive(Serialize)]
struct DescribeReply {
    /// 一句话（写入 desc_short）
    desc: String,
    /// 模型自述的依据
    basis: Option<String>,
    /// 完整说明（写入 desc_long），模型没给则为 null
    desc_long: Option<String>,
    tags: Vec<String>,
    category: Option<String>,
    degraded: bool,
}

/// 生成描述草稿（只读，不写库）
#[tauri::command]
fn ai_describe(app: State<App>, tool_id: i64, refresh: bool) -> R<DescribeReply> {
    let cfg = ai::load_config(&app.store).map_err(err)?;
    let tool = app
        .store
        .get(tool_id)
        .map_err(err)?
        .ok_or_else(|| format!("工具 #{tool_id} 不存在"))?;

    // 证据收集统一在 toolkit_ai::tasks::collect_evidence（CLI 与 GUI 同一套，
    // 否则同一台机器上两边生成的描述质量会不一样）
    let ev_owned = ai::tasks::collect_evidence(&app.store, &tool);
    let ev = ev_owned.as_evidence();
    let draft = ai::tasks::describe(&app.store, &cfg, &tool, &ev, refresh).map_err(err)?;
    Ok(DescribeReply {
        desc: draft.desc_short,
        desc_long: draft.desc_long,
        tags: draft.tags,
        category: draft.category,
        basis: draft.basis,
        degraded: draft.degraded,
    })
}

/// 采纳 AI 描述（用户点了"采用"才会走到这里）
///
/// 短描述与长描述一起写；标签存 `extra.ai_tags`（与 CLI `ai describe --yes` 一致）。
#[tauri::command]
fn ai_apply_description(
    app: State<App>,
    tool_id: i64,
    desc: String,
    desc_long: Option<String>,
    tags: Vec<String>,
) -> R<()> {
    let mut tool = app
        .store
        .get(tool_id)
        .map_err(err)?
        .ok_or_else(|| format!("工具 #{tool_id} 不存在"))?;
    tool.desc_short = Some(desc.trim().to_string());
    if let Some(long) = desc_long.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        tool.desc_long = Some(long);
    }
    tool.desc_src = Some("ai".to_string());
    let tags: Vec<String> = tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if !tags.is_empty() {
        let mut map = match tool.extra.take() {
            Some(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        map.insert(
            "ai_tags".into(),
            serde_json::Value::Array(tags.into_iter().map(serde_json::Value::String).collect()),
        );
        tool.extra = Some(serde_json::Value::Object(map));
    }
    app.store.upsert_one(tool).map_err(err)?;
    Ok(())
}

#[derive(Serialize)]
struct AskCitation {
    doc_id: i64,
    tool_name: String,
    title: String,
    kind: String,
}

#[derive(Serialize)]
struct AskReply {
    text: String,
    citations: Vec<AskCitation>,
    cached: bool,
}

#[tauri::command]
fn ai_ask(app: State<App>, question: String, top_k: usize) -> R<AskReply> {
    let cfg = ai::load_config(&app.store).map_err(err)?;
    let data_root = app.store.data_root().map_err(err)?;
    let ans = ai::tasks::ask(&app.store, &cfg, &data_root, &question, top_k).map_err(err)?;
    Ok(AskReply {
        text: ans.text,
        cached: ans.cached,
        citations: ans
            .citations
            .into_iter()
            .map(|h| AskCitation {
                doc_id: h.doc_id,
                tool_name: h.tool_name,
                title: h.title,
                kind: h.kind,
            })
            .collect(),
    })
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
    // debug 构建加载的是 devUrl（Vite 开发服务器）。如果它没起，WebView 只会给你一张
    // "无法访问此页面"的错误页，看起来像程序坏了。
    //
    // 这里提前探测 1420：不通就**弹一个原生对话框**说明原因再退出。
    // 为什么是 MessageBox 而不是 eprintln：用户多半是双击 exe 启动的，
    // 控制台要么看不到要么一闪而过，错误信息必须能停在眼前。
    #[cfg(debug_assertions)]
    {
        use std::net::{SocketAddr, TcpStream};
        let addr: SocketAddr = ([127, 0, 0, 1], 1420).into();
        if TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(400)).is_err() {
            let msg = "这是开发构建（target\\debug），界面来自 Vite 开发服务器 http://127.0.0.1:1420，\n但它没有在运行，所以窗口只会是一张「无法访问此页面」。\n\n两种做法：\n\n1) 用脚本启动（会替你起 Vite）：\n   powershell -ExecutionPolicy Bypass -File scripts\\gui.ps1\n\n2) 直接用发布版（前端已内嵌，不需要 Vite）：\n   D:\\Toolkit\\toolkit-gui.exe";
            eprintln!("{msg}");
            debug_message_box("Toolkit 开发构建缺少 Vite", msg);
            std::process::exit(1);
        }
    }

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
            scan_cancel: std::sync::Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            env_info,
            search,
            kind_counts,
            pending,
            tool_detail,
            icon_for,
            icons_available,
            review,
            set_favorite,
            launch_tool,
            probe_import,
            import_tool,
            ignore_rules,
            set_ignore_rules,
            purge_pending_noise,
            start_discover,
            start_scan,
            cancel_scan,
            tool_configs,
            config_candidates,
            config_register,
            config_preview,
            config_snapshot,
            config_snapshots,
            config_diff,
            config_restore,
            config_open,
            tool_docs,
            doc_add,
            doc_text,
            doc_open,
            doc_index_tool,
            ai_state,
            ai_describe,
            ai_apply_description,
            ai_ask
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 启动失败");
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolkit_platform::paths::clean_input_path;

    // 清洗逻辑本身在 toolkit-platform::paths 里测过；这里只验"壳确实用的是它"，
    // 防止哪天有人在壳里另写一份（历史上就有一份）

    #[test]
    fn clean_scan_path_delegates_to_platform() {
        for raw in [
            r#""C:\Program Files\""#,
            r"C:\Program Files\\",
            "  D:/Tools/  ",
            r"C:\",
            "D:",
            "%USERPROFILE%",
            "%NOT_A_REAL_VAR_XYZ%\\a",
        ] {
            assert_eq!(clean_scan_path(raw), clean_input_path(raw), "输入 {raw:?}");
        }
    }
}
