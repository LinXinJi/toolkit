//! toolkit: 本机工具索引工具箱的命令行入口
//!
//! 这一层只做参数解析与格式化输出 —— 全部逻辑在 toolkit-core / toolkit-store，
//! 将来 Tauri GUI 走同一批 API（docs/01 §2 的分层硬约束）。

use std::path::PathBuf;

mod bench;
mod configcmd;
mod diag;
mod wizard;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use toolkit_core::model::Tool;
use toolkit_core::{query, SearchQuery};
use toolkit_discover::{scan_path, RootKind, ScanOptions, ScanStats};
use toolkit_platform::portable::{exe_dir, DataDir};
use toolkit_store::Store;
use tracing_subscriber::EnvFilter;

const ABOUT: &str = "本机工具索引工具箱（便携 / 高性能 / AI 辅助）";

#[derive(Parser, Debug)]
#[command(name = "toolkit", version, about = ABOUT, long_about = None)]
struct Cli {
    /// 指定数据目录（优先于自动判定）
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// 强制便携模式：数据写到 exe 同级 data/
    #[arg(long, global = true)]
    portable: bool,

    /// 详细日志（可重复：-v info, -vv debug）
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 打印数据目录、介质判定、库信息与告警
    Doctor {
        /// 同时生成诊断包（JSON，已脱敏），便于反馈问题
        #[arg(long)]
        bundle: bool,
        /// 诊断包输出路径（默认 data/logs/diagnostics-<时间>.json）
        #[arg(long)]
        bundle_out: Option<PathBuf>,
    },
    /// 性能基准：写入吞吐 / 检索延迟 / 冷启动
    Bench {
        #[arg(short, long, default_value_t = 50000)]
        tools: usize,
        /// 每个查询跑几轮
        #[arg(long, default_value_t = 20)]
        rounds: usize,
        /// 未达阈值时返回非 0（CI 用）
        #[arg(long)]
        enforce: bool,
        /// 结果写成 JSON
        #[arg(long)]
        json: Option<PathBuf>,
    },
    /// 统计概览
    Stats,
    /// 登记一个本地可执行文件/脚本
    Add {
        /// 文件路径
        path: PathBuf,
        /// 覆盖显示名
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        version: Option<String>,
        /// 一句话描述
        #[arg(long)]
        desc: Option<String>,
        /// 跳过向导，直接按参数写入（明确知道自己在做什么时用）
        #[arg(long)]
        yes: bool,
    },
    /// 给工具加/去星标（左栏「星标」视图就是按它筛的）
    Fav {
        /// 工具 id 或名字
        tool: String,
        /// 去掉星标
        #[arg(long)]
        off: bool,
    },
    /// 审核扫描/AI 产生的待确认草稿
    Review {
        /// 只看某个来源，例如 "scan:C:\Windows"
        #[arg(long)]
        source: Option<String>,
        /// 全部确认（不逐条交互）
        #[arg(long)]
        accept_all: bool,
    },
    /// 配置文件管理（登记/快照/预览/diff/还原）
    Config {
        #[command(subcommand)]
        action: configcmd::ConfigAction,
    },
    /// 自动发现已装软件（注册表 / App Paths / PATH），结果进待确认队列
    Discover {
        /// 只扫卸载信息表
        #[arg(long)]
        registry: bool,
        /// 只扫 App Paths
        #[arg(long)]
        app_paths: bool,
        /// 只扫 %PATH% 目录
        #[arg(long)]
        path: bool,
        /// 只扫开始菜单快捷方式（.lnk）
        #[arg(long)]
        start_menu: bool,
        /// 只扫开始菜单 App 列表（含 UWP/打包应用）
        #[arg(long)]
        apps: bool,
        /// 只统计不写库
        #[arg(long)]
        dry_run: bool,
    },
    /// 启动一个工具（--dry-run 可先看命令行）
    Launch {
        /// 工具 id 或名字
        tool: String,
        /// 附加参数（放在 -- 之后）
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
        /// 等它结束并收取输出（适合 CLI 工具）
        #[arg(long)]
        capture: bool,
        /// 只打印将要执行的命令行，不真的执行
        #[arg(long)]
        dry_run: bool,
    },
    /// 查看某工具记录到的安装来源（换机还原要用它）
    Sources {
        /// 工具 id 或名字
        tool: String,
    },
    /// 提取并保存某工具的图标（排查"为什么没图标"用）
    Icon {
        /// 工具 id 或名字
        tool: String,
        /// 输出路径，默认写到 data/icons/<uid>.bmp
        out: Option<PathBuf>,
    },
    /// 换机还原：生成计划 / 执行安装
    Restore {
        /// 只处理名字/路径匹配该串的工具
        #[arg(long)]
        only: Option<String>,
        /// 只处理等级 <= 该值（例如 A 只用包管理器）
        #[arg(long)]
        tier: Option<String>,
        /// 只出人工清单，不做自动安装
        #[arg(long)]
        manual_only: bool,
        /// 把"路径已存在"的也列出来（默认视为已装跳过）
        #[arg(long)]
        include_present: bool,
        /// 真正执行安装（不加就是只出计划）
        #[arg(long)]
        yes: bool,
        /// 续跑某次未完成的还原
        #[arg(long)]
        resume: Option<i64>,
        /// 离线模式：只从本地包仓装，不联网（U 盘换机用）
        #[arg(long)]
        offline: bool,
    },
    /// AI 辅助：描述补全 / 自然语言检索 / 文档问答（只给建议，不执行）
    Ai {
        #[command(subcommand)]
        action: AiCmd,
    },
    /// 文档索引：发现 README/手册、全文检索
    Doc {
        #[command(subcommand)]
        action: DocCmd,
    },
    /// 离线安装包仓：缓存/校验/清理安装包
    Pkg {
        #[command(subcommand)]
        action: PkgCmd,
    },
    /// 导出人读清单（可进 git、可带走的还原依据）
    Export {
        /// 输出路径，默认 data/manifest.json
        out: Option<PathBuf>,
    },
    /// 导入清单：只把来源补进库，不新建工具、不改确认状态
    Import {
        /// 清单路径
        manifest: PathBuf,
    },
    /// 列出工具（按常用度排序）
    List {
        #[arg(short, long, default_value_t = 30)]
        limit: usize,
    },
    /// 检索（支持 tag:/kind:/cat:/fav: 语法）
    Search {
        /// 查询词，例如：解压  or  git kind:cli
        words: Vec<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// 扫描目录，建立/更新工具索引
    Scan {
        /// 要扫描的目录（可多个）
        paths: Vec<PathBuf>,
        /// 递归深度（默认不限；1 = 只看直接子项）
        #[arg(short, long)]
        depth: Option<usize>,
        /// 忽略指纹缓存，全部重新探测
        #[arg(short, long)]
        force: bool,
        /// 只统计不写库
        #[arg(long)]
        dry_run: bool,
        /// 按 PATH 目录处理（只看一层）
        #[arg(long)]
        env: bool,
    },
    /// 生成假数据，用于验证写入/检索性能
    Demo {
        #[arg(short, long, default_value_t = 1000)]
        count: usize,
    },
    /// 备份数据库快照（VACUUM INTO，可热备）
    Backup {
        /// 输出文件；默认 data/backup/toolkit-<时间>.db
        out: Option<PathBuf>,
    },
    /// 清空全部工具记录（危险，仅供测试）
    Reset {
        #[arg(long)]
        yes: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging(cli.verbose);

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let data = DataDir::resolve(&exe_dir(), &raw_args);
    let store = Store::open(&data)
        .with_context(|| format!("打开数据库失败: {}", data.db_path().display()))?;

    match cli.cmd {
        Cmd::Doctor { bundle, bundle_out } => {
            doctor(&store, &data)?;
            if bundle {
                let path = diag::bundle(&store, &data, bundle_out)?;
                println!(
                    "
诊断包已生成 → {}",
                    path.display()
                );
                println!("（已脱敏：Key/token 类设置显示为 ***，用户目录换成 %USERPROFILE%）");
            }
            Ok(())
        }
        Cmd::Bench {
            tools,
            rounds,
            enforce,
            json,
        } => bench::run(tools, rounds, enforce, json),
        Cmd::Stats => stats(&store),
        Cmd::Add {
            path,
            name,
            version,
            desc,
            yes,
        } => {
            if yes {
                add(&store, path, name, version, desc)
            } else {
                // 默认走向导：每步可见、完全可控（docs/04）
                wizard::add_wizard(&store, path, name)
            }
        }
        Cmd::Fav { tool, off } => {
            let t = wizard::resolve_tool(&store, &tool)?;
            let id = t.id.context("工具没有 id")?;
            store.set_favorite(id, !off)?;
            println!(
                "{}：{}（#{id}）",
                if off { "已取消星标" } else { "已加星标" },
                t.name
            );
            Ok(())
        }
        Cmd::Review { source, accept_all } => wizard::review(&store, source.as_deref(), accept_all),
        Cmd::Config { action } => configcmd::run(&store, action),
        Cmd::Discover {
            registry,
            app_paths,
            path,
            start_menu,
            apps,
            dry_run,
        } => discover(&store, registry, app_paths, path, start_menu, apps, dry_run),
        Cmd::Launch {
            tool,
            args,
            capture,
            dry_run,
        } => launch(&store, &tool, args, capture, dry_run),
        Cmd::Sources { tool } => sources(&store, &tool),
        Cmd::Icon { tool, out } => icon(&store, &data, &tool, out),
        Cmd::Restore {
            only,
            tier,
            manual_only,
            include_present,
            yes,
            resume,
            offline,
        } => restore(
            &store,
            only,
            tier,
            manual_only,
            include_present,
            yes,
            resume,
            offline,
        ),
        Cmd::Ai { action } => aicmd(&store, &data, action),
        Cmd::Doc { action } => doccmd(&store, &data, action),
        Cmd::Pkg { action } => pkg(&store, &data, action),
        Cmd::Export { out } => export_manifest(&store, &data, out),
        Cmd::Import { manifest } => import_manifest(&store, manifest),
        Cmd::List { limit } => {
            let q = SearchQuery {
                limit,
                ..Default::default()
            };
            print_list(&store.search(&q)?);
            Ok(())
        }
        Cmd::Search { words, limit } => {
            let mut q = query::parse(&words.join(" "));
            q.limit = limit;
            let t0 = std::time::Instant::now();
            let hits = store.search(&q)?;
            let ms = t0.elapsed().as_micros() as f64 / 1000.0;
            print_list(&hits);
            eprintln!("-- {} 条，{ms:.2} ms", hits.len());
            Ok(())
        }
        Cmd::Scan {
            paths,
            depth,
            force,
            dry_run,
            env,
        } => scan(&store, paths, depth, force, dry_run, env),
        Cmd::Demo { count } => demo(&store, count),
        Cmd::Backup { out } => backup(&store, &data, out),
        Cmd::Reset { yes } => reset(&store, yes),
    }
}

fn init_logging(verbose: u8) {
    let level = match verbose {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(level))
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

fn doctor(store: &Store, data: &DataDir) -> Result<()> {
    let info = store.info()?;
    println!("数据目录   {}", data.root.display());
    println!("模式       {}（{}）", data.mode.as_str(), data.reason);
    println!("数据库     {}", info.db_path);
    println!(
        "库大小     {}（page_size={} journal={}）",
        human_bytes(info.bytes),
        info.page_size,
        info.journal
    );
    println!("介质       {}", info.media);
    if let Some(v) = &info.volume_id {
        println!("卷序列号   {v}");
    }
    println!("schema     v{}", info.schema_version);
    println!("db_uuid    {}", info.db_uuid);
    println!("只读       {}", if info.writable { "否" } else { "是" });
    println!(
        "工具数     已确认 {} / 待确认 {}",
        store.count_review(toolkit_core::ReviewState::Confirmed)?,
        store.count_review(toolkit_core::ReviewState::Pending)?
    );
    if info.warnings.is_empty() {
        println!("告警       无");
    } else {
        println!("告警:");
        for w in &info.warnings {
            println!("  ! {w}");
        }
    }
    Ok(())
}

fn stats(store: &Store) -> Result<()> {
    let s = store.stats()?;
    println!("工具总数   {}（已确认）", s.total);
    if s.pending > 0 {
        println!("待确认     {}（草稿，不在列表/搜索里）", s.pending);
    }
    println!("星标       {}", s.favorites);
    println!("失效       {}", s.missing);
    println!("启动记录   {}", s.launches);
    if !s.by_kind.is_empty() {
        println!("按类型:");
        let mut kinds: Vec<_> = s.by_kind.iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(a.1));
        for (k, n) in kinds {
            println!("  {k:<10} {n}");
        }
    }
    Ok(())
}

fn add(
    store: &Store,
    path: PathBuf,
    name: Option<String>,
    version: Option<String>,
    desc: Option<String>,
) -> Result<()> {
    if !path.exists() {
        anyhow::bail!("路径不存在: {}", path.display());
    }
    let now = toolkit_platform::now_ms();
    let mut tool = Tool::from_path(&path, now)?;
    if let Some(n) = name {
        tool.name = n;
    }
    if let Some(v) = version {
        tool.version = Some(v);
        tool.version_src = Some("manual".to_string());
    }
    if let Some(d) = desc {
        tool.desc_short = Some(d);
        tool.desc_src = Some("manual".to_string());
    }
    let key = tool.path_key.clone();
    store.upsert_one(tool)?;
    let got = store.get_by_path_key(&key)?.context("写入后读取失败")?;
    println!(
        "已登记 #{} {} v{} — {}",
        got.id.map(|i| i.to_string()).unwrap_or_else(|| "-".into()),
        got.name,
        got.version.unwrap_or_else(|| "-".into()),
        got.path.unwrap_or_default()
    );
    Ok(())
}

fn scan(
    store: &Store,
    paths: Vec<PathBuf>,
    depth: Option<usize>,
    force: bool,
    dry_run: bool,
    env_mode: bool,
) -> Result<()> {
    if paths.is_empty() {
        anyhow::bail!("请至少给一个目录，例如：toolkit scan \"C:\\Program Files\"");
    }

    let opts = ScanOptions {
        max_depth: if env_mode { Some(1) } else { depth },
        force,
        dry_run,
        // 规则存在 settings.scan.ignore（GUI 里可编辑），CLI 与 GUI 共用同一份
        ignore: toolkit_discover::ignore::load(store),
        ..Default::default()
    };
    let kind = if env_mode {
        RootKind::PathEnv
    } else {
        RootKind::Dir
    };

    let mut grand = ScanStats::default();
    let mut grand_ms: u128 = 0;

    for raw in &paths {
        let p = std::path::absolute(raw).unwrap_or_else(|_| raw.clone());
        if !p.is_dir() {
            eprintln!("跳过（不是目录）: {}", p.display());
            continue;
        }
        let t0 = std::time::Instant::now();
        let last_tick = std::cell::Cell::new(t0);
        let stats = scan_path(store, &p, kind, &opts, |s| {
            if last_tick.get().elapsed().as_millis() >= 400 {
                eprint!(
                    "\r    seen={:<7} probed={:<7} tools={:<6} cached={:<7}",
                    s.seen, s.probed, s.tools_found, s.skipped_cached
                );
                last_tick.set(std::time::Instant::now());
            }
        })?;
        let ms = t0.elapsed().as_millis();
        eprint!("\r{}\r", " ".repeat(72));

        println!(
            "{:<52} seen {:<6} tools {:<5} cached {:<6} {} ms",
            truncate(&p.display().to_string(), 50),
            stats.seen,
            stats.tools_found,
            stats.skipped_cached,
            ms
        );
        if stats.errors > 0 {
            eprintln!("    ! {} 个文件读/解析失败（已跳过）", stats.errors);
        }

        grand.seen += stats.seen;
        grand.ignored += stats.ignored;
        grand.skipped_cached += stats.skipped_cached;
        grand.probed += stats.probed;
        grand.tools_found += stats.tools_found;
        grand.errors += stats.errors;
        grand_ms += ms;
    }

    println!();
    println!(
        "合计 {} 个文件 → 探测 {}（跳缓存 {}）→ 工具 {}，失败 {}，耗时 {} ms",
        grand.seen, grand.probed, grand.skipped_cached, grand.tools_found, grand.errors, grand_ms
    );
    if grand.probed > 0 && grand_ms > 0 {
        println!(
            "吞吐 {:.0} 探测/秒",
            grand.probed as f64 * 1000.0 / grand_ms as f64
        );
    }
    if dry_run {
        println!("(dry-run：本次未写入数据库)");
    } else {
        let pending = store.count_review(toolkit_core::ReviewState::Pending)?;
        let confirmed = store.count_review(toolkit_core::ReviewState::Confirmed)?;
        println!("库内：已确认 {confirmed} 条 / 待确认 {pending} 条");
        if pending > 0 {
            println!("草稿不会出现在搜索结果里 —— 用 `toolkit review` 逐条确认。");
        }
    }
    Ok(())
}

fn print_list(hits: &[toolkit_core::model::ToolSummary]) {
    if hits.is_empty() {
        println!("(无结果)");
        return;
    }
    println!(
        "{:>5}  {:<8} {:<10} {:<28} 路径",
        "ID", "类型", "版本", "名称"
    );
    for h in hits {
        println!(
            "{:>5}  {:<8} {:<10} {:<28} {}",
            h.id,
            h.kind.as_str(),
            h.version.as_deref().unwrap_or("-"),
            truncate(&h.name, 26),
            truncate(h.path.as_deref().unwrap_or(""), 60),
        );
    }
}

fn truncate(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    let mut out: String = chars[..n.saturating_sub(1)].iter().collect();
    out.push('…');
    out
}

fn demo(store: &Store, count: usize) -> Result<()> {
    let samples = [
        ("解压工具", "支持 7z/zip/rar 的解压缩与归档管理"),
        ("串口调试助手", "串口通信调试与协议分析"),
        ("版本控制客户端", "Git 图形化版本管理工具"),
        ("图片压缩器", "批量无损压缩图片体积"),
        ("数据库管理器", "SQLite / MySQL 数据库浏览与查询"),
        ("终端模拟器", "多标签终端与 SSH 会话管理"),
        ("Git", "分布式版本控制系统命令行"),
        ("7-Zip", "高压缩率归档工具"),
        ("Node.js", "JavaScript 运行时"),
        ("Python", "通用脚本语言解释器"),
    ];
    let now = toolkit_platform::now_ms();
    let mut tools: Vec<Tool> = Vec::with_capacity(count);
    for i in 0..count {
        let (base, desc) = samples[i % samples.len()];
        let name = format!("{base}{i:05}");
        let path = format!("C:\\Demo\\{name}\\{name}.exe");
        let mut t = Tool::from_path(std::path::Path::new(&path), now)?;
        t.name = name.clone();
        t.desc_short = Some(format!("{desc}（示例 #{i}）"));
        t.desc_long = Some(format!(
            "这是 {name} 的示例长描述，用于验证 FTS 检索与列表渲染。"
        ));
        t.version = Some(format!("{}.{}.{}", i % 5 + 1, i % 20, i % 50));
        t.vendor = Some(
            if i % 2 == 0 {
                "示例软件"
            } else {
                "Demo Inc."
            }
            .to_string(),
        );
        t.use_score = (i % 100) as f64 / 100.0;
        t.launch_count = (i % 30) as i64;
        tools.push(t);
    }

    let t0 = std::time::Instant::now();
    let mut written = 0;
    for chunk in tools.chunks(500) {
        store.upsert_many(chunk.to_vec())?;
        written += chunk.len();
    }
    let ms = t0.elapsed().as_millis();
    let total = store.count()?;
    println!(
        "写入 {written} 条 → 库内共 {total} 条，耗时 {ms} ms（{:.0} 条/秒）",
        if ms > 0 {
            written as f64 * 1000.0 / ms as f64
        } else {
            0.0
        }
    );

    for q in ["解压", "串口调试", "git", "数据库管理器00001"] {
        let t1 = std::time::Instant::now();
        let n = store.search(&query::parse(q))?.len();
        println!(
            "  检索 {q:<14} 命中 {n:<4} {:.2} ms",
            t1.elapsed().as_micros() as f64 / 1000.0
        );
    }
    Ok(())
}

fn backup(store: &Store, data: &DataDir, out: Option<PathBuf>) -> Result<()> {
    let out = out.unwrap_or_else(|| {
        data.backup_dir()
            .join(format!("toolkit-{}.db", toolkit_platform::now_ms()))
    });
    let p = store.backup(&out)?;
    let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    println!("已备份 → {}（{}）", p.display(), human_bytes(bytes));
    Ok(())
}

fn reset(store: &Store, yes: bool) -> Result<()> {
    if !yes {
        anyhow::bail!("这会清空全部工具记录，确认请加 --yes");
    }
    let n = store.count()?;
    store.wipe_tools()?;
    println!("已清空 {n} 条工具记录");
    Ok(())
}

fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

// ── M2：自动发现 / 启动 / 来源查看 ────────────────────────────────────────

fn discover(
    store: &Store,
    registry: bool,
    app_paths: bool,
    path: bool,
    start_menu: bool,
    apps: bool,
    dry_run: bool,
) -> Result<()> {
    let all = !registry && !app_paths && !path && !start_menu && !apps;
    let mut total_tools = 0u64;
    // 用"待确认条数的增量"来报新增，才是用户能核对的口径
    let pending_before = if dry_run {
        0
    } else {
        store.count_review(toolkit_core::ReviewState::Pending)?
    };

    if all || registry {
        println!("扫描卸载信息表（HKLM/HKCU + WOW6432Node）…");
        let st = toolkit_discover::registry::scan_uninstall(store, dry_run, |_| {})?;
        println!(
            "  条目 {} → 工具 {}（跳过 {}，无可用路径 {}）→ 来源 {}，{} ms",
            st.entries, st.tools, st.skipped, st.no_path, st.sources, st.elapsed_ms
        );
        total_tools += st.tools;
    }
    if all || app_paths {
        println!("扫描 App Paths…");
        let st = toolkit_discover::registry::scan_app_paths(store, dry_run, |_| {})?;
        println!(
            "  条目 {} → 工具 {}，{} ms",
            st.entries, st.tools, st.elapsed_ms
        );
        total_tools += st.tools;
    }
    if all || start_menu {
        println!("扫描开始菜单快捷方式（.lnk）…");
        let st = toolkit_discover::start_menu::scan_start_menu(store, dry_run, |_| {})?;
        println!(
            "  快捷方式 {} → 解析出目标 {} / 降级启动 {}（跳过 {}）→ 工具 {}，{} ms",
            st.links, st.resolved, st.fallback, st.skipped, st.tools, st.elapsed_ms
        );
        total_tools += st.tools;
    }
    if all || apps {
        println!("扫描开始菜单 App 列表（含 UWP）…");
        let st = toolkit_discover::appx::scan_start_apps(store, dry_run, |_| {})?;
        if !st.available {
            println!("  PowerShell/Get-StartApps 不可用，跳过（不影响其它来源）");
        } else {
            println!(
                "  条目 {} → UWP {} / 桌面 {} / 打包 {}（跳过 {}）→ 工具 {}，{} ms",
                st.items, st.uwp, st.desktop, st.packaged, st.skipped, st.tools, st.elapsed_ms
            );
        }
        total_tools += st.tools;
    }
    if all || path {
        println!("扫描 %PATH% 目录…");
        let opts = toolkit_discover::ScanOptions {
            dry_run,
            ignore: toolkit_discover::ignore::load(store),
            ..Default::default()
        };
        let st = toolkit_discover::scan_path_env(store, &opts, dry_run, |_| {})?;
        println!(
            "  文件 {} → 工具 {}（清音 {}，跳缓存 {}），{} ms",
            st.seen, st.tools_found, st.noise, st.skipped_cached, st.elapsed_ms
        );
        total_tools += st.tools_found;
    }

    if dry_run {
        println!("\n(dry-run：未写入数据库)");
        return Ok(());
    }
    let pending = store.count_review(toolkit_core::ReviewState::Pending)?;
    let confirmed = store.count_review(toolkit_core::ReviewState::Confirmed)?;
    let added = (pending - pending_before).max(0);
    let merged = total_tools as i64 - added;
    print!("\n本次新增草稿 {added} 条");
    if merged > 0 {
        print!("（发现 {total_tools} 项，其中 {merged} 项因路径重复已合并到已有记录）");
    }
    println!();
    println!("库内：已确认 {confirmed} 条 / 待确认 {pending} 条");
    if pending > 0 {
        println!(
            "用 `toolkit review` 逐条确认，或用 `toolkit review --accept-all --source registry`。"
        );
    }
    Ok(())
}

fn launch(store: &Store, key: &str, args: Vec<String>, capture: bool, dry_run: bool) -> Result<()> {
    let tool = wizard::resolve_tool(store, key)?;
    let line = toolkit_launch::preview(&tool.launch_spec, &args);

    println!("工具   {}（#{}）", tool.name, tool.id.unwrap_or(0));
    println!("命令行 {line}");
    if let Some(cwd) = &tool.launch_spec.cwd {
        println!("工作目录 {cwd}");
    }
    if dry_run {
        println!("\n(--dry-run：未执行)");
        return Ok(());
    }

    let out = toolkit_launch::run(Some(store), &tool, &args, capture)?;
    if out.captured {
        if !out.stdout.is_empty() {
            print!("{}", out.stdout);
        }
        if !out.stderr.is_empty() {
            eprint!("{}", out.stderr);
        }
        println!(
            "\n退出码 {:?}，耗时 {} ms",
            out.exit_code,
            out.duration_ms.unwrap_or(0)
        );
        if out.exit_code.unwrap_or(0) != 0 {
            std::process::exit(out.exit_code.unwrap_or(1));
        }
    } else if let Some(pid) = out.pid {
        println!("\n已启动，pid={pid}");
    }
    Ok(())
}

fn sources(store: &Store, key: &str) -> Result<()> {
    let tool = wizard::resolve_tool(store, key)?;
    let id = tool.id.unwrap_or(0);
    let list = store.list_sources(id)?;
    println!("{}（#{}）", tool.name, id);
    if list.is_empty() {
        println!("  没有记录到安装来源。");
        println!("  提示：`toolkit discover` 会从注册表顺手补上；手工添加的工具没有来源。");
        return Ok(());
    }
    // 中文双宽：表头列宽要比数据列少「汉字数」
    println!("  {:<8} {:<4} {:<6} 来源引用", "渠道", "等级", "置信度");
    for s in list {
        println!(
            "  {:<10} {:<6} {:<8.2} {}",
            s.channel,
            s.tier,
            s.confidence,
            s.reference.clone().unwrap_or_else(|| "-".into())
        );
        if let Some(u) = &s.uninstall_ref {
            println!("             卸载: {u}");
        }
        if let Some(n) = &s.note {
            println!("             说明: {n}");
        }
    }
    println!("\n等级说明：A 包管理器可复现 / B 官方 URL / C 便携包 / D msi·商店 / E 仅人工");
    Ok(())
}

// ── M2.5：换机还原 ────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn restore(
    store: &Store,
    only: Option<String>,
    tier: Option<String>,
    manual_only: bool,
    include_present: bool,
    yes: bool,
    resume: Option<i64>,
    offline: bool,
) -> Result<()> {
    let adapters = toolkit_install::adapters::detect_adapters();
    if resume.is_none() {
        if adapters.is_empty() {
            println!("本机没有可用的包管理器（winget / scoop / choco 都没探测到）");
            println!("下面的计划里所有可自动安装项都会失败 —— 建议先只出人工清单。");
        } else {
            let names: Vec<&str> = adapters.iter().map(|a| a.channel()).collect();
            println!("可用包管理器：{}", names.join(", "));
        }
    }

    let opts = toolkit_install::ExecOptions {
        dry_run: !yes,
        stop_on_error: false,
    };

    if let Some(run_id) = resume {
        println!("续跑还原运行 #{run_id}（只处理 pending 项）…\n");
        let sum = toolkit_install::resume(store, run_id, &adapters, &opts, |item, out| {
            print_restore_item(item, out);
        })?;
        println!("\n{}", sum.line());
        return Ok(());
    }

    let filter = toolkit_install::PlanFilter {
        only,
        tier_max: tier.as_deref().and_then(|t| t.chars().next()),
        include_present,
        manual_only,
        prefer_local: offline,
    };
    if offline {
        println!("离线模式：只使用 data/pkgs 下已缓存的安装包");
    }
    let plan = toolkit_install::build_plan(store, &filter)?;
    if plan.items.is_empty() {
        println!("没有需要还原的工具（库里已确认的工具都在这台机器上？）。");
        return Ok(());
    }

    println!("\n{}", plan.summary());
    if let Some((t, n)) = plan.tier_histogram().first() {
        let mut s = format!("可自动安装按等级：{t} {n}");
        for (t2, n2) in plan.tier_histogram().iter().skip(1) {
            s.push_str(&format!(" · {t2} {n2}"));
        }
        println!("{s}");
    }
    println!();

    for item in &plan.items {
        print_restore_item(item, None);
    }

    if !yes {
        println!("\n(仅出计划，未执行。加 --yes 才会真的安装。)");
        return Ok(());
    }
    if plan.count(toolkit_install::Action::Install) == 0 {
        println!("\n没有可自动安装的项 —— 上面「人工」列表需要你自己装。");
        return Ok(());
    }

    println!("\n开始执行…");
    let sum = toolkit_install::execute(store, &plan, &adapters, &opts, |item, out| {
        if let Some(o) = out {
            let mark = if o.ok { "✔" } else { "✘" };
            println!(
                "  {mark} {:<24} {}",
                truncate(&item.name, 22),
                o.command_line
            );
        }
    })?;
    println!("\n{}", sum.line());
    if let Some(id) = sum.run_id {
        println!("运行记录 #{id}（中断可用 `toolkit restore --resume {id}` 续跑）");
    }
    if sum.failed > 0 {
        println!(
            "有 {} 项失败，人工清单见上；用 `toolkit restore --manual-only` 可只看人工部分。",
            sum.failed
        );
    }
    Ok(())
}

fn print_restore_item(
    item: &toolkit_install::PlanItem,
    out: Option<&toolkit_install::AdapterOutcome>,
) {
    let act = match item.action {
        toolkit_install::Action::Install => "安装",
        toolkit_install::Action::Manual => "人工",
        toolkit_install::Action::Skip => "跳过",
    };
    let channel = item.channel.clone().unwrap_or_else(|| "-".into());
    let ver = item
        .resolved_version
        .clone()
        .or_else(|| item.recorded_version.clone())
        .unwrap_or_else(|| "-".into());
    if out.is_none() {
        println!(
            "  {act:<3} {:<2} {:<8} {:<22} {:<10} {}",
            item.tier,
            channel,
            truncate(&item.name, 20),
            truncate(&ver, 9),
            item.reason
        );
    }
}

fn export_manifest(store: &Store, data: &DataDir, out: Option<PathBuf>) -> Result<()> {
    let path = out.unwrap_or_else(|| data.root.join("manifest.json"));
    let m = toolkit_install::manifest::export(store)?;
    toolkit_install::manifest::write(&path, &m)?;
    println!("已导出 {} 个工具 → {}", m.tools.len(), path.display());
    let mut by_tier: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for t in &m.tools {
        *by_tier.entry(t.tier.clone()).or_default() += 1;
    }
    for (tier, n) in by_tier {
        println!("  等级 {tier}: {n} 个");
    }
    println!(
        "\n提示：这份清单可以进 git；换机后 `toolkit import --manifest <路径>` 即可把来源补回来。"
    );
    Ok(())
}

fn import_manifest(store: &Store, path: PathBuf) -> Result<()> {
    let m = toolkit_install::manifest::read(&path)
        .with_context(|| format!("读取清单失败: {}", path.display()))?;
    println!(
        "清单来自 {} / {}，导出时间 {}，共 {} 个工具",
        m.host.name,
        m.host.os,
        toolkit_platform::fmt_ms(m.exported),
        m.tools.len()
    );
    let rep = toolkit_install::manifest::import_sources(store, &m)?;
    println!(
        "\n匹配到 {} 个已有工具，补入来源 {} 条",
        rep.matched, rep.sources_added
    );
    if !rep.unmatched.is_empty() {
        println!(
            "未匹配 {} 个（库里没有同名/同 uid 的工具，未做任何改动）：",
            rep.unmatched.len()
        );
        for n in rep.unmatched.iter().take(20) {
            println!("  · {n}");
        }
    }
    Ok(())
}

// ── 图标提取（M1.5b）──────────────────────────────────────────────────────

fn icon(store: &Store, data: &DataDir, key: &str, out: Option<PathBuf>) -> Result<()> {
    if !toolkit_platform::icon::SUPPORTED {
        anyhow::bail!("当前平台不支持图标提取（仅 Windows）");
    }
    let tool = wizard::resolve_tool(store, key)?;
    let path = tool
        .path
        .clone()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or_else(|| anyhow::anyhow!("该工具没有可读取的本地文件（UWP/商店应用不提取图标）"))?;

    let bytes = toolkit_platform::icon::extract_bmp(&path, 32)
        .ok_or_else(|| anyhow::anyhow!("提取失败：{}", path.display()))?;
    let target = out.unwrap_or_else(|| data.icons_dir().join(format!("{}.bmp", tool.uid)));
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&target, &bytes)?;
    println!(
        "已提取 {} 的图标 → {}（{} 字节，32×32 BMP，已预乘深色底）",
        tool.name,
        target.display(),
        bytes.len()
    );
    Ok(())
}

// ── 离线包仓（docs/02 §3.2）───────────────────────────────────────────────

#[derive(Subcommand, Debug)]
enum PkgCmd {
    /// 列出已缓存的安装包
    List {
        #[arg(short, long, default_value_t = 200)]
        limit: usize,
    },
    /// 把本地已下载的安装包登记进包仓（无网/需手动下载时用）
    Import {
        /// 安装包路径（.msi/.exe/.zip）
        file: PathBuf,
        /// 关联到哪个工具（id 或名字）
        #[arg(long)]
        tool: Option<String>,
    },
    /// 下载某个工具的安装包进包仓
    Fetch {
        /// 工具 id 或名字
        tool: String,
        /// 直接给 URL（不给则用该工具记录的官网来源）
        #[arg(long)]
        url: Option<String>,
    },
    /// 重算所有缓存包的哈希，检查是否完好
    Verify,
    /// 清理缓存包
    Prune {
        /// 全清
        #[arg(long)]
        all: bool,
        /// 只清理没有关联工具的
        #[arg(long)]
        unlinked: bool,
        /// 只列出将删除的内容，不真删
        #[arg(long)]
        dry_run: bool,
    },
}

fn pkg(store: &Store, data: &DataDir, action: PkgCmd) -> Result<()> {
    let root = &data.root;
    match action {
        PkgCmd::List { limit } => {
            let rows = store.list_artifacts(limit)?;
            if rows.is_empty() {
                println!("包仓是空的。用 `toolkit pkg fetch <工具>` 或 `toolkit pkg import <文件>` 添加。");
                return Ok(());
            }
            let total = store.artifacts_total_bytes()?;
            // 中文按双宽显示：表头列宽要比数据列少"汉字数"
            println!(
                "{:>4}  {:<6} {:<8} {:>10}  文件名",
                "ID", "工具", "类型", "大小"
            );
            for a in &rows {
                println!(
                    "{:>4}  {:<8} {:<10} {:>10}  {}",
                    a.id,
                    a.tool_id
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "-".into()),
                    a.kind.clone().unwrap_or_else(|| "-".into()),
                    human_bytes(a.bytes.unwrap_or(0) as u64),
                    a.filename
                );
            }
            println!(
                "\n共 {} 个包，合计 {}（{}）",
                rows.len(),
                human_bytes(total as u64),
                toolkit_install::pkg_dir(root).display()
            );
            Ok(())
        }
        PkgCmd::Import { file, tool } => {
            let tool_id = match tool {
                Some(k) => Some(wizard::resolve_tool(store, &k)?.id.unwrap_or(0)),
                None => None,
            };
            let a = toolkit_install::store_file(store, root, &file, tool_id, None, "manual")?;
            println!(
                "已登记 #{} → {}（{}，sha256 {}…）",
                a.row.id,
                a.path.display(),
                human_bytes(a.row.bytes.unwrap_or(0) as u64),
                &a.row.sha256[..12]
            );
            if tool_id.is_none() {
                println!(
                    "提示：没关联工具，换机还原时不会自动用上它；可用 `--tool <工具>` 重新登记。"
                );
            }
            Ok(())
        }
        PkgCmd::Fetch { tool, url } => {
            let t = wizard::resolve_tool(store, &tool)?;
            let tool_id = t.id.context("工具没有 id")?;
            let url = match url {
                Some(u) => u,
                None => {
                    let srcs = store.list_sources(tool_id)?;
                    srcs.iter()
                        .filter_map(|s| s.reference.clone())
                        .find(|r| r.starts_with("http"))
                        .unwrap_or_else(|| {
                            String::from("") // 下面统一报错
                        })
                }
            };
            if url.is_empty() {
                anyhow::bail!(
                    "该工具没有记录可下载的 URL。请用 `--url <链接>` 指定，或先 `toolkit pkg import <本地文件>`"
                );
            }
            println!("下载 {} …", url);
            let a = toolkit_install::fetch(store, root, tool_id, &url)?;
            println!(
                "已缓存 #{} {}（{}）",
                a.row.id,
                a.path.display(),
                human_bytes(a.row.bytes.unwrap_or(0) as u64)
            );
            Ok(())
        }
        PkgCmd::Verify => {
            let results = toolkit_install::verify_all(store, root)?;
            if results.is_empty() {
                println!("包仓是空的，无需校验。");
                return Ok(());
            }
            let bad: Vec<_> = results.iter().filter(|(_, ok)| !ok).collect();
            for (a, ok) in &results {
                println!("  {} {}", if *ok { "✔" } else { "✘" }, a.filename);
            }
            println!("\n校验完成：{} 个包，{} 个有问题", results.len(), bad.len());
            if !bad.is_empty() {
                anyhow::bail!(
                    "有 {} 个包损坏或缺失（可 `pkg prune` 清理后重新缓存）",
                    bad.len()
                );
            }
            Ok(())
        }
        PkgCmd::Prune {
            all,
            unlinked,
            dry_run,
        } => {
            let mode = if all {
                toolkit_install::PruneMode::All
            } else if unlinked {
                toolkit_install::PruneMode::Unlinked
            } else {
                toolkit_install::PruneMode::Missing
            };
            let rep = toolkit_install::artifact::prune(store, root, mode, dry_run)?;
            if dry_run {
                println!(
                    "将删除 {} 个包，可释放 {}（未实际删除）",
                    rep.removed,
                    human_bytes(rep.freed_bytes.max(0) as u64)
                );
            } else {
                println!(
                    "已删除 {} 个包，释放 {}",
                    rep.removed,
                    human_bytes(rep.freed_bytes.max(0) as u64)
                );
            }
            Ok(())
        }
    }
}

// ── 文档索引（M3）─────────────────────────────────────────────────────────

#[derive(Subcommand, Debug)]
enum DocCmd {
    /// 发现工具旁边的文档并建立索引（默认只列出，加 --yes 才写入）
    Discover {
        /// 只处理这个工具（id 或名字）
        #[arg(long)]
        tool: Option<String>,
        /// 处理全部已确认工具
        #[arg(long)]
        all: bool,
        /// 同时抓取 `--help` 输出存成文档
        #[arg(long)]
        help_text: bool,
        /// 真的写入（不加则只预览）
        #[arg(long)]
        yes: bool,
    },
    /// 手动登记一篇文档（自动发现覆盖不到的手册/笔记，pdf·chm 只登记不抽正文）
    Add {
        /// 工具 id 或名字
        tool: String,
        /// 文档文件路径
        path: PathBuf,
        /// 覆盖显示标题（默认用文件名）
        #[arg(long)]
        title: Option<String>,
    },
    /// 列出已索引的文档
    List {
        #[arg(long)]
        tool: Option<String>,
        #[arg(short, long, default_value_t = 100)]
        limit: usize,
    },
    /// 全文检索文档（跨工具）
    Search {
        words: Vec<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// 查看文档元数据 + 正文开头
    Show { id: i64 },
    /// 打开文档（Windows 用默认程序）
    Open { id: i64 },
    /// 删除一篇文档索引
    Remove { id: i64 },
}

fn doccmd(store: &Store, data: &DataDir, action: DocCmd) -> Result<()> {
    match action {
        DocCmd::Discover {
            tool,
            all,
            help_text,
            yes,
        } => doc_discover(store, data, tool, all, help_text, yes),
        DocCmd::Add { tool, path, title } => {
            let t = wizard::resolve_tool(store, &tool)?;
            if !path.exists() {
                anyhow::bail!("文件不存在：{}", path.display());
            }
            let data_root = store.data_root()?;
            let id = toolkit_discover::docs::add_doc(store, &data_root, &t, &path, title.as_deref())?;
            let has_text = store.read_doc_text(id).is_some();
            println!(
                "已登记文档 #{id} → {}（{}）",
                path.display(),
                if has_text { "可全文检索" } else { "仅登记，无正文" }
            );
            Ok(())
        }
        DocCmd::List { tool, limit } => {
            let tid = match tool {
                Some(k) => Some(wizard::resolve_tool(store, &k)?.id.unwrap_or(0)),
                None => None,
            };
            let rows = store.list_docs(tid, limit)?;
            if rows.is_empty() {
                println!("还没有索引任何文档。用 `toolkit doc discover --all` 试试。");
                return Ok(());
            }
            println!(
                "{:>4}  {:<6} {:<8} {:<10} 标题",
                "ID", "工具", "类型", "正文"
            );
            for d in &rows {
                let has_text = toolkit_discover::docs::read_doc_text(&data.root, d.id).is_some();
                println!(
                    "{:>4}  {:<6} {:<8} {:<10} {}",
                    d.id,
                    d.tool_id
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "-".into()),
                    d.kind,
                    if has_text { "已抽取" } else { "仅登记" },
                    truncate(&d.title, 40)
                );
            }
            println!("\n共 {} 篇", rows.len());
            Ok(())
        }
        DocCmd::Search { words, limit } => {
            let mut q = query::parse(&words.join(" "));
            q.limit = limit;
            let t0 = std::time::Instant::now();
            let hits = store.search_docs(&q)?;
            if hits.is_empty() {
                println!("(没有命中)");
            }
            for h in &hits {
                println!(
                    "\n[{}] {} · {}  ({})",
                    h.doc_id,
                    truncate(&h.tool_name, 24),
                    truncate(&h.title, 40),
                    h.kind
                );
                if let Some(snip) = snippet(&data.root, h.doc_id, &words.join(" ")) {
                    println!("    …{snip}…");
                }
            }
            println!(
                "\n-- {} 篇，{:.2} ms",
                hits.len(),
                t0.elapsed().as_micros() as f64 / 1000.0
            );
            Ok(())
        }
        DocCmd::Show { id } => {
            let Some(d) = store.get_doc(id)? else {
                anyhow::bail!("文档 #{id} 不存在");
            };
            println!("标题   {}", d.title);
            println!(
                "类型   {}   工具 {}",
                d.kind,
                d.tool_id
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "-".into())
            );
            println!("位置   {}", d.uri);
            println!(
                "大小   {}   修改 {}",
                human_bytes(d.bytes.unwrap_or(0) as u64),
                d.mtime
                    .map(toolkit_platform::fmt_ms)
                    .unwrap_or_else(|| "-".into())
            );
            match toolkit_discover::docs::read_doc_text(&data.root, id) {
                Some(text) => {
                    println!("──────────────────────────────────────────");
                    for line in text.lines().take(40) {
                        println!("{line}");
                    }
                    let total = text.lines().count();
                    if total > 40 {
                        println!("…（共 {total} 行，只显示前 40 行）");
                    }
                }
                None => {
                    println!("\n（这类文档没有抽取正文：PDF/CHM 请用 `doc open` 交给系统程序打开）")
                }
            }
            Ok(())
        }
        DocCmd::Open { id } => {
            let Some(d) = store.get_doc(id)? else {
                anyhow::bail!("文档 #{id} 不存在");
            };
            if d.uri.starts_with("help://") {
                // --help 抓下来的：直接打印
                if let Some(text) = toolkit_discover::docs::read_doc_text(&data.root, id) {
                    print!("{text}");
                    return Ok(());
                }
            }
            #[cfg(windows)]
            {
                std::process::Command::new("cmd")
                    .args(["/c", "start", "", &d.uri])
                    .spawn()
                    .context("调用系统默认程序失败")?;
                println!("已用系统默认程序打开：{}", d.uri);
            }
            #[cfg(not(windows))]
            {
                println!("{}", d.uri);
            }
            Ok(())
        }
        DocCmd::Remove { id } => {
            store.delete_doc(id)?;
            let p = data.root.join("docs").join(format!("{id}.txt"));
            let _ = std::fs::remove_file(p);
            println!("已删除文档 #{id}");
            Ok(())
        }
    }
}

fn doc_discover(
    store: &Store,
    data: &DataDir,
    tool: Option<String>,
    all: bool,
    help_text: bool,
    yes: bool,
) -> Result<()> {
    // 目标工具集合
    let mut targets = Vec::new();
    if let Some(k) = tool {
        targets.push(wizard::resolve_tool(store, &k)?);
    } else if all {
        targets = store.list_confirmed(100_000)?;
    } else {
        anyhow::bail!("请用 `--tool <工具>` 指定一个，或用 `--all` 处理全部已确认工具");
    }

    let mut total_docs = 0u64;
    let mut total_text = 0u64;
    let mut with_docs = 0u64;
    for t in &targets {
        let cands = toolkit_discover::docs::candidates(t);
        if cands.is_empty() && !help_text {
            continue;
        }
        with_docs += 1;
        if !yes {
            println!("{}（{} 篇候选）", t.name, cands.len());
            for c in &cands {
                println!(
                    "   {:>8}  {}  {}",
                    c.kind,
                    human_bytes(std::fs::metadata(&c.path).map(|m| m.len()).unwrap_or(0) as u64),
                    c.path.display()
                );
            }
            continue;
        }
        let st = toolkit_discover::docs::index_tool_docs(store, &data.root, t, false)?;
        total_docs += st.indexed;
        total_text += st.text_docs;
        if help_text {
            if let Some(_id) = toolkit_discover::docs::index_help_text(store, &data.root, t)? {
                total_docs += 1;
                total_text += 1;
            }
        }
        if st.indexed > 0 {
            println!(
                "{}：索引 {} 篇（可全文检索 {} 篇）",
                t.name, st.indexed, st.text_docs
            );
        }
    }

    if !yes {
        println!(
            "\n以上为预览，共 {} 个工具。加 `--yes` 才会写入索引。",
            with_docs
        );
    } else {
        println!("\n完成：索引 {total_docs} 篇（其中 {total_text} 篇有正文可全文检索）");
        println!("试试 `toolkit doc search <关键词>`");
    }
    Ok(())
}

/// 从正文里截一段包含关键词的上下文
fn snippet(data_root: &std::path::Path, doc_id: i64, query: &str) -> Option<String> {
    let text = toolkit_discover::docs::read_doc_text(data_root, doc_id)?;
    let needle = query
        .split_whitespace()
        .next()
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    if needle.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    let idx = lower.find(&needle)?;
    let chars: Vec<char> = text.chars().collect();
    // 把字节位置换算成字符位置并不精确，这里用近似：按字符比例截取
    let approx = (idx as f64 / text.len().max(1) as f64 * chars.len() as f64) as usize;
    let start = approx.saturating_sub(40);
    let end = (approx + 80).min(chars.len());
    Some(
        chars[start..end]
            .iter()
            .collect::<String>()
            .replace('\n', " "),
    )
}

// ── AI 辅助（M4）──────────────────────────────────────────────────────────

#[derive(Subcommand, Debug)]
enum AiCmd {
    /// 查看 AI 配置与用量（Key 不会显示）
    Status,
    /// 配置 provider / key / 模型 / 每日预算
    Config {
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        /// 每日 token 上限（护栏）
        #[arg(long)]
        budget: Option<i64>,
        /// 清空已保存的 Key
        #[arg(long)]
        clear_key: bool,
    },
    /// 生成工具描述草稿（默认只打印，加 --yes 才写入）
    Describe {
        /// 工具 id 或名字；不给则配合 --all
        tool: Option<String>,
        /// 处理所有"没有描述"的已确认工具
        #[arg(long)]
        all: bool,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        /// 真的写入 desc_short（desc_src 标为 ai）
        #[arg(long)]
        yes: bool,
    },
    /// 自然语言检索：先翻译成 DSL，再由本地执行
    Search {
        words: Vec<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        /// 不调用模型，直接按关键词搜
        #[arg(long)]
        no_ai: bool,
    },
    /// 基于本地文档索引回答问题（带引用）
    Ask {
        words: Vec<String>,
        /// 检索几篇文档作为上下文
        #[arg(long, default_value_t = 3)]
        top_k: usize,
    },
}

fn aicmd(store: &Store, data: &DataDir, action: AiCmd) -> Result<()> {
    match action {
        AiCmd::Status => {
            let st = toolkit_ai::status(store)?;
            println!(
                "已配置     {}",
                if st.configured {
                    "是"
                } else {
                    "否（运行 `toolkit ai config --key <KEY>`）"
                }
            );
            println!("接口       {}", st.base_url);
            println!("模型       {}", st.model);
            println!("今日用量   {} / {} token", st.tokens_today, st.daily_budget);
            println!(
                "累计调用   {} 次（输入 {} / 输出 {} token）",
                st.calls, st.tokens_in, st.tokens_out
            );
            println!("缓存条目   {}（命中不发请求、不花钱）", st.cache_entries);
            Ok(())
        }
        AiCmd::Config {
            key,
            model,
            base_url,
            budget,
            clear_key,
        } => {
            if clear_key {
                store.set_setting("ai.api_key", "")?;
                println!("已清空 AI Key");
            }
            if let Some(k) = key {
                store.set_setting("ai.api_key", k.trim())?;
                println!("已保存 AI Key（存本地 settings 表；后续版本改用 DPAPI 加密）");
            }
            if let Some(m) = model {
                store.set_setting("ai.model", &m)?;
                println!("模型 → {m}");
            }
            if let Some(b) = base_url {
                store.set_setting("ai.base_url", &b)?;
                println!("接口 → {b}");
            }
            if let Some(n) = budget {
                store.set_setting("ai.daily_token_budget", &n.to_string())?;
                println!("每日预算 → {n} token");
            }
            Ok(())
        }
        AiCmd::Describe {
            tool,
            all,
            limit,
            yes,
        } => ai_describe(store, tool, all, limit, yes),
        AiCmd::Search {
            words,
            limit,
            no_ai,
        } => ai_search(store, &words.join(" "), limit, no_ai),
        AiCmd::Ask { words, top_k } => ai_ask(store, data, &words.join(" "), top_k),
    }
}

fn ai_describe(
    store: &Store,
    tool: Option<String>,
    all: bool,
    limit: usize,
    yes: bool,
) -> Result<()> {
    let cfg = toolkit_ai::load_config(store)?;
    if !cfg.configured() {
        anyhow::bail!("未配置 API Key：先运行 `toolkit ai config --key <KEY>`");
    }
    let targets: Vec<toolkit_core::Tool> = match tool {
        Some(k) => vec![wizard::resolve_tool(store, &k)?],
        None if all => {
            let mut missing: Vec<_> = store
                .list_confirmed(100_000)?
                .into_iter()
                .filter(|t| t.desc_short.is_none() || t.desc_src.as_deref() != Some("manual"))
                .collect();
            missing.truncate(limit);
            missing
        }
        None => anyhow::bail!("请给一个工具，或用 `--all` 处理没有描述的工具"),
    };
    if targets.is_empty() {
        println!("没有需要补描述的工具。");
        return Ok(());
    }

    let mut written = 0usize;
    for t in &targets {
        // 证据收集统一在 toolkit_ai::tasks::collect_evidence（与 GUI 同一套）
        let ev_owned = toolkit_ai::tasks::collect_evidence(store, t);
        let ev = ev_owned.as_evidence();
        let draft = toolkit_ai::tasks::describe(store, &cfg, t, &ev, false)?;
        let flag = if draft.degraded {
            "（降级：模型输出非 JSON）"
        } else {
            ""
        };
        println!(
            "{}  →  {}{}\n   详述：{}\n   依据：{}\n   标签：{}   分类：{}",
            truncate(&t.name, 28),
            draft.desc_short,
            flag,
            draft.desc_long.as_deref().unwrap_or("-"),
            draft.basis.as_deref().unwrap_or("-"),
            if draft.tags.is_empty() {
                "-".to_string()
            } else {
                draft.tags.join(", ")
            },
            draft.category.clone().unwrap_or_else(|| "-".into())
        );
        if yes {
            let mut updated = t.clone();
            updated.desc_short = Some(draft.desc_short.clone());
            if let Some(long) = draft.desc_long.clone() {
                updated.desc_long = Some(long);
            }
            updated.desc_src = Some("ai".to_string());
            if !draft.tags.is_empty() {
                let mut map = match updated.extra.take() {
                    Some(serde_json::Value::Object(m)) => m,
                    _ => serde_json::Map::new(),
                };
                map.insert(
                    "ai_tags".into(),
                    serde_json::Value::Array(
                        draft
                            .tags
                            .iter()
                            .map(|s| serde_json::Value::String(s.clone()))
                            .collect(),
                    ),
                );
                updated.extra = Some(serde_json::Value::Object(map));
            }
            store.upsert_one(updated)?;
            written += 1;
        }
    }
    if yes {
        println!("\n已写入 {written} 条描述（desc_src=ai）。不满意可再手改，或 `--yes` 重跑覆盖。");
    } else {
        println!("\n以上为草稿，未写入。确认后加 `--yes` 写入。");
    }
    Ok(())
}

fn ai_search(store: &Store, query: &str, limit: usize, no_ai: bool) -> Result<()> {
    let dsl = if no_ai {
        toolkit_ai::tasks::fallback_dsl(query)
    } else {
        let cfg = toolkit_ai::load_config(store)?;
        if !cfg.configured() {
            println!("（未配置 AI，退化为关键词检索）");
            toolkit_ai::tasks::fallback_dsl(query)
        } else {
            match toolkit_ai::tasks::nl_to_dsl(store, &cfg, query) {
                Ok((dsl, degraded)) => {
                    if degraded {
                        println!("（模型输出不可用，退化为关键词）");
                    }
                    dsl
                }
                Err(e) => {
                    println!("（AI 调用失败：{e}；退化为关键词检索）");
                    toolkit_ai::tasks::fallback_dsl(query)
                }
            }
        }
    };
    println!("查询 DSL：{dsl}\n");
    let mut q = query::parse(&dsl);
    q.limit = limit;
    // 让 NL 检索能看到草稿（否则"我刚扫的东西"搜不到会显得很蠢）
    q.review = toolkit_core::query::ReviewFilter::All;
    let hits = store.search(&q)?;
    print_list(&hits);
    Ok(())
}

fn ai_ask(store: &Store, data: &DataDir, question: &str, top_k: usize) -> Result<()> {
    let cfg = toolkit_ai::load_config(store)?;
    if !cfg.configured() {
        anyhow::bail!("未配置 API Key：先运行 `toolkit ai config --key <KEY>`（文档问答需要模型）");
    }
    let ans = toolkit_ai::tasks::ask(store, &cfg, &data.root, question, top_k)?;
    println!("{}", ans.text);
    if !ans.citations.is_empty() {
        println!("\n引用：");
        for h in &ans.citations {
            println!(
                "  [{}] {} · {}（{}）",
                h.doc_id,
                truncate(&h.tool_name, 20),
                truncate(&h.title, 36),
                h.kind
            );
        }
        println!("\n用 `toolkit doc show <id>` 看原文。");
    }
    if ans.cached {
        println!("（命中本地缓存，未产生费用）");
    }
    Ok(())
}
