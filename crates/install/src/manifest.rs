//! 人读清单（manifest）：可以带走的、能进 git 的还原依据。
//!
//! 为什么不能只靠数据库：换机时数据库可能丢/版本不兼容/你想只带一份清单。
//! 清单是**只读快照 + 可手改**的中间格式，`import` 能把来源补回库里。
//!
//! 格式用 JSON（schema = `toolkit.manifest/v1`）：结构简单、任何语言都能读、
//! 手改不会像 YAML 那样被缩进坑到。docs/02 里画的 YAML 版结构保持一致，仅编码不同。

use std::path::Path;

use serde::{Deserialize, Serialize};
use toolkit_store::Store;

pub const SCHEMA: &str = "toolkit.manifest/v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: String,
    /// epoch 毫秒
    pub exported: i64,
    pub host: HostInfo,
    pub tools: Vec<ManifestTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostInfo {
    pub name: String,
    pub os: String,
    pub db_uuid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestTool {
    pub uid: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 最高等级（便于人快速扫一眼哪些能自动装）
    pub tier: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ManifestSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestSource {
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_pin: Option<String>,
    pub tier: String,
    pub confidence: f64,
    #[serde(default)]
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninstall_ref: Option<String>,
}

fn tier_of(sources: &[ManifestSource]) -> String {
    sources
        .iter()
        .map(|s| s.tier.clone())
        .min()
        .unwrap_or_else(|| "E".to_string())
}

/// 从库里导出清单（只包含已确认工具）
pub fn export(store: &Store) -> toolkit_store::Result<Manifest> {
    let tools = store.list_confirmed(100_000)?;
    let db_uuid = store.get_meta("db_uuid")?;
    let mut out = Vec::new();
    for t in tools {
        let id = match t.id {
            Some(id) => id,
            None => continue,
        };
        let rows = store.list_sources(id)?;
        let sources: Vec<ManifestSource> = rows
            .into_iter()
            .map(|s| ManifestSource {
                channel: s.channel,
                reference: s.reference,
                version_pin: s.version_pin,
                tier: s.tier,
                confidence: s.confidence,
                verified: s.verified,
                uninstall_ref: s.uninstall_ref,
            })
            .collect();
        out.push(ManifestTool {
            uid: t.uid,
            name: t.name,
            version: t.version,
            kind: t.kind.as_str().to_string(),
            path: t.path,
            tier: tier_of(&sources),
            sources,
        });
    }
    Ok(Manifest {
        schema: SCHEMA.to_string(),
        exported: toolkit_platform::now_ms(),
        host: HostInfo {
            name: std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "unknown".to_string()),
            os: crate::OS_NAME.to_string(),
            db_uuid,
        },
        tools: out,
    })
}

pub fn write(path: &Path, m: &Manifest) -> toolkit_store::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(m)?;
    std::fs::write(path, json)?;
    Ok(())
}

pub fn read(path: &Path) -> toolkit_store::Result<Manifest> {
    let text = std::fs::read_to_string(path)?;
    let m: Manifest = serde_json::from_str(&text)
        .map_err(|e| toolkit_store::Error::Msg(format!("清单解析失败: {e}")))?;
    if !m.schema.starts_with("toolkit.manifest/") {
        return Err(toolkit_store::Error::Msg(format!(
            "不认识的清单 schema: {}",
            m.schema
        )));
    }
    Ok(m)
}

#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub matched: usize,
    pub sources_added: usize,
    pub unmatched: Vec<String>,
}

/// 把清单里的来源补进库。
///
/// 匹配策略：先按 `uid`（路径派生，稳定），失败再按名字精确匹配。
/// **只补来源，不新建工具、不改确认状态** —— 避免清单把库里塞成你不认识的样子。
pub fn import_sources(store: &Store, m: &Manifest) -> toolkit_store::Result<ImportReport> {
    let existing = store.list_confirmed(100_000)?;
    let mut by_uid = std::collections::HashMap::new();
    let mut by_name = std::collections::HashMap::new();
    for t in &existing {
        if let Some(id) = t.id {
            by_uid.insert(t.uid.clone(), id);
            by_name.insert(t.name.to_ascii_lowercase(), id);
        }
    }

    let mut rep = ImportReport::default();
    for mt in &m.tools {
        let id = by_uid
            .get(&mt.uid)
            .copied()
            .or_else(|| by_name.get(&mt.name.to_ascii_lowercase()).copied());
        let Some(tool_id) = id else {
            rep.unmatched.push(mt.name.clone());
            continue;
        };
        rep.matched += 1;
        for s in &mt.sources {
            store.add_source(toolkit_store::SourceRow {
                tool_id,
                channel: s.channel.clone(),
                reference: s.reference.clone(),
                version_pin: s.version_pin.clone(),
                arch: None,
                silent_args: None,
                uninstall_ref: s.uninstall_ref.clone(),
                tier: s.tier.clone(),
                confidence: s.confidence,
                verified: s.verified,
                note: Some("来自清单导入".to_string()),
            })?;
            rep.sources_added += 1;
        }
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolkit_core::model::Tool;
    use toolkit_platform::portable::{DataDir, Mode};
    use toolkit_store::SourceRow;

    fn open_store(dir: &std::path::Path) -> Store {
        let data = DataDir {
            root: dir.to_path_buf(),
            mode: Mode::Overridden,
            reason: "test".into(),
        };
        Store::open(&data).expect("开库")
    }

    fn seed(store: &Store, name: &str, path: &str) -> i64 {
        let mut t = Tool::from_path(std::path::Path::new(path), 1_800_000_000_000).unwrap();
        t.name = name.to_string();
        t.version = Some("2.0".into());
        store.upsert_one(t.clone()).unwrap();
        store
            .get_by_path_key(&t.path_key)
            .unwrap()
            .unwrap()
            .id
            .unwrap()
    }

    #[test]
    fn export_import_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let old = open_store(&tmp.path().join("old"));
        let id = seed(&old, "7-Zip", "C:\\Old\\7z.exe");
        old.add_source(SourceRow {
            tool_id: id,
            channel: "winget".into(),
            reference: Some("7zip.7zip".into()),
            version_pin: Some("24.08".into()),
            arch: None,
            silent_args: None,
            uninstall_ref: Some("uninst.exe".into()),
            tier: "A".into(),
            confidence: 0.9,
            verified: true,
            note: None,
        })
        .unwrap();

        let m = export(&old).unwrap();
        assert_eq!(m.schema, SCHEMA);
        assert_eq!(m.tools.len(), 1);
        assert_eq!(m.tools[0].tier, "A");
        assert_eq!(
            m.tools[0].sources[0].reference.as_deref(),
            Some("7zip.7zip")
        );

        let path = tmp.path().join("tools.json");
        write(&path, &m).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.tools[0].name, "7-Zip");

        // 新机器：有同名工具但没有来源 → 导入后补上
        let new = open_store(&tmp.path().join("new"));
        seed(&new, "7-Zip", "C:\\New\\7z.exe");
        assert!(new.list_sources(1).unwrap().is_empty());
        let rep = import_sources(&new, &back).unwrap();
        assert_eq!(rep.matched, 1);
        assert_eq!(rep.sources_added, 1);
        let srcs = new.list_sources(1).unwrap();
        assert_eq!(srcs[0].channel, "winget");
        assert_eq!(srcs[0].tier, "A");
    }

    #[test]
    fn unmatched_tools_are_reported_not_silently_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let old = open_store(&tmp.path().join("old"));
        let id = seed(&old, "OnlyOnOld", "C:\\Old\\x.exe");
        old.add_source(SourceRow {
            tool_id: id,
            channel: "scoop".into(),
            reference: Some("x".into()),
            version_pin: None,
            arch: None,
            silent_args: None,
            uninstall_ref: None,
            tier: "A".into(),
            confidence: 0.9,
            verified: false,
            note: None,
        })
        .unwrap();
        let m = export(&old).unwrap();

        let new = open_store(&tmp.path().join("new"));
        let rep = import_sources(&new, &m).unwrap();
        assert_eq!(rep.matched, 0);
        assert_eq!(rep.unmatched, vec!["OnlyOnOld".to_string()]);
    }

    #[test]
    fn bad_schema_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("bad.json");
        std::fs::write(&p, r#"{"schema":"something/else","exported":0,"host":{"name":"x","os":"windows"},"tools":[]}"#).unwrap();
        let err = read(&p).unwrap_err();
        assert!(format!("{err}").contains("schema"));
    }
}
