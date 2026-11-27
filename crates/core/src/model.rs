use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    /// 有 GUI 的 .exe
    Exe,
    /// 命令行工具（CONTROL 型命令名也能是 exe，靠 subsystem 区分）
    Cli,
    Script,
    Shortcut,
    Msix,
    Url,
    Plugin,
}

impl ToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolKind::Exe => "exe",
            ToolKind::Cli => "cli",
            ToolKind::Script => "script",
            ToolKind::Shortcut => "shortcut",
            ToolKind::Msix => "msix",
            ToolKind::Url => "url",
            ToolKind::Plugin => "plugin",
        }
    }

    pub fn parse(s: &str) -> ToolKind {
        match s.to_ascii_lowercase().as_str() {
            "cli" => ToolKind::Cli,
            "script" => ToolKind::Script,
            "shortcut" | "lnk" => ToolKind::Shortcut,
            "msix" | "appx" => ToolKind::Msix,
            "url" => ToolKind::Url,
            "plugin" => ToolKind::Plugin,
            _ => ToolKind::Exe,
        }
    }

    /// 仅按扩展名粗判（M1 会升级为读 PE 头判定 GUI/CUI）
    pub fn from_path(p: &Path) -> ToolKind {
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "exe" | "com" => ToolKind::Exe,
            "bat" | "cmd" | "ps1" | "sh" | "py" | "js" | "vbs" => ToolKind::Script,
            "lnk" => ToolKind::Shortcut,
            "msix" | "appx" => ToolKind::Msix,
            "url" => ToolKind::Url,
            _ => ToolKind::Plugin,
        }
    }

    pub fn all() -> &'static [ToolKind] {
        &[
            ToolKind::Exe,
            ToolKind::Cli,
            ToolKind::Script,
            ToolKind::Shortcut,
            ToolKind::Msix,
            ToolKind::Url,
            ToolKind::Plugin,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    Ok,
    Missing,
    Moved,
    Locked,
}
impl ToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolStatus::Ok => "ok",
            ToolStatus::Missing => "missing",
            ToolStatus::Moved => "moved",
            ToolStatus::Locked => "locked",
        }
    }

    pub fn parse(s: &str) -> ToolStatus {
        match s {
            "missing" => ToolStatus::Missing,
            "moved" => ToolStatus::Moved,
            "locked" => ToolStatus::Locked,
            _ => ToolStatus::Ok,
        }
    }
}

/// 确认状态：这是"完全可控"的根基（见 docs/04）
///
/// 扫描/AI 只能产出 `Pending`，只有用户点头才变 `Confirmed`。
/// `Rejected` 是墓碑：保留记录以避免下次扫描又把它塞回队列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReviewState {
    Pending,
    #[default]
    Confirmed,
    Rejected,
}

impl ReviewState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewState::Pending => "pending",
            ReviewState::Confirmed => "confirmed",
            ReviewState::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> ReviewState {
        match s {
            "pending" => ReviewState::Pending,
            "rejected" => ReviewState::Rejected,
            _ => ReviewState::Confirmed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellKind {
    #[default]
    None,
    Cmd,
    PowerShell,
}

impl ShellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ShellKind::None => "none",
            ShellKind::Cmd => "cmd",
            ShellKind::PowerShell => "powershell",
        }
    }

    pub fn parse(s: &str) -> ShellKind {
        match s {
            "cmd" => ShellKind::Cmd,
            "powershell" | "pwsh" => ShellKind::PowerShell,
            _ => ShellKind::None,
        }
    }
}

/// 启动描述。存库为 JSON，这样加字段不需要迁移。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LaunchSpec {
    pub exe: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub shell: ShellKind,
    #[serde(default)]
    pub elevate: bool,
}

/// 工具完整记录（与 tools 表一一对应）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub id: Option<i64>,
    pub uid: String,
    pub name: String,
    pub kind: ToolKind,
    pub path: Option<String>,
    pub path_key: String,
    pub root_id: Option<i64>,
    pub rel_path: Option<String>,
    pub launch_spec: LaunchSpec,
    pub version: Option<String>,
    pub version_raw: Option<String>,
    pub version_src: Option<String>,
    pub arch: Option<String>,
    pub subsystem: Option<String>,
    pub vendor: Option<String>,
    pub category_id: Option<i64>,
    pub desc_short: Option<String>,
    pub desc_long: Option<String>,
    pub desc_src: Option<String>,
    pub status: ToolStatus,
    pub size_bytes: Option<i64>,
    pub mtime: Option<i64>,
    pub head_hash: Option<String>,
    pub icon_key: Option<String>,
    pub favorite: bool,
    pub is_portable: bool,
    pub use_score: f64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub last_launched: Option<i64>,
    pub launch_count: i64,
    pub extra: Option<serde_json::Value>,
    /// 确认状态（pending 只能在审核队列里看到）
    pub review_state: ReviewState,
    /// 来源：scan:<root> / manual / import / ai
    pub source: Option<String>,
    pub reviewed_at: Option<i64>,
    pub review_note: Option<String>,
}

impl Tool {
    /// 由路径构造最小可用记录（M0：不读 PE、不探测版本）
    pub fn from_path(p: &Path, now: i64) -> Result<Tool, Error> {
        let name = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::InvalidPath(p.display().to_string()))?;
        let key = crate::path_key(p);
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let kind = ToolKind::from_path(p);
        let shell = match ext.as_str() {
            "bat" | "cmd" => ShellKind::Cmd,
            "ps1" => ShellKind::PowerShell,
            _ => ShellKind::None,
        };
        let meta = std::fs::metadata(p).ok();
        Ok(Tool {
            id: None,
            uid: crate::uid_from_path(&key),
            name,
            kind,
            path: Some(p.display().to_string()),
            path_key: key,
            root_id: None,
            rel_path: None,
            launch_spec: LaunchSpec {
                exe: p.display().to_string(),
                shell,
                cwd: p.parent().map(|d| d.display().to_string()),
                ..Default::default()
            },
            version: None,
            version_raw: None,
            version_src: None,
            arch: None,
            subsystem: None,
            vendor: None,
            category_id: None,
            desc_short: None,
            desc_long: None,
            desc_src: None,
            status: ToolStatus::Ok,
            size_bytes: meta.as_ref().map(|m| m.len() as i64),
            mtime: meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64),
            head_hash: None,
            icon_key: None,
            favorite: false,
            is_portable: false,
            use_score: 0.0,
            first_seen: now,
            last_seen: now,
            last_launched: None,
            launch_count: 0,
            extra: None,
            // 手写/向导添加的工具天生就是用户亲自确认过的
            review_state: ReviewState::Confirmed,
            source: Some("manual".to_string()),
            reviewed_at: Some(now),
            review_note: None,
        })
    }
}

/// 列表/搜索结果用的轻量投影（避免把 desc_long 等大字段搬到 UI）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSummary {
    pub id: i64,
    pub name: String,
    pub kind: ToolKind,
    pub version: Option<String>,
    pub path: Option<String>,
    pub desc_short: Option<String>,
    pub icon_key: Option<String>,
    pub favorite: bool,
    pub use_score: f64,
    pub status: ToolStatus,
    pub last_launched: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub total: i64,
    /// 待确认草稿数（默认不参与 total/列表）
    pub pending: i64,
    pub favorites: i64,
    pub missing: i64,
    pub launches: i64,
    pub by_kind: BTreeMap<String, i64>,
}

// ── 配置文件管理（docs/04 §5）─────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ConfigKind {
    #[default]
    File,
    Dir,
}

impl ConfigKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ConfigKind::File => "file",
            ConfigKind::Dir => "dir",
        }
    }
    pub fn parse(s: &str) -> ConfigKind {
        match s {
            "dir" => ConfigKind::Dir,
            _ => ConfigKind::File,
        }
    }
}

impl ConfigKind {
    /// 按路径判断：目录型配置（如整个 %APPDATA%\Foo）
    pub fn detect(p: &std::path::Path) -> ConfigKind {
        if p.is_dir() {
            ConfigKind::Dir
        } else {
            ConfigKind::File
        }
    }
}

/// 一个工具的一个配置文件/目录登记
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigFile {
    pub id: Option<i64>,
    pub tool_id: i64,
    pub path: String,
    pub path_key: String,
    pub kind: ConfigKind,
    pub label: Option<String>,
    pub fmt: Option<String>,
    pub sensitive: bool,
    pub auto_snapshot: bool,
    pub exists: bool,
    pub size_bytes: Option<i64>,
    pub mtime: Option<i64>,
    pub sha256: Option<String>,
    pub added_at: i64,
    pub last_seen: Option<i64>,
}

impl ConfigFile {
    pub fn new(tool_id: i64, path: &std::path::Path, now: i64) -> ConfigFile {
        let meta = std::fs::metadata(path).ok();
        ConfigFile {
            id: None,
            tool_id,
            path: path.display().to_string(),
            path_key: crate::path_key(path),
            kind: ConfigKind::detect(path),
            label: None,
            fmt: guess_format(path),
            sensitive: crate::looks_secret_path(path),
            auto_snapshot: true,
            exists: meta.is_some(),
            size_bytes: meta.as_ref().map(|m| m.len() as i64),
            mtime: meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64),
            sha256: None,
            added_at: now,
            last_seen: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotReason {
    Manual,
    PreEdit,
    PreRestore,
    Auto,
}

impl SnapshotReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotReason::Manual => "manual",
            SnapshotReason::PreEdit => "pre_edit",
            SnapshotReason::PreRestore => "pre_restore",
            SnapshotReason::Auto => "auto",
        }
    }
    pub fn parse(s: &str) -> SnapshotReason {
        match s {
            "pre_edit" => SnapshotReason::PreEdit,
            "pre_restore" => SnapshotReason::PreRestore,
            "auto" => SnapshotReason::Auto,
            _ => SnapshotReason::Manual,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub id: Option<i64>,
    pub config_id: i64,
    pub tool_id: i64,
    pub taken_at: i64,
    pub reason: SnapshotReason,
    /// 相对 data/ 的路径
    pub rel_path: String,
    pub bytes: Option<i64>,
    pub sha256: Option<String>,
    pub note: Option<String>,
}

/// 按后缀猜配置格式（只用于展示/语法高亮，不影响存储）
pub fn guess_format(p: &std::path::Path) -> Option<String> {
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let fmt = match ext.as_str() {
        "json" | "jsonc" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "ini" | "cfg" | "conf" | "properties" => "ini",
        "xml" | "plist" => "xml",
        "env" => "env",
        "sh" | "ps1" | "bat" | "cmd" => "script",
        "" => return None,
        _ => "text",
    };
    Some(fmt.to_string())
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn format_guess() {
        use std::path::Path;
        assert_eq!(guess_format(Path::new("a/b.json")).as_deref(), Some("json"));
        assert_eq!(guess_format(Path::new("x.yaml")).as_deref(), Some("yaml"));
        assert_eq!(guess_format(Path::new("gitconfig")).as_deref(), None);
    }
}
