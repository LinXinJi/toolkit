//! 单写者 actor。
//!
//! 为什么这么做：
//! * 多线程直接写 SQLite 只会换来 endless 的 SQLITE_BUSY 和 WAL 抖动
//! * 扫描时一次事务写 500 条，比 500 次单条事务快一个数量级
//! * 调用方（UI/IPC）永不阻塞在磁盘 IO 上

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use rusqlite::Connection;

use toolkit_core::Tool;

use crate::{repo, Error, Result};

/// 在写线程上执行的自定义写操作（必须自己保证幂等/事务语义）
pub type WriteOp = Box<dyn FnOnce(&Connection) -> Result<()> + Send>;

pub enum WriteCmd {
    /// 批量 upsert（一次事务）
    Tools(Vec<Tool>),
    /// 扫描批次：工具 + 指纹一起写，一个事务搞定
    Batch(Vec<Tool>, Vec<repo::CacheRow>),
    Delete(i64),
    Setting(String, String),
    /// (tool_id, 启动时间戳)
    Launch(i64, i64),
    /// 扫描过程增量更新：写 scans.note 进度
    ScanMark(i64, String),
    /// 逃生口：需要事务语义的复杂写操作（如 VACUUM INTO）
    Fn(WriteOp),
    Flush(Sender<()>),
    Shutdown(Sender<()>),
}

pub struct WriterHandle {
    tx: Sender<WriteCmd>,
    join: Option<JoinHandle<()>>,
    /// 写失败不能静默：调用方（UI/CLI）必须能发现
    errors: Arc<Mutex<Vec<String>>>,
}

impl WriterHandle {
    pub fn spawn(db_path: &Path, pragmas: &[String], batch_size: usize) -> Result<WriterHandle> {
        let (tx, rx) = mpsc::channel::<WriteCmd>();
        let path: PathBuf = db_path.to_path_buf();
        let pragmas: Vec<String> = pragmas.to_vec();
        let batch = batch_size.max(1);
        let errors = Arc::new(Mutex::new(Vec::new()));
        let errs = errors.clone();
        let join = std::thread::Builder::new()
            .name("toolkit-writer".to_string())
            .spawn(move || {
                if let Err(e) = run(&path, &pragmas, batch, rx, &errs) {
                    tracing::error!(error = %e, "写线程异常退出");
                    errs.lock().map(|mut v| v.push(e.to_string())).ok();
                }
            })?;
        Ok(WriterHandle {
            tx,
            join: Some(join),
            errors,
        })
    }

    /// 取走目前为止的写失败（被调用过就清空）
    pub fn drain_errors(&self) -> Vec<String> {
        self.errors
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }

    pub fn send(&self, cmd: WriteCmd) -> Result<()> {
        self.tx.send(cmd).map_err(|_| Error::WriterClosed)
    }

    /// 阻塞直到之前的写操作全部提交
    pub fn flush(&self) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(WriteCmd::Flush(tx))?;
        rx.recv().map_err(|_| Error::WriterClosed)
    }

    pub fn shutdown(&mut self) {
        let (tx, rx) = mpsc::channel();
        if self.send(WriteCmd::Shutdown(tx)).is_ok() {
            let _ = rx.recv();
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WriterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(
    path: &Path,
    pragmas: &[String],
    batch_size: usize,
    rx: Receiver<WriteCmd>,
    errors: &Arc<Mutex<Vec<String>>>,
) -> Result<()> {
    let mut conn = Connection::open(path)?;
    if !pragmas.is_empty() {
        conn.execute_batch(&pragmas.join("\n"))?;
    }
    let mut pending: Vec<WriteCmd> = Vec::with_capacity(batch_size);

    loop {
        let cmd = match rx.recv() {
            Ok(c) => c,
            Err(_) => break, // 所有发送端已释放
        };
        match cmd {
            WriteCmd::Flush(ack) => {
                commit(&mut conn, &mut pending, errors);
                let _ = ack.send(());
            }
            WriteCmd::Shutdown(ack) => {
                commit(&mut conn, &mut pending, errors);
                let _ = ack.send(());
                break;
            }
            // Fn 必须在事务外执行：VACUUM INTO 这类语句不允许出现在事务里
            WriteCmd::Fn(f) => {
                commit(&mut conn, &mut pending, errors);
                if let Err(e) = f(&conn) {
                    let msg = format!("写操作失败: {e}");
                    tracing::error!(error = %e, "自定义写操作失败");
                    record(errors, msg);
                }
            }
            other => {
                pending.push(other);
                if pending.len() >= batch_size {
                    commit(&mut conn, &mut pending, errors);
                }
            }
        }
    }
    commit(&mut conn, &mut pending, errors);
    Ok(())
}

fn record(errors: &Arc<Mutex<Vec<String>>>, msg: String) {
    if let Ok(mut v) = errors.lock() {
        // 防止错误刷爆内存（只保留最近 100 条）
        if v.len() >= 100 {
            v.remove(0);
        }
        v.push(msg);
    }
}

/// 一条事务内应用整批。单条失败只记录日志，不影响同批其他语句
/// （SQLite 语句级失败不会自动回滚事务，unless ABORT/IOERR）。
fn commit(conn: &mut Connection, pending: &mut Vec<WriteCmd>, errors: &Arc<Mutex<Vec<String>>>) {
    if pending.is_empty() {
        return;
    }
    let started = std::time::Instant::now();
    let n = pending.len();

    let tx = match conn.transaction() {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(error = %e, "开启事务失败，丢弃本批写入");
            record(errors, format!("开启事务失败: {e}"));
            pending.clear();
            return;
        }
    };
    for cmd in pending.drain(..) {
        if let Err(e) = apply(&tx, cmd) {
            tracing::error!(error = %e, "写操作失败");
            record(errors, format!("写操作失败: {e}"));
        }
    }
    if let Err(e) = tx.commit() {
        tracing::error!(error = %e, "提交失败");
        record(errors, format!("提交失败: {e}"));
    } else {
        tracing::debug!(
            cmds = n,
            ms = started.elapsed().as_millis() as u64,
            "批量提交完成"
        );
    }
}

fn apply(conn: &Connection, cmd: WriteCmd) -> Result<()> {
    match cmd {
        WriteCmd::Tools(tools) => {
            for t in &tools {
                repo::upsert_tool(conn, t)?;
            }
        }
        WriteCmd::Batch(tools, cache) => {
            for t in &tools {
                repo::upsert_tool(conn, t)?;
            }
            for row in &cache {
                repo::upsert_cache(conn, row)?;
            }
        }
        WriteCmd::ScanMark(id, note) => {
            conn.execute(
                "UPDATE scans SET note=?2 WHERE id=?1",
                rusqlite::params![id, note],
            )?;
        }
        WriteCmd::Delete(id) => repo::delete_tool(conn, id)?,
        WriteCmd::Setting(k, v) => repo::set_setting(conn, &k, &v)?,
        WriteCmd::Launch(id, ts) => repo::record_launch(conn, id, ts)?,
        // 理论上不可达：run() 已经把 Fn 提到事务外执行
        WriteCmd::Fn(_) => tracing::error!("Fn 命令被错误地放入批量事务，已跳过"),
        WriteCmd::Flush(_) | WriteCmd::Shutdown(_) => {}
    }
    Ok(())
}
