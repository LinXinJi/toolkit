//! 开始菜单 App 发现（含 UWP/打包应用）。
//!
//! 数据源用 PowerShell 的 `Get-StartApps`：一次调用就能拿到 321 项，
//! 比翻 `shell:AppsFolder` 的 COM 枚举简单得多，也不需要 unsafe。
//!
//! 实测三类（本机 321 项为例）：
//! * `AppID` 含 `!` → UWP/MSIX，66 项，用 `explorer shell:AppsFolder\<AUMID>` 启动
//! * `AppID` 是已存在的 exe 路径 → 经典桌面程序，63 项，按普通工具处理
//! * 其它（如 `com.aionui.app`）→ 打包应用，仍用 `shell:AppsFolder\` 启动

use std::path::{Path, PathBuf};

use serde::Deserialize;
use toolkit_core::model::{ReviewState, Tool, ToolKind, ToolStatus};
use toolkit_store::{Result, SourceRow, Store};

#[derive(Debug, Clone, Default)]
pub struct AppxStats {
    pub items: u64,
    pub uwp: u64,
    pub desktop: u64,
    pub packaged: u64,
    pub skipped: u64,
    pub tools: u64,
    /// PowerShell 调用失败时为 false（不当作致命错误）
    pub available: bool,
    pub elapsed_ms: u128,
}

impl AppxStats {
    pub fn note(&self) -> String {
        format!(
            "items={} uwp={} desktop={} packaged={} skipped={} tools={} {}ms",
            self.items,
            self.uwp,
            self.desktop,
            self.packaged,
            self.skipped,
            self.tools,
            self.elapsed_ms
        )
    }
}

#[derive(Debug, Deserialize)]
pub struct StartApp {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "AppID")]
    app_id: String,
}

/// 调用 PowerShell 拉取开始菜单 App 列表。
pub fn list_start_apps() -> Option<Vec<StartApp>> {
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
                  Get-StartApps | Select-Object Name,AppID | ConvertTo-Json -Compress";
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .ok()?;
    if !out.status.success() {
        tracing::debug!("Get-StartApps 调用失败: {:?}", out.status.code());
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // 只有 1 项时 ConvertTo-Json 返回对象而不是数组
    if text.starts_with('[') {
        serde_json::from_str(text).ok()
    } else {
        let one: StartApp = serde_json::from_str(text).ok()?;
        Some(vec![one])
    }
}

/// 把 AppID 分类
enum Kind {
    Uwp,
    Desktop(PathBuf),
    Packaged,
}

fn classify(app_id: &str) -> Kind {
    if app_id.contains('!') {
        return Kind::Uwp;
    }
    let p = Path::new(app_id);
    if p.is_file() {
        return Kind::Desktop(p.to_path_buf());
    }
    Kind::Packaged
}

/// 从路径里认出包管理器（顺手给还原提供 A 级来源）
fn package_manager_of(path: &Path) -> Option<(&'static str, String)> {
    let s = path.to_string_lossy().to_ascii_lowercase();
    if let Some(idx) = s.find(r"\scoop\apps\") {
        let after = &s[idx + r"\scoop\apps\".len()..];
        let pkg = after.split('\\').next().unwrap_or("").to_string();
        if !pkg.is_empty() {
            return Some(("scoop", pkg));
        }
    }
    if s.contains(r"\chocolatey\") || s.contains(r"\programdata\chocolatey") {
        let stem = path
            .file_stem()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        return Some(("choco", stem));
    }
    None
}

pub fn scan_start_apps(
    store: &Store,
    dry_run: bool,
    mut on_progress: impl FnMut(&AppxStats),
) -> Result<AppxStats> {
    let started = std::time::Instant::now();
    let mut st = AppxStats::default();
    let apps = match list_start_apps() {
        Some(a) => {
            st.available = true;
            a
        }
        None => {
            st.elapsed_ms = started.elapsed().as_millis();
            on_progress(&st);
            return Ok(st);
        }
    };

    let now = toolkit_platform::now_ms();
    let mut tools: Vec<Tool> = Vec::new();
    let mut sources: Vec<(String, SourceRow)> = Vec::new();

    for app in apps {
        st.items += 1;
        if app.name.trim().is_empty() || app.app_id.trim().is_empty() {
            st.skipped += 1;
            continue;
        }
        let (mut tool, channel_note) = match classify(&app.app_id) {
            Kind::Desktop(path) => {
                // 只收 exe：chm/pdf 之类点了也起不到"启动工具"的作用
                if !path
                    .extension()
                    .map(|e| e.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
                {
                    st.skipped += 1;
                    continue;
                }
                st.desktop += 1;
                let mut t = match Tool::from_path(&path, now) {
                    Ok(t) => t,
                    Err(_) => {
                        st.skipped += 1;
                        continue;
                    }
                };
                if let Ok(p) = toolkit_probe::probe(&path) {
                    t.arch = p.arch;
                    t.subsystem = p.subsystem.clone();
                    t.head_hash = p.head_hash;
                    if p.subsystem.as_deref() == Some("console") {
                        t.kind = ToolKind::Cli;
                    }
                    if let Some(v) = p.version {
                        t.version = Some(v);
                        t.version_src = Some("pe".to_string());
                    }
                    if t.desc_short.is_none() {
                        t.desc_short = p.file_desc;
                        t.desc_src = Some("pe".to_string());
                    }
                    if t.vendor.is_none() {
                        t.vendor = p.company;
                    }
                }
                // scoop/choco 装的程序 → A 级来源（还原时能自动装回）
                let note = package_manager_of(&path).unwrap_or(("start_apps", String::new()));
                (t, Some(note))
            }
            Kind::Uwp | Kind::Packaged => {
                if app.app_id.contains('!') {
                    st.uwp += 1;
                } else {
                    st.packaged += 1;
                }
                let shell_path = format!("shell:AppsFolder\\{}", app.app_id);
                let mut t = Tool::from_path(Path::new("C:\\startapp.exe"), now)
                    .unwrap_or_else(|_| unreachable!("兜底路径必然可构造"));
                t.uid = toolkit_core::uid_from_path(&shell_path);
                t.path = Some(shell_path.clone());
                t.path_key = toolkit_core::path_key(Path::new(&shell_path));
                t.kind = ToolKind::Msix;
                t.launch_spec.exe = "explorer.exe".to_string();
                t.launch_spec.args = vec![shell_path];
                t.launch_spec.cwd = None;
                t.launch_spec.shell = toolkit_core::model::ShellKind::None;
                (t, None)
            }
        };

        tool.name = app.name.clone();
        tool.status = ToolStatus::Ok;
        tool.review_state = ReviewState::Pending;
        tool.source = Some("start_apps".to_string());
        tool.reviewed_at = None;
        st.tools += 1;

        let key = tool.path_key.clone();
        tools.push(tool);
        if let Some((channel, pkg)) = channel_note {
            let tier = if channel == "start_apps" { "E" } else { "A" };
            sources.push((
                key,
                SourceRow {
                    tool_id: 0,
                    channel: channel.to_string(),
                    reference: if pkg.is_empty() { None } else { Some(pkg) },
                    version_pin: None,
                    arch: None,
                    silent_args: None,
                    uninstall_ref: None,
                    tier: tier.to_string(),
                    confidence: if tier == "A" { 0.85 } else { 0.2 },
                    verified: false,
                    note: Some("来自开始菜单 App 列表".to_string()),
                },
            ));
        }

        if tools.len() >= 200 {
            flush(store, dry_run, &mut tools, &mut sources)?;
        }
    }
    flush(store, dry_run, &mut tools, &mut sources)?;

    st.elapsed_ms = started.elapsed().as_millis();
    on_progress(&st);
    Ok(st)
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
    fn classify_three_kinds() {
        assert!(matches!(
            classify("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            Kind::Uwp
        ));
        assert!(matches!(classify("com.aionui.app"), Kind::Packaged));
        // 用一个当前进程的 exe 当"已存在路径"
        let me = std::env::current_exe().unwrap();
        match classify(&me.display().to_string()) {
            Kind::Desktop(p) => assert!(p.is_file()),
            _ => panic!("可执行文件路径应判为 Desktop"),
        }
    }

    #[test]
    fn detects_scoop_and_choco() {
        let s = package_manager_of(Path::new(r"C:\Users\me\scoop\apps\7zip\current\7zFM.exe"));
        assert_eq!(s, Some(("scoop", "7zip".to_string())));

        let c = package_manager_of(Path::new(r"C:\ProgramData\chocolatey\bin\git.exe"));
        assert_eq!(c.map(|(a, _)| a), Some("choco"));

        assert!(package_manager_of(Path::new(r"C:\Program Files\Foo\foo.exe")).is_none());
    }

    #[test]
    fn json_parsing_handles_array_and_single_object() {
        let arr = r#"[{"Name":"A","AppID":"a.b"},{"Name":"B","AppID":"c!App"}]"#;
        let v: Vec<StartApp> = serde_json::from_str(arr).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].app_id, "c!App");

        let one = r#"{"Name":"Solo","AppID":"x.y"}"#;
        let s: StartApp = serde_json::from_str(one).unwrap();
        assert_eq!(s.name, "Solo");
    }
}
