//! 开始菜单发现：解析 `.lnk`，把快捷方式指向的真实程序变成草稿。
//!
//! 两种结果：
//! * 能解析出目标路径 → 按目标 exe 建记录（能读版本/架构，最好）
//! * 解析不出目标（很多商店应用快捷方式只有 IDList）→ 降级为"启动 .lnk 本身"
//!   （`cmd /c start "" x.lnk`），**不丢掉这条**，也不编造目标路径

use std::path::{Path, PathBuf};

use toolkit_core::model::{ReviewState, ShellKind, Tool, ToolKind, ToolStatus};
use toolkit_core::path_key;
use toolkit_store::{Result, SourceRow, Store};

#[derive(Debug, Clone, Default)]
pub struct StartMenuStats {
    pub links: u64,
    pub resolved: u64,
    pub fallback: u64,
    pub skipped: u64,
    pub tools: u64,
    pub elapsed_ms: u128,
}

impl StartMenuStats {
    pub fn note(&self) -> String {
        format!(
            "links={} resolved={} fallback={} skipped={} tools={} {}ms",
            self.links, self.resolved, self.fallback, self.skipped, self.tools, self.elapsed_ms
        )
    }
}

fn start_menu_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(v) = std::env::var_os("ProgramData") {
        dirs.push(
            PathBuf::from(v).join(r"Microsoft\Windows\Start Menu\Programs"),
        );
    }
    if let Some(v) = std::env::var_os("APPDATA") {
        dirs.push(
            PathBuf::from(v).join(r"Microsoft\Windows\Start Menu\Programs"),
        );
    }
    dirs.into_iter().filter(|d| d.is_dir()).collect()
}

fn is_noise(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("uninstall")
        || n.contains("卸载")
        || n.contains("readme")
        || n.contains("帮助")
        || n.contains("help")
        || n.starts_with("desktop.ini")
}

pub fn scan_start_menu(
    store: &Store,
    dry_run: bool,
    mut on_progress: impl FnMut(&StartMenuStats),
) -> Result<StartMenuStats> {
    let started = std::time::Instant::now();
    let mut st = StartMenuStats::default();
    let now = toolkit_platform::now_ms();
    let mut tools: Vec<Tool> = Vec::new();
    let mut sources: Vec<(String, SourceRow)> = Vec::new();

    for dir in start_menu_dirs() {
        for entry in walkdir::WalkDir::new(&dir)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let is_lnk = path
                .extension()
                .map(|e| e.eq_ignore_ascii_case("lnk"))
                .unwrap_or(false);
            if !is_lnk {
                continue;
            }
            st.links += 1;
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if is_noise(&stem) {
                st.skipped += 1;
                continue;
            }

            let info = toolkit_probe::lnk::parse_file(path);
            let target = info
                .as_ref()
                .and_then(|i| i.target.clone())
                .map(PathBuf::from)
                .filter(|p| p.is_file())
                // 只接可执行类：.chm/.pdf/.url 指向的是文档或链接，
                // 记成工具只会污染列表，交给下面的"启动 .lnk 本身"更实在
                .filter(|p| {
                    p.extension()
                        .map(|e| {
                            let e = e.to_string_lossy().to_ascii_lowercase();
                            matches!(e.as_str(), "exe" | "com" | "bat" | "cmd" | "ps1")
                        })
                        .unwrap_or(false)
                });

            let mut tool = match &target {
                Some(t) => {
                    st.resolved += 1;
                    let mut t2 = Tool::from_path(t, now).unwrap_or_else(|_| fallback_tool(path, &stem, now));
                    // 显示名用快捷方式名（比 exe 名更贴近用户认知）
                    t2.name = stem.clone();
                    if let Some(d) = info.as_ref().and_then(|i| i.description.clone()) {
                        t2.desc_short = Some(d);
                        t2.desc_src = Some("shortcut".to_string());
                    }
                    if let Some(args) = info.as_ref().and_then(|i| i.arguments.clone()) {
                        t2.launch_spec.args = split_args(&args);
                    }
                    if let Some(wd) = info.as_ref().and_then(|i| i.working_dir.clone()) {
                        t2.launch_spec.cwd = Some(wd);
                    }
                    // PE 事实
                    if let Ok(p) = toolkit_probe::probe(t) {
                        t2.arch = p.arch;
                        t2.subsystem = p.subsystem.clone();
                        t2.head_hash = p.head_hash;
                        if p.subsystem.as_deref() == Some("console") {
                            t2.kind = ToolKind::Cli;
                        }
                        if t2.version.is_none() {
                            if let Some(v) = p.version {
                                t2.version = Some(v);
                                t2.version_src = Some("pe".to_string());
                            }
                        }
                        if t2.vendor.is_none() {
                            t2.vendor = p.company;
                        }
                    }
                    t2
                }
                None => {
                    // 拿不到目标 → 降级：启动 .lnk 本身
                    st.fallback += 1;
                    fallback_tool(path, &stem, now)
                }
            };

            tool.review_state = ReviewState::Pending;
            tool.source = Some("start_menu".to_string());
            tool.reviewed_at = None;
            tool.status = ToolStatus::Ok;
            st.tools += 1;
            tools.push(tool.clone());

            // 快捷方式本身不是"安装来源"：等级记 E，别骗自己
            sources.push((
                tool.path_key.clone(),
                SourceRow {
                    tool_id: 0,
                    channel: "shortcut".to_string(),
                    reference: Some(path.display().to_string()),
                    version_pin: None,
                    arch: None,
                    silent_args: None,
                    uninstall_ref: None,
                    tier: "E".to_string(),
                    confidence: 0.2,
                    verified: false,
                    note: Some("开始菜单快捷方式（无法据此自动重装）".to_string()),
                },
            ));

            if tools.len() >= 200 {
                flush(store, dry_run, &mut tools, &mut sources)?;
            }
        }
    }
    flush(store, dry_run, &mut tools, &mut sources)?;

    st.elapsed_ms = started.elapsed().as_millis();
    on_progress(&st);
    Ok(st)
}

fn fallback_tool(lnk: &Path, name: &str, now: i64) -> Tool {
    let mut t = Tool::from_path(lnk, now).unwrap_or_else(|_| {
        let mut f = Tool::from_path(Path::new("C:\\shortcut.lnk"), now)
            .expect("兜底路径必然可构造");
        f.name = name.to_string();
        f.path = Some(lnk.display().to_string());
        f.path_key = path_key(lnk);
        f.uid = toolkit_core::uid_from_path(&f.path_key);
        f
    });
    t.name = name.to_string();
    t.kind = ToolKind::Shortcut;
    // cmd /c start "" "<lnk>"：这是 Windows 上最稳的"执行快捷方式"方式
    t.launch_spec.shell = ShellKind::Cmd;
    t.launch_spec.exe = "start".to_string();
    t.launch_spec.args = vec![String::new(), lnk.display().to_string()];
    t.launch_spec.cwd = lnk.parent().map(|p| p.display().to_string());
    t
}

/// 快捷方式里的命令行参数串 → 数组（简单地尊重引号）
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    for c in s.chars() {
        match c {
            '"' => in_quote = !in_quote,
            ' ' | '\t' if !in_quote => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn flush(
    store: &Store,
    dry_run: bool,
    tools: &mut Vec<Tool>,
    sources: &mut Vec<(String, SourceRow)>,
) -> Result<()> {
    if tools.is_empty() {
        return Ok(());
    }
    if dry_run {
        tools.clear();
        sources.clear();
        return Ok(());
    }
    store.upsert_batch(std::mem::take(tools), Vec::new())?;
    for (key, mut src) in sources.drain(..) {
        if let Some(saved) = store.get_by_path_key(&key)? {
            src.tool_id = saved.id.unwrap_or(0);
            store.add_source(src)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arg_splitting_respects_quotes() {
        assert_eq!(
            split_args(r#"/x "D:\My Docs\a.zip" -y"#),
            vec![
                "/x".to_string(),
                r"D:\My Docs\a.zip".to_string(),
                "-y".to_string()
            ]
        );
        assert!(split_args("").is_empty());
        assert_eq!(split_args("solo").len(), 1);
    }

    #[test]
    fn noise_filter() {
        assert!(is_noise("Uninstall Foo"));
        assert!(is_noise("卸载 Foo"));
        assert!(is_noise("readme"));
        assert!(!is_noise("Visual Studio Code"));
    }

    #[test]
    fn fallback_tool_launches_via_start() {
        let t = fallback_tool(
            Path::new(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\X.lnk"),
            "X",
            1_800_000_000_000,
        );
        assert_eq!(t.kind, ToolKind::Shortcut);
        assert_eq!(t.launch_spec.shell, ShellKind::Cmd);
        assert_eq!(t.launch_spec.exe, "start");
        assert_eq!(t.launch_spec.args.len(), 2);
        assert!(t.launch_spec.args[1].ends_with("X.lnk"));
    }
}
