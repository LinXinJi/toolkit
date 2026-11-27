//! 读连接池。
//!
//! 每个连接都带 `query_only=ON`：读路径永远不会意外加写锁，
//! 单写者 actor 的假设才成立。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;

use crate::Result;

pub struct ReaderPool {
    path: PathBuf,
    pragmas: Vec<String>,
    idle: Mutex<Vec<Connection>>,
    max_idle: usize,
}

impl ReaderPool {
    pub fn new(path: &Path, pragmas: Vec<String>, max_idle: usize) -> ReaderPool {
        ReaderPool {
            path: path.to_path_buf(),
            pragmas,
            idle: Mutex::new(Vec::new()),
            max_idle,
        }
    }

    fn open(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path)?;
        if !self.pragmas.is_empty() {
            conn.execute_batch(&self.pragmas.join("\n"))?;
        }
        Ok(conn)
    }

    pub fn get(&self) -> Result<ConnLease<'_>> {
        let conn = {
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            idle.pop()
        };
        let conn = match conn {
            Some(c) => c,
            None => self.open()?,
        };
        Ok(ConnLease {
            pool: self,
            conn: Some(conn),
        })
    }

    /// 预热：UI 启动后立刻可用，不用等第一次查询
    pub fn warm(&self, n: usize) -> Result<()> {
        for _ in 0..n {
            let c = self.open()?;
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            if idle.len() >= self.max_idle {
                break;
            }
            idle.push(c);
        }
        Ok(())
    }
}

pub struct ConnLease<'a> {
    pool: &'a ReaderPool,
    conn: Option<Connection>,
}

impl std::ops::Deref for ConnLease<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("lease 已释放")
    }
}

impl std::ops::DerefMut for ConnLease<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("lease 已释放")
    }
}

impl Drop for ConnLease<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let mut idle = self.pool.idle.lock().unwrap_or_else(|e| e.into_inner());
            if idle.len() < self.pool.max_idle {
                idle.push(conn);
            }
        }
    }
}
