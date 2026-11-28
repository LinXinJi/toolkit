//! M0 验收测试：写入 / 重启读回 / 中文检索 / 并发 / 备份 / 介质决策留痕
//!
//! 跑法：cargo test -p toolkit-store --test m0

use std::sync::Arc;

use toolkit_core::model::{Tool, ToolKind};
use toolkit_core::{query, SearchQuery};
use toolkit_platform::media::Journal;
use toolkit_platform::portable::{DataDir, Mode};
use toolkit_store::Store;

fn data_dir(root: &std::path::Path) -> DataDir {
    DataDir {
        root: root.to_path_buf(),
        mode: Mode::Overridden,
        reason: "test".to_string(),
    }
}

fn open(dir: &tempfile::TempDir) -> Store {
    Store::open(&data_dir(dir.path())).expect("打开库")
}

fn fake_tool(i: usize, name: &str, desc: &str, now: i64) -> Tool {
    let path = format!("C:\\Fake\\tools\\{name}\\{name}.exe");
    let mut t = Tool::from_path(std::path::Path::new(&path), now).expect("构造工具");
    t.name = name.to_string();
    t.kind = ToolKind::Exe;
    t.desc_short = Some(desc.to_string());
    t.version = Some(format!("1.0.{i}"));
    let key = t.path_key.clone();
    t.uid = toolkit_core::uid_from_path(&key);
    t
}

fn bulk(n: usize, base: i64) -> Vec<Tool> {
    let samples = [
        ("解压工具", "支持 7z/zip/rar 的解压缩与归档管理"),
        ("串口调试助手", "串口通信调试与协议分析"),
        ("版本控制客户端", "Git 图形化版本管理工具"),
        ("图片压缩器", "批量无损压缩图片体积"),
        ("数据库管理器", "SQLite / MySQL 数据库浏览与查询"),
        ("终端模拟器", "多标签终端与 SSH 会话管理"),
        ("Git", "分布式版本控制系统命令行"),
        ("7-Zip", "高压缩率归档工具"),
    ];
    (0..n)
        .map(|i| {
            let (base_name, desc) = samples[i % samples.len()];
            // 名字必须唯一，否则 path_key 冲突会走 update 而不是 insert
            let name = format!("{base_name}{i:04}");
            fake_tool(i, &name, desc, base + i as i64)
        })
        .collect()
}

#[test]
fn write_1000_then_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let now = 1_800_000_000_000;

    {
        let store = open(&dir);
        assert!(store.is_writable());
        let tools = bulk(1000, now);
        let t0 = std::time::Instant::now();
        store.upsert_many(tools).expect("批量写入");
        let ms = t0.elapsed().as_millis();
        eprintln!("写入 1000 条耗时 {ms} ms");
        assert_eq!(store.count().unwrap(), 1000);
        assert!(ms < 5_000, "1000 条批量写入应在 5s 内完成，实际 {ms} ms");
    } // store drop → writer 线程关闭

    // 重新打开（模拟"关掉软件再启动"）
    let store = open(&dir);
    assert_eq!(store.count().unwrap(), 1000, "重启后数据必须还在");

    let hits = store.search(&query::parse("解压工具0000")).expect("检索");
    assert_eq!(hits.len(), 1, "精确名应只命中一条: {hits:?}");
    assert_eq!(hits[0].name, "解压工具0000");
}

#[test]
fn cjk_two_char_query_works() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    store
        .upsert_many(vec![
            fake_tool(1, "好用的解压工具", "支持多种归档格式", 1_800_000_000_000),
            fake_tool(2, "串口调试", "串口通信", 1_800_000_000_000),
        ])
        .unwrap();

    // 2 字查询：这正是没有 bigram 分词时 FTS5 会失手的场景
    let hits = store.search(&query::parse("解压")).unwrap();
    assert!(!hits.is_empty(), "中文 2 字查询必须有召回");
    assert_eq!(hits[0].name, "好用的解压工具");

    // 1 字查询也不能漏
    let hits = store.search(&query::parse("串")).unwrap();
    assert!(!hits.is_empty(), "中文 1 字查询必须有召回");

    // 描述里的词也能命中
    let hits = store.search(&query::parse("归档")).unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn fts_is_updated_on_rename() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let mut t = fake_tool(1, "alpha工具", "alpha 描述", 1_800_000_000_000);
    store.upsert_one(t.clone()).unwrap();
    assert_eq!(store.search(&query::parse("alpha")).unwrap().len(), 1);

    // 同一 path_key → 走 UPDATE 分支，FTS 必须同步
    t.name = "beta工具".to_string();
    t.desc_short = Some("beta 描述".to_string());
    store.upsert_one(t.clone()).unwrap();

    assert_eq!(store.count().unwrap(), 1, "同一路径不能重复插入");
    assert_eq!(
        store.search(&query::parse("beta")).unwrap().len(),
        1,
        "改名后新词可搜"
    );
    assert!(
        store.search(&query::parse("alpha")).unwrap().is_empty(),
        "改名后旧词不应再命中"
    );
}

#[test]
fn delete_removes_row_and_fts() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    store
        .upsert_one(fake_tool(1, "待删除工具", "要被删掉", 1_800_000_000_000))
        .unwrap();
    let id = store
        .search(&query::parse("待删除"))
        .unwrap()
        .first()
        .unwrap()
        .id;
    store.delete_tool(id).unwrap();
    assert_eq!(store.count().unwrap(), 0);
    assert!(store.search(&query::parse("待删除")).unwrap().is_empty());
    assert!(store.get(id).unwrap().is_none());
}

#[test]
fn concurrent_readers_during_bulk_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open(&dir));
    store.upsert_many(bulk(200, 1_800_000_000_000)).unwrap();

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let s = store.clone();
        let stop = stop.clone();
        readers.push(std::thread::spawn(move || {
            let q = query::parse("工具");
            let mut n = 0u32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                // 读路径不允许出现 SQLITE_BUSY / 锁错误
                let r = s.search(&q).expect("并发读取不应失败");
                n += r.len() as u32;
            }
            n
        }));
    }

    // 同时猛写
    for round in 0..5 {
        let mut tools = bulk(200, 1_800_000_000_000 + round * 10_000);
        for t in &mut tools {
            t.name = format!("{}-r{round}", t.name);
            let exe = format!("{}-r{round}.exe", t.launch_spec.exe);
            let key = toolkit_core::path_key(std::path::Path::new(&exe));
            // uid 必须跟着 path_key 走，否则会撞 UNIQUE 约束
            t.uid = toolkit_core::uid_from_path(&key);
            t.path_key = key;
            t.launch_spec.exe = exe;
        }
        store.upsert_many(tools).expect("并发写入不应失败");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for r in readers {
        r.join().expect("reader 线程");
    }
    assert_eq!(store.count().unwrap(), 1200);
}

#[test]
fn media_decision_persisted_in_meta() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = open(&dir);
        // 本地 NTFS 盘应为 WAL
        assert!(
            matches!(store.journal, Journal::Wal),
            "warnings={:?}",
            store.warnings
        );
        let info = store.info().unwrap();
        assert!(!info.db_uuid.is_empty(), "首次打开必须生成 db_uuid");
        assert_eq!(info.schema_version, "3", "迁移版本应跟随 MIGRATIONS");
        assert_eq!(info.page_size, 8192);
        eprintln!("介质: {} | journal={}", info.media, info.journal);
    }
    let store = open(&dir);
    let decided = store.get_meta("media.decision").unwrap();
    assert!(decided.is_some(), "介质决策必须留痕（换机排查用）");
    let uuid = store.get_meta("db_uuid").unwrap();
    let uuid2 = store.info().unwrap().db_uuid;
    assert_eq!(uuid.unwrap(), uuid2, "db_uuid 不能每次启动都变");
}

#[test]
fn launch_history_updates_score() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let t = fake_tool(1, "常用命令", "经常用的", 1_800_000_000_000);
    store.upsert_one(t.clone()).unwrap();
    let id = store.search(&SearchQuery::default()).unwrap()[0].id;

    let now = toolkit_platform::now_ms();
    for _ in 0..3 {
        store.record_launch(id, now).unwrap();
    }
    let got = store.get(id).unwrap().unwrap();
    assert_eq!(got.launch_count, 3);
    assert!(got.use_score > 0.0, "启动后 use_score 应上升");
    assert_eq!(store.stats().unwrap().launches, 3);
}

#[test]
fn backup_is_readable_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    store.upsert_many(bulk(50, 1_800_000_000_000)).unwrap();

    let out = dir.path().join("backup/copy.db");
    store.backup(&out).unwrap();
    assert!(out.exists(), "备份文件应生成");

    // 用备份文件单独打开，数据应完整
    let restored = Store::open_at(&out).unwrap();
    assert_eq!(restored.count().unwrap(), 50);
}

#[test]
fn settings_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    store.set_setting("ai.provider", "deepseek").unwrap();
    assert_eq!(
        store.get_setting("ai.provider").unwrap().as_deref(),
        Some("deepseek")
    );
    store
        .set_setting("ai.provider", "openai-compatible")
        .unwrap();
    assert_eq!(
        store.get_setting("ai.provider").unwrap().as_deref(),
        Some("openai-compatible")
    );
}

#[test]
fn search_dsl_filters() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let mut a = fake_tool(1, "命令行工具A", "cli 工具", 1_800_000_000_000);
    a.kind = ToolKind::Cli;
    a.favorite = true;
    let b = fake_tool(2, "图形工具B", "gui 工具", 1_800_000_000_000);
    store.upsert_many(vec![a, b]).unwrap();

    assert_eq!(store.search(&query::parse("kind:cli")).unwrap().len(), 1);
    assert_eq!(store.search(&query::parse("fav:1")).unwrap().len(), 1);
    assert_eq!(store.search(&query::parse("工具")).unwrap().len(), 2);
}

/// 回归：左栏「按类型」的计数必须与真实总数一致，不能拿列表前 N 条去数。
///
/// 真实事故：界面上「脚本」显示 1 条，点进去 142 条 —— 因为前端把
/// `search(limit=500)` 的结果按 kind 累加，而脚本类的 `use_score` 偏低，
/// 挤不进前 500。现在计数走 SQL `GROUP BY kind`，与列表同一套过滤。
#[test]
fn count_by_kind_is_not_limited_by_page_size() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);

    let mut tools = Vec::new();
    // 300 个 exe：use_score 高，会霸占列表前 N 条
    for i in 0..300 {
        let mut t = fake_tool(i, &format!("gui{i:04}"), "GUI 工具", 1_800_000_000_000 + i as i64);
        t.kind = ToolKind::Exe;
        t.use_score = 0.9;
        tools.push(t);
    }
    // 40 个脚本：use_score 低，永远排在后面
    for i in 0..40 {
        let mut t = fake_tool(
            1000 + i,
            &format!("script{i:04}"),
            "脚本工具",
            1_800_000_000_000 + i as i64,
        );
        t.kind = ToolKind::Script;
        t.use_score = 0.0;
        tools.push(t);
    }
    store.upsert_many(tools).unwrap();

    // 列表只取 100 条：脚本一条都不该出现在里面（这正是 bug 的成因）
    let q = SearchQuery {
        limit: 100,
        ..query::parse("")
    };
    let page = store.search(&q).unwrap();
    assert_eq!(page.len(), 100);
    let scripts_in_page = page.iter().filter(|t| t.kind == ToolKind::Script).count();
    assert_eq!(scripts_in_page, 0, "前 100 条本来就轮不到脚本");

    // 计数不受 limit 影响
    let counts = store.count_by_kind(&q).unwrap();
    let get = |k: &str| {
        counts
            .iter()
            .find(|(name, _)| name == k)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    assert_eq!(get("exe"), 300, "exe 总数: {counts:?}");
    assert_eq!(get("script"), 40, "脚本总数不该受分页影响: {counts:?}");

    // 带文本查询时也要一致：搜 "script" 后仍应数到 40 个脚本
    let q2 = SearchQuery {
        limit: 5,
        ..query::parse("script")
    };
    let counts2 = store.count_by_kind(&q2).unwrap();
    let scripts2 = counts2
        .iter()
        .find(|(name, _)| name == "script")
        .map(|(_, n)| *n)
        .unwrap_or(0);
    assert_eq!(scripts2, 40, "文本条件下计数也要准: {counts2:?}");

    // 视图过滤同样生效：草稿不计入
    let mut draft = fake_tool(9999, "draft-tool", "草稿", 1_800_000_000_000);
    draft.review_state = toolkit_core::model::ReviewState::Pending;
    store.upsert_one(draft).unwrap();
    let counts3 = store.count_by_kind(&query::parse("")).unwrap();
    let exe3 = counts3
        .iter()
        .find(|(name, _)| name == "exe")
        .map(|(_, n)| *n)
        .unwrap_or(0);
    assert_eq!(exe3, 300, "草稿不该出现在已确认的计数里: {counts3:?}");
}
