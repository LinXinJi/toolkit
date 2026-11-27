//! 计划生成：读库 → 判断本机现状 → 产出差异计划。

use toolkit_store::Store;

use crate::plan::{exists, pick_source, Action, PlanFilter, PlanItem, RestorePlan};

/// 生成还原计划。**只读**，不写库、不执行。
pub fn build_plan(store: &Store, filter: &PlanFilter) -> toolkit_store::Result<RestorePlan> {
    let tools = store.list_confirmed(100_000)?;
    let mut items = Vec::new();

    for tool in tools {
        if !filter.matches(&tool) {
            continue;
        }
        let tool_id = match tool.id {
            Some(id) => id,
            None => continue,
        };
        let path_exists = exists(tool.path.as_deref());
        // UWP/商店应用与 shell 项没有可判定的本地路径，不参与还原（否则计划里全是"缺"）
        let is_shell = tool
            .path
            .as_deref()
            .map(|p| p.to_ascii_lowercase().starts_with("shell:"))
            .unwrap_or(false)
            || tool.kind == toolkit_core::model::ToolKind::Msix;
        let sources = store.list_sources(tool_id)?;
        let best = pick_source(&sources);

        let (action, channel, reference, tier, confidence, resolved, reason) = if is_shell {
            (
                Action::Skip,
                None,
                None,
                "E".to_string(),
                0.0,
                None,
                "UWP/商店应用，没有可复现的安装路径，不参与还原".to_string(),
            )
        } else if path_exists && !filter.include_present {
                (
                    Action::Skip,
                    best.as_ref().map(|s| s.channel.clone()),
                    best.as_ref().and_then(|s| s.reference.clone()),
                    best.as_ref().map(|s| s.tier.clone()).unwrap_or_default(),
                    best.as_ref().map(|s| s.confidence).unwrap_or(0.0),
                    None,
                    "记录路径在本机存在，视为已安装".to_string(),
                )
            } else if filter.manual_only {
                (
                    Action::Manual,
                    best.as_ref().map(|s| s.channel.clone()),
                    best.as_ref().and_then(|s| s.reference.clone()),
                    best.as_ref().map(|s| s.tier.clone()).unwrap_or("E".into()),
                    best.as_ref().map(|s| s.confidence).unwrap_or(0.0),
                    None,
                    "按 --manual-only 要求只出人工清单".to_string(),
                )
            } else {
                match best {
                    Some(s) if filter.tier_allowed(&s.tier) => {
                        let resolved = s.version_pin.clone().or_else(|| tool.version.clone());
                        (
                            Action::Install,
                            Some(s.channel.clone()),
                            s.reference.clone(),
                            s.tier.clone(),
                            s.confidence,
                            resolved,
                            format!(
                                "路径不存在；来源 {}/{}（置信度 {:.2}）",
                                s.channel, s.tier, s.confidence
                            ),
                        )
                    }
                    Some(s) => (
                        Action::Manual,
                        Some(s.channel.clone()),
                        s.reference.clone(),
                        s.tier.clone(),
                        s.confidence,
                        None,
                        format!("来源等级 {} 超出 --tier-max 限制", s.tier),
                    ),
                    None => (
                        Action::Manual,
                        None,
                        None,
                        "E".to_string(),
                        0.0,
                        None,
                        "没有任何安装来源记录，只能人工装".to_string(),
                    ),
                }
            };

        // 离线模式：只认本地包仓，绝不联网
        let mut local_file = None;
        let (mut action, mut channel, mut reference, mut reason) =
            (action, channel, reference, reason);
        if filter.prefer_local && action != Action::Skip {
            match crate::artifact::find_for_tool(store, &store.data_root()?, tool_id)? {
                Some(a) => {
                    local_file = Some(a.path.display().to_string());
                    action = Action::Install;
                    channel = Some("artifact".to_string());
                    reference = Some(a.row.filename.clone());
                    reason = format!("离线包已缓存（{} 字节）", a.row.bytes.unwrap_or(0));
                }
                None => {
                    action = Action::Manual;
                    reason = "离线模式：没有缓存的安装包（先在有网机器上 `pkg fetch`）".to_string();
                }
            }
        }

        items.push(PlanItem {
            tool_id,
            name: tool.name.clone(),
            recorded_version: tool.version.clone(),
            path: tool.path.clone(),
            path_exists,
            channel,
            reference,
            tier,
            confidence,
            action,
            reason,
            resolved_version: resolved,
            local_file,
        });
    }

    Ok(RestorePlan { items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolkit_core::model::Tool;
    use toolkit_platform::portable::{DataDir, Mode};
    use toolkit_store::{SourceRow, Store};

    fn open_store(dir: &std::path::Path) -> Store {
        let data = DataDir {
            root: dir.to_path_buf(),
            mode: Mode::Overridden,
            reason: "test".into(),
        };
        Store::open(&data).expect("开库")
    }

    fn add_tool(store: &Store, name: &str, path: &str) -> Tool {
        let mut t = Tool::from_path(std::path::Path::new(path), 1_800_000_000_000).unwrap();
        t.name = name.to_string();
        t.version = Some("1.0".into());
        store.upsert_one(t.clone()).unwrap();
        store.get_by_path_key(&t.path_key).unwrap().unwrap()
    }

    fn add_source(store: &Store, tool_id: i64, channel: &str, r: &str, tier: &str) {
        store
            .add_source(SourceRow {
                tool_id,
                channel: channel.to_string(),
                reference: Some(r.to_string()),
                version_pin: Some("1.0".into()),
                arch: None,
                silent_args: None,
                uninstall_ref: None,
                tier: tier.to_string(),
                confidence: 0.9,
                verified: false,
                note: None,
            })
            .unwrap();
    }

    #[test]
    fn present_tool_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        // 用真实存在的文件当工具路径
        let exe = tmp.path().join("app.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let t = add_tool(&store, "app", &exe.display().to_string());
        add_source(&store, t.id.unwrap(), "winget", "a.b", "A");

        let plan = build_plan(&store, &PlanFilter::default()).unwrap();
        assert_eq!(plan.count(Action::Skip), 1);
        assert_eq!(plan.count(Action::Install), 0);
    }

    #[test]
    fn missing_with_tier_a_is_installable() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let t = add_tool(&store, "ghost", "C:\\Not\\Here\\ghost.exe");
        add_source(&store, t.id.unwrap(), "winget", "ghost.app", "A");

        let plan = build_plan(&store, &PlanFilter::default()).unwrap();
        assert_eq!(plan.count(Action::Install), 1);
        let item = plan.installable().next().unwrap();
        assert_eq!(item.channel.as_deref(), Some("winget"));
        assert_eq!(item.reference.as_deref(), Some("ghost.app"));
        assert_eq!(item.resolved_version.as_deref(), Some("1.0"));
    }

    #[test]
    fn missing_without_source_goes_manual() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        add_tool(&store, "selfmade", "C:\\Not\\Here\\selfmade.exe");

        let plan = build_plan(&store, &PlanFilter::default()).unwrap();
        assert_eq!(plan.count(Action::Manual), 1);
        assert!(plan.installable().next().is_none());
    }

    #[test]
    fn tier_e_source_is_manual() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let t = add_tool(&store, "a", "C:\\Not\\Here\\a.exe");
        add_source(&store, t.id.unwrap(), "registry", "uninst.exe", "E");
        let plan = build_plan(&store, &PlanFilter::default()).unwrap();
        assert_eq!(plan.count(Action::Manual), 1);
    }

    #[test]
    fn tier_max_filter_works() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let a = add_tool(&store, "a", "C:\\Not\\Here\\a.exe");
        add_source(&store, a.id.unwrap(), "winget", "pkg.a", "A");
        let b = add_tool(&store, "b", "C:\\Not\\Here\\b.exe");
        add_source(&store, b.id.unwrap(), "msi", "{GUID}", "D");

        let plan = build_plan(
            &store,
            &PlanFilter {
                tier_max: Some('A'),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plan.count(Action::Install), 1, "只有 A 级可装");
        assert_eq!(plan.count(Action::Manual), 1, "D 级被降级为人工");
    }

    #[test]
    fn offline_mode_uses_cached_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let t = add_tool(&store, "offline-tool", "C:\\Not\\Here\\off.exe");
        add_source(&store, t.id.unwrap(), "winget", "pkg.off", "A");

        // 先模拟"有网时缓存了安装包"
        let pkg = tmp.path().join("setup.msi");
        std::fs::write(&pkg, b"fake msi").unwrap();
        let data_root = store.data_root().unwrap();
        crate::artifact::store_file(&store, &data_root, &pkg, t.id, None, "manual").unwrap();

        let plan = build_plan(
            &store,
            &PlanFilter {
                prefer_local: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plan.count(Action::Install), 1);
        let item = plan.installable().next().unwrap();
        assert_eq!(item.channel.as_deref(), Some("artifact"));
        assert!(item.local_file.as_deref().unwrap().ends_with(".msi"));
    }

    #[test]
    fn offline_mode_without_artifact_goes_manual() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let t = add_tool(&store, "no-pkg", "C:\\Not\\Here\\nopkg.exe");
        add_source(&store, t.id.unwrap(), "winget", "pkg.none", "A");

        let plan = build_plan(
            &store,
            &PlanFilter {
                prefer_local: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plan.count(Action::Install), 0, "没有离线包就不能声称能装");
        assert_eq!(plan.count(Action::Manual), 1);
        let item = plan.manual().next().unwrap();
        assert!(item.reason.contains("离线"), "理由要说清是离线模式: {}", item.reason);
    }

    #[test]
    fn only_filter_matches_name() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let a = add_tool(&store, "7-Zip", "C:\\Not\\Here\\7z.exe");
        add_source(&store, a.id.unwrap(), "winget", "7zip.7zip", "A");
        add_tool(&store, "Git", "C:\\Not\\Here\\git.exe");

        let plan = build_plan(
            &store,
            &PlanFilter {
                only: Some("7-zip".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].name, "7-Zip");
    }
}
