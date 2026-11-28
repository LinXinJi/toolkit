//! 仓储层：SQL 与行映射都关在这里。
//!
//! 约定：
//! * 参数一律用带编号的 `?1..?n`（prepare_cached 复用文本）
//! * 动态拼接的 SQL 用位置式 `?`，并按 SQL 文本出现顺序压值

use rusqlite::{params, Connection, OptionalExtension, Row};

use toolkit_core::model::{
    ConfigFile, ConfigKind, ConfigSnapshot, LaunchSpec, ReviewState, SnapshotReason, Tool,
    ToolKind, ToolStatus, ToolSummary,
};
use toolkit_core::text::{index_tokens, match_expr, query_tokens};
use toolkit_core::{SearchQuery, Stats};

use crate::Result;

/// 必须与 `map_tool` 的下标顺序严格一致
pub const TOOL_COLS: &str = "\
t.id, t.uid, t.name, t.kind, t.path, t.path_key, t.root_id, t.rel_path, t.launch_spec, \
t.version, t.version_raw, t.version_src, t.arch, t.subsystem, t.vendor, t.category_id, \
t.desc_short, t.desc_long, t.desc_src, t.status, t.size_bytes, t.mtime, t.head_hash, \
t.icon_key, t.favorite, t.is_portable, t.use_score, t.first_seen, t.last_seen, \
t.last_launched, t.launch_count, t.extra, \
t.review_state, t.source, t.reviewed_at, t.review_note";

pub const SUMMARY_COLS: &str = "\
t.id, t.name, t.kind, t.version, t.path, t.desc_short, t.icon_key, t.favorite, \
t.use_score, t.status, t.last_launched";

const INSERT_SQL: &str = "\
INSERT INTO tools (uid, name, kind, path, path_key, root_id, rel_path, launch_spec,
  version, version_raw, version_src, arch, subsystem, vendor, category_id,
  desc_short, desc_long, desc_src, status, size_bytes, mtime, head_hash,
  icon_key, favorite, is_portable, use_score, first_seen, last_seen,
  last_launched, launch_count, extra, review_state, source, reviewed_at)
VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,
  ?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34)";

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
                t.review_state.as_str(),
                t.source,
                t.reviewed_at,
            ])?;
            conn.last_insert_rowid()
        }
    };

    fts_sync(conn, id, t)?;
    Ok(id)
}

/// 星标（收藏）。只动 favorite 一列：它是"人的判断"，不该被扫描/重扫覆盖，
/// 所以单独一条语句，而不是走 upsert_tool（那条 UPDATE 分支碰不到 favorite）。
pub fn set_favorite(conn: &Connection, id: i64, on: bool) -> Result<usize> {
    let n = conn.execute(
        "UPDATE tools SET favorite=?2 WHERE id=?1",
        params![id, on as i64],
    )?;
    Ok(n)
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
    record_launch_full(conn, tool_id, ts, None, None, None, None, None, "ok")
}

/// 完整启动记录。`use_score` 以"启动次数 + 最近时间"重算。
#[allow(clippy::too_many_arguments)]
pub fn record_launch_full(
    conn: &Connection,
    tool_id: i64,
    ts: i64,
    args: Option<&str>,
    cwd: Option<&str>,
    pid: Option<u32>,
    exit_code: Option<i32>,
    duration_ms: Option<i64>,
    result: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO launches(tool_id, ts, args, cwd, pid, exit_code, duration_ms, result)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            tool_id,
            ts,
            args,
            cwd,
            pid.map(|p| p as i64),
            exit_code.map(|c| c as i64),
            duration_ms,
            result
        ],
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
    let total: i64 = conn.query_row(
        "SELECT count(*) FROM tools WHERE review_state='confirmed'",
        [],
        |r| r.get(0),
    )?;
    let pending: i64 = conn.query_row(
        "SELECT count(*) FROM tools WHERE review_state='pending'",
        [],
        |r| r.get(0),
    )?;
    let favorites: i64 =
        conn.query_row("SELECT count(*) FROM tools WHERE favorite=1", [], |r| {
            r.get(0)
        })?;
    let missing: i64 =
        conn.query_row("SELECT count(*) FROM tools WHERE status<>'ok'", [], |r| {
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
        pending,
        favorites,
        missing,
        launches,
        by_kind,
    })
}

/// 检索：FTS（词级 + 前缀）+ LIKE（中缀兜底）+ 过滤 + 排序。
///
/// 为什么要两层：
/// * FTS5 是**词级**匹配，`note` 搜不到 `notepad` —— 所以 ASCII 词用前缀查询 `"note"*`
/// * 前缀也救不了中缀：`lookup` 永远匹配不到 `nslookup` —— 所以再用 LIKE 兜一层
///
/// 结果顺序：FTS 命中的（bm25 排序）在前，LIKE 补上的（精确/前缀/包含）在后，
/// 这样"最好猜的"不会因为兜底查询而被稀释。
pub fn search(conn: &Connection, q: &SearchQuery) -> Result<Vec<ToolSummary>> {
    let tokens = query_tokens(&q.free);
    let expr = match_expr(&tokens);
    let limit = q.limit.max(1);

    let mut out = if let Some(e) = &expr {
        run_query(conn, q, Some(e), None, &Default::default(), limit)?
    } else if tokens.raw.is_empty() {
        run_query(conn, q, None, None, &Default::default(), limit)?
    } else {
        Vec::new()
    };

    // LIKE 兜底：只补 FTS 没覆盖到的名额
    if out.len() < limit && !tokens.raw.is_empty() {
        let have: std::collections::HashSet<i64> = out.iter().map(|t| t.id).collect();
        let rest = limit - out.len();
        let extra = run_query(conn, q, None, Some(&tokens.raw), &have, rest)?;
        out.extend(extra);
    }
    if q.offset > 0 && out.len() > q.offset {
        out.drain(..q.offset);
    }
    Ok(out)
}

/// 把 `SearchQuery` 里的过滤条件压成 (条件片段, 绑定值)。
///
/// 抽出来是为了让「按类型计数」（`count_by_kind`）和「列表」（`run_query`）
/// 用**同一套过滤逻辑**——计数和列表不一致是很烦人的 bug（曾经就发生过：
/// 前端拿列表前 500 条去数，脚本类显示 1 条，点进去 142 条）。
///
/// `include_kinds=false` 时跳过 `kind:` 过滤：计数时要按 kind 分组，
/// 不能先用 kind 把结果筛成一种。
fn push_filters(
    conds: &mut Vec<String>,
    vals: &mut Vec<rusqlite::types::Value>,
    q: &SearchQuery,
    include_kinds: bool,
) {
    if include_kinds && !q.kinds.is_empty() {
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
    // 默认只看已确认：草稿必须经过审核队列才会出现在正常列表里
    if let Some(rs) = q.review.as_str() {
        conds.push("t.review_state = ?".to_string());
        vals.push(rusqlite::types::Value::Text(rs.to_string()));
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
}

/// 按类型计数：与列表用同一套过滤，但**不受 limit 影响**。
///
/// 文本条件用「FTS 成员 OR LIKE」，与 `search` 的两轮语义对齐：
/// 列表是"先 FTS 再 LIKE 补名额"，计数则是"任意一轮能命中就算一条"。
pub fn count_by_kind(conn: &Connection, q: &SearchQuery) -> Result<Vec<(String, i64)>> {
    let tokens = query_tokens(&q.free);
    let expr = match_expr(&tokens);
    let like = tokens.raw.to_lowercase();

    let mut conds: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    push_filters(&mut conds, &mut vals, q, false);

    if let Some(e) = &expr {
        conds.push(
            "(t.id IN (SELECT rowid FROM tools_fts WHERE tools_fts MATCH ?) \
             OR lower(t.name) LIKE ? OR lower(t.path) LIKE ?)"
                .to_string(),
        );
        vals.push(rusqlite::types::Value::Text(e.to_string()));
        vals.push(rusqlite::types::Value::Text(format!("%{like}%")));
        vals.push(rusqlite::types::Value::Text(format!("%{like}%")));
    } else if !like.is_empty() {
        // 有自由词但拼不出 FTS 表达式（比如只有标点）→ 纯 LIKE
        conds.push("(lower(t.name) LIKE ? OR lower(t.path) LIKE ?)".to_string());
        vals.push(rusqlite::types::Value::Text(format!("%{like}%")));
        vals.push(rusqlite::types::Value::Text(format!("%{like}%")));
    }

    let mut sql = String::from("SELECT t.kind AS k, count(*) FROM tools t");
    if !conds.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conds.join(" AND "));
    }
    sql.push_str(" GROUP BY t.kind ORDER BY count(*) DESC");

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// 一次具体查询：`fts` 与 `like` 互斥（都不给 = 纯过滤列表）。
fn run_query(
    conn: &Connection,
    q: &SearchQuery,
    fts: Option<&str>,
    like: Option<&str>,
    exclude: &std::collections::HashSet<i64>,
    limit: usize,
) -> Result<Vec<ToolSummary>> {
    let mut sql = format!("SELECT {SUMMARY_COLS} FROM tools t");
    if fts.is_some() {
        sql.push_str(" JOIN tools_fts ON tools_fts.rowid = t.id");
    }

    let mut conds: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(e) = fts {
        conds.push("tools_fts MATCH ?".to_string());
        vals.push(rusqlite::types::Value::Text(e.to_string()));
    }
    if let Some(pattern) = like {
        conds.push("(lower(t.name) LIKE ? OR lower(t.path) LIKE ?)".to_string());
        let p = format!("%{}%", pattern.to_lowercase());
        vals.push(rusqlite::types::Value::Text(p.clone()));
        vals.push(rusqlite::types::Value::Text(p));
    }
    push_filters(&mut conds, &mut vals, q, true);
    if !exclude.is_empty() {
        let ph = vec!["?"; exclude.len()].join(",");
        conds.push(format!("t.id NOT IN ({ph})"));
        for id in exclude {
            vals.push(rusqlite::types::Value::Integer(*id));
        }
    }

    if !conds.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conds.join(" AND "));
    }

    // 排序里的占位符必须排在 WHERE 的绑定值之后
    let mut order_vals: Vec<rusqlite::types::Value> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let raw = q.free.trim().to_lowercase();
    if !raw.is_empty() {
        if like.is_some() {
            order.push(
                "CASE WHEN lower(t.name)=? THEN 0 WHEN lower(t.name) LIKE ? THEN 1 \
                 WHEN lower(t.name) LIKE ? THEN 2 ELSE 3 END ASC"
                    .to_string(),
            );
            order_vals.push(rusqlite::types::Value::Text(raw.clone()));
            order_vals.push(rusqlite::types::Value::Text(format!("{raw}%")));
            order_vals.push(rusqlite::types::Value::Text(format!("%{raw}%")));
        } else {
            order.push(
                "CASE WHEN lower(t.name)=? THEN 0 WHEN lower(t.name) LIKE ? THEN 1 ELSE 2 END ASC"
                    .to_string(),
            );
            order_vals.push(rusqlite::types::Value::Text(raw.clone()));
            order_vals.push(rusqlite::types::Value::Text(format!("%{raw}%")));
        }
    }
    if fts.is_some() {
        order.push("bm25(tools_fts, 10.0, 6.0, 3.0, 1.0, 1.0, 1.0) ASC".to_string());
    }
    order.push("t.use_score DESC".to_string());
    order.push("t.name ASC".to_string());

    sql.push_str(" ORDER BY ");
    sql.push_str(&order.join(", "));
    sql.push_str(" LIMIT ?");
    vals.extend(order_vals);
    vals.push(rusqlite::types::Value::Integer(limit as i64));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals), map_summary)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

// ── 审核队列（docs/04 §2）─────────────────────────────────────────────────

pub fn list_pending(conn: &Connection, limit: usize) -> Result<Vec<Tool>> {
    let sql = format!(
        "SELECT {TOOL_COLS} FROM tools t WHERE t.review_state='pending' \
         ORDER BY t.source, t.name LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit.max(1) as i64], map_tool)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn count_review(conn: &Connection, state: ReviewState) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM tools WHERE review_state=?1",
        params![state.as_str()],
        |r| r.get(0),
    )?)
}

pub fn set_review_state(
    conn: &Connection,
    ids: &[i64],
    state: ReviewState,
    note: Option<&str>,
    ts: i64,
) -> Result<usize> {
    let mut n = 0;
    let mut stmt = conn.prepare_cached(
        "UPDATE tools SET review_state=?2, reviewed_at=?3, review_note=coalesce(?4, review_note) \
         WHERE id=?1",
    )?;
    for id in ids {
        n += stmt.execute(params![id, state.as_str(), ts, note])?;
    }
    Ok(n)
}

// ── 安装来源溯源（docs/02）────────────────────────────────────────────────

/// 一条安装来源。`tier` 见 docs/02 §2.1：A 包管理器 / B 官方 URL / C 便携包 / D msi·商店 / E 人工
#[derive(Debug, Clone, PartialEq)]
pub struct SourceRow {
    pub tool_id: i64,
    pub channel: String,
    pub reference: Option<String>,
    pub version_pin: Option<String>,
    pub arch: Option<String>,
    pub silent_args: Option<String>,
    pub uninstall_ref: Option<String>,
    pub tier: String,
    pub confidence: f64,
    pub verified: bool,
    pub note: Option<String>,
}

pub fn insert_source(conn: &Connection, s: &SourceRow) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO install_sources(tool_id, channel, ref, version_pin, arch, silent_args,
            uninstall_ref, tier, confidence, verified, note, updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT(tool_id, channel, ifnull(ref,'')) DO UPDATE SET
            version_pin=coalesce(excluded.version_pin, version_pin),
            arch=coalesce(excluded.arch, arch),
            silent_args=coalesce(excluded.silent_args, silent_args),
            uninstall_ref=coalesce(excluded.uninstall_ref, uninstall_ref),
            tier=excluded.tier,
            confidence=max(confidence, excluded.confidence),
            note=coalesce(excluded.note, note),
            updated_at=excluded.updated_at",
    )?
    .execute(params![
        s.tool_id,
        s.channel,
        s.reference,
        s.version_pin,
        s.arch,
        s.silent_args,
        s.uninstall_ref,
        s.tier,
        s.confidence,
        s.verified as i64,
        s.note,
        toolkit_platform::now_ms(),
    ])?;
    Ok(())
}

pub fn list_sources(conn: &Connection, tool_id: i64) -> Result<Vec<SourceRow>> {
    let mut stmt = conn.prepare(
        "SELECT tool_id, channel, ref, version_pin, arch, silent_args, uninstall_ref,
                tier, confidence, verified, note
         FROM install_sources WHERE tool_id=?1 ORDER BY confidence DESC, channel",
    )?;
    let rows = stmt.query_map(params![tool_id], |r| {
        Ok(SourceRow {
            tool_id: r.get(0)?,
            channel: r.get(1)?,
            reference: r.get(2)?,
            version_pin: r.get(3)?,
            arch: r.get(4)?,
            silent_args: r.get(5)?,
            uninstall_ref: r.get(6)?,
            tier: r.get(7)?,
            confidence: r.get(8)?,
            verified: r.get::<_, i64>(9)? != 0,
            note: r.get(10)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

// ── 配置文件（docs/04 §5）────────────────────────────────────────────────

const CONFIG_COLS: &str = "\
id, tool_id, path, path_key, kind, label, fmt, sensitive, auto_snapshot, exists_flag, \
size_bytes, mtime, sha256, added_at, last_seen";

pub fn insert_config(conn: &Connection, c: &ConfigFile) -> Result<i64> {
    conn.prepare_cached(
        "INSERT INTO tool_configs(tool_id, path, path_key, kind, label, fmt, sensitive,
           auto_snapshot, exists_flag, size_bytes, mtime, sha256, added_at, last_seen)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
         ON CONFLICT(tool_id, path_key) DO UPDATE SET
           label=coalesce(excluded.label, label), fmt=excluded.fmt,
           sensitive=excluded.sensitive, auto_snapshot=excluded.auto_snapshot,
           exists_flag=excluded.exists_flag, size_bytes=excluded.size_bytes,
           mtime=excluded.mtime, sha256=coalesce(excluded.sha256, sha256)",
    )?
    .execute(params![
        c.tool_id,
        c.path,
        c.path_key,
        c.kind.as_str(),
        c.label,
        c.fmt,
        c.sensitive as i64,
        c.auto_snapshot as i64,
        c.exists as i64,
        c.size_bytes,
        c.mtime,
        c.sha256,
        c.added_at,
        c.last_seen,
    ])?;
    // upsert 之后按 (tool_id, path_key) 取回真实 id
    Ok(conn.query_row(
        "SELECT id FROM tool_configs WHERE tool_id=?1 AND path_key=?2",
        params![c.tool_id, c.path_key],
        |r| r.get(0),
    )?)
}

pub fn get_config(conn: &Connection, id: i64) -> Result<Option<ConfigFile>> {
    let sql = format!("SELECT {CONFIG_COLS} FROM tool_configs WHERE id=?1");
    Ok(conn.query_row(&sql, params![id], map_config).optional()?)
}

pub fn list_configs(conn: &Connection, tool_id: i64) -> Result<Vec<ConfigFile>> {
    let sql = format!("SELECT {CONFIG_COLS} FROM tool_configs WHERE tool_id=?1 ORDER BY id");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![tool_id], map_config)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn find_config_by_path(conn: &Connection, path_key: &str) -> Result<Option<ConfigFile>> {
    let sql = format!("SELECT {CONFIG_COLS} FROM tool_configs WHERE path_key=?1");
    Ok(conn
        .query_row(&sql, params![path_key], map_config)
        .optional()?)
}

pub fn touch_config(
    conn: &Connection,
    id: i64,
    exists: bool,
    size: Option<i64>,
    mtime: Option<i64>,
    sha256: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE tool_configs SET exists_flag=?2, size_bytes=?3, mtime=?4, \
         sha256=coalesce(?5, sha256), last_seen=?6 WHERE id=?1",
        params![
            id,
            exists as i64,
            size,
            mtime,
            sha256,
            toolkit_platform::now_ms()
        ],
    )?;
    Ok(())
}

pub fn insert_snapshot(conn: &Connection, s: &ConfigSnapshot) -> Result<i64> {
    conn.execute(
        "INSERT INTO config_snapshots(config_id, tool_id, taken_at, reason, rel_path, bytes, sha256, note)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            s.config_id,
            s.tool_id,
            s.taken_at,
            s.reason.as_str(),
            s.rel_path,
            s.bytes,
            s.sha256,
            s.note
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn list_snapshots(conn: &Connection, config_id: i64) -> Result<Vec<ConfigSnapshot>> {
    let mut stmt = conn.prepare(
        "SELECT id, config_id, tool_id, taken_at, reason, rel_path, bytes, sha256, note \
         FROM config_snapshots WHERE config_id=?1 ORDER BY taken_at DESC, id DESC",
    )?;
    let rows = stmt.query_map(params![config_id], map_snapshot)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_snapshot(conn: &Connection, id: i64) -> Result<Option<ConfigSnapshot>> {
    Ok(conn
        .query_row(
            "SELECT id, config_id, tool_id, taken_at, reason, rel_path, bytes, sha256, note \
             FROM config_snapshots WHERE id=?1",
            params![id],
            map_snapshot,
        )
        .optional()?)
}

/// 保留最近 `keep` 个快照，返回被淘汰的记录（调用方负责删文件）
pub fn prune_snapshots(
    conn: &Connection,
    config_id: i64,
    keep: usize,
) -> Result<Vec<ConfigSnapshot>> {
    let all = list_snapshots(conn, config_id)?;
    if all.len() <= keep {
        return Ok(Vec::new());
    }
    let doomed: Vec<ConfigSnapshot> = all.into_iter().skip(keep).collect();
    for s in &doomed {
        if let Some(id) = s.id {
            conn.execute("DELETE FROM config_snapshots WHERE id=?1", params![id])?;
        }
    }
    Ok(doomed)
}

fn map_config(row: &Row<'_>) -> rusqlite::Result<ConfigFile> {
    let kind: String = row.get(4)?;
    Ok(ConfigFile {
        id: Some(row.get(0)?),
        tool_id: row.get(1)?,
        path: row.get(2)?,
        path_key: row.get(3)?,
        kind: ConfigKind::parse(&kind),
        label: row.get(5)?,
        fmt: row.get(6)?,
        sensitive: row.get::<_, i64>(7)? != 0,
        auto_snapshot: row.get::<_, i64>(8)? != 0,
        exists: row.get::<_, i64>(9)? != 0,
        size_bytes: row.get(10)?,
        mtime: row.get(11)?,
        sha256: row.get(12)?,
        added_at: row.get(13)?,
        last_seen: row.get(14)?,
    })
}

fn map_snapshot(row: &Row<'_>) -> rusqlite::Result<ConfigSnapshot> {
    let reason: String = row.get(4)?;
    Ok(ConfigSnapshot {
        id: Some(row.get(0)?),
        config_id: row.get(1)?,
        tool_id: row.get(2)?,
        taken_at: row.get(3)?,
        reason: SnapshotReason::parse(&reason),
        rel_path: row.get(5)?,
        bytes: row.get(6)?,
        sha256: row.get(7)?,
        note: row.get(8)?,
    })
}

// ── 换机还原（docs/02）────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct RestoreItemRow {
    pub run_id: i64,
    pub tool_id: i64,
    pub ord: i64,
    pub action: String,
    pub channel: Option<String>,
    pub reference: Option<String>,
    pub resolved_version: Option<String>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub log: Option<String>,
    pub started: Option<i64>,
    pub finished: Option<i64>,
}

pub fn insert_restore_run(
    conn: &Connection,
    mode: &str,
    total: i64,
    host: &str,
    os: &str,
    ts: i64,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO restore_runs(mode, started, host, os, total, ok, skipped, failed, manual, status)
         VALUES(?1,?2,?3,?4,?5,0,0,0,0,'running')",
        params![mode, ts, host, os, total],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn insert_restore_item(conn: &Connection, i: &RestoreItemRow) -> Result<()> {
    conn.execute(
        "INSERT INTO restore_items(run_id, tool_id, ord, action, channel, ref, resolved_version,
            status, exit_code, log, started, finished)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            i.run_id,
            i.tool_id,
            i.ord,
            i.action,
            i.channel,
            i.reference,
            i.resolved_version,
            i.status,
            i.exit_code,
            i.log,
            i.started,
            i.finished
        ],
    )?;
    Ok(())
}

/// 更新单项状态；log 只保留尾部 8KB，防止大输出撑爆库
#[allow(clippy::too_many_arguments)]
pub fn update_restore_item(
    conn: &Connection,
    run_id: i64,
    tool_id: i64,
    status: &str,
    exit_code: Option<i32>,
    log: &str,
    started: Option<i64>,
    finished: Option<i64>,
) -> Result<()> {
    let tail = if log.len() > 8192 {
        &log[log.len() - 8192..]
    } else {
        log
    };
    conn.execute(
        "UPDATE restore_items SET status=?3, exit_code=?4, log=?5,
            started=coalesce(?6, started), finished=?7
         WHERE run_id=?1 AND tool_id=?2",
        params![run_id, tool_id, status, exit_code, tail, started, finished],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn finish_restore_run(
    conn: &Connection,
    run_id: i64,
    ok: i64,
    failed: i64,
    manual: i64,
    skipped: i64,
    status: &str,
    ts: i64,
    note: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE restore_runs SET finished=?2, ok=?3, failed=?4, manual=?5, skipped=?6,
            status=?7, note=coalesce(?8, note) WHERE id=?1",
        params![run_id, ts, ok, failed, manual, skipped, status, note],
    )?;
    Ok(())
}

pub fn list_restore_items(conn: &Connection, run_id: i64) -> Result<Vec<RestoreItemRow>> {
    let mut stmt = conn.prepare(
        "SELECT run_id, tool_id, ord, action, channel, ref, resolved_version, status,
                exit_code, log, started, finished
         FROM restore_items WHERE run_id=?1 ORDER BY ord",
    )?;
    let rows = stmt.query_map(params![run_id], |r| {
        Ok(RestoreItemRow {
            run_id: r.get(0)?,
            tool_id: r.get(1)?,
            ord: r.get(2)?,
            action: r.get(3)?,
            channel: r.get(4)?,
            reference: r.get(5)?,
            resolved_version: r.get(6)?,
            status: r.get(7)?,
            exit_code: r.get::<_, Option<i64>>(8)?.map(|v| v as i32),
            log: r.get(9)?,
            started: r.get(10)?,
            finished: r.get(11)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// 全部已确认工具（还原计划用；默认只取有路径的）
pub fn list_confirmed(conn: &Connection, limit: usize) -> Result<Vec<Tool>> {
    let sql = format!(
        "SELECT {TOOL_COLS} FROM tools t WHERE t.review_state='confirmed' \
         ORDER BY t.name LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit.max(1) as i64], map_tool)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

// ── 离线安装包仓（docs/02 §3.2）──────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct ArtifactRow {
    pub id: i64,
    pub sha256: String,
    pub tool_id: Option<i64>,
    pub filename: String,
    pub bytes: Option<i64>,
    /// installer | msi | zip | other
    pub kind: Option<String>,
    pub url: Option<String>,
    pub fetched_at: Option<i64>,
    /// download | manual | usb
    pub origin: Option<String>,
}

const ARTIFACT_COLS: &str = "id, sha256, tool_id, filename, bytes, kind, url, fetched_at, origin";

pub fn insert_artifact(conn: &Connection, a: &ArtifactRow) -> Result<i64> {
    conn.prepare_cached(
        "INSERT INTO artifacts(sha256, tool_id, filename, bytes, kind, url, fetched_at, origin)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(sha256) DO UPDATE SET
            tool_id=coalesce(excluded.tool_id, tool_id),
            filename=excluded.filename,
            bytes=excluded.bytes,
            kind=coalesce(excluded.kind, kind),
            url=coalesce(excluded.url, url),
            fetched_at=coalesce(excluded.fetched_at, fetched_at),
            origin=coalesce(excluded.origin, origin)",
    )?
    .execute(params![
        a.sha256,
        a.tool_id,
        a.filename,
        a.bytes,
        a.kind,
        a.url,
        a.fetched_at,
        a.origin,
    ])?;
    Ok(conn.query_row(
        "SELECT id FROM artifacts WHERE sha256=?1",
        params![a.sha256],
        |r| r.get(0),
    )?)
}

pub fn list_artifacts(conn: &Connection, limit: usize) -> Result<Vec<ArtifactRow>> {
    let sql = format!("SELECT {ARTIFACT_COLS} FROM artifacts ORDER BY fetched_at DESC LIMIT ?1");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit.max(1) as i64], map_artifact)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// 某个工具最近缓存的那个安装包
pub fn artifact_for_tool(conn: &Connection, tool_id: i64) -> Result<Option<ArtifactRow>> {
    let sql = format!(
        "SELECT {ARTIFACT_COLS} FROM artifacts WHERE tool_id=?1 \
         ORDER BY fetched_at DESC LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![tool_id], map_artifact)
        .optional()?)
}

pub fn artifact_by_sha(conn: &Connection, sha256: &str) -> Result<Option<ArtifactRow>> {
    let sql = format!("SELECT {ARTIFACT_COLS} FROM artifacts WHERE sha256=?1");
    Ok(conn
        .query_row(&sql, params![sha256], map_artifact)
        .optional()?)
}

pub fn delete_artifact(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM artifacts WHERE id=?1", params![id])?;
    Ok(())
}

pub fn artifacts_total_bytes(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT ifnull(sum(bytes),0) FROM artifacts", [], |r| {
            r.get(0)
        })?,
    )
}

fn map_artifact(row: &Row<'_>) -> rusqlite::Result<ArtifactRow> {
    Ok(ArtifactRow {
        id: row.get(0)?,
        sha256: row.get(1)?,
        tool_id: row.get(2)?,
        filename: row.get(3)?,
        bytes: row.get(4)?,
        kind: row.get(5)?,
        url: row.get(6)?,
        fetched_at: row.get(7)?,
        origin: row.get(8)?,
    })
}

// ── 文档（docs / docs_fts）────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct DocRow {
    pub id: i64,
    pub tool_id: Option<i64>,
    pub title: String,
    /// 文件路径或 help://<uid> 这种伪 URI
    pub uri: String,
    /// readme | manual | pdf | chm | url | help | license
    pub kind: String,
    pub lang: Option<String>,
    pub bytes: Option<i64>,
    pub mtime: Option<i64>,
    pub summary: Option<String>,
    pub summary_src: Option<String>,
    pub last_open: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocHit {
    pub doc_id: i64,
    pub tool_id: Option<i64>,
    pub tool_name: String,
    pub title: String,
    pub uri: String,
    pub kind: String,
}

const DOC_COLS: &str =
    "id, tool_id, title, uri, kind, lang, bytes, mtime, summary, summary_src, last_open";

/// 插入/更新一篇文档，并把正文写进 FTS（汉字走 bigram，与工具检索一致）
pub fn upsert_doc(conn: &Connection, d: &DocRow, body: &str) -> Result<i64> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM docs WHERE ifnull(tool_id,-1)=ifnull(?1,-1) AND uri=?2",
            params![d.tool_id, d.uri],
            |r| r.get(0),
        )
        .optional()?;

    let id = match existing {
        Some(id) => {
            conn.execute(
                "UPDATE docs SET title=?2, kind=?3, lang=?4, bytes=?5, mtime=?6,
                    summary=coalesce(?7, summary), summary_src=coalesce(?8, summary_src),
                    last_open=coalesce(?9, last_open)
                 WHERE id=?1",
                params![
                    id,
                    d.title,
                    d.kind,
                    d.lang,
                    d.bytes,
                    d.mtime,
                    d.summary,
                    d.summary_src,
                    d.last_open
                ],
            )?;
            id
        }
        None => {
            conn.execute(
                "INSERT INTO docs(tool_id, title, uri, kind, lang, bytes, mtime,
                    summary, summary_src, last_open)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    d.tool_id,
                    d.title,
                    d.uri,
                    d.kind,
                    d.lang,
                    d.bytes,
                    d.mtime,
                    d.summary,
                    d.summary_src,
                    d.last_open
                ],
            )?;
            conn.last_insert_rowid()
        }
    };

    // FTS：先删后插，保证幂等
    conn.execute("DELETE FROM docs_fts WHERE rowid=?1", params![id])?;
    let title_tokens = index_tokens(&d.title);
    let body_tokens = index_tokens(body);
    conn.prepare_cached("INSERT INTO docs_fts(rowid, title, body) VALUES (?1, ?2, ?3)")?
        .execute(params![id, title_tokens, body_tokens])?;
    Ok(id)
}

pub fn get_doc(conn: &Connection, id: i64) -> Result<Option<DocRow>> {
    let sql = format!("SELECT {DOC_COLS} FROM docs WHERE id=?1");
    Ok(conn.query_row(&sql, params![id], map_doc).optional()?)
}

/// tool_id 为 None 时返回所有文档
pub fn list_docs(conn: &Connection, tool_id: Option<i64>, limit: usize) -> Result<Vec<DocRow>> {
    let sql = format!(
        "SELECT {DOC_COLS} FROM docs WHERE (?1 IS NULL OR tool_id=?1) \
         ORDER BY tool_id, kind, title LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![tool_id, limit.max(1) as i64], map_doc)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn delete_doc(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM docs_fts WHERE rowid=?1", params![id])?;
    conn.execute("DELETE FROM docs WHERE id=?1", params![id])?;
    Ok(())
}

pub fn count_docs(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM docs", [], |r| r.get(0))?)
}

/// 全库文档检索（跨工具）
pub fn search_docs(conn: &Connection, q: &SearchQuery) -> Result<Vec<DocHit>> {
    let tokens = crate::repo::super_tokens(&q.free);
    let Some(expr) = tokens else {
        return Ok(Vec::new());
    };
    let sql = "SELECT d.id, d.tool_id, ifnull(t.name,''), d.title, d.uri, d.kind \
               FROM docs d JOIN docs_fts f ON f.rowid = d.id \
               LEFT JOIN tools t ON t.id = d.tool_id \
               WHERE docs_fts MATCH ?1 \
               ORDER BY bm25(docs_fts, 8.0, 1.0) ASC LIMIT ?2";
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![expr, q.limit.max(1) as i64], |r| {
        Ok(DocHit {
            doc_id: r.get(0)?,
            tool_id: r.get(1)?,
            tool_name: r.get(2)?,
            title: r.get(3)?,
            uri: r.get(4)?,
            kind: r.get(5)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// 把查询串变成 FTS 表达式（供 search_docs 用）
fn super_tokens(free: &str) -> Option<String> {
    let t = query_tokens(free);
    match_expr(&t)
}

fn map_doc(row: &Row<'_>) -> rusqlite::Result<DocRow> {
    Ok(DocRow {
        id: row.get(0)?,
        tool_id: row.get(1)?,
        title: row.get(2)?,
        uri: row.get(3)?,
        kind: row.get(4)?,
        lang: row.get(5)?,
        bytes: row.get(6)?,
        mtime: row.get(7)?,
        summary: row.get(8)?,
        summary_src: row.get(9)?,
        last_open: row.get(10)?,
    })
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
        review_state: {
            let rs: String = row.get(32)?;
            ReviewState::parse(&rs)
        },
        source: row.get(33)?,
        reviewed_at: row.get(34)?,
        review_note: row.get(35)?,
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
