//! 注册表发现：卸载信息（Uninstall）+ App Paths + 安装来源溯源。
//!
//! 这是"自动认出已装软件"的主力：绝大多数在 Windows 装过的软件都会在
//! `...\CurrentVersion\Uninstall` 下留一条，带 DisplayName/Version/Publisher/InstallLocation。
//!
//! 三条约束（与 docs/04 一致）：
//! 1. 产物一律 `review_state = Pending`，绝不直接进正式库
//! 2. 只读注册表，不写（除了我们自己的数据库）
//! 3. 顺手记 `install_sources`：这是 M2.5 换机还原能不能做的前提

use std::path::{Path, PathBuf};

use toolkit_core::model::{ReviewState, Tool, ToolKind, ToolStatus};
use toolkit_core::path_key;
use toolkit_platform::registry::{RegKey, Root};
use toolkit_store::{Result, SourceRow, Store};

/// 卸载信息所在的键（64 位视图 + WOW6432Node 32 位视图）
const UNINSTALL_KEYS: &[(Root, &str)] = &[
    (
        Root::Hklm,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        Root::Hklm,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        Root::Hkcu,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        Root::Hkcu,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
];

const APP_PATH_KEYS: &[(Root, &str)] = &[
    (
        Root::Hklm,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
    ),
    (
        Root::Hklm,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths",
    ),
    (
        Root::Hkcu,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
    ),
];

#[derive(Debug, Clone, Default)]
pub struct RegistryStats {
    pub entries: u64,
    /// 有可用路径、被登记为草稿的
    pub tools: u64,
    /// 系统组件 / 补丁 / 无 DisplayName → 跳过
    pub skipped: u64,
    /// 有名字但找不到可执行文件（无 InstallLocation 也没 DisplayIcon）
    pub no_path: u64,
    pub sources: u64,
    pub elapsed_ms: u128,
}

impl RegistryStats {
    pub fn note(&self) -> String {
        format!(
            "entries={} tools={} skipped={} no_path={} sources={} {}ms",
            self.entries, self.tools, self.skipped, self.no_path, self.sources, self.elapsed_ms
        )
    }
}

/// 扫卸载信息表。`dry_run` 只统计不写库。
pub fn scan_uninstall(
    store: &Store,
    dry_run: bool,
    mut on_progress: impl FnMut(&RegistryStats),
) -> Result<RegistryStats> {
    let started = std::time::Instant::now();
    let mut st = RegistryStats::default();
    let now = toolkit_platform::now_ms();
    let mut tools: Vec<Tool> = Vec::new();
    // 与 tools 一一对应的来源（写库时才拿到 tool_id）
    let mut pending_sources: Vec<(String, SourceRow)> = Vec::new();

    for (root, key_path) in UNINSTALL_KEYS {
        let Some(key) = RegKey::open(*root, key_path) else {
            continue; // 没权限/不存在，静默跳过
        };
        for sub in key.subkeys() {
            st.entries += 1;
            let Some(entry) = RegKey::open(*root, &format!("{key_path}\\{sub}")) else {
                st.errors_inc();
                continue;
            };
            // 系统组件、补丁、更新包一律不要
            if entry.u32("SystemComponent") == Some(1) {
                st.skipped += 1;
                continue;
            }
            if entry.string("ParentKeyName").is_some() || entry.string("ReleaseType").is_some() {
                st.skipped += 1;
                continue;
            }
            let Some(display) = entry.string("DisplayName") else {
                st.skipped += 1;
                continue;
            };
            let Some(path) = resolve_exe(&entry) else {
                st.no_path += 1;
                continue;
            };

            let mut tool = build_tool(&display, &path, now);
            tool.version = entry.string("DisplayVersion");
            if tool.version.is_some() {
                tool.version_src = Some("registry".to_string());
            }
            tool.vendor = entry.string("Publisher");
            st.tools += 1;
            tools.push(tool.clone());

            let is_msi = entry.u32("WindowsInstaller") == Some(1) || looks_like_guid(&sub);
            let src = detect_source(
                &display,
                entry.string("InstallLocation").as_deref(),
                entry.string("UninstallString").as_deref(),
                entry.string("QuietUninstallString").as_deref(),
                entry.string("URLInfoAbout").as_deref(),
                is_msi,
                if is_msi { Some(sub.as_str()) } else { None },
                tool.version.as_deref(),
            );
            pending_sources.push((tool.path_key.clone(), src));

            if tools.len() >= 200 {
                flush(store, dry_run, &mut tools, &mut pending_sources, &mut st)?;
            }
        }
    }
    flush(store, dry_run, &mut tools, &mut pending_sources, &mut st)?;

    st.elapsed_ms = started.elapsed().as_millis();
    on_progress(&st);
    Ok(st)
}

impl RegistryStats {
    fn errors_inc(&mut self) {
        // 目前把"子键打不开"归到 skipped，不单独计数
        self.skipped += 1;
    }
}

/// 扫 App Paths：子键名就是 exe 名，默认值就是完整路径。质量很高。
pub fn scan_app_paths(
    store: &Store,
    dry_run: bool,
    mut on_progress: impl FnMut(&RegistryStats),
) -> Result<RegistryStats> {
    let started = std::time::Instant::now();
    let mut st = RegistryStats::default();
    let now = toolkit_platform::now_ms();
    let mut tools: Vec<Tool> = Vec::new();
    let mut pending_sources: Vec<(String, SourceRow)> = Vec::new();

    for (root, key_path) in APP_PATH_KEYS {
        let Some(key) = RegKey::open(*root, key_path) else {
            continue;
        };
        for sub in key.subkeys() {
            st.entries += 1;
            let Some(entry) = RegKey::open(*root, &format!("{key_path}\\{sub}")) else {
                st.skipped += 1;
                continue;
            };
            let Some(path) = entry.default_string() else {
                st.no_path += 1;
                continue;
            };
            let p = PathBuf::from(path.trim_matches('"'));
            if !p.exists() {
                st.no_path += 1;
                continue;
            }
            let name = sub.trim_end_matches(".exe").trim_end_matches(".EXE");
            let tool = build_tool(name, &p, now);
            st.tools += 1;
            tools.push(tool.clone());
            pending_sources.push((
                tool.path_key.clone(),
                SourceRow {
                    tool_id: 0,
                    channel: "app_paths".to_string(),
                    reference: Some(path.clone()),
                    version_pin: None,
                    arch: None,
                    silent_args: None,
                    uninstall_ref: None,
                    tier: "C".to_string(),
                    confidence: 0.5,
                    verified: false,
                    note: Some("注册表 App Paths".to_string()),
                },
            ));
        }
    }
    flush(store, dry_run, &mut tools, &mut pending_sources, &mut st)?;

    st.elapsed_ms = started.elapsed().as_millis();
    on_progress(&st);
    Ok(st)
}

fn flush(
    store: &Store,
    dry_run: bool,
    tools: &mut Vec<Tool>,
    sources: &mut Vec<(String, SourceRow)>,
    st: &mut RegistryStats,
) -> Result<()> {
    if tools.is_empty() {
        return Ok(());
    }
    if dry_run {
        tools.clear();
        sources.clear();
        return Ok(());
    }
    // 一个事务写完全部草稿
    store.upsert_batch(std::mem::take(tools), Vec::new())?;
    // 逐条挂来源（需要真实 tool_id）
    for (key, mut src) in sources.drain(..) {
        if let Some(saved) = store.get_by_path_key(&key)? {
            src.tool_id = saved.id.unwrap_or(0);
            store.add_source(src)?;
            st.sources += 1;
        }
    }
    Ok(())
}

/// 从注册表条目里解析出一个可启动的可执行文件路径。
fn resolve_exe(entry: &RegKey) -> Option<PathBuf> {
    // 1) DisplayIcon（最常见，形如 "C:\...\app.exe,0"）
    if let Some(icon) = entry.string("DisplayIcon") {
        if let Some(p) = exe_from_display_icon(&icon) {
            if p.exists() {
                return Some(p);
            }
        }
    }
    // 2) InstallLocation 里的主程序：优先与目录同名 / 唯一一个 exe
    if let Some(dir) = entry.string("InstallLocation") {
        let d = PathBuf::from(dir.trim_matches('"').trim_end_matches('\\'));
        if d.is_dir() {
            if let Some(p) = pick_main_exe(&d) {
                return Some(p);
            }
        }
    }
    // 3) 从卸载命令里抠路径
    for v in ["UninstallString", "QuietUninstallString"] {
        if let Some(cmd) = entry.string(v) {
            if let Some(p) = exe_from_command(&cmd) {
                if p.exists() && !is_uninstaller(&p) {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn exe_from_display_icon(s: &str) -> Option<PathBuf> {
    let s = s.trim();
    // "C:\x\a.exe,0" / "C:\x\a.exe" / "C:\x\a.exe,-123"
    let cut = s.rsplit_once(',').map(|(a, b)| {
        if b.trim().parse::<i32>().is_ok() {
            a
        } else {
            s
        }
    });
    let path = cut.unwrap_or(s).trim().trim_matches('"');
    if path.to_ascii_lowercase().ends_with(".exe") {
        Some(PathBuf::from(path))
    } else {
        None
    }
}

fn exe_from_command(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(PathBuf::from(&rest[..end]));
    }
    // 无引号：取第一个以 .exe 结尾的片段
    for part in cmd.split_whitespace() {
        if part.to_ascii_lowercase().ends_with(".exe") {
            return Some(PathBuf::from(part));
        }
    }
    None
}

fn pick_main_exe(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let dir_stem = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut exes: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|x| x.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
                && !is_uninstaller(p)
        })
        .collect();
    if exes.is_empty() {
        return None;
    }
    exes.sort();
    // 与目录同名的优先，否则取第一个
    exes.iter()
        .find(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase() == dir_stem)
                .unwrap_or(false)
        })
        .cloned()
        .or_else(|| exes.into_iter().next())
}

fn is_uninstaller(p: &Path) -> bool {
    let n = p
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    n.starts_with("unins") || n.contains("uninstall") || n == "msiexec.exe"
}

fn looks_like_guid(s: &str) -> bool {
    s.len() > 30 && s.starts_with('{') && s.ends_with('}')
}

fn build_tool(name: &str, path: &Path, now: i64) -> Tool {
    let mut t = Tool::from_path(path, now).unwrap_or_else(|_| {
        let mut fallback =
            Tool::from_path(Path::new("C:\\unknown.exe"), now).expect("兜底路径必然可构造");
        fallback.name = name.to_string();
        fallback.path = Some(path.display().to_string());
        fallback.path_key = path_key(path);
        fallback.uid = toolkit_core::uid_from_path(&fallback.path_key);
        fallback.launch_spec.exe = path.display().to_string();
        fallback
    });
    t.name = name.to_string();
    t.kind = ToolKind::from_path(path);
    t.status = if path.exists() {
        ToolStatus::Ok
    } else {
        ToolStatus::Missing
    };
    // 草稿（docs/04 铁律 A）
    t.review_state = ReviewState::Pending;
    t.source = Some("registry".to_string());
    t.reviewed_at = None;

    // 顺手补 PE 事实（架构 / GUI-CLI / 描述），失败就算了
    if path.exists() {
        if let Ok(p) = toolkit_probe::probe(path) {
            t.arch = p.arch.clone();
            t.subsystem = p.subsystem.clone();
            t.head_hash = p.head_hash.clone();
            if p.subsystem.as_deref() == Some("console") {
                t.kind = ToolKind::Cli;
            }
            if t.desc_short.is_none() {
                t.desc_short = p.file_desc.clone();
                t.desc_src = Some("pe".to_string());
            }
            if t.vendor.is_none() {
                t.vendor = p.company.clone();
            }
            if t.version.is_none() {
                if let Some(v) = p.version {
                    t.version = Some(v);
                    t.version_src = Some("pe".to_string());
                }
            }
        }
    }
    t
}

/// 推断安装来源。分级见 docs/02 §2.1。
#[allow(clippy::too_many_arguments)]
fn detect_source(
    _name: &str,
    install_location: Option<&str>,
    uninstall: Option<&str>,
    quiet_uninstall: Option<&str>,
    url: Option<&str>,
    is_msi: bool,
    product_code: Option<&str>,
    version: Option<&str>,
) -> SourceRow {
    let loc = install_location.unwrap_or("").to_ascii_lowercase();
    let uninstall_ref = quiet_uninstall.or(uninstall).map(|s| s.to_string());

    let base =
        |channel: &str, reference: Option<String>, tier: &str, confidence: f64, note: &str| {
            SourceRow {
                tool_id: 0,
                channel: channel.to_string(),
                reference,
                version_pin: version.map(|v| v.to_string()),
                arch: None,
                silent_args: None,
                uninstall_ref: uninstall_ref.clone(),
                tier: tier.to_string(),
                confidence,
                verified: false,
                note: Some(note.to_string()),
            }
        };

    if loc.contains("\\scoop\\apps\\") {
        let pkg = loc
            .split("\\scoop\\apps\\")
            .nth(1)
            .and_then(|r| r.split('\\').next())
            .map(|s| s.to_string());
        return base("scoop", pkg, "A", 0.9, "scoop 安装目录特征");
    }
    if loc.contains("\\chocolatey\\") || loc.contains("\\programdata\\chocolatey") {
        return base("choco", None, "A", 0.85, "chocolatey 目录特征");
    }
    if is_msi {
        return base(
            "msi",
            product_code.map(|s| s.to_string()),
            "D",
            0.6,
            "Windows Installer（有 ProductCode）",
        );
    }
    if let Some(u) = url {
        if u.starts_with("http") {
            return base("url", Some(u.to_string()), "B", 0.45, "注册表带官网 URL");
        }
    }
    base(
        "registry",
        uninstall_ref.clone(),
        "E",
        0.2,
        "仅有卸载命令，无法自动重装",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_icon_parsing() {
        assert_eq!(
            exe_from_display_icon(r"C:\A\b.exe,0"),
            Some(PathBuf::from(r"C:\A\b.exe"))
        );
        assert_eq!(
            exe_from_display_icon(r"C:\A\b.exe,-101"),
            Some(PathBuf::from(r"C:\A\b.exe"))
        );
        assert_eq!(
            exe_from_display_icon(r"C:\A\b.exe"),
            Some(PathBuf::from(r"C:\A\b.exe"))
        );
        // 不是 exe 就别硬当路径
        assert_eq!(exe_from_display_icon(r"C:\A\icon.ico"), None);
    }

    #[test]
    fn command_parsing() {
        assert_eq!(
            exe_from_command(r#""C:\Program Files\X\app.exe" /uninstall"#),
            Some(PathBuf::from(r"C:\Program Files\X\app.exe"))
        );
        assert_eq!(
            exe_from_command(r"MsiExec.exe /X{1234}"),
            Some(PathBuf::from("MsiExec.exe"))
        );
    }

    #[test]
    fn uninstaller_detection() {
        assert!(is_uninstaller(Path::new("unins000.exe")));
        assert!(is_uninstaller(Path::new("Uninstall.exe")));
        assert!(is_uninstaller(Path::new("msiexec.exe")));
        assert!(!is_uninstaller(Path::new("app.exe")));
    }

    #[test]
    fn guid_detection() {
        assert!(looks_like_guid("{90160000-008C-0000-1000-0000000FF1CE}"));
        assert!(!looks_like_guid("7-Zip"));
    }

    #[test]
    fn source_detection_tiers() {
        let s = detect_source(
            "7-Zip",
            Some(r"C:\Users\me\scoop\apps\7zip\current"),
            None,
            None,
            None,
            false,
            None,
            Some("24.08"),
        );
        assert_eq!(s.channel, "scoop");
        assert_eq!(s.tier, "A");
        assert_eq!(s.version_pin.as_deref(), Some("24.08"));

        let m = detect_source(
            "Foo",
            Some(r"C:\Program Files\Foo"),
            Some(r"MsiExec.exe /X{ABC}"),
            None,
            None,
            true,
            Some("{ABC}"),
            None,
        );
        assert_eq!(m.channel, "msi");
        assert_eq!(m.tier, "D");
        assert!(m.uninstall_ref.is_some());

        let u = detect_source(
            "Bar",
            None,
            Some("uninstall.exe"),
            None,
            Some("https://bar.example.com"),
            false,
            None,
            None,
        );
        assert_eq!(u.channel, "url");
        assert_eq!(u.tier, "B");

        let e = detect_source("Baz", None, None, None, None, false, None, None);
        assert_eq!(e.tier, "E");
    }
}
