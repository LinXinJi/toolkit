//! 执行器：逐项执行计划、可续跑。
//!
//! 为什么必须可续：装 50 个工具时中途断网/断电/关窗口是常态。
//! 每次执行先建一条 `restore_runs`，每项建 `restore_items`（pending），
//! 执行一项更新一项；`resume` 只捞还没 ok 的项继续。

use std::collections::HashMap;

use toolkit_store::{RestoreItemRow, Store};

use crate::adapters::{AdapterOutcome, InstallerAdapter};
use crate::plan::{Action, PlanItem, RestorePlan};

#[derive(Debug, Clone, Default)]
pub struct ExecOptions {
    /// 只出计划不动手（不写 restore_runs）
    pub dry_run: bool,
    /// 遇到失败是否停止后续项
    pub stop_on_error: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RunSummary {
    pub run_id: Option<i64>,
    pub planned: usize,
    pub installed: usize,
    pub failed: usize,
    pub manual: usize,
    pub skipped: usize,
    pub duration_ms: u128,
}

impl RunSummary {
    pub fn line(&self) -> String {
        format!(
            "计划 {} 项 → 成功 {} · 失败 {} · 人工 {} · 跳过 {}（{} ms）",
            self.planned, self.installed, self.failed, self.manual, self.skipped, self.duration_ms
        )
    }
}

fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn adapter_map(adapters: &[Box<dyn InstallerAdapter>]) -> HashMap<&str, &dyn InstallerAdapter> {
    adapters.iter().map(|a| (a.channel(), a.as_ref())).collect()
}

/// 执行计划。`on_item` 会在每一项开始时被调用（用于打印进度）。
pub fn execute<F>(
    store: &Store,
    plan: &RestorePlan,
    adapters: &[Box<dyn InstallerAdapter>],
    opts: &ExecOptions,
    mut on_item: F,
) -> toolkit_store::Result<RunSummary>
where
    F: FnMut(&PlanItem, Option<&AdapterOutcome>),
{
    let started = std::time::Instant::now();
    let mut summary = RunSummary {
        planned: plan.items.len(),
        ..Default::default()
    };

    if opts.dry_run {
        for item in &plan.items {
            match item.action {
                Action::Install => summary.installed += 0, // 干跑不计
                Action::Manual => summary.manual += 1,
                Action::Skip => summary.skipped += 1,
            }
            on_item(item, None);
        }
        summary.duration_ms = started.elapsed().as_millis();
        return Ok(summary);
    }

    let run_id = store.begin_restore_run(
        if plan.count(Action::Install) > 0 {
            "full"
        } else {
            "manual"
        },
        plan.items.len() as i64,
        host_name(),
        crate::OS_NAME.to_string(),
    )?;
    summary.run_id = Some(run_id);

    // 先把整张计划的项都落成 pending，这样中断后能看出"还没做的有哪些"
    for (ord, item) in plan.items.iter().enumerate() {
        store.add_restore_item(RestoreItemRow {
            run_id,
            tool_id: item.tool_id,
            ord: ord as i64,
            action: item.action.as_str().to_string(),
            channel: item.channel.clone(),
            reference: item.reference.clone(),
            resolved_version: item.resolved_version.clone(),
            status: if item.action == Action::Install {
                "pending".to_string()
            } else if item.action == Action::Manual {
                "manual".to_string()
            } else {
                "skipped".to_string()
            },
            exit_code: None,
            log: None,
            started: None,
            finished: None,
        })?;
    }

    let map = adapter_map(adapters);
    let mut stopped = false;

    for item in &plan.items {
        match item.action {
            Action::Skip => {
                summary.skipped += 1;
                on_item(item, None);
                continue;
            }
            Action::Manual => {
                summary.manual += 1;
                on_item(item, None);
                continue;
            }
            Action::Install => {}
        }
        if stopped {
            continue;
        }

        let Some(adapter) = map.get(item.channel.as_deref().unwrap_or("")) else {
            let out = AdapterOutcome {
                ok: false,
                exit_code: None,
                command_line: String::new(),
                log: format!(
                    "找不到可用适配器（来源渠道 {} 在本机不可用）",
                    item.channel.clone().unwrap_or_default()
                ),
            };
            summary.failed += 1;
            on_item(item, Some(&out));
            store.update_restore_item(
                run_id,
                item.tool_id,
                "failed".to_string(),
                None,
                out.log.clone(),
                Some(toolkit_platform::now_ms()),
                Some(toolkit_platform::now_ms()),
            )?;
            if opts.stop_on_error {
                stopped = true;
            }
            continue;
        };

        let began = toolkit_platform::now_ms();
        let out = adapter.install(item);
        let ended = toolkit_platform::now_ms();
        if out.ok {
            summary.installed += 1;
        } else {
            summary.failed += 1;
        }
        store.update_restore_item(
            run_id,
            item.tool_id,
            if out.ok { "ok" } else { "failed" }.to_string(),
            out.exit_code,
            out.log.clone(),
            Some(began),
            Some(ended),
        )?;
        on_item(item, Some(&out));
        if !out.ok && opts.stop_on_error {
            stopped = true;
        }
    }

    store.finish_restore_run(
        run_id,
        summary.installed as i64,
        summary.failed as i64,
        summary.manual as i64,
        summary.skipped as i64,
        if stopped { "aborted" } else { "done" }.to_string(),
        Some(format!("host={}", host_name())),
    )?;

    summary.duration_ms = started.elapsed().as_millis();
    Ok(summary)
}

/// 续跑：只处理 pending 项。返回摘要（`planned` 是本次处理的项数）。
pub fn resume<F>(
    store: &Store,
    run_id: i64,
    adapters: &[Box<dyn InstallerAdapter>],
    opts: &ExecOptions,
    mut on_item: F,
) -> toolkit_store::Result<RunSummary>
where
    F: FnMut(&PlanItem, Option<&AdapterOutcome>),
{
    let rows = store.list_restore_items(run_id)?;
    if rows.is_empty() {
        return Err(toolkit_store::Error::Msg(format!(
            "还原运行 #{run_id} 不存在或没有明细"
        )));
    }
    // 把 DB 行还原成计划项，只留 pending
    let data_root = store.data_root()?;
    let plan = RestorePlan {
        items: rows
            .iter()
            .filter(|r| r.status == "pending")
            .map(|r| PlanItem {
                tool_id: r.tool_id,
                name: r
                    .reference
                    .clone()
                    .unwrap_or_else(|| format!("tool#{}", r.tool_id)),
                recorded_version: r.resolved_version.clone(),
                path: None,
                path_exists: false,
                channel: r.channel.clone(),
                reference: r.reference.clone(),
                tier: String::new(),
                confidence: 0.0,
                action: Action::Install,
                reason: format!("续跑运行 #{run_id}"),
                resolved_version: r.resolved_version.clone(),
                // 离线包装的项目：续跑时重新定位包文件（DB 里只存了文件名）
                local_file: if r.channel.as_deref() == Some("artifact") {
                    crate::artifact::find_for_tool(store, &data_root, r.tool_id)
                        .ok()
                        .flatten()
                        .map(|a| a.path.display().to_string())
                } else {
                    None
                },
            })
            .collect(),
    };
    let skipped = rows.iter().filter(|r| r.status != "pending").count();
    let mut summary = execute(store, &plan, adapters, opts, &mut on_item)?;
    summary.skipped += skipped;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::CommandSpec;
    use toolkit_core::model::Tool;
    use toolkit_platform::portable::{DataDir, Mode};

    /// 假适配器：不真的装，只记录被调用了几次（可指定成功/失败）
    struct Fake {
        ok: bool,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl InstallerAdapter for Fake {
        fn channel(&self) -> &'static str {
            "winget"
        }
        fn available(&self) -> bool {
            true
        }
        fn command(&self, item: &PlanItem) -> Option<CommandSpec> {
            Some(CommandSpec {
                program: "fake".into(),
                args: vec![item.reference.clone().unwrap_or_default()],
            })
        }
        fn install(&self, _item: &PlanItem) -> AdapterOutcome {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            AdapterOutcome {
                ok: self.ok,
                exit_code: Some(if self.ok { 0 } else { 1 }),
                command_line: "fake".into(),
                log: "fake log".into(),
            }
        }
    }

    fn open_store(dir: &std::path::Path) -> Store {
        let data = DataDir {
            root: dir.to_path_buf(),
            mode: Mode::Overridden,
            reason: "test".into(),
        };
        Store::open(&data).expect("开库")
    }

    fn seed_tool(store: &Store, name: &str) -> i64 {
        let mut t = Tool::from_path(
            std::path::Path::new(&format!("C:\\Ghost\\{name}.exe")),
            1_800_000_000_000,
        )
        .unwrap();
        t.name = name.to_string();
        store.upsert_one(t.clone()).unwrap();
        store
            .get_by_path_key(&t.path_key)
            .unwrap()
            .unwrap()
            .id
            .unwrap()
    }

    fn plan_with(ids: &[i64]) -> RestorePlan {
        RestorePlan {
            items: ids
                .iter()
                .map(|id| PlanItem {
                    tool_id: *id,
                    name: format!("t{id}"),
                    recorded_version: None,
                    path: None,
                    path_exists: false,
                    channel: Some("winget".into()),
                    reference: Some(format!("pkg.{id}")),
                    tier: "A".into(),
                    confidence: 0.9,
                    action: Action::Install,
                    reason: "test".into(),
                    resolved_version: None,
                    local_file: None,
                })
                .collect(),
        }
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let id = seed_tool(&store, "a");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let adapters: Vec<Box<dyn InstallerAdapter>> = vec![Box::new(Fake {
            ok: true,
            calls: calls.clone(),
        })];

        let sum = execute(
            &store,
            &plan_with(&[id]),
            &adapters,
            &ExecOptions {
                dry_run: true,
                stop_on_error: false,
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(sum.run_id.is_none(), "干跑不该建运行记录");
        let empty = store.list_restore_items(1).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn successful_run_records_items() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let a = seed_tool(&store, "a");
        let b = seed_tool(&store, "b");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let adapters: Vec<Box<dyn InstallerAdapter>> = vec![Box::new(Fake {
            ok: true,
            calls: calls.clone(),
        })];

        let sum = execute(
            &store,
            &plan_with(&[a, b]),
            &adapters,
            &ExecOptions::default(),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(sum.installed, 2);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        let items = store.list_restore_items(sum.run_id.unwrap()).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.status == "ok"));
        assert!(items.iter().all(|i| i.exit_code == Some(0)));
    }

    #[test]
    fn failure_marks_item_and_stop_on_error_aborts_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let a = seed_tool(&store, "a");
        let b = seed_tool(&store, "b");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let adapters: Vec<Box<dyn InstallerAdapter>> = vec![Box::new(Fake {
            ok: false,
            calls: calls.clone(),
        })];

        let sum = execute(
            &store,
            &plan_with(&[a, b]),
            &adapters,
            &ExecOptions {
                dry_run: false,
                stop_on_error: true,
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(sum.failed, 1, "第一项失败后应停止");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // 第二项仍是 pending（可续跑）
        let items = store.list_restore_items(sum.run_id.unwrap()).unwrap();
        assert_eq!(items[1].status, "pending");
    }

    #[test]
    fn resume_only_runs_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let a = seed_tool(&store, "a");
        let b = seed_tool(&store, "b");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let failing: Vec<Box<dyn InstallerAdapter>> = vec![Box::new(Fake {
            ok: false,
            calls: calls.clone(),
        })];
        let sum = execute(
            &store,
            &plan_with(&[a, b]),
            &failing,
            &ExecOptions {
                dry_run: false,
                stop_on_error: true,
            },
            |_, _| {},
        )
        .unwrap();
        let run_id = sum.run_id.unwrap();

        // 换成"会成功"的适配器续跑
        let calls2 = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ok: Vec<Box<dyn InstallerAdapter>> = vec![Box::new(Fake {
            ok: true,
            calls: calls2.clone(),
        })];
        let sum2 = resume(&store, run_id, &ok, &ExecOptions::default(), |_, _| {}).unwrap();
        assert_eq!(
            calls2.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "只该重跑那个 pending 项"
        );
        assert_eq!(sum2.installed, 1);
    }

    #[test]
    fn missing_adapter_is_failure_not_silent_skip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(&tmp.path().join("data"));
        let id = seed_tool(&store, "a");
        let empty: Vec<Box<dyn InstallerAdapter>> = Vec::new();
        let sum = execute(
            &store,
            &plan_with(&[id]),
            &empty,
            &ExecOptions::default(),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(sum.failed, 1);
        let items = store.list_restore_items(sum.run_id.unwrap()).unwrap();
        assert_eq!(items[0].status, "failed");
        assert!(items[0].log.clone().unwrap_or_default().contains("适配器"));
    }
}
