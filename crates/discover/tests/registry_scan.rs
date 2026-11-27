//! 注册表发现的集成测试（只在 Windows 上跑）。
//!
//! 这类测试依赖本机真实注册表，所以**只断言不变量**，不硬编码具体软件名：
//! * 卸载信息表里应该能枚举到条目（正常开发机几乎必然成立）
//! * 扫出来的每一件都必须是 pending 草稿（铁律 A）
//! * 有工具的必须有来源记录（M2.5 的前提）
//!
//! 如果机器是极简容器（没有安装任何软件），前两条会自动跳过而不是误报失败。

#![cfg(windows)]

use toolkit_core::model::ReviewState;
use toolkit_platform::portable::{DataDir, Mode};
use toolkit_store::Store;

fn open_store(dir: &std::path::Path) -> Store {
    let data = DataDir {
        root: dir.to_path_buf(),
        mode: Mode::Overridden,
        reason: "test".into(),
    };
    Store::open(&data).expect("开库")
}

#[test]
fn uninstall_scan_yields_pending_drafts_with_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("data"));

    let st = toolkit_discover::registry::scan_uninstall(&store, false, |_| {}).expect("扫描注册表");

    if st.entries == 0 {
        eprintln!("本机卸载信息表为空，跳过断言");
        return;
    }
    assert!(
        st.tools <= st.entries,
        "工具数不可能多于条目数：tools={} entries={}",
        st.tools,
        st.entries
    );

    // 铁律 A：一条都不能是 confirmed
    assert_eq!(
        store
            .count_review(ReviewState::Confirmed)
            .expect("统计已确认"),
        0,
        "扫描不得产生已确认记录"
    );
    let pending = store.count_review(ReviewState::Pending).unwrap();
    // 去重会让实际条数略少于"发现次数"，所以只断言不超过
    assert!(
        pending <= st.tools as i64,
        "待确认数 {pending} 不应超过发现次数 {}",
        st.tools
    );

    // 来源：每个工具至少一条
    if st.tools > 0 {
        assert!(st.sources > 0, "有工具就应该有来源记录");
    }
}

#[test]
fn dry_run_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("data"));

    let st = toolkit_discover::registry::scan_uninstall(&store, true, |_| {}).expect("干跑");
    assert!(st.tools <= st.entries);
    assert_eq!(store.count().unwrap(), 0, "干跑不得写入工具");
    assert_eq!(
        store.count_review(ReviewState::Pending).unwrap(),
        0,
        "干跑连草稿都不该有"
    );
}

#[test]
fn rescan_does_not_demote_confirmed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("data"));

    let st = toolkit_discover::registry::scan_uninstall(&store, false, |_| {}).expect("首次扫描");
    if st.tools == 0 {
        eprintln!("本机没有可识别的工具，跳过");
        return;
    }
    // 全部确认
    let pending = store.list_pending(500).unwrap();
    let ids: Vec<i64> = pending.iter().filter_map(|t| t.id).collect();
    store
        .set_review(ids.clone(), ReviewState::Confirmed, None)
        .expect("确认");
    let before = store.count_review(ReviewState::Confirmed).unwrap();
    assert_eq!(before, ids.len() as i64);

    // 重扫：已确认的不能被降级回 pending
    toolkit_discover::registry::scan_uninstall(&store, false, |_| {}).expect("重扫");
    assert_eq!(
        store.count_review(ReviewState::Confirmed).unwrap(),
        before,
        "重扫不应把已确认的工具打回草稿"
    );
}
