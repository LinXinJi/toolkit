//! 诊断包导出：出问题时一键生成可粘贴的环境报告。
//!
//! 脱敏原则：**任何 key/token/secret 相关的设置值一律替换成 `***`**，
//! 用户目录路径换 `%USERPROFILE%`，不包含任何工具清单内容。

use std::path::PathBuf;

use anyhow::{Context, Result};
use toolkit_platform::portable::DataDir;
use toolkit_store::Store;

fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["key", "token", "secret", "password", "passwd", "auth"]
        .iter()
        .any(|w| k.contains(w))
}

fn redact_path(s: &str) -> String {
    match std::env::var("USERPROFILE") {
        Ok(home) if home.len() > 3 => s.replace(&home, "%USERPROFILE%"),
        _ => s.to_string(),
    }
}

pub fn bundle(store: &Store, data: &DataDir, out: Option<PathBuf>) -> Result<PathBuf> {
    let info = store.info()?;
    let stats = store.stats()?;
    let settings: Vec<serde_json::Value> = store
        .list_settings()?
        .into_iter()
        .map(|(k, v)| {
            let shown = if is_secret_key(&k) && !v.is_empty() {
                "***"
            } else {
                v.as_str()
            };
            serde_json::json!({ "key": k, "value": shown })
        })
        .collect();

    let integrity = store.quick_check().unwrap_or_else(|e| format!("检查失败: {e}"));

    let payload = serde_json::json!({
        "schema": "toolkit.diagnostics/v1",
        "generated_at": toolkit_platform::fmt_ms(toolkit_platform::now_ms()),
        "app": {
            "version": env!("CARGO_PKG_VERSION"),
            "exe": redact_path(&std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()),
        },
        "host": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        },
        "data": {
            "dir": redact_path(&data.root.display().to_string()),
            "mode": data.mode.as_str(),
            "reason": data.reason,
            "db_path": redact_path(&info.db_path),
            "db_bytes": info.bytes,
            "page_size": info.page_size,
            "journal": info.journal,
            "media": info.media,
            "volume_id": info.volume_id,
            "db_uuid": info.db_uuid,
            "schema_version": info.schema_version,
            "writable": info.writable,
        },
        "counts": {
            "confirmed": stats.total,
            "pending": stats.pending,
            "launches": stats.launches,
            "docs": store.count_docs().unwrap_or(-1),
            "artifacts": store.list_artifacts(100000).map(|v| v.len() as i64).unwrap_or(-1),
        },
        "integrity": integrity,
        "warnings": info.warnings,
        "settings": settings,
    });

    let path = out.unwrap_or_else(|| {
        data.logs_dir().join(format!(
            "diagnostics-{}.json",
            toolkit_platform::now_ms()
        ))
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("创建诊断包目录失败")?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&payload)?)?;
    Ok(path)
}
