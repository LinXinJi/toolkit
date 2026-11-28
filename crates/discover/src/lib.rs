//! 目录扫描器 + 增量指纹。
//!
//! 三段流水线（见 docs/01 §2）：
//! ```text
//! walk（单线程，IO 密集，边走边比对指纹）
//!   → probe（rayon 并行，CPU/IO 混合）
//!     → store（单写者 actor，批量事务）
//! ```
//! 指纹比对用"预载 HashMap + size/mtime"：5 万文件如果逐条查库，光查询就赢了。
//! 命中的文件直接跳过，二次扫描能做到接近 0 探测开销。

pub mod appx;
pub mod docs;
pub mod ignore;
pub mod registry;
pub mod start_menu;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use toolkit_core::model::{Tool, ToolKind, ToolStatus};
use toolkit_core::path_key;
use toolkit_store::{repo::CacheRow, ScanOutcome, Store};

pub use toolkit_store::Result;

/// 扫描根的语义：普通目录 / PATH 目录（只认直接子项）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    Dir,
    PathEnv,
}

impl RootKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RootKind::Dir => "dir",
            RootKind::PathEnv => "path_env",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub max_depth: Option<usize>,
    /// 忽略指纹缓存，全部重新探测
    pub force: bool,
    /// 每批并行探测的文件数（也是写事务的粒度）
    pub batch: usize,
    /// 噪音过滤规则：目录名 / 文件名 / 路径前缀（见 discover::ignore）
    pub ignore: ignore::IgnoreRules,
    /// 只统计不写库
    pub dry_run: bool,
    /// 取消令牌：置位后尽快停止遍历（GUI 的"取消"按钮用）
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            max_depth: None,
            force: false,
            batch: 500,
            ignore: ignore::IgnoreRules::default(),
            dry_run: false,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScanStats {
    /// 遍历到的文件总数
    pub seen: u64,
    /// 扩展名不感兴趣，跳过
    pub ignored: u64,
    /// 命中忽略规则（清音），未探测
    pub noise: u64,
    /// 指纹命中，未探测
    pub skipped_cached: u64,
    /// 实际探测了 PE 头的文件
    pub probed: u64,
    /// 探测成功并写入的工具数
    pub tools_found: u64,
    /// 解析失败（坏文件/权限）
    pub errors: u64,
    pub tools_added: u64,
    pub tools_updated: u64,
    pub elapsed_ms: u128,
    /// 是否被取消（遍历中途退出）
    pub cancelled: bool,
}

impl ScanStats {
    pub fn note(&self) -> String {
        format!(
            "seen={} ignored={} noise={} cached={} probed={} tools={} err={} {}ms{}",
            self.seen,
            self.ignored,
            self.noise,
            self.skipped_cached,
            self.probed,
            self.tools_found,
            self.errors,
            self.elapsed_ms,
            if self.cancelled { " cancelled" } else { "" }
        )
    }
}

struct Candidate {
    key: String,
    path: PathBuf,
    size: i64,
    mtime: i64,
}

/// 我们关心的工具扩展名。`.lnk` 要等 M2 的 IShellLink 解析，先不纳入。
fn is_tool_file(p: &Path) -> bool {
    matches!(
        p.extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .as_deref(),
        Some("exe") | Some("com") | Some("bat") | Some("cmd") | Some("ps1")
    )
}

pub fn scan_path(
    store: &Store,
    root: &Path,
    kind: RootKind,
    opts: &ScanOptions,
    mut on_progress: impl FnMut(&ScanStats),
) -> Result<ScanStats> {
    let started = std::time::Instant::now();
    let mut stats = ScanStats::default();

    let root_display = root.display().to_string();
    let root_id = if opts.dry_run {
        -1
    } else {
        store.ensure_root(&root_display, kind.as_str())?
    };
    let scan_id = if opts.dry_run {
        0
    } else {
        store.begin_scan(kind.as_str())?
    };

    // 指纹预载：一次读，后面全在内存里比
    let cache: HashMap<String, (i64, i64)> = if opts.dry_run || opts.force {
        HashMap::new()
    } else {
        store.load_cache(root_id)?
    };
    tracing::info!(
        root = %root_display,
        cache = cache.len(),
        "开始扫描"
    );

    let now = toolkit_platform_now();
    let source_label = format!("scan:{root_display}");
    let depth = match kind {
        RootKind::PathEnv => Some(1),
        RootKind::Dir => opts.max_depth,
    };

    let mut walker = walkdir::WalkDir::new(root).follow_links(false).min_depth(0);
    if let Some(d) = depth {
        walker = walker.max_depth(d);
    }

    let mut tools: Vec<Tool> = Vec::with_capacity(opts.batch);
    let mut cache_rows: Vec<CacheRow> = Vec::with_capacity(opts.batch);
    let mut candidates: Vec<Candidate> = Vec::with_capacity(opts.batch);

    // 注意：这里必须是"函数 + 显式传入回调"，不能是捕获 on_progress 的闭包——
    // 遍历循环里也要调用 on_progress，闭包捕获会导致 FnMut 借用冲突
    fn flush<F>(
        store: &Store,
        dry_run: bool,
        scan_id: i64,
        tools: &mut Vec<Tool>,
        cache_rows: &mut Vec<CacheRow>,
        stats: &mut ScanStats,
        on_progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&ScanStats),
    {
        if !tools.is_empty() || !cache_rows.is_empty() {
            if !dry_run {
                store.upsert_batch(std::mem::take(tools), std::mem::take(cache_rows))?;
                // 进度落库：崩了也能从 scans.note 看出停在哪儿
                let _ = store.scan_mark(scan_id, stats.note());
            } else {
                tools.clear();
                cache_rows.clear();
            }
        }
        on_progress(stats);
        Ok(())
    }

    let iter = walker.into_iter().filter_entry(|e| {
        if e.depth() == 0 || !e.file_type().is_dir() {
            return true;
        }
        let name = e.file_name().to_string_lossy();
        // 目录名命中规则 → 整棵子树不遍历（conda 的 site-packages 就死在这）
        !opts.ignore.matches_dir(&name)
    });

    // 遍历阶段也要按时间上报：只在"凑够 500 个候选"时才回调，会让
    // 大目录（文件多但可执行文件少）看起来完全卡住
    let mut last_tick = std::time::Instant::now();

    for entry in iter {
        // 每 250ms 上报一次真实进度，并检查取消
        if last_tick.elapsed().as_millis() >= 250 {
            if let Some(flag) = &opts.cancel {
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    stats.cancelled = true;
                    break;
                }
            }
            stats.elapsed_ms = started.elapsed().as_millis();
            on_progress(&stats);
            last_tick = std::time::Instant::now();
        }
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                stats.errors += 1;
                tracing::debug!(error = %e, "遍历出错");
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        stats.seen += 1;
        let path = entry.path();
        if !is_tool_file(path) {
            stats.ignored += 1;
            continue;
        }
        // 文件名命中规则 → 不探测、不入队（activate.bat / unins000.exe 这类）
        let file_name = entry.file_name().to_string_lossy().to_string();
        if opts.ignore.matches_name(&file_name) {
            stats.noise += 1;
            continue;
        }

        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => {
                stats.errors += 1;
                continue;
            }
        };
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let key = path_key(path);

        if !opts.force {
            if let Some(&(cs, cm)) = cache.get(&key) {
                if cs == size && cm == mtime {
                    stats.skipped_cached += 1;
                    continue;
                }
            }
        }

        candidates.push(Candidate {
            key,
            path: path.to_path_buf(),
            size,
            mtime,
        });

        if candidates.len() >= opts.batch {
            probe_batch(
                &candidates,
                root_id,
                &source_label,
                now,
                &mut tools,
                &mut cache_rows,
                &mut stats,
            );
            candidates.clear();
            flush(
                store,
                opts.dry_run,
                scan_id,
                &mut tools,
                &mut cache_rows,
                &mut stats,
                &mut on_progress,
            )?;
        }
    }
    if !candidates.is_empty() {
        probe_batch(
            &candidates,
            root_id,
            &source_label,
            now,
            &mut tools,
            &mut cache_rows,
            &mut stats,
        );
    }
    flush(
        store,
        opts.dry_run,
        scan_id,
        &mut tools,
        &mut cache_rows,
        &mut stats,
        &mut on_progress,
    )?;

    stats.elapsed_ms = started.elapsed().as_millis();
    if !opts.dry_run {
        let outcome = ScanOutcome {
            roots: 1,
            seen: stats.seen as i64,
            added: stats.tools_added as i64,
            updated: stats.tools_updated as i64,
            errors: stats.errors as i64,
            note: stats.note(),
        };
        store.finish_scan(scan_id, &outcome)?;
    }
    Ok(stats)
}

fn probe_batch(
    candidates: &[Candidate],
    root_id: i64,
    source: &str,
    now: i64,
    tools: &mut Vec<Tool>,
    cache_rows: &mut Vec<CacheRow>,
    stats: &mut ScanStats,
) {
    let results: Vec<(&Candidate, std::io::Result<toolkit_probe::ProbeResult>)> = candidates
        .par_iter()
        .map(|c| (c, toolkit_probe::probe(&c.path)))
        .collect();

    for (c, r) in results {
        stats.probed += 1;
        match r {
            Ok(p) => {
                let (tool, verdict) = build_tool(c, &p, source, now);
                if let Some(t) = tool {
                    stats.tools_found += 1;
                    stats.tools_added += 1;
                    tools.push(t);
                }
                cache_rows.push(CacheRow {
                    path_key: c.key.clone(),
                    root_id,
                    size: c.size,
                    mtime: c.mtime,
                    head_hash: p.head_hash,
                    verdict: verdict.to_string(),
                    sig_json: None,
                    checked_at: now,
                });
            }
            Err(e) => {
                // 读失败不写指纹：下次扫描要重试
                stats.errors += 1;
                tracing::debug!(path = %c.path.display(), error = %e, "探测失败");
            }
        }
    }
}

fn build_tool(
    c: &Candidate,
    p: &toolkit_probe::ProbeResult,
    source: &str,
    now: i64,
) -> (Option<Tool>, &'static str) {
    let mut t = match Tool::from_path(&c.path, now) {
        Ok(t) => t,
        Err(e) => {
            tracing::debug!(path = %c.path.display(), error = %e, "构造工具失败");
            return (None, "skip");
        }
    };
    t.status = ToolStatus::Ok;
    // 铁律 A（docs/04）：扫描只能产出草稿，必须经过审核队列才会进入正常列表
    t.review_state = toolkit_core::model::ReviewState::Pending;
    t.source = Some(source.to_string());
    t.reviewed_at = None;
    t.size_bytes = Some(c.size);
    t.mtime = Some(c.mtime);
    t.head_hash = p.head_hash.clone();

    if p.is_pe {
        t.arch = p.arch.clone();
        t.subsystem = p.subsystem.clone();
        // console 子系统就是命令行工具 —— 这条比扩展名判类型准得多
        if p.subsystem.as_deref() == Some("console") {
            t.kind = ToolKind::Cli;
        }
        if let Some(v) = &p.version {
            t.version = Some(v.clone());
            t.version_raw = p.version_raw.clone();
            t.version_src = Some("pe".to_string());
        }
        // 产品名/签名状态放 extra：不占正式列，也不丢
        let mut ex = serde_json::Map::new();
        if let Some(pn) = &p.product_name {
            if !pn.eq_ignore_ascii_case(&t.name) {
                ex.insert("product_name".into(), pn.clone().into());
            }
        }
        if p.signed {
            ex.insert("signed".into(), true.into());
        }
        if !ex.is_empty() {
            t.extra = Some(serde_json::Value::Object(ex));
        }
        if t.desc_short.is_none() {
            t.desc_short = p.file_desc.clone();
            t.desc_src = Some("pe".to_string());
        }
        t.vendor = p.company.clone();
        return (
            Some(t),
            if p.version.is_some() {
                "pe"
            } else {
                "pe_nover"
            },
        );
    }

    // 非 PE（bat/ps1）：保留记录，但标成脚本
    t.kind = ToolKind::Script;
    (Some(t), "script")
}

fn toolkit_platform_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 扫 `%PATH%` 里的所有目录（每个目录只看一层）。
/// 去重按 path_key，避免同一个目录被扫多次。
pub fn scan_path_env(
    store: &Store,
    opts: &ScanOptions,
    dry_run: bool,
    mut on_progress: impl FnMut(&ScanStats),
) -> Result<ScanStats> {
    let mut seen = std::collections::HashSet::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for part in std::env::var("PATH").unwrap_or_default().split(';') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let pb = PathBuf::from(p);
        if !pb.is_dir() {
            continue;
        }
        if seen.insert(path_key(&pb)) {
            dirs.push(pb);
        }
    }

    let mut agg = ScanStats::default();
    let started = std::time::Instant::now();
    let mut path_opts = opts.clone();
    path_opts.dry_run = dry_run;
    for d in dirs {
        match scan_path(store, &d, RootKind::PathEnv, &path_opts, &mut on_progress) {
            Ok(s) => {
                agg.seen += s.seen;
                agg.ignored += s.ignored;
                agg.noise += s.noise;
                agg.skipped_cached += s.skipped_cached;
                agg.probed += s.probed;
                agg.tools_found += s.tools_found;
                agg.errors += s.errors;
            }
            Err(e) => {
                tracing::debug!(dir = %d.display(), error = %e, "PATH 目录扫描失败");
                agg.errors += 1;
            }
        }
    }
    agg.elapsed_ms = started.elapsed().as_millis();
    Ok(agg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolkit_platform::portable::{DataDir, Mode};

    fn open_store(dir: &Path) -> Store {
        let data = DataDir {
            root: dir.to_path_buf(),
            mode: Mode::Overridden,
            reason: "test".into(),
        };
        Store::open(&data).expect("开库")
    }

    fn write_fake_pe(path: &Path) {
        // 复用 probe 测试里的最小 PE 构造思路：MZ + PE32+ + console + 一个节
        let mut b = vec![0u8; 0x600];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        let coff = 0x44;
        b[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes());
        b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        b[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes());
        let opt = coff + 20;
        b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        b[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes()); // console
        let sec = opt + 0xF0;
        b[sec..sec + 5].copy_from_slice(b".text");
        b[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes());
        b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        b[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
        b[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes());
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn scans_dir_and_skips_unchanged_on_second_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let tools_dir = tmp.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        write_fake_pe(&tools_dir.join("alpha.exe"));
        write_fake_pe(&tools_dir.join("beta.exe"));
        std::fs::write(tools_dir.join("readme.txt"), b"not a tool").unwrap();
        std::fs::create_dir_all(tools_dir.join("node_modules")).unwrap();
        write_fake_pe(&tools_dir.join("node_modules/skipme.exe"));

        let store = open_store(&tmp.path().join("data"));
        let opts = ScanOptions::default();

        let s1 = scan_path(&store, &tools_dir, RootKind::Dir, &opts, |_| {}).unwrap();
        assert_eq!(
            s1.tools_found, 2,
            "应找到 2 个工具，跳过 node_modules: {s1:?}"
        );
        assert_eq!(s1.ignored, 1, "txt 应被忽略");

        // 铁律 A：扫描只产生草稿，默认搜索（Confirmed 过滤）查不到
        assert!(
            store
                .search(&toolkit_core::query::parse("alpha"))
                .unwrap()
                .is_empty(),
            "草稿不应出现在正常搜索里"
        );
        assert_eq!(store.count().unwrap(), 2, "库里确实有 2 条（草稿）");
        assert_eq!(
            store
                .count_review(toolkit_core::model::ReviewState::Pending)
                .unwrap(),
            2
        );

        // console 子系统 → Cli（草稿里查）
        let mut q = toolkit_core::query::parse("alpha");
        q.review = toolkit_core::query::ReviewFilter::Pending;
        let hits = store.search(&q).unwrap();
        assert_eq!(hits[0].kind, ToolKind::Cli);

        // 二次扫描：指纹命中，不该再探测
        let s2 = scans_cached(&store, &tools_dir, &opts);
        assert_eq!(s2.skipped_cached, 2, "二次扫描应全部走缓存: {s2:?}");
        assert_eq!(s2.probed, 0);

        // force 则重新探测
        let mut force = opts.clone();
        force.force = true;
        let s3 = scan_path(&store, &tools_dir, RootKind::Dir, &force, |_| {}).unwrap();
        assert_eq!(s3.probed, 2);
        assert_eq!(
            store
                .count_review(toolkit_core::model::ReviewState::Pending)
                .unwrap(),
            2,
            "重扫不应重复插入"
        );
    }

    /// 二次扫描只关心缓存命中，用同一个 store
    fn scans_cached(store: &Store, dir: &Path, opts: &ScanOptions) -> ScanStats {
        scan_path(store, dir, RootKind::Dir, opts, |_| {}).unwrap()
    }

    #[test]
    fn records_version_and_arch_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("t");
        std::fs::create_dir_all(&dir).unwrap();
        write_fake_pe(&dir.join("x64tool.exe"));
        let store = open_store(&tmp.path().join("data"));
        scan_path(&store, &dir, RootKind::Dir, &ScanOptions::default(), |_| {}).unwrap();
        let mut q = toolkit_core::query::parse("x64tool");
        q.review = toolkit_core::query::ReviewFilter::Pending;
        let t = &store.search(&q).unwrap()[0];
        let full = store.get(t.id).unwrap().unwrap();
        assert_eq!(full.arch.as_deref(), Some("x64"));
        assert_eq!(full.subsystem.as_deref(), Some("console"));
        assert!(full.head_hash.is_some());
    }

    #[test]
    fn path_env_root_only_looks_one_level() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        write_fake_pe(&dir.join("top.exe"));
        write_fake_pe(&dir.join("nested/deep.exe"));
        let store = open_store(&tmp.path().join("data"));
        let s = scan_path(
            &store,
            &dir,
            RootKind::PathEnv,
            &ScanOptions::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(s.tools_found, 1, "PATH 目录只看一层: {s:?}");
    }

    #[test]
    fn ignore_rules_keep_noise_out_of_queue() {
        // 复现用户现场：conda 环境目录里的 activate 脚本 + site-packages + 卸载器
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("miniconda3");
        std::fs::create_dir_all(dir.join("Scripts")).unwrap();
        std::fs::create_dir_all(dir.join("Lib/site-packages/torch/bin")).unwrap();
        std::fs::write(dir.join("Scripts/activate.bat"), b"@echo off").unwrap();
        std::fs::write(dir.join("Scripts/deactivate.bat"), b"@echo off").unwrap();
        write_fake_pe(&dir.join("Scripts/conda.exe"));
        write_fake_pe(&dir.join("Scripts/unins000.exe"));
        write_fake_pe(&dir.join("Lib/site-packages/torch/bin/packaged.exe"));

        let store = open_store(&tmp.path().join("data"));
        let s = scan_path(&store, &dir, RootKind::Dir, &ScanOptions::default(), |_| {}).unwrap();

        assert_eq!(s.tools_found, 1, "只该剩下 conda.exe: {s:?}");
        assert_eq!(s.noise, 3, "activate/deactivate/unins000 应算噪音: {s:?}");
        let pending = store
            .count_review(toolkit_core::model::ReviewState::Pending)
            .unwrap();
        assert_eq!(pending, 1, "噪音不该进待确认队列");

        // 规则清空后噪音重新出现（证明是规则在起作用，不是扩展名白名单）
        let opts = ScanOptions {
            force: true,
            ignore: super::ignore::IgnoreRules {
                dirs: Vec::new(),
                names: Vec::new(),
                paths: Vec::new(),
            },
            ..Default::default()
        };
        let s2 = scan_path(&store, &dir, RootKind::Dir, &opts, |_| {}).unwrap();
        assert!(s2.tools_found > 1, "清空规则后应该都能看到: {s2:?}");
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("t");
        std::fs::create_dir_all(&dir).unwrap();
        write_fake_pe(&dir.join("a.exe"));
        let store = open_store(&tmp.path().join("data"));
        let opts = ScanOptions {
            dry_run: true,
            ..Default::default()
        };
        let s = scan_path(&store, &dir, RootKind::Dir, &opts, |_| {}).unwrap();
        assert_eq!(s.tools_found, 1);
        assert_eq!(store.count().unwrap(), 0, "dry-run 不应写库");
        assert_eq!(
            store
                .count_review(toolkit_core::model::ReviewState::Pending)
                .unwrap(),
            0,
            "dry-run 连草稿都不该有"
        );
    }
}
