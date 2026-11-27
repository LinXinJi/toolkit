//! 领域模型与纯函数工具。
//!
//! 硬约束：本 crate 不得依赖 tauri / rusqlite —— 保证 core 可被 GUI、CLI、
//! 测试、未来的后台服务无差别复用。

pub mod model;
pub mod query;
pub mod text;

pub use model::{
    ConfigFile, ConfigKind, ConfigSnapshot, LaunchSpec, ReviewState, ShellKind, SnapshotReason,
    Stats, Tool, ToolKind, ToolStatus, ToolSummary,
};
pub use query::SearchQuery;

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("路径无效: {0}")]
    InvalidPath(String),
    #[error("不支持的启动类型: {0}")]
    UnsupportedKind(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// 路径 → 唯一键。统一小写、统一分隔符、去尾部分隔符。
/// Windows 路径大小写不敏感，这是去重的第一道闸门。
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.trim_end_matches('\\');
    s.to_lowercase()
}

/// 稳定 uid：同一路径 → 同一 uid（便于导出/导入时对账）。
pub fn uid_from_path(key: &str) -> String {
    short_hash(key, 16)
}

/// blake3 短哈希（hex，截断到 n 位）。
pub fn short_hash(s: &str, n: usize) -> String {
    let h = blake3::hash(s.as_bytes());
    h.to_hex()[..n.min(64)].to_string()
}

/// 路径看起来像"含机密"的配置（docs/04 §5.2）。
///
/// 保守策略：宁可比实际多标几个，也不要让 `.env` / `id_rsa` 静默进导出包。
pub fn looks_secret_path(p: &Path) -> bool {
    // 1) 高风险的扩展名
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "pem" | "key" | "pfx" | "p12" | "kdbx" | "jks" | "keystore" | "ppk"
    ) {
        return true;
    }

    // 2) 文件名按非字母数字切段，命中敏感词才算（避免 "keyboard.json" 误伤）
    let name = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.starts_with(".env") || name == "netrc" || name == "id_rsa" || name == "id_ed25519" {
        return true;
    }
    const WORDS: &[&str] = &[
        "key",
        "token",
        "secret",
        "credential",
        "credentials",
        "password",
        "passwd",
        "auth",
        "apikey",
        "private",
        "session",
        "license",
    ];
    for seg in name.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !seg.is_empty() && WORDS.contains(&seg) {
            return true;
        }
    }

    // 3) 家目录里的敏感配置目录
    for part in p.components() {
        let s = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        if matches!(s.as_str(), ".ssh" | ".aws" | ".gnupg" | ".kube" | "gcloud") {
            return true;
        }
    }
    false
}

/// 使用度评分：频率 + 新近度衰减。列表默认排序用它。
/// - `launch_count` 权重用 log2 压制"万年老工具"
/// - 30 天不碰衰减一半
pub fn use_score(launch_count: i64, last_launched_ms: Option<i64>, now_ms: i64) -> f64 {
    let freq = (1.0 + launch_count as f64).log2();
    let recency = match last_launched_ms {
        Some(t) => {
            let days = ((now_ms - t).max(0) as f64) / 86_400_000.0;
            0.5f64.powf(days / 30.0)
        }
        None => 0.0,
    };
    (freq * 0.6 + recency * 0.4).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn path_key_normalizes() {
        assert_eq!(
            path_key(&PathBuf::from("C:/Tools/7z/7z.exe")),
            r"c:\tools\7z\7z.exe"
        );
        assert_eq!(path_key(&PathBuf::from(r"D:\X\")), r"d:\x");
    }

    #[test]
    fn uid_is_stable() {
        let a = uid_from_path(&path_key(Path::new("C:/A/b.exe")));
        let b = uid_from_path(&path_key(Path::new("c:/a/B.EXE")));
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn secret_path_detection() {
        assert!(looks_secret_path(Path::new("C:/u/.ssh/id_rsa")));
        assert!(looks_secret_path(Path::new("C:/app/.env.local")));
        assert!(looks_secret_path(Path::new("C:/app/config/api_key.json")));
        assert!(looks_secret_path(Path::new("C:/app/token.yaml")));
        assert!(looks_secret_path(Path::new("C:/app/server.pem")));
        // 不该误伤
        assert!(!looks_secret_path(Path::new("C:/app/keyboard.json")));
        assert!(!looks_secret_path(Path::new("C:/app/settings.json")));
        assert!(!looks_secret_path(Path::new("C:/app/monkey.ini")));
    }

    #[test]
    fn score_prefers_recent_and_frequent() {
        let now = 1_800_000_000_000;
        let hot = use_score(100, Some(now - 3_600_000), now);
        let cold = use_score(0, None, now);
        let stale = use_score(5, Some(now - 86_400_000 * 180), now);
        assert!(hot > cold);
        assert!(hot > stale);
        assert!(cold < stale.max(cold));
    }
}
