//! 性能基准：写入吞吐 / 检索延迟 / 库打开耗时。
//!
//! 在临时目录里跑，不污染你的真实数据；`--enforce` 时超阈值返回非 0，可进 CI。

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use toolkit_core::model::Tool;
use toolkit_core::query;
use toolkit_platform::portable::{DataDir, Mode};
use toolkit_store::Store;

/// 阈值（release 构建，SSD）
const MIN_WRITE_PER_SEC: f64 = 3000.0;
const MAX_SEARCH_P95_MS: f64 = 60.0;
const MAX_OPEN_MS: f64 = 500.0;

const SAMPLES: &[(&str, &str)] = &[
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

const QUERIES: &[&str] = &[
    "解压",
    "串口调试",
    "git",
    "数据库管理器00001",
    "kind:cli",
    "压缩",
    "7z",
    "review:all 终端",
];

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub fn run(tools: usize, rounds: usize, enforce: bool, json: Option<PathBuf>) -> Result<()> {
    let stamp = toolkit_platform::now_ms();
    let dir = std::env::temp_dir().join(format!("tk-bench-{stamp}"));
    let data = DataDir {
        root: dir.clone(),
        mode: Mode::Overridden,
        reason: "bench".to_string(),
    };
    println!("基准目录 {}", dir.display());

    // 1) 首次打开（建库 + 迁移）
    let t = Instant::now();
    let store = Store::open(&data)?;
    let open_ms = t.elapsed().as_secs_f64() * 1000.0;

    // 2) 批量写入
    let mut batch: Vec<Tool> = Vec::with_capacity(500);
    let t = Instant::now();
    for i in 0..tools {
        let (base, desc) = SAMPLES[i % SAMPLES.len()];
        let name = format!("{base}{i:05}");
        let path = format!("C:\\Bench\\{name}\\{name}.exe");
        let mut tool = Tool::from_path(std::path::Path::new(&path), stamp + i as i64)?;
        tool.name = name;
        tool.desc_short = Some(format!("{desc}（基准 #{i}）"));
        tool.version = Some(format!("{}.{}.{}", i % 5 + 1, i % 20, i % 50));
        tool.vendor = Some("Bench".to_string());
        batch.push(tool);
        if batch.len() == 500 {
            store.upsert_many(std::mem::take(&mut batch))?;
        }
    }
    if !batch.is_empty() {
        store.upsert_many(batch)?;
    }
    let insert_ms = t.elapsed().as_secs_f64() * 1000.0;
    let per_sec = tools as f64 / (insert_ms / 1000.0);

    // 3) 关闭后重新打开（≈冷启动里"打开库"那部分）
    drop(store);
    let t = Instant::now();
    let store = Store::open(&data)?;
    let reopen_ms = t.elapsed().as_secs_f64() * 1000.0;

    // 4) 检索延迟
    let mut all: Vec<f64> = Vec::new();
    for q in QUERIES {
        let sq = query::parse(q);
        for _ in 0..rounds {
            let t = Instant::now();
            let _ = store.search(&sq)?;
            all.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    all.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (p50, p95, max) = (pct(&all, 0.5), pct(&all, 0.95), pct(&all, 1.0));

    let db_bytes = std::fs::metadata(data.db_path())
        .map(|m| m.len())
        .unwrap_or(0);
    let count = store.count()?;
    drop(store);

    println!();
    println!("工具数           {count}");
    println!("首次打开(建库)    {open_ms:.1} ms");
    println!("写入 {tools} 条     {insert_ms:.0} ms（{per_sec:.0} 条/秒）");
    println!("重开库(冷启动)    {reopen_ms:.1} ms");
    println!(
        "检索 p50/p95/max  {p50:.1} / {p95:.1} / {max:.1} ms（{} 次）",
        all.len()
    );
    println!(
        "库大小           {:.1} MB",
        db_bytes as f64 / 1024.0 / 1024.0
    );

    // 5) 阈值判定
    let mut failures = Vec::new();
    if per_sec < MIN_WRITE_PER_SEC {
        failures.push(format!(
            "写入吞吐 {per_sec:.0} < {MIN_WRITE_PER_SEC:.0} 条/秒"
        ));
    }
    if p95 > MAX_SEARCH_P95_MS {
        failures.push(format!("检索 p95 {p95:.1} > {MAX_SEARCH_P95_MS:.0} ms"));
    }
    if reopen_ms > MAX_OPEN_MS {
        failures.push(format!("重开库 {reopen_ms:.1} > {MAX_OPEN_MS:.0} ms"));
    }

    if let Some(out) = json {
        let v = serde_json::json!({
            "tools": count,
            "write_per_sec": per_sec.round(),
            "insert_ms": insert_ms.round(),
            "open_ms": open_ms,
            "reopen_ms": reopen_ms,
            "search_p50_ms": p50,
            "search_p95_ms": p95,
            "search_max_ms": max,
            "search_samples": all.len(),
            "db_bytes": db_bytes,
            "failures": failures,
        });
        std::fs::write(&out, serde_json::to_string_pretty(&v)?)?;
        println!("\nJSON 结果 → {}", out.display());
    }

    let _ = std::fs::remove_dir_all(&dir);

    if failures.is_empty() {
        println!("\n✔ 全部指标在阈值内");
        Ok(())
    } else {
        println!("\n✘ 未达标：");
        for f in &failures {
            println!("  · {f}");
        }
        if enforce {
            std::process::exit(1);
        }
        Ok(())
    }
}
