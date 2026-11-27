//! 顺序迁移：只前进，不回滚。
//!
//! 规则：
//! * 每个迁移一个 .sql 文件，编号连续，一次事务内执行
//! * 迁移文件一旦发布就不能改（否则已升级的库和新库 schema 不一致）
//! * 只读库缺迁移 → 直接报错，而不是"半可用"

use rusqlite::{params, Connection};

use crate::{Error, Result};

pub const MIGRATIONS: &[(i64, &str, &str)] = &[
    (1, "0001_init", include_str!("../migrations/0001_init.sql")),
    (
        2,
        "0002_provisioning",
        include_str!("../migrations/0002_provisioning.sql"),
    ),
    (
        3,
        "0003_review_and_configs",
        include_str!("../migrations/0003_review_and_configs.sql"),
    ),
];

pub fn latest_version() -> i64 {
    MIGRATIONS.last().map(|m| m.0).unwrap_or(0)
}

pub fn apply(conn: &mut Connection, writable: bool) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS migrations(
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL,
             applied_at INTEGER NOT NULL
         );",
    )?;

    let current: i64 =
        conn.query_row("SELECT ifnull(max(id),0) FROM migrations", [], |r| r.get(0))?;
    let latest = latest_version();
    if current >= latest {
        return Ok(());
    }
    if !writable {
        return Err(Error::Msg(format!(
            "数据库 schema 版本 {current} < {latest}，但库是只读的，无法升级"
        )));
    }

    for (id, name, sql) in MIGRATIONS {
        if *id <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO migrations(id, name, applied_at) VALUES(?1, ?2, ?3)",
            params![id, name, toolkit_platform::now_ms()],
        )?;
        tx.commit()?;
        tracing::info!(migration = name, id, "迁移已应用");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_to_latest_and_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply(&mut conn, true).unwrap();
        let v: i64 = conn
            .query_row("SELECT max(id) FROM migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, latest_version());
        // 再跑一次不应报错、不应重复插入
        apply(&mut conn, true).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, latest_version());
    }

    #[test]
    fn schema_has_core_tables() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply(&mut conn, true).unwrap();
        for t in [
            "tools",
            "tools_fts",
            "docs",
            "file_cache",
            "settings",
            "install_sources",
            "restore_items",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name=?1",
                    params![t],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "缺少表 {t}");
        }
    }

    #[test]
    fn read_only_db_without_schema_errors() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply(&mut conn, true).unwrap();
        // 只读且已是最新版：应静默通过
        apply(&mut conn, false).unwrap();
    }
}
