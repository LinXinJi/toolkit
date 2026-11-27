//! 仓储层：SQL 与行映射都关在这里。
//!
//! 约定：
//! * 参数一律用带编号的 `?1..?n`（prepare_cached 复用文本）
//! * 动态拼接的 SQL 用位置式 `?`，并按 SQL 文本出现顺序压值

use rusqlite::{params, Connection, OptionalExtension, Row};

use toolkit_core::model::{LaunchSpec, Tool, ToolKind, ToolStatus, ToolSummary};
use toolkit_core::text::{index_tokens, match_expr, query_tokens};
use toolkit_core::{SearchQuery, Stats};

use crate::Result;

/// 必须与 `map_tool` 的下标顺序严格一致
pub const TOOL_COLS: &str = "\
t.id, t.uid, t.name, t.kind, t.path, t.path_key, t.root_id, t.rel_path, t.launch_spec, \
t.version, t.version_raw, t.version_src, t.arch, t.subsystem, t.vendor, t.category_id, \
t.desc_short, t.desc_long, t.desc_src, t.status, t.size_bytes, t.mtime, t.head_hash, \
t.icon_key, t.favorite, t.is_portable, t.use_score, t.first_seen, t.last_seen, \
t.last_launched, t.launch_count, t.extra";

pub const SUMMARY_COLS: &str = "\
t.id, t.name, t.kind, t.version, t.path, t.desc_short, t.icon_key, t.favorite, \
t.use_score, t.status, t.last_launched";

const INSERT_SQL: &str = "\
INSERT INTO tools (uid, name, kind, path, path_key, root_id, rel_path, launch_spec,
  version, version_raw, version_src, arch, subsystem, vendor, category_id,
  desc_short, desc_long, desc_src, status, size_bytes, mtime, head_hash,
  icon_key, favorite, is_portable, use_score, first_seen, last_seen,
  last_launched, launch_count, extra)
VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,
  ?23,?24,?25,?26,?27,?28,?29,?30,?31)";

const UPDATE_SQL: &str = "\
UPDATE tools SET
  name=?2, kind=?3, path=?4, root_id=?5, rel_path=?6, launch_spec=?7,
  version=?8, version_raw=?9, version_src=?10, arch=?11, subsystem=?12, vendor=?13,
  desc_short=?14, desc_long=?15, desc_src=?16, status=?17, size_bytes=?18, mtime=?19,
  head_hash=?20, icon_key=?21, is_portable=?22, last_seen=?23,
  category_id=coalesce(?24, category_id), extra=coalesce(?25, extra)
WHERE path_key=?1";

pub fn upsert_tool(conn: &Connection, t: &Tool) -> Result<i64> {
    let launch_spec = serde_json::to_string(&t.launch_spec)?;
    let extra = match &t.extra {
        Some(v) => Some(serde_json::to_string(v)?),
        None => None,
    };
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM tools WHERE path_key=?1",
            params![t.path_key],
            |r| r.get(0),
        )
        .optional()?;

    let id = match existing {
        Some(id) => {
            conn.prepare_cached(UPDATE_SQL)?.execute(params![
                t.path_key,
                t.name,
                t.kind.as_str(),
                t.path,
                t.root_id,
                t.rel_path,
                launch_spec,
                t.version,
                t.version_raw,
                t.version_src,
                t.arch,
                t.subsystem,
                t.vendor,
                t.desc_short,
                t.desc_long,
                t.desc_src,
                t.status.as_str(),
                t.size_bytes,
                t.mtime,
                t.head_hash,
                t.icon_key,
                t.is_portable as i64,
                t.last_seen,
                t.category_id,
                extra,
            ])?;
            id
        }
        None => {
            conn.prepare_cached(INSERT_SQL)?.execute(params![
                t.uid,
                t.name,
                t.kind.as_str(),
                t.path,
                t.path_key,
                t.root_id,
                t.rel_path,
                launch_spec,
                t.version,
                t.version_raw,
                t.version_src,
                t.arch,
                t.subsystem,
                t.vendor,
                t.category_id,
                t.desc_short,
                t.desc_long,
                t.desc_src,
                t.status.as_str(),
                t.size_bytes,
                t.mtime,
                t.head_hash,
                t.icon_key,
                t.favorite as i64,
                t.is_portable as i64,
                t.use_score,
                t.first_seen,
                t.last_seen,
                t.last_launched,
                t.launch_count,
                extra,
            ])?;
            conn.last_insert_rowid()
        }
    };

    fts_sync(conn, id, t)?;
    Ok(id)
}

pub fn delete_tool(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM tools_fts WHERE rowid=?1", params![id])?;
    conn.execute("DELETE FROM tools WHERE id=?1", params![id])?;
    Ok(())
}

/// 把一条工具写进 FTS。汉字部分预切成 bigram，否则 unicode61 会把
/// 「好用的解压工具」当一个 token，"解压"永远搜不到。
fn fts_sync(conn: &Connection, id: i64, t: &Tool) -> Result<()> {
    // contentless_delete 让"先删后插"成为幂等 upsert
    conn.execute("DELETE FROM tools_fts WHERE rowid=?1", params![id])?;

    let name_tokens = index_tokens(&t.name);
    let desc_short = t
        .desc_short
        .as_deref()
        .map(index_tokens)
        .unwrap_or_default();
    let desc_long = t.desc_long.as_deref().map(index_tokens).unwrap_or_default();
    let vendor = t.vendor.as_deref().map(index_tokens).unwrap_or_default();

    conn.prepare_cached(
        "INSERT INTO tools_fts(rowid, name, name_tokens, desc_short, desc_long, vendor, tags)
         VALUES (?1,?2,?3,?4,?5,?6,'')",
    )?
    .execute(params![
        id,
        t.name,
        name_tokens,
        desc_short,
        desc_long,
        vendor
    ])?;
    Ok(())
}

pub fn get_tool(conn: &Connection, id: i64) -> Result<Option<Tool>> {
    let sql = format!("SELECT {TOOL_COLS} FROM tools t WHERE t.id=?1");
    let r = conn.query_row(&sql, params![id], map_tool).optional()?;
    Ok(r)
}

pub fn get_by_path_key(conn: &Connection, key: &str) -> Result<Option<Tool>> {
    let sql = format!("SELECT {TOOL_COLS} FROM tools t WHERE t.path_key=?1");
    Ok(conn.query_row(&sql, params![key], map_tool).optional()?)
}

pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM tools", [], |r| r.get(0))?)
}

pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            params![key],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings(key,value,updated_at) VALUES(?1,?2,?3)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
        params![key, value, toolkit_platform::now_ms()],
    )?;
    Ok(())
}

pub fn record_launch(conn: &Connection, tool_id: i64, ts: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO launches(tool_id, ts, result) VALUES(?1,?2,'ok')",
        params![tool_id, ts],
    )?;
    let (n, last): (i64, Option<i64>) = conn.query_row(
        "SELECT count(*), max(ts) FROM launches WHERE tool_id=?1",
        params![tool_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let score = toolkit_core::use_score(n, last, ts);
    conn.execute(
        "UPDATE tools SET launch_count=?2, last_launched=?3, use_score=?4 WHERE id=?1",
        params![tool_id, n, last, score],
    )?;
    Ok(())
}

/// 增量扫描指纹行。一次性批量写入，不要逐条 execute。
#[derive(Debug, Clone, PartialEq)]
pub struct CacheRow {
    pub path_key: String,
    pub root_id: i64,
    pub size: i64,
    pub mtime: i64,
    pub head_hash: Option<String>,
    /// pe|script|doc|skip|dir
    pub verdict: String,
    pub sig_json: Option<String>,
    pub checked_at: i64,
}

pub fn upsert_cache(conn: &Connection, row: &CacheRow) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO file_cache(path_key, root_id, size, mtime, head_hash, verdict, sig_json, checked_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(path_key) DO UPDATE SET
           root_id=excluded.root_id, size=excluded.size, mtime=excluded.mtime,
           head_hash=excluded.head_hash, verdict=excluded.verdict,
           sig_json=excluded.sig_json, checked_at=excluded.checked_at",
    )?
    .execute(params![
        row.path_key,
        row.root_id,
        row.size,
        row.mtime,
        row.head_hash,
        row.verdict,
        row.sig_json,
        row.checked_at
    ])?;
    Ok(())
}

/// 预载某个 root 的指纹：(size, mtime)。
/// 扫描 5 万个文件时逐条查库是主要开销，必须整表载入内存做比对。
pub fn load_cache(
    conn: &Connection,
    root_id: i64,
) -> Result<std::collections::HashMap<String, (i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT path_key, ifnull(size,0), ifnull(mtime,0) FROM file_cache WHERE root_id=?1",
    )?;
    let rows = stmt.query_map(params![root_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?),
        ))
    })?;
    let mut map = std::collections::HashMap::new();
    for r in rows {
        let (k, v) = r?;
        map.insert(k, v);
    }
    Ok(map)
}

/// 扫描根登记（同路径复用）。
pub fn upsert_root(
    conn: &Connection,
    path: &str,
    kind: &str,
    volume_id: Option<&str>,
) -> Result<i64> {
    if let Some(id) = conn
        .query_row("SELECT id FROM roots WHERE path=?1", params![path], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO roots(path, kind, volume_id, enabled) VALUES(?1,?2,?3,1)",
        params![path, kind, volume_id],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn list_by_status(conn: &Connection, root_id: Option<i64>, limit: usize) -> Result<Vec<Tool>> {
    let sql = format!(
        "SELECT {TOOL_COLS} FROM tools t WHERE t.status<>'ok' \
         AND (?1 IS NULL OR t.root_id = ?1) ORDER BY t.name LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![root_id, limit.max(1) as i64], map_tool)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn stats(conn: &Connection) -> Result<Stats> {
    let total = count(conn)?;
    let favorites: i64 = conn.query_row("SELECT count(*) FROM tools WHERE favorite=1", [], |r| {
        r.get(0)
    })?;
    let missing: i64 = conn.query_row("SELECT count(*) FROM tools WHERE status<>'ok'", [], |r| {
        r.get(0)
    })?;
    let launches: i64 = conn.query_row("SELECT count(*) FROM launches", [], |r| r.get(0))?;

    let mut by_kind = std::collections::BTreeMap::new();
    let mut stmt = conn.prepare("SELECT kind, count(*) FROM tools GROUP BY kind")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for r in rows {
        let (k, n) = r?;
        by_kind.insert(k, n);
    }

    Ok(Stats {
        total,
        favorites,
        missing,
        launches,
        by_kind,
    })
}

/// 检索：FTS + 过滤 + 排序。
///
/// 排序策略：
/// 1. 精确名命中优先（`LIKE %query%`，保证"输入 git 时 git 排在 GitHub Desktop 前面"）
/// 2. bm25（weights: name 10 / bigram 6 / 简短描述 3 / 长描述 1 / 厂商 1）
/// 3. use_score（常用度）
pub fn search(conn: &Connection, q: &SearchQuery) -> Result<Vec<ToolSummary>> {
    let tokens = query_tokens(&q.free);
    let expr = match_expr(&tokens);

    let mut sql = format!("SELECT {SUMMARY_COLS} FROM tools t");
    if expr.is_some() {
        sql.push_str(" JOIN tools_fts ON tools_fts.rowid = t.id");
    }

    let mut conds: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let mut order_vals: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(e) = &expr {
        conds.push("tools_fts MATCH ?".to_string());
        vals.push(rusqlite::types::Value::Text(e.clone()));
    }
    if !q.kinds.is_empty() {
        let ph = vec!["?"; q.kinds.len()].join(",");
        conds.push(format!("t.kind IN ({ph})"));
        for k in &q.kinds {
            vals.push(rusqlite::types::Value::Text(k.as_str().to_string()));
        }
    }
    if let Some(st) = q.status {
        conds.push("t.status = ?".to_string());
        vals.push(rusqlite::types::Value::Text(st.as_str().to_string()));
    }
    if q.favorite_only {
        conds.push("t.favorite = 1".to_string());
    }
    for tag in &q.tags {
        conds.push(
            "EXISTS (SELECT 1 FROM tool_tags tt JOIN tags g ON g.id=tt.tag_id \
             WHERE tt.tool_id=t.id AND g.name=?)"
                .to_string(),
        );
        vals.push(rusqlite::types::Value::Text(tag.clone()));
    }
    if let Some(c) = &q.category {
        conds.push(
            "EXISTS (SELECT 1 FROM categories c2 WHERE c2.id=t.category_id AND c2.name=?)"
                .to_string(),
        );
        vals.push(rusqlite::types::Value::Text(c.clone()));
    }

    if !conds.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conds.join(" AND "));
    }

    if !tokens.raw.is_empty() {
        order.push(
            "CASE WHEN lower(t.name) = ? THEN 0 WHEN lower(t.name) LIKE ? THEN 1 ELSE 2 END ASC"
                .to_string(),
        );
        order_vals.push(rusqlite::types::Value::Text(tokens.raw.clone()));
        order_vals.push(rusqlite::types::Value::Text(format!("%{}%", tokens.raw)));
    }
    if expr.is_some() {
        order.push("bm25(tools_fts, 10.0, 6.0, 3.0, 1.0, 1.0, 1.0) ASC".to_string());
    }
    order.push("t.use_score DESC".to_string());
    order.push("t.name ASC".to_string());

    sql.push_str(" ORDER BY ");
    sql.push_str(&order.join(", "));
    sql.push_str(" LIMIT ? OFFSET ?");

    vals.extend(order_vals);
    vals.push(rusqlite::types::Value::Integer(q.limit.max(1) as i64));
    vals.push(rusqlite::types::Value::Integer(q.offset as i64));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals), map_summary)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn map_tool(row: &Row<'_>) -> rusqlite::Result<Tool> {
    let launch_spec_json: String = row.get(8)?;
    let kind: String = row.get(3)?;
    let status: String = row.get(19)?;
    let extra_json: Option<String> = row.get(31)?;
    let launch_spec: LaunchSpec = match serde_json::from_str(&launch_spec_json) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "launch_spec JSON 损坏，回退为空");
            LaunchSpec::default()
        }
    };
    Ok(Tool {
        id: Some(row.get(0)?),
        uid: row.get(1)?,
        name: row.get(2)?,
        kind: ToolKind::parse(&kind),
        path: row.get(4)?,
        path_key: row.get(5)?,
        root_id: row.get(6)?,
        rel_path: row.get(7)?,
        launch_spec,
        version: row.get(9)?,
        version_raw: row.get(10)?,
        version_src: row.get(11)?,
        arch: row.get(12)?,
        subsystem: row.get(13)?,
        vendor: row.get(14)?,
        category_id: row.get(15)?,
        desc_short: row.get(16)?,
        desc_long: row.get(17)?,
        desc_src: row.get(18)?,
        status: ToolStatus::parse(&status),
        size_bytes: row.get(20)?,
        mtime: row.get(21)?,
        head_hash: row.get(22)?,
        icon_key: row.get(23)?,
        favorite: row.get::<_, i64>(24)? != 0,
        is_portable: row.get::<_, i64>(25)? != 0,
        use_score: row.get(26)?,
        first_seen: row.get(27)?,
        last_seen: row.get(28)?,
        last_launched: row.get(29)?,
        launch_count: row.get(30)?,
        extra: extra_json.and_then(|j| serde_json::from_str(&j).ok()),
    })
}

fn map_summary(row: &Row<'_>) -> rusqlite::Result<ToolSummary> {
    let kind: String = row.get(2)?;
    let status: String = row.get(9)?;
    Ok(ToolSummary {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: ToolKind::parse(&kind),
        version: row.get(3)?,
        path: row.get(4)?,
        desc_short: row.get(5)?,
        icon_key: row.get(6)?,
        favorite: row.get::<_, i64>(7)? != 0,
        use_score: row.get(8)?,
        status: ToolStatus::parse(&status),
        last_launched: row.get(10)?,
    })
}
