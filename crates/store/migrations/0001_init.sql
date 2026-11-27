-- 0001_init.sql — M0 骨架：核心索引模型
-- 约定：
--   * 所有时间一律 epoch 毫秒 (INTEGER)
--   * 所有 JSON 字段带 _spec / extra 后缀，schema 演进不迁移
--   * 图标存文件（data/icons/），库里只存 key，避免 DB 膨胀

-- ── 扫描根：决定 path 是相对还是绝对，也是重置扫描范围的边界 ──────────────
CREATE TABLE roots (
  id        INTEGER PRIMARY KEY,
  path      TEXT NOT NULL,
  volume_id TEXT,
  kind      TEXT NOT NULL,              -- dir|path_env|startmenu|registry|appx|pkgmgr
  depth     INTEGER,                    -- NULL = 不限
  opts      TEXT,                       -- JSON
  enabled   INTEGER NOT NULL DEFAULT 1,
  last_scan INTEGER
);
CREATE UNIQUE INDEX ux_roots_path ON roots(path);

-- ── 分类 ─────────────────────────────────────────────────────────────────
CREATE TABLE categories (
  id        INTEGER PRIMARY KEY,
  name      TEXT NOT NULL,
  parent_id INTEGER REFERENCES categories(id),
  sort      INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX ux_cat_name ON categories(name, ifnull(parent_id, 0));

-- ── 工具主表 ─────────────────────────────────────────────────────────────
CREATE TABLE tools (
  id            INTEGER PRIMARY KEY,
  uid           TEXT NOT NULL UNIQUE,
  name          TEXT NOT NULL,
  kind          TEXT NOT NULL,
  path          TEXT,
  path_key      TEXT NOT NULL,
  root_id       INTEGER REFERENCES roots(id) ON DELETE SET NULL,
  rel_path      TEXT,
  launch_spec   TEXT NOT NULL,           -- JSON: {exe,args,cwd,env,shell,elevate}
  version       TEXT,
  version_raw   TEXT,
  version_src   TEXT,                    -- pe|fileattr|exec|dir|manual|ai
  arch          TEXT,                    -- x86|x64|arm64|any
  subsystem     TEXT,                    -- gui|console
  vendor        TEXT,
  category_id   INTEGER REFERENCES categories(id) ON DELETE SET NULL,
  desc_short    TEXT,
  desc_long     TEXT,
  desc_src      TEXT,                    -- manual|ai|readme|registry
  status        TEXT NOT NULL DEFAULT 'ok',
  size_bytes    INTEGER,
  mtime         INTEGER,
  head_hash     TEXT,
  icon_key      TEXT,
  favorite      INTEGER NOT NULL DEFAULT 0,
  is_portable   INTEGER NOT NULL DEFAULT 0,
  use_score     REAL NOT NULL DEFAULT 0,
  first_seen    INTEGER NOT NULL,
  last_seen     INTEGER NOT NULL,
  last_launched INTEGER,
  launch_count  INTEGER NOT NULL DEFAULT 0,
  extra         TEXT
);
CREATE UNIQUE INDEX ux_tools_path ON tools(path_key);
CREATE INDEX ix_tools_cat    ON tools(category_id, name);
CREATE INDEX ix_tools_score  ON tools(use_score DESC);
CREATE INDEX ix_tools_status ON tools(status) WHERE status <> 'ok';
CREATE INDEX ix_tools_hash   ON tools(head_hash) WHERE head_hash IS NOT NULL;
CREATE INDEX ix_tools_name   ON tools(name);

-- ── 别名 / 标签 ───────────────────────────────────────────────────────────
CREATE TABLE aliases (
  id      INTEGER PRIMARY KEY,
  tool_id INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  alias   TEXT NOT NULL,
  src     TEXT
);
CREATE INDEX ix_alias_text ON aliases(alias);
CREATE INDEX ix_alias_tool ON aliases(tool_id);

CREATE TABLE tags (
  id   INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE
);
CREATE TABLE tool_tags (
  tool_id INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  tag_id  INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
  PRIMARY KEY (tool_id, tag_id)
);

CREATE TABLE collections (
  id   INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  sort INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE collection_items (
  collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
  tool_id       INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  sort          INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (collection_id, tool_id)
);

-- ── 文档 ─────────────────────────────────────────────────────────────────
CREATE TABLE docs (
  id          INTEGER PRIMARY KEY,
  tool_id     INTEGER REFERENCES tools(id) ON DELETE CASCADE,
  title       TEXT NOT NULL,
  uri         TEXT NOT NULL,
  kind        TEXT NOT NULL,             -- readme|manual|pdf|chm|url|help|license
  lang        TEXT,
  bytes       INTEGER,
  mtime       INTEGER,
  summary     TEXT,
  summary_src TEXT,
  last_open   INTEGER
);
CREATE INDEX ix_docs_tool ON docs(tool_id, kind);
CREATE UNIQUE INDEX ux_docs_uri ON docs(tool_id, uri);

-- ── 启动历史 ──────────────────────────────────────────────────────────────
CREATE TABLE launches (
  id          INTEGER PRIMARY KEY,
  tool_id     INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  ts          INTEGER NOT NULL,
  args        TEXT,
  cwd         TEXT,
  pid         INTEGER,
  exit_code   INTEGER,
  duration_ms INTEGER,
  result      TEXT
);
CREATE INDEX ix_launch_ts ON launches(ts DESC);
CREATE INDEX ix_launch_tool ON launches(tool_id, ts DESC);

-- ── 增量扫描指纹缓存 ──────────────────────────────────────────────────────
CREATE TABLE file_cache (
  path_key   TEXT PRIMARY KEY,
  root_id    INTEGER NOT NULL,
  size       INTEGER,
  mtime      INTEGER,
  head_hash  TEXT,
  verdict    TEXT,                        -- pe|script|doc|skip|dir
  sig_json   TEXT,
  checked_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX ix_cache_root ON file_cache(root_id);

CREATE TABLE scans (
  id       INTEGER PRIMARY KEY,
  started  INTEGER NOT NULL,
  finished INTEGER,
  mode     TEXT,
  roots    INTEGER,
  seen     INTEGER,
  added    INTEGER,
  updated  INTEGER,
  removed  INTEGER,
  errors   INTEGER,
  note     TEXT
);

-- ── 设置 / AI ─────────────────────────────────────────────────────────────
CREATE TABLE settings (
  key        TEXT PRIMARY KEY,
  value      TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE ai_cache (
  input_hash TEXT PRIMARY KEY,
  task       TEXT,
  model      TEXT,
  output     TEXT NOT NULL,
  tokens_in  INTEGER,
  tokens_out INTEGER,
  created_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE ai_usage (
  id         INTEGER PRIMARY KEY,
  ts         INTEGER NOT NULL,
  provider   TEXT,
  model      TEXT,
  task       TEXT,
  tokens_in  INTEGER,
  tokens_out INTEGER,
  cost       REAL,
  ok         INTEGER
);
CREATE INDEX ix_ai_usage_ts ON ai_usage(ts DESC);

-- ── 全文索引 ──────────────────────────────────────────────────────────────
-- contentless + contentless_delete：省一半空间，且只靠 rowid 维护，
-- 不需要给 tools 表挂触发器（批量扫描时触发器是性能杀手）。
CREATE VIRTUAL TABLE tools_fts USING fts5(
  name,
  name_tokens,
  desc_short,
  desc_long,
  vendor,
  tags,
  content='',
  contentless_delete=1,
  tokenize='unicode61 remove_diacritics 2'
);

CREATE VIRTUAL TABLE docs_fts USING fts5(
  title,
  body,
  content='',
  contentless_delete=1,
  tokenize='unicode61 remove_diacritics 2'
);
