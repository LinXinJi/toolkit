//! SQLite 存储层。
//!
//! 性能与稳定性要点（见 docs/01 §2 并发模型）：
//! * **单写者 actor**：所有写操作走 channel，由一条专职线程批量提交事务。
//!   彻底消灭 SQLITE_BUSY，也让批量扫描能跑满吞吐。
//! * **读连接池**：UI/CLI 查询走独立只读连接，永不阻塞写入。
//! * **介质自适应**：journal_mode 由 platform::media 决定，打开库时只决定一次。

pub mod migrations;
pub mod pool;
pub mod repo;
pub mod writer;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use toolkit_core::{SearchQuery, Stats, Tool, ToolSummary};
use toolkit_platform::media::{Journal, MediaProfile};
use toolkit_platform::portable::DataDir;

pub use writer::WriteCmd;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sqlite 错误: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("领域错误: {0}")]
    Core(#[from] toolkit_core::Error),
    #[error("json 错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("写线程已关闭")]
    WriterClosed,
    #[error("数据库为只读，无法写入")]
    ReadOnly,
    #[error("{0}")]
    Msg(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// 一次扫描的汇总（用于回写 scans 表 + CLI 输出）
#[derive(Debug, Clone, Default)]
pub struct ScanOutcome {
    pub roots: i64,
    pub seen: i64,
    pub added: i64,
    pub updated: i64,
    pub errors: i64,
    pub note: String,
}

pub struct Store {
    pub db_path: PathBuf,
    pub media: MediaProfile,
    /// 实际生效的 journal 模式（可能因介质/权限与期望值不同）
    pub journal: Journal,
    pub writable: bool,
    /// 启动时收集到的注意事项，UI 需要展示（网络盘、只读、降级等）
    pub warnings: Vec<String>,
    writer: Option<writer::WriterHandle>,
    readers: pool::ReaderPool,
}

impl Store {
    pub fn open(data: &DataDir) -> Result<Store> {
        data.ensure()?;
        Self::open_at(&data.db_path())
    }

    pub fn open_at(db_path: &Path) -> Result<Store> {
        let media = MediaProfile::detect(db_path);
        let mut warnings = Vec::new();
        if let Some(w) = &media.warning {
            warnings.push(w.clone());
        }

        // 先尝试读写打开；失败（只读介质/权限）则降级为只读模式
        let (mut conn, writable) = match Connection::open(db_path) {
            Ok(c) => (c, true),
            Err(e) => {
                let c = Connection::open_with_flags(
                    db_path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
                )?;
                warnings.push(format!("以只读方式打开数据库（{e}）"));
                (c, false)
            }
        };

        configure(&conn, &media, writable)?;
        let journal = read_journal(&conn)?;
        if journal != media.journal {
            warnings.push(format!(
                "期望 journal={}，实际为 {}（可能被其他进程占用或介质限制）",
                media.journal.as_str(),
                journal.as_str()
            ));
        }

        migrations::apply(&mut conn, writable)?;

        if writable {
            bootstrap_meta(&conn, &media, journal)?;
            if media.needs_quick_check() {
                match quick_check(&conn) {
                    Ok(()) => tracing::info!("quick_check: ok"),
                    Err(e) => warnings.push(format!("完整性快速检查异常: {e}")),
                }
            }
        }

        let writer = if writable {
            Some(writer::WriterHandle::spawn(
                db_path,
                &media.pragmas(),
                media.batch_size,
            )?)
        } else {
            None
        };

        let readers = pool::ReaderPool::new(db_path, media.read_pragmas(), 8);

        Ok(Store {
            db_path: db_path.to_path_buf(),
            media,
            journal,
            writable,
            warnings,
            writer,
            readers,
        })
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// 建库信息（doctor 命令 / 设置页展示）
    pub fn info(&self) -> Result<StoreInfo> {
        let conn = self.readers.get()?;
        let db_uuid = query_meta(&conn, "db_uuid")?.unwrap_or_default();
        let schema_version = query_meta(&conn, "schema_version")?.unwrap_or_default();
        let created_at = query_meta(&conn, "created_at")?.unwrap_or_default();
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        drop(conn);
        let bytes = std::fs::metadata(&self.db_path)
            .map(|m| m.len())
            .unwrap_or(0);
        Ok(StoreInfo {
            db_path: self.db_path.display().to_string(),
            db_uuid,
            schema_version,
            created_at,
            page_size,
            journal,
            bytes,
            media: self.media.describe(),
            volume_id: self.media.volume_id.clone(),
            writable: self.writable,
            warnings: self.warnings.clone(),
        })
    }

    // ── 写：提交给 actor ───────────────────────────────────────────────
    pub fn submit(&self, cmd: WriteCmd) -> Result<()> {
        match &self.writer {
            Some(w) => w.send(cmd),
            None => Err(Error::ReadOnly),
        }
    }

    pub fn flush(&self) -> Result<()> {
        match &self.writer {
            Some(w) => w.flush(),
            None => Ok(()),
        }
    }

    /// 取走写线程积累的失败信息（被调用过就清空）
    pub fn write_errors(&self) -> Vec<String> {
        self.writer
            .as_ref()
            .map(|w| w.drain_errors())
            .unwrap_or_default()
    }

    /// 批量 upsert（一次事务），返回后数据已落盘。
    /// 写失败不会被吞掉：取第一条错误上报给调用方。
    pub fn upsert_many(&self, tools: Vec<Tool>) -> Result<()> {
        if tools.is_empty() {
            return Ok(());
        }
        self.submit(WriteCmd::Tools(tools))?;
        self.flush()?;
        if let Some(e) = self.write_errors().into_iter().next() {
            return Err(Error::Msg(e));
        }
        Ok(())
    }

    pub fn upsert_one(&self, tool: Tool) -> Result<()> {
        self.upsert_many(vec![tool])
    }

    /// 设置星标。返回受影响行数（0 表示 id 不存在）
    pub fn set_favorite(&self, id: i64, on: bool) -> Result<usize> {
        self.write_wait(move |conn| repo::set_favorite(conn, id, on))
    }

    pub fn delete_tool(&self, id: i64) -> Result<()> {
        self.submit(WriteCmd::Delete(id))?;
        self.flush()
    }

    /// 扫描批次：工具 + 指纹同一事务写入（一个批 500 条时最重要的一条路径）
    pub fn upsert_batch(&self, tools: Vec<Tool>, cache: Vec<repo::CacheRow>) -> Result<()> {
        if tools.is_empty() && cache.is_empty() {
            return Ok(());
        }
        self.submit(WriteCmd::Batch(tools, cache))?;
        self.flush()?;
        if let Some(e) = self.write_errors().into_iter().next() {
            return Err(Error::Msg(e));
        }
        Ok(())
    }

    /// 登记扫描根，返回 root_id（同路径复用）
    pub fn ensure_root(&self, path: &str, kind: &str) -> Result<i64> {
        let volume = self.media.volume_id.clone();
        let p = path.to_string();
        let k = kind.to_string();
        self.write_wait(move |conn| repo::upsert_root(conn, &p, &k, volume.as_deref()))
    }

    /// 预载一个 root 的指纹表（扫描前调一次，避免 5 万次查询）
    pub fn load_cache(&self, root_id: i64) -> Result<HashMap<String, (i64, i64)>> {
        let conn = self.readers.get()?;
        repo::load_cache(&conn, root_id)
    }

    /// 开一次扫描记录，返回 scan_id
    pub fn begin_scan(&self, mode: &str) -> Result<i64> {
        let now = toolkit_platform::now_ms();
        let m = mode.to_string();
        self.write_wait(move |conn| {
            conn.execute(
                "INSERT INTO scans(started, mode) VALUES(?1,?2)",
                rusqlite::params![now, m],
            )?;
            Ok(conn.last_insert_rowid())
        })
    }

    /// 扫描进度落库（崩溃后可看出死在哪一步）
    pub fn scan_mark(&self, scan_id: i64, note: impl Into<String>) -> Result<()> {
        self.submit(WriteCmd::ScanMark(scan_id, note.into()))?;
        self.flush()
    }

    pub fn finish_scan(&self, scan_id: i64, s: &ScanOutcome) -> Result<()> {
        let now = toolkit_platform::now_ms();
        let roots = s.roots;
        let seen = s.seen;
        let changed = s.added + s.updated;
        let errors = s.errors;
        let note = s.note.clone();
        self.write_wait(move |conn| {
            conn.execute(
                "UPDATE scans SET finished=?2, roots=?3, seen=?4, updated=?5, errors=?6, note=?7 WHERE id=?1",
                rusqlite::params![scan_id, now, roots, seen, changed, errors, note],
            )?;
            Ok(())
        })
    }

    /// 在写线程上同步执行一段自定义写操作并等待结果。
    /// 用于需要返回值的写（新建扫描记录、计数回读），仍然只走单写者。
    pub fn write_wait<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel::<Result<T>>();
        self.submit(WriteCmd::Fn(Box::new(move |conn| {
            let _ = tx.send(f(conn));
            Ok(())
        })))?;
        rx.recv().map_err(|_| Error::WriterClosed)?
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.submit(WriteCmd::Setting(key.to_string(), value.to_string()))?;
        self.flush()
    }

    pub fn record_launch(&self, tool_id: i64, ts: i64) -> Result<()> {
        self.submit(WriteCmd::Launch(tool_id, ts))?;
        self.flush()
    }

    /// 清空全部工具（含 FTS）。仅供测试/重置使用。
    pub fn wipe_tools(&self) -> Result<()> {
        self.submit(WriteCmd::Fn(Box::new(|conn| {
            conn.execute_batch("DELETE FROM tools_fts; DELETE FROM launches; DELETE FROM tools;")?;
            Ok(())
        })))?;
        self.flush()
    }

    /// 在线备份：VACUUM INTO（一致性快照，可热备）
    pub fn backup(&self, out: &Path) -> Result<PathBuf> {
        if out.exists() {
            return Err(Error::Msg(format!("目标已存在: {}", out.display())));
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let target = out.to_path_buf();
        let t = target.clone();
        self.submit(WriteCmd::Fn(Box::new(move |conn| {
            conn.execute("VACUUM INTO ?1", rusqlite::params![t.display().to_string()])?;
            Ok(())
        })))?;
        self.flush()?;

        // 失败时 VACUUM 可能留下 0 字节残文件，别让它骗过 exists() 检查
        let err = self.write_errors().into_iter().next();
        let bytes = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        if err.is_some() || bytes == 0 {
            let _ = std::fs::remove_file(&target);
            return Err(Error::Msg(format!(
                "备份失败: {}",
                err.unwrap_or_else(|| "生成的文件为 0 字节".to_string())
            )));
        }
        Ok(target)
    }

    // ── 读 ────────────────────────────────────────────────────────────
    pub fn search(&self, q: &SearchQuery) -> Result<Vec<ToolSummary>> {
        let conn = self.readers.get()?;
        repo::search(&conn, q)
    }

    /// 按类型计数（视图/搜索条件相同，但不受 limit 影响）
    pub fn count_by_kind(&self, q: &SearchQuery) -> Result<Vec<(String, i64)>> {
        let conn = self.readers.get()?;
        repo::count_by_kind(&conn, q)
    }

    pub fn get(&self, id: i64) -> Result<Option<Tool>> {
        let conn = self.readers.get()?;
        repo::get_tool(&conn, id)
    }

    pub fn get_by_path_key(&self, key: &str) -> Result<Option<Tool>> {
        let conn = self.readers.get()?;
        repo::get_by_path_key(&conn, key)
    }

    /// 已标记失效的工具（重新扫描前用它拿到旧记录对比）
    pub fn list_by_status(&self, root_id: Option<i64>, limit: usize) -> Result<Vec<Tool>> {
        let conn = self.readers.get()?;
        repo::list_by_status(&conn, root_id, limit)
    }

    pub fn count(&self) -> Result<i64> {
        let conn = self.readers.get()?;
        repo::count(&conn)
    }

    pub fn stats(&self) -> Result<Stats> {
        let conn = self.readers.get()?;
        repo::stats(&conn)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.readers.get()?;
        repo::get_setting(&conn, key)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let conn = self.readers.get()?;
        query_meta(&conn, key)
    }
}

#[derive(Debug, Clone)]
pub struct StoreInfo {
    pub db_path: String,
    pub db_uuid: String,
    pub schema_version: String,
    pub created_at: String,
    pub page_size: i64,
    pub journal: String,
    pub bytes: u64,
    pub media: String,
    pub volume_id: Option<String>,
    pub writable: bool,
    pub warnings: Vec<String>,
}

fn configure(conn: &Connection, media: &MediaProfile, writable: bool) -> Result<()> {
    if writable {
        // page_size 必须在建表前设置；对已有库是 no-op
        conn.execute_batch("PRAGMA page_size=8192;")?;
        conn.execute_batch(&media.pragmas().join("\n"))?;
    } else {
        conn.execute_batch(
            "PRAGMA busy_timeout=5000;\nPRAGMA mmap_size=268435456;\nPRAGMA query_only=ON;",
        )?;
    }
    Ok(())
}

fn read_journal(conn: &Connection) -> Result<Journal> {
    let jm: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    Ok(if jm.eq_ignore_ascii_case("wal") {
        Journal::Wal
    } else {
        Journal::Truncate
    })
}

fn quick_check(conn: &Connection) -> Result<()> {
    let r: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if r.eq_ignore_ascii_case("ok") {
        Ok(())
    } else {
        Err(Error::Msg(r))
    }
}

/// 首次打开时写入库标识与介质决策，之后每次启动只校验/补全
fn bootstrap_meta(conn: &Connection, media: &MediaProfile, journal: Journal) -> Result<()> {
    let now = toolkit_platform::now_ms();
    let put = |k: &str, v: String| -> Result<()> {
        conn.execute(
            "INSERT INTO meta(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![k, v],
        )?;
        Ok(())
    };

    if query_meta(conn, "db_uuid")?.is_none() {
        let seed = format!("{}:{}:{}", now, std::process::id(), media.probe_path);
        let uuid = toolkit_core::short_hash(&seed, 24);
        put("db_uuid", uuid)?;
        put("created_at", now.to_string())?;
        tracing::info!("新建数据库 db_uuid 已生成");
    }
    put("schema_version", migrations::latest_version().to_string())?;
    // 介质决策留痕：换机/换盘后能看出"当初为什么选了 TRUNCATE"
    put("media.fs", media.fs.as_str().to_string())?;
    put("media.drive", media.drive.as_str().to_string())?;
    put("media.decision", media.describe())?;
    put("journal.actual", journal.as_str().to_string())?;
    put("last_open", now.to_string())?;
    Ok(())
}

fn query_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            rusqlite::params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

// ── 受控导入：审核队列 + 配置文件（docs/04）────────────────────────────────
impl Store {
    pub fn list_pending(&self, limit: usize) -> Result<Vec<Tool>> {
        let conn = self.readers.get()?;
        repo::list_pending(&conn, limit)
    }

    pub fn count_review(&self, state: toolkit_core::ReviewState) -> Result<i64> {
        let conn = self.readers.get()?;
        repo::count_review(&conn, state)
    }

    /// 批量改确认状态。`Rejected` 是墓碑，扫描不会把它塞回队列。
    pub fn set_review(
        &self,
        ids: Vec<i64>,
        state: toolkit_core::ReviewState,
        note: Option<String>,
    ) -> Result<usize> {
        let now = toolkit_platform::now_ms();
        self.write_wait(move |conn| repo::set_review_state(conn, &ids, state, note.as_deref(), now))
    }

    // ── 配置文件 ─────────────────────────────────────────────────────
    pub fn add_config(&self, cfg: toolkit_core::ConfigFile) -> Result<i64> {
        self.write_wait(move |conn| repo::insert_config(conn, &cfg))
    }

    pub fn list_configs(&self, tool_id: i64) -> Result<Vec<toolkit_core::ConfigFile>> {
        let conn = self.readers.get()?;
        repo::list_configs(&conn, tool_id)
    }

    pub fn get_config(&self, id: i64) -> Result<Option<toolkit_core::ConfigFile>> {
        let conn = self.readers.get()?;
        repo::get_config(&conn, id)
    }

    pub fn find_config_by_path(&self, path_key: &str) -> Result<Option<toolkit_core::ConfigFile>> {
        let conn = self.readers.get()?;
        repo::find_config_by_path(&conn, path_key)
    }

    pub fn touch_config(
        &self,
        id: i64,
        exists: bool,
        size: Option<i64>,
        mtime: Option<i64>,
        hash: Option<String>,
    ) -> Result<()> {
        self.write_wait(move |conn| {
            repo::touch_config(conn, id, exists, size, mtime, hash.as_deref())
        })
    }

    pub fn insert_snapshot(&self, snap: toolkit_core::ConfigSnapshot) -> Result<i64> {
        self.write_wait(move |conn| repo::insert_snapshot(conn, &snap))
    }

    pub fn list_snapshots(&self, config_id: i64) -> Result<Vec<toolkit_core::ConfigSnapshot>> {
        let conn = self.readers.get()?;
        repo::list_snapshots(&conn, config_id)
    }

    pub fn get_snapshot(&self, id: i64) -> Result<Option<toolkit_core::ConfigSnapshot>> {
        let conn = self.readers.get()?;
        repo::get_snapshot(&conn, id)
    }

    pub fn prune_snapshots(
        &self,
        config_id: i64,
        keep: usize,
    ) -> Result<Vec<toolkit_core::ConfigSnapshot>> {
        self.write_wait(move |conn| repo::prune_snapshots(conn, config_id, keep))
    }

    /// data 根目录（图标/快照/pkgs 的父目录）
    pub fn data_root(&self) -> Result<PathBuf> {
        Ok(self
            .db_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")))
    }
}

// ── 安装来源与启动记录（M2）──────────────────────────────────────────────
pub use repo::SourceRow;

impl Store {
    pub fn add_source(&self, s: SourceRow) -> Result<()> {
        self.write_wait(move |conn| repo::insert_source(conn, &s))
    }

    pub fn list_sources(&self, tool_id: i64) -> Result<Vec<SourceRow>> {
        let conn = self.readers.get()?;
        repo::list_sources(&conn, tool_id)
    }

    /// 记录一次启动（含 pid/退出码/耗时），并刷新 use_score
    #[allow(clippy::too_many_arguments)]
    pub fn record_launch_full(
        &self,
        tool_id: i64,
        ts: i64,
        args: Option<String>,
        cwd: Option<String>,
        pid: Option<u32>,
        exit_code: Option<i32>,
        duration_ms: Option<i64>,
        result: &str,
    ) -> Result<()> {
        let r = result.to_string();
        self.write_wait(move |conn| {
            repo::record_launch_full(
                conn,
                tool_id,
                ts,
                args.as_deref(),
                cwd.as_deref(),
                pid,
                exit_code,
                duration_ms,
                &r,
            )
        })
    }
}

// ── 换机还原持久化（docs/02）─────────────────────────────────────────────
pub use repo::RestoreItemRow;

impl Store {
    pub fn begin_restore_run(
        &self,
        mode: &str,
        total: i64,
        host: String,
        os: String,
    ) -> Result<i64> {
        let m = mode.to_string();
        let ts = toolkit_platform::now_ms();
        self.write_wait(move |conn| repo::insert_restore_run(conn, &m, total, &host, &os, ts))
    }

    pub fn add_restore_item(&self, item: RestoreItemRow) -> Result<()> {
        self.write_wait(move |conn| repo::insert_restore_item(conn, &item))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_restore_item(
        &self,
        run_id: i64,
        tool_id: i64,
        status: String,
        exit_code: Option<i32>,
        log: String,
        started: Option<i64>,
        finished: Option<i64>,
    ) -> Result<()> {
        self.write_wait(move |conn| {
            repo::update_restore_item(
                conn, run_id, tool_id, &status, exit_code, &log, started, finished,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_restore_run(
        &self,
        run_id: i64,
        ok: i64,
        failed: i64,
        manual: i64,
        skipped: i64,
        status: String,
        note: Option<String>,
    ) -> Result<()> {
        let ts = toolkit_platform::now_ms();
        self.write_wait(move |conn| {
            repo::finish_restore_run(
                conn,
                run_id,
                ok,
                failed,
                manual,
                skipped,
                &status,
                ts,
                note.as_deref(),
            )
        })
    }

    pub fn list_restore_items(&self, run_id: i64) -> Result<Vec<RestoreItemRow>> {
        let conn = self.readers.get()?;
        repo::list_restore_items(&conn, run_id)
    }

    /// 还原计划的输入：全部已确认工具
    pub fn list_confirmed(&self, limit: usize) -> Result<Vec<Tool>> {
        let conn = self.readers.get()?;
        repo::list_confirmed(&conn, limit)
    }
}

// ── 离线安装包仓（docs/02 §3.2）──────────────────────────────────────────
pub use repo::ArtifactRow;

impl Store {
    pub fn add_artifact(&self, a: ArtifactRow) -> Result<i64> {
        self.write_wait(move |conn| repo::insert_artifact(conn, &a))
    }

    pub fn list_artifacts(&self, limit: usize) -> Result<Vec<ArtifactRow>> {
        let conn = self.readers.get()?;
        repo::list_artifacts(&conn, limit)
    }

    pub fn artifact_for_tool(&self, tool_id: i64) -> Result<Option<ArtifactRow>> {
        let conn = self.readers.get()?;
        repo::artifact_for_tool(&conn, tool_id)
    }

    pub fn delete_artifact(&self, id: i64) -> Result<()> {
        self.write_wait(move |conn| repo::delete_artifact(conn, id))
    }

    pub fn artifacts_total_bytes(&self) -> Result<i64> {
        let conn = self.readers.get()?;
        repo::artifacts_total_bytes(&conn)
    }
}

// ── 文档索引（M3）────────────────────────────────────────────────────────
pub use repo::{DocHit, DocRow};

impl Store {
    pub fn upsert_doc(&self, doc: DocRow, body: String) -> Result<i64> {
        self.write_wait(move |conn| repo::upsert_doc(conn, &doc, &body))
    }

    pub fn get_doc(&self, id: i64) -> Result<Option<DocRow>> {
        let conn = self.readers.get()?;
        repo::get_doc(&conn, id)
    }

    pub fn list_docs(&self, tool_id: Option<i64>, limit: usize) -> Result<Vec<DocRow>> {
        let conn = self.readers.get()?;
        repo::list_docs(&conn, tool_id, limit)
    }

    pub fn delete_doc(&self, id: i64) -> Result<()> {
        self.write_wait(move |conn| repo::delete_doc(conn, id))
    }

    pub fn count_docs(&self) -> Result<i64> {
        let conn = self.readers.get()?;
        repo::count_docs(&conn)
    }

    pub fn search_docs(&self, q: &SearchQuery) -> Result<Vec<DocHit>> {
        let conn = self.readers.get()?;
        repo::search_docs(&conn, q)
    }
}

// ── AI 缓存与用量（M4）───────────────────────────────────────────────────
impl Store {
    /// 命中缓存就直接返回，避免同输入重复付费
    pub fn ai_cache_get(&self, input_hash: &str) -> Result<Option<String>> {
        let conn = self.readers.get()?;
        Ok(conn
            .query_row(
                "SELECT output FROM ai_cache WHERE input_hash=?1",
                rusqlite::params![input_hash],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    pub fn ai_cache_put(
        &self,
        input_hash: String,
        task: String,
        model: String,
        output: String,
        tokens_in: i64,
        tokens_out: i64,
    ) -> Result<()> {
        let now = toolkit_platform::now_ms();
        self.write_wait(move |conn| {
            conn.execute(
                "INSERT INTO ai_cache(input_hash, task, model, output, tokens_in, tokens_out, created_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(input_hash) DO UPDATE SET output=excluded.output",
                rusqlite::params![input_hash, task, model, output, tokens_in, tokens_out, now],
            )?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ai_usage_add(
        &self,
        provider: String,
        model: String,
        task: String,
        tokens_in: i64,
        tokens_out: i64,
        ok: bool,
    ) -> Result<()> {
        let now = toolkit_platform::now_ms();
        self.write_wait(move |conn| {
            conn.execute(
                "INSERT INTO ai_usage(ts, provider, model, task, tokens_in, tokens_out, cost, ok)
                 VALUES(?1,?2,?3,?4,?5,?6,NULL,?7)",
                rusqlite::params![now, provider, model, task, tokens_in, tokens_out, ok as i64],
            )?;
            Ok(())
        })
    }

    /// (调用次数, 输入 token, 输出 token, 缓存条目数)
    pub fn ai_stats(&self) -> Result<(i64, i64, i64, i64)> {
        let conn = self.readers.get()?;
        let calls: i64 = conn.query_row("SELECT count(*) FROM ai_usage", [], |r| r.get(0))?;
        let tin: i64 =
            conn.query_row("SELECT ifnull(sum(tokens_in),0) FROM ai_usage", [], |r| {
                r.get(0)
            })?;
        let tout: i64 =
            conn.query_row("SELECT ifnull(sum(tokens_out),0) FROM ai_usage", [], |r| {
                r.get(0)
            })?;
        let cached: i64 = conn.query_row("SELECT count(*) FROM ai_cache", [], |r| r.get(0))?;
        Ok((calls, tin, tout, cached))
    }

    /// 今天的用量（用于预算护栏）
    pub fn ai_tokens_today(&self) -> Result<i64> {
        let conn = self.readers.get()?;
        let now = toolkit_platform::now_ms();
        let day_start = now - (now % 86_400_000);
        Ok(conn.query_row(
            "SELECT ifnull(sum(ifnull(tokens_in,0)+ifnull(tokens_out,0)),0) FROM ai_usage WHERE ts>=?1",
            rusqlite::params![day_start],
            |r| r.get(0),
        )?)
    }
}

impl Store {
    /// 正文文件位置：`data/docs/<doc_id>.txt`
    pub fn doc_text_path(&self, doc_id: i64) -> PathBuf {
        self.db_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
            .join("docs")
            .join(format!("{doc_id}.txt"))
    }

    pub fn read_doc_text(&self, doc_id: i64) -> Option<String> {
        std::fs::read_to_string(self.doc_text_path(doc_id)).ok()
    }

    pub fn write_doc_text(&self, doc_id: i64, text: &str) -> Result<()> {
        let p = self.doc_text_path(doc_id);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, text)?;
        Ok(())
    }
}

impl Store {
    /// 列出全部设置（诊断包用；调用方负责脱敏）
    pub fn list_settings(&self) -> Result<Vec<(String, String)>> {
        let conn = self.readers.get()?;
        let mut stmt = conn.prepare("SELECT key, value FROM settings ORDER BY key")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 库完整性快速检查（便携介质/异常退出后排查用）
    pub fn quick_check(&self) -> Result<String> {
        let conn = self.readers.get()?;
        Ok(conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))?)
    }
}
