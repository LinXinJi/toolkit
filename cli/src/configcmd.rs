//! `toolkit config ...` 子命令（设计见 docs/04 §7）。

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;
use toolkit_config::{candidates, diff, preview, restore, take_snapshot};
use toolkit_core::model::ConfigFile;
use toolkit_core::SnapshotReason;
use toolkit_store::Store;

use crate::wizard::resolve_tool;

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// 给工具登记一个配置文件或目录
    Add {
        /// 工具 id 或名字
        tool: String,
        /// 配置文件/目录路径
        path: PathBuf,
        #[arg(long)]
        label: Option<String>,
        /// 强制标记为含机密（默认按文件名自动判断）
        #[arg(long)]
        sensitive: bool,
    },
    /// 列出登记的配置
    List {
        /// 只看某个工具（id 或名字）
        tool: Option<String>,
    },
    /// 预览内容（敏感文件默认掩码）
    Show {
        id: i64,
        /// 不掩码（确认自己要看明文时用）
        #[arg(long)]
        raw: bool,
    },
    /// 给配置拍快照
    Snapshot {
        id: i64,
        #[arg(long)]
        note: Option<String>,
    },
    /// 列出快照
    Snapshots { id: i64 },
    /// 比较两次快照 / 快照与当前（默认：最近快照 → 当前）
    Diff {
        id: i64,
        #[arg(long)]
        from: Option<i64>,
        #[arg(long)]
        to: Option<i64>,
    },
    /// 还原到指定快照（还原前自动备份当前状态）
    Restore { id: i64, snap: i64 },
    /// 猜测某个工具的配置文件位置（只读，不写库）
    Candidates { tool: String },
}

pub fn run(store: &Store, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Add {
            tool,
            path,
            label,
            sensitive,
        } => add(store, &tool, path, label, sensitive),
        ConfigAction::List { tool } => list(store, tool.as_deref()),
        ConfigAction::Show { id, raw } => show(store, id, raw),
        ConfigAction::Snapshot { id, note } => snapshot(store, id, note),
        ConfigAction::Snapshots { id } => snapshots(store, id),
        ConfigAction::Diff { id, from, to } => show_diff(store, id, from, to),
        ConfigAction::Restore { id, snap } => do_restore(store, id, snap),
        ConfigAction::Candidates { tool } => show_candidates(store, &tool),
    }
}

fn get(store: &Store, id: i64) -> Result<ConfigFile> {
    store
        .get_config(id)?
        .with_context(|| format!("配置 #{id} 不存在"))
}

fn add(
    store: &Store,
    tool_key: &str,
    path: PathBuf,
    label: Option<String>,
    sensitive: bool,
) -> Result<()> {
    let tool = resolve_tool(store, tool_key)?;
    let tool_id = tool.id.context("工具没有 id")?;
    if !path.exists() {
        anyhow::bail!("路径不存在: {}", path.display());
    }
    let mut cfg = ConfigFile::new(tool_id, &path, toolkit_platform::now_ms());
    cfg.sensitive = cfg.sensitive || sensitive;
    toolkit_config::sniff_sensitive(&mut cfg);
    if label.is_some() {
        cfg.label = label;
    }
    let is_secret = cfg.sensitive;
    let kind = cfg.kind;
    let fmt = cfg.fmt.clone();
    let id = store.add_config(cfg)?;
    println!(
        "已登记 配置 #{id} → {}（{} / {}{}）",
        path.display(),
        kind.as_str(),
        fmt.unwrap_or_else(|| "-".into()),
        if is_secret { " / 疑似含机密" } else { "" }
    );
    println!("拍首张快照：toolkit config snapshot {id}");
    Ok(())
}

fn list(store: &Store, tool_key: Option<&str>) -> Result<()> {
    let configs = match tool_key {
        Some(k) => {
            let t = resolve_tool(store, k)?;
            store.list_configs(t.id.unwrap_or(0))?
        }
        None => {
            // 没有 tool 时遍历所有已确认工具（数量可控，M1 阶段够用）
            let q = toolkit_core::query::parse("");
            let hits = store.search(&toolkit_core::SearchQuery { limit: 1000, ..q })?;
            let mut all = Vec::new();
            for h in hits {
                all.extend(store.list_configs(h.id)?);
            }
            all
        }
    };
    if configs.is_empty() {
        println!("(没有登记的配置)");
        return Ok(());
    }
    // 注意：中文按双宽显示，表头宽度要比数据列小「汉字数×1」才能对齐
    println!(
        "{:>4}  {:<4} {:<5} {:<8} {:<8} 路径",
        "ID", "工具", "类型", "格式", "状态"
    );
    for c in configs {
        let snaps = store.list_snapshots(c.id.unwrap_or(0))?.len();
        println!(
            "{:>4}  {:<6} {:<7} {:<10} {:<8} {}{}  [{} 快照]",
            c.id.unwrap_or(0),
            c.tool_id,
            c.kind.as_str(),
            c.fmt.unwrap_or_else(|| "-".into()),
            if c.exists { "存在" } else { "缺失" },
            c.path,
            if c.sensitive { "  ⚠" } else { "" },
            snaps
        );
    }
    Ok(())
}

fn show(store: &Store, id: i64, raw: bool) -> Result<()> {
    let mut cfg = get(store, id)?;
    if raw {
        cfg.sensitive = false;
    }
    println!("路径   {}", cfg.path);
    println!(
        "类型   {}   格式 {}   大小 {}   {}",
        cfg.kind.as_str(),
        cfg.fmt.clone().unwrap_or_else(|| "-".into()),
        cfg.size_bytes
            .map(|b| format!("{b} B"))
            .unwrap_or_else(|| "-".into()),
        if cfg.sensitive {
            "⚠ 含机密（已掩码）"
        } else {
            ""
        }
    );
    println!("──────────────────────────────────────────");
    print!("{}", preview(&cfg)?);
    Ok(())
}

fn snapshot(store: &Store, id: i64, note: Option<String>) -> Result<()> {
    let cfg = get(store, id)?;
    let s = take_snapshot(store, &cfg, SnapshotReason::Manual, note.as_deref())?;
    println!(
        "已创建快照 #{} {} 字节 → data/{}",
        s.id.unwrap_or(0),
        s.bytes.unwrap_or(0),
        s.rel_path
    );
    Ok(())
}

fn snapshots(store: &Store, id: i64) -> Result<()> {
    let _cfg = get(store, id)?;
    let snaps = store.list_snapshots(id)?;
    if snaps.is_empty() {
        println!("(还没有快照)");
        return Ok(());
    }
    println!(
        "{:>4}  {:<18}  {:<9} {:>5}  说明",
        "ID", "时间", "原因", "字节"
    );
    for s in snaps {
        println!(
            "{:>4}  {:<18}  {:<11} {:>7}  {}",
            s.id.unwrap_or(0),
            toolkit_platform::fmt_ms(s.taken_at),
            s.reason.as_str(),
            s.bytes.unwrap_or(0),
            s.note.clone().unwrap_or_default()
        );
    }
    Ok(())
}

fn show_diff(store: &Store, id: i64, from: Option<i64>, to: Option<i64>) -> Result<()> {
    let cfg = get(store, id)?;
    let d = diff(store, &cfg, from, to)?;
    if d.trim().is_empty() {
        println!("(无差异)");
    } else {
        print!("{d}");
    }
    Ok(())
}

fn do_restore(store: &Store, id: i64, snap: i64) -> Result<()> {
    let cfg = get(store, id)?;
    // 给用户看一眼将要还原成什么
    let snaps = store.list_snapshots(id)?;
    if let Some(s) = snaps.iter().find(|s| s.id == Some(snap)) {
        println!(
            "将把 {} 还原到 快照#{}（{} / {} 字节）",
            cfg.path,
            snap,
            toolkit_platform::fmt_ms(s.taken_at),
            s.bytes.unwrap_or(0)
        );
    }
    let rep = restore(store, &cfg, snap)?;
    println!("{}", rep.note);
    println!("写入 {} 个文件", rep.files_written);
    if let Some(sid) = rep.safety_snapshot {
        println!("还原前的状态已备份为 快照#{sid}（可用它撤销本次还原）");
    }
    Ok(())
}

fn show_candidates(store: &Store, tool_key: &str) -> Result<()> {
    let tool = resolve_tool(store, tool_key)?;
    let cands = candidates(&tool);
    if cands.is_empty() {
        println!("没找到候选（同目录配置文件 / AppData 约定位置都没有）。");
        return Ok(());
    }
    println!(
        "候选（只读，未写入；用 `toolkit config add {} <路径>` 登记）：",
        tool.name
    );
    for c in cands {
        println!(
            "  {}  [{}] {}  {}{}",
            c.path.display(),
            c.kind.as_str(),
            c.reason,
            if c.sensitive { "⚠疑似机密" } else { "" },
            if c.path.exists() {
                ""
            } else {
                "（不存在）"
            }
        );
    }
    Ok(())
}
