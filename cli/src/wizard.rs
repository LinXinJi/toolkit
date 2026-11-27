//! 受控导入的交互层：7 步添加向导 + 审核队列（设计见 docs/04）。
//!
//! 所有输入都是"草稿 + 你确认"：每一步都告诉你值从哪来、写入后会变成什么；
//! 任何一步敲 `q`/Ctrl-C 都能整体取消，**取消时一个字节都不写库**。

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use toolkit_config::{candidates, take_snapshot};
use toolkit_core::model::{ConfigFile, ReviewState, ShellKind, Tool, ToolKind};
use toolkit_core::query;
use toolkit_core::SnapshotReason;
use toolkit_probe::ProbeResult;
use toolkit_store::Store;

const STEPS: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nav {
    Next,
    Back,
    Cancel,
}

// ── 输入原语 ─────────────────────────────────────────────────────────────

fn read_line() -> Result<Option<String>> {
    let mut s = String::new();
    let n = io::stdin().read_line(&mut s)?;
    if n == 0 {
        return Ok(None); // EOF
    }
    Ok(Some(s.trim().to_string()))
}

/// Enter 取默认值；`b` 返回上一步；`q` 取消
fn ask(label: &str, default: &str) -> Result<Option<Edit>> {
    print!("{label}");
    if !default.is_empty() {
        print!(" [{default}]");
    }
    print!("  › ");
    io::stdout().flush()?;
    let line = match read_line()? {
        Some(l) => l,
        None => return Ok(Some(Edit::Cancel)), // EOF = 取消
    };
    Ok(Some(match line.as_str() {
        "q" | "Q" => Edit::Cancel,
        "b" | "B" => Edit::Back,
        "" => Edit::Keep,
        other => Edit::Set(other.to_string()),
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Edit {
    Keep,
    Set(String),
    Back,
    Cancel,
}

fn apply(edit: Edit, default: &str) -> (Nav, String) {
    match edit {
        Edit::Keep => (Nav::Next, default.to_string()),
        Edit::Set(v) => (Nav::Next, v),
        Edit::Back => (Nav::Back, default.to_string()),
        Edit::Cancel => (Nav::Cancel, default.to_string()),
    }
}

/// `ask` + `apply` 的组合：读一行输入，套用默认值，返回 (导航, 最终值)
fn ask_apply(label: &str, default: &str) -> Result<(Nav, String)> {
    let edit = ask(label, default)?.unwrap_or(Edit::Cancel);
    Ok(apply(edit, default))
}

fn ask_bool(label: &str, default: bool) -> Result<(Nav, bool)> {
    let (nav, v) = ask_apply(label, if default { "y" } else { "n" })?;
    Ok((
        nav,
        match v.to_ascii_lowercase().as_str() {
            "y" | "yes" | "1" | "是" => true,
            "n" | "no" | "0" | "否" => false,
            _ => default,
        },
    ))
}

fn header(step: usize, title: &str) {
    println!("\n── 步骤 {}/{} · {} ──", step + 1, STEPS, title);
}

fn hint() {
    println!("   [Enter] 接受默认 · 输入新值覆盖 · b 返回 · q 取消");
}

// ── 向导主体 ─────────────────────────────────────────────────────────────

pub fn add_wizard(store: &Store, path: PathBuf, name: Option<String>) -> Result<()> {
    let now = toolkit_platform::now_ms();
    let mut tool = Tool::from_path(&path, now)?;
    if let Some(n) = name {
        tool.name = n;
    }
    let mut probe: Option<ProbeResult> = toolkit_probe::probe(&path).ok().filter(|p| p.is_pe);
    apply_probe(&mut tool, &probe);
    let mut configs: Vec<ConfigFile> = Vec::new();
    let mut snapshot_after = true;

    println!("添加工具向导 —— 每步都会告诉你「值从哪来」，最后给出完整预览。");

    let mut step = 0usize;
    while step < STEPS {
        let nav = match step {
            0 => step_path(store, &mut tool, &mut probe)?,
            1 => step_probe(&mut tool, &probe)?,
            2 => step_name(&mut tool, &probe)?,
            3 => step_launch(&mut tool)?,
            4 => step_meta(&mut tool)?,
            5 => step_configs(&mut configs, &tool)?,
            _ => step_preview(&mut tool, &mut configs, &mut snapshot_after)?,
        };
        match nav {
            Nav::Next => step += 1,
            Nav::Back => step = step.saturating_sub(1),
            Nav::Cancel => {
                println!("已取消，未写入任何数据。");
                return Ok(());
            }
        }
    }

    // ── 落库（唯一写入点）────────────────────────────────────────────
    tool.review_state = ReviewState::Confirmed; // 用户亲手确认过
    tool.source = Some("wizard".to_string());
    tool.reviewed_at = Some(toolkit_platform::now_ms());
    let key = tool.path_key.clone();
    store.upsert_one(tool.clone())?;
    let saved = store
        .get_by_path_key(&key)?
        .ok_or_else(|| anyhow::anyhow!("写入后读不回来"))?;

    let mut cfg_ids = Vec::new();
    for mut c in configs {
        c.tool_id = saved.id.unwrap_or(0);
        let id = store.add_config(c.clone())?;
        c.id = Some(id);
        cfg_ids.push((id, c));
    }

    let mut snap_note = String::new();
    if snapshot_after {
        for (id, _c) in &cfg_ids {
            let Some(cfg) = store.get_config(*id)? else {
                continue;
            };
            match take_snapshot(store, &cfg, SnapshotReason::Manual, Some("向导创建时首拍"))
            {
                Ok(s) => {
                    snap_note.push_str(&format!("  · 快照#{} {}\n", s.id.unwrap_or(0), s.rel_path))
                }
                Err(e) => snap_note.push_str(&format!("  · 快照跳过：{e}\n")),
            }
        }
    }

    println!("\n✔ 已写入：");
    println!("  tools          #{} {}", saved.id.unwrap_or(0), saved.name);
    println!("  tool_configs   {} 条", cfg_ids.len());
    if !snap_note.is_empty() {
        println!("  data/configs/  首次快照：\n{snap_note}");
    }
    println!(
        "接下来可用 `toolkit config list {}` 查看配置，`toolkit search` 检索。",
        saved.id.unwrap_or(0)
    );
    Ok(())
}

/// 把 PE 读到的硬事实填进记录。只在字段为空时填，绝不覆盖用户已经改过的值。
fn apply_probe(tool: &mut Tool, probe: &Option<ProbeResult>) {
    let Some(p) = probe else { return };
    if tool.version.is_none() {
        if let Some(v) = &p.version {
            tool.version = Some(v.clone());
            tool.version_raw = p.version_raw.clone();
            tool.version_src = Some("pe".to_string());
        }
    }
    if tool.arch.is_none() {
        tool.arch = p.arch.clone();
        tool.subsystem = p.subsystem.clone();
    }
    if tool.head_hash.is_none() {
        tool.head_hash = p.head_hash.clone();
    }
    if tool.vendor.is_none() {
        tool.vendor = p.company.clone();
    }
    if tool.desc_short.is_none() {
        if let Some(d) = &p.file_desc {
            tool.desc_short = Some(d.clone());
            tool.desc_src = Some("pe".to_string());
        }
    }
    // console 子系统 → 命令行工具，比扩展名可靠
    if p.subsystem.as_deref() == Some("console") && tool.kind == ToolKind::Exe {
        tool.kind = ToolKind::Cli;
    }
}

fn step_path(store: &Store, tool: &mut Tool, probe: &mut Option<ProbeResult>) -> Result<Nav> {
    header(0, "确认路径");
    let exists = Path::new(tool.launch_spec.exe.as_str()).exists();
    println!("   路径   {}", tool.launch_spec.exe);
    println!(
        "   状态   {}  大小 {}",
        if exists {
            "存在 ✔"
        } else {
            "不存在 ✘"
        },
        tool.size_bytes
            .map(|b| format!("{b} B"))
            .unwrap_or_else(|| "-".into())
    );
    if let Ok(Some(old)) = store.get_by_path_key(&tool.path_key) {
        println!(
            "   ! 库里已存在同一路径（#{:?} {}），继续将更新该记录",
            old.id, old.name
        );
    }
    hint();
    let (nav, v) = ask_apply("新路径", "")?;
    if nav != Nav::Next {
        return Ok(nav);
    }
    if !v.is_empty() {
        let p = PathBuf::from(&v);
        if !p.exists() {
            println!("   ! 该路径不存在，仍可登记（之后会显示为缺失）");
        }
        let mut fresh = Tool::from_path(&p, toolkit_platform::now_ms())?;
        fresh.name = tool.name.clone();
        fresh.desc_short = tool.desc_short.clone();
        *tool = fresh;
        *probe = toolkit_probe::probe(&p).ok().filter(|p| p.is_pe);
        apply_probe(tool, probe);
    }
    Ok(Nav::Next)
}

fn step_probe(tool: &mut Tool, probe: &Option<ProbeResult>) -> Result<Nav> {
    header(1, "PE 静态信息（只读，来自文件头，不执行程序）");
    match probe {
        Some(p) => {
            println!("   架构 / 子系统   {} / {}", s(&p.arch), s(&p.subsystem));
            println!("   版本（资源）    {}", s(&p.version));
            println!("   产品名          {}", s(&p.product_name));
            println!("   文件描述        {}", s(&p.file_desc));
            println!("   厂商            {}", s(&p.company));
            println!(
                "   Authenticode    {}",
                if p.signed { "有签名" } else { "无" }
            );
            println!("   头部指纹        {}", s(&p.head_hash));
            println!("\n   依据：这些值直接读自 PE 资源，不是猜的。");
        }
        None => println!("   不是 PE 文件（脚本/快捷方式），无版本资源可读。"),
    }
    hint();
    let (nav, v) = ask_apply("版本号（留空=采用上面的值，可手改）", "")?;
    if nav == Nav::Next && !v.is_empty() {
        tool.version = Some(v);
        tool.version_src = Some("manual".to_string());
    }
    Ok(nav)
}

fn step_name(tool: &mut Tool, probe: &Option<ProbeResult>) -> Result<Nav> {
    header(2, "名称与描述");
    let from_file = Path::new(&tool.launch_spec.exe)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let product = probe.as_ref().and_then(|p| p.product_name.clone());
    println!("   候选 A（文件名）  {from_file}");
    println!(
        "   候选 B（产品名）  {}",
        product.clone().unwrap_or_else(|| "（无）".into())
    );
    hint();
    let (nav, v) = ask_apply("显示名称", &tool.name)?;
    if nav != Nav::Next {
        return Ok(nav);
    }
    tool.name = v;

    let desc_default = probe
        .as_ref()
        .and_then(|p| p.file_desc.clone())
        .unwrap_or_default();
    let (nav, d) = ask_apply("一句话描述", &desc_default)?;
    if nav == Nav::Next && !d.is_empty() {
        tool.desc_short = Some(d);
        tool.desc_src = Some("manual".to_string());
    }
    Ok(nav)
}

fn step_launch(tool: &mut Tool) -> Result<Nav> {
    header(3, "类型与启动方式（这里决定双击时到底执行什么）");
    let kinds = ["exe", "cli", "script", "shortcut", "msix", "url"];
    println!("   类型候选：{}", kinds.join(" / "));
    println!(
        "   当前判定：{}（依据：扩展名 + PE 子系统）",
        tool.kind.as_str()
    );
    hint();
    let (nav, v) = ask_apply("类型", tool.kind.as_str())?;
    if nav != Nav::Next {
        return Ok(nav);
    }
    tool.kind = ToolKind::parse(&v);

    let args = tool.launch_spec.args.join(" ");
    let (nav, a) = ask_apply("启动参数（空格分隔）", &args)?;
    if nav == Nav::Next {
        tool.launch_spec.args = a.split_whitespace().map(|s| s.to_string()).collect();
    }
    let cwd = tool.launch_spec.cwd.clone().unwrap_or_default();
    let (nav, c) = ask_apply("工作目录", &cwd)?;
    if nav == Nav::Next && !c.is_empty() {
        tool.launch_spec.cwd = Some(c);
    }
    let shell = match tool.launch_spec.shell {
        ShellKind::None => "none",
        ShellKind::Cmd => "cmd",
        ShellKind::PowerShell => "powershell",
    };
    let (nav, sh) = ask_apply("是否经 shell 执行（none/cmd/powershell）", shell)?;
    if nav == Nav::Next {
        tool.launch_spec.shell = ShellKind::parse(&sh);
    }

    println!("\n   将执行：{}", preview_cmd(tool));
    Ok(Nav::Next)
}

fn step_meta(tool: &mut Tool) -> Result<Nav> {
    header(4, "分类 / 标签 / 长描述（都可留空，之后随时改）");
    hint();
    let cur = tool.desc_long.clone().unwrap_or_default();
    let (nav, v) = ask_apply("长描述（可选）", &cur)?;
    if nav != Nav::Next {
        return Ok(nav);
    }
    if !v.is_empty() {
        tool.desc_long = Some(v);
    }
    let extra = tool
        .extra
        .as_ref()
        .and_then(|e| e.get("tags"))
        .and_then(|t| t.as_str())
        .unwrap_or("");
    let (nav, tags) = ask_apply("标签（逗号分隔，可选）", extra)?;
    if nav == Nav::Next && !tags.is_empty() {
        let mut map = match tool.extra.take() {
            Some(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        map.insert("tags".into(), tags.into());
        tool.extra = Some(serde_json::Value::Object(map));
    }
    Ok(nav)
}

fn step_configs(configs: &mut Vec<ConfigFile>, tool: &Tool) -> Result<Nav> {
    header(5, "配置文件登记（可选）");
    let cands = candidates(tool);
    if cands.is_empty() {
        println!("   没找到明显的配置候选（同目录配置文件 / AppData 约定位置）。");
    } else {
        println!("   找到 {} 个候选 —— 逐个决定要不要登记：", cands.len());
    }
    for (i, c) in cands.iter().enumerate() {
        println!(
            "\n   [{}/{}] {}\n        理由：{}  类型：{}  {}",
            i + 1,
            cands.len(),
            c.path.display(),
            c.reason,
            if c.kind == toolkit_core::ConfigKind::Dir {
                "目录"
            } else {
                "文件"
            },
            if c.sensitive {
                "⚠ 疑似含机密"
            } else {
                ""
            }
        );
        let (nav, yes) = ask_bool("   登记这个配置？(y/n)", false)?;
        match nav {
            Nav::Cancel => return Ok(Nav::Cancel),
            Nav::Back => return Ok(Nav::Back),
            Nav::Next => {
                if yes {
                    let mut cfg =
                        ConfigFile::new(tool.id.unwrap_or(0), &c.path, toolkit_platform::now_ms());
                    cfg.sensitive = cfg.sensitive || c.sensitive;
                    toolkit_config::sniff_sensitive(&mut cfg);
                    cfg.label = Some(c.reason.clone());
                    configs.push(cfg);
                    println!("       已加入待写入列表");
                }
            }
        }
    }
    hint();
    let (nav, extra) = ask_apply("再手动加一个配置路径（留空跳过）", "")?;
    if nav != Nav::Next {
        return Ok(nav);
    }
    if !extra.is_empty() {
        let p = PathBuf::from(&extra);
        if p.exists() {
            let mut cfg = ConfigFile::new(tool.id.unwrap_or(0), &p, toolkit_platform::now_ms());
            cfg.label = Some("手动登记".into());
            configs.push(cfg);
            println!("   已加入待写入列表");
        } else {
            println!("   ! 路径不存在，已跳过");
        }
    }
    Ok(Nav::Next)
}

fn step_preview(
    tool: &mut Tool,
    configs: &mut [ConfigFile],
    snapshot_after: &mut bool,
) -> Result<Nav> {
    header(6, "最终预览（这一步之后才会写库）");
    println!("   ┌─ tools ────────────────────────────────────────────");
    println!("   │ 名称      {}", tool.name);
    println!("   │ 类型      {}", tool.kind.as_str());
    println!(
        "   │ 版本      {}（来源 {}）",
        s(&tool.version),
        s(&tool.version_src)
    );
    println!("   │ 架构      {} / {}", s(&tool.arch), s(&tool.subsystem));
    println!("   │ 路径      {}", tool.path.clone().unwrap_or_default());
    println!("   │ 启动      {}", preview_cmd(tool));
    println!("   │ 描述      {}", s(&tool.desc_short));
    println!("   │ 厂商      {}", s(&tool.vendor));
    println!("   │ 确认状态  confirmed（你正在确认的就是它）");
    println!("   ├─ tool_configs ────────────────────────────────────");
    if configs.is_empty() {
        println!("   │ （无）");
    }
    for c in configs.iter() {
        println!(
            "   │ {}{}  {}",
            c.path,
            if c.sensitive { "  ⚠敏感" } else { "" },
            c.label.clone().unwrap_or_default()
        );
    }
    println!("   └────────────────────────────────────────────────────");
    println!("\n   将产生的副作用：");
    println!("     · tools 插入/更新 1 条");
    println!("     · tool_configs {} 条", configs.len());

    let (nav, snap) = ask_bool("   是否为登记项各拍一张初始快照？", true)?;
    match nav {
        Nav::Cancel => return Ok(Nav::Cancel),
        Nav::Back => return Ok(Nav::Back),
        Nav::Next => *snapshot_after = snap,
    }

    if snap && !configs.is_empty() {
        println!("     · data/configs/ 下创建 {} 个快照目录", configs.len());
    }
    let (nav, ok) = ask_bool("确认写入？(y/n)", false)?;
    Ok(match (nav, ok) {
        (Nav::Cancel, _) => Nav::Cancel,
        (Nav::Back, _) => Nav::Back,
        (_, true) => Nav::Next,
        (_, false) => Nav::Back,
    })
}

fn preview_cmd(t: &Tool) -> String {
    let exe = t.launch_spec.exe.clone();
    let args = t.launch_spec.args.join(" ");
    let base = format!("{exe} {args}").trim().to_string();
    match t.launch_spec.shell {
        ShellKind::None => base,
        ShellKind::Cmd => format!("cmd /c {base}"),
        ShellKind::PowerShell => format!("powershell -File {base}"),
    }
}

fn s(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "-".to_string())
}

// ── 审核队列 ─────────────────────────────────────────────────────────────

pub fn review(store: &Store, source: Option<&str>, accept_all: bool) -> Result<()> {
    let mut pending = store.list_pending(500)?;
    if let Some(f) = source {
        pending.retain(|t| t.source.as_deref().unwrap_or("").contains(f));
    }
    if pending.is_empty() {
        println!("没有待确认的草稿。");
        return Ok(());
    }

    if accept_all {
        // 分批取完：list_pending 一次最多 500 条，草稿上千时必须循环
        let mut total = 0usize;
        loop {
            let mut batch = store.list_pending(500)?;
            if let Some(f) = source {
                batch.retain(|t| t.source.as_deref().unwrap_or("").contains(f));
            }
            let ids: Vec<i64> = batch.iter().filter_map(|t| t.id).collect();
            if ids.is_empty() {
                break;
            }
            total += store.set_review(ids, ReviewState::Confirmed, Some("批量确认".into()))?;
        }
        println!("已确认 {total} 条。");
        return Ok(());
    }

    println!("待确认 {} 条。逐条决定：a 确认 / r 拒绝 / s 跳过 / e 改名后确认 / A 全部确认 / R 全部拒绝 / q 退出", pending.len());
    let mut accepted = 0;
    let mut rejected = 0;
    let mut skipped = 0;

    for (i, t) in pending.iter().enumerate() {
        let id = match t.id {
            Some(id) => id,
            None => continue,
        };
        println!("\n[{}/{}] {}", i + 1, pending.len(), t.name);
        println!(
            "   版本 {}   {}/{}   {}   {}",
            s(&t.version),
            s(&t.arch),
            s(&t.subsystem),
            t.desc_short.clone().unwrap_or_else(|| "-".into()),
            t.source.clone().unwrap_or_default()
        );
        println!("   路径 {}", t.path.clone().unwrap_or_default());
        print!("   › [a/r/s/e/A/R/q] ");
        io::stdout().flush()?;
        let cmd = read_line()?.unwrap_or_else(|| "q".to_string());
        match cmd.chars().next().unwrap_or('s') {
            'a' => {
                store.set_review(vec![id], ReviewState::Confirmed, Some("审核确认".into()))?;
                accepted += 1;
            }
            'r' => {
                store.set_review(vec![id], ReviewState::Rejected, Some("审核拒绝".into()))?;
                rejected += 1;
            }
            'e' => {
                let (nav, name) = ask_apply("   新名称", &t.name)?;
                if nav != Nav::Next {
                    skipped += 1;
                    continue;
                }
                let mut edited = t.clone();
                edited.name = name;
                edited.review_state = ReviewState::Confirmed;
                edited.reviewed_at = Some(toolkit_platform::now_ms());
                store.upsert_one(edited)?;
                accepted += 1;
            }
            'A' => {
                let ids: Vec<i64> = pending[i..].iter().filter_map(|x| x.id).collect();
                let n = store.set_review(ids, ReviewState::Confirmed, Some("批量确认".into()))?;
                accepted += n as i64;
                break;
            }
            'R' => {
                let ids: Vec<i64> = pending[i..].iter().filter_map(|x| x.id).collect();
                let n = store.set_review(ids, ReviewState::Rejected, Some("批量拒绝".into()))?;
                rejected += n as i64;
                break;
            }
            'q' => break,
            _ => skipped += 1,
        }
    }

    println!("\n完成：确认 {accepted}，拒绝 {rejected}，跳过 {skipped}。");
    let left = store.count_review(ReviewState::Pending)?;
    if left > 0 {
        println!("仍剩 {left} 条待确认，可再次运行 `toolkit review`。");
    }
    Ok(())
}

/// 按 id 或名字找工具（供 config 子命令用）
pub fn resolve_tool(store: &Store, key: &str) -> Result<Tool> {
    if let Ok(id) = key.parse::<i64>() {
        if let Some(t) = store.get(id)? {
            return Ok(t);
        }
    }
    let mut q = query::parse(key);
    q.limit = 50;
    q.review = toolkit_core::query::ReviewFilter::All;
    let hits = store.search(&q)?;
    match hits.len() {
        0 => anyhow::bail!("找不到工具：{key}"),
        1 => {
            let id = hits[0].id;
            store
                .get(id)?
                .ok_or_else(|| anyhow::anyhow!("工具 #{id} 读取失败"))
        }
        n => {
            println!("匹配到 {n} 个工具，请用 id 指定：");
            for h in hits.iter().take(10) {
                println!(
                    "   #{:<5} {}  {}",
                    h.id,
                    h.name,
                    h.path.clone().unwrap_or_default()
                );
            }
            anyhow::bail!("匹配不唯一")
        }
    }
}
