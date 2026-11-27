-- 0003_review_and_configs.sql — 受控导入 + 配置管理（见 docs/04）
--
-- 设计要点：确认状态和扫描来的元数据在同一张表里，靠 review_state 隔开。
-- 好处：审核队列能直接复用 FTS/排序/过滤，不必再维护第二套查询。

ALTER TABLE tools ADD COLUMN review_state TEXT NOT NULL DEFAULT 'confirmed';
ALTER TABLE tools ADD COLUMN source TEXT;
ALTER TABLE tools ADD COLUMN reviewed_at INTEGER;
ALTER TABLE tools ADD COLUMN review_note TEXT;

CREATE INDEX ix_tools_review ON tools(review_state);
CREATE INDEX ix_tools_source ON tools(source);

-- 配置文件登记：一个工具可挂多个（文件或整个目录）
CREATE TABLE tool_configs (
  id            INTEGER PRIMARY KEY,
  tool_id       INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  path          TEXT NOT NULL,
  path_key      TEXT NOT NULL,
  kind          TEXT NOT NULL DEFAULT 'file',   -- file|dir
  label         TEXT,
  fmt           TEXT,                           -- json|ini|yaml|toml|xml|text|binary
  sensitive     INTEGER NOT NULL DEFAULT 0,
  auto_snapshot INTEGER NOT NULL DEFAULT 1,
  exists_flag   INTEGER NOT NULL DEFAULT 1,
  size_bytes    INTEGER,
  mtime         INTEGER,
  sha256        TEXT,
  added_at      INTEGER NOT NULL,
  last_seen     INTEGER
);
CREATE UNIQUE INDEX ux_config ON tool_configs(tool_id, path_key);
CREATE INDEX ix_config_tool ON tool_configs(tool_id);
CREATE INDEX ix_config_path ON tool_configs(path_key);

-- 快照：文件本体在 data/configs/<tool_uid>/<config_id>/<ts>-<reason>.bak
CREATE TABLE config_snapshots (
  id        INTEGER PRIMARY KEY,
  config_id INTEGER NOT NULL REFERENCES tool_configs(id) ON DELETE CASCADE,
  tool_id   INTEGER NOT NULL,
  taken_at  INTEGER NOT NULL,
  reason    TEXT NOT NULL,      -- manual|pre_edit|pre_restore|auto
  rel_path  TEXT NOT NULL,      -- 相对 data/ 的路径
  bytes     INTEGER,
  sha256    TEXT,
  note      TEXT
);
CREATE INDEX ix_snap_config ON config_snapshots(config_id, taken_at DESC);

-- 用户信任的目录：扫描时可自动放行（默认关闭，由用户显式开启）
CREATE TABLE trusted_roots (
  id         INTEGER PRIMARY KEY,
  path       TEXT NOT NULL,
  path_key   TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL,
  note       TEXT
);
