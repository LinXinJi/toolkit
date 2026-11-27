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
    pub favorites: i64,
    pub missing: i64,
    pub launches: i64,
    pub by_kind: BTreeMap<String, i64>,
}
