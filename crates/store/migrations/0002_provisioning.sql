-- 0002_provisioning.sql — 换机还原（M2.5，见 docs/02）
-- 说明：M0 阶段先把表建好，这样后续只需填数据不用再迁移，
--       也顺便验证迁移框架能正确按序执行。

-- ── 来源溯源：决定"换机后能不能装回来" ────────────────────────────────────
CREATE TABLE install_sources (
  id            INTEGER PRIMARY KEY,
  tool_id       INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  channel       TEXT NOT NULL,            -- winget|scoop|choco|msstore|msi|url|zip|git|manual
  ref           TEXT,                     -- winget id / 包名 / ProductCode / URL / repo
  version_pin   TEXT,
  arch          TEXT,
  silent_args   TEXT,
  uninstall_ref TEXT,
  sha256        TEXT,
  size_bytes    INTEGER,
  tier          TEXT NOT NULL DEFAULT 'E',-- A|B|C|D|E
  confidence    REAL NOT NULL DEFAULT 0,
  verified      INTEGER NOT NULL DEFAULT 0,
  note          TEXT,
  updated_at    INTEGER NOT NULL
);
CREATE UNIQUE INDEX ux_src ON install_sources(tool_id, channel, ifnull(ref, ''));
CREATE INDEX ix_src_tier ON install_sources(tier, verified);

-- ── 离线安装包仓（文件在 data/pkgs/<sha256>.exe，库里只存元数据）──────────
CREATE TABLE artifacts (
  id         INTEGER PRIMARY KEY,
  sha256     TEXT NOT NULL UNIQUE,
  tool_id    INTEGER REFERENCES tools(id) ON DELETE SET NULL,
  filename   TEXT NOT NULL,
  bytes      INTEGER,
  kind       TEXT,
  url        TEXT,
  fetched_at INTEGER,
  origin     TEXT
);

-- ── 还原清单 / 工作区（同表两用，kind 区分）───────────────────────────────
CREATE TABLE profiles (
  id         INTEGER PRIMARY KEY,
  uid        TEXT NOT NULL UNIQUE,
  name       TEXT NOT NULL,
  kind       TEXT NOT NULL,               -- restore|workspace
  desc       TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE profile_items (
  profile_id  INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
  tool_id     INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  sort        INTEGER NOT NULL DEFAULT 0,
  version_pin TEXT,
  optional    INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (profile_id, tool_id)
);

-- ── 还原运行与逐项状态（中断可续的核心）───────────────────────────────────
CREATE TABLE restore_runs (
  id         INTEGER PRIMARY KEY,
  profile_id INTEGER REFERENCES profiles(id) ON DELETE SET NULL,
  mode       TEXT,                        -- full|subset|dry
  started    INTEGER,
  finished   INTEGER,
  host       TEXT,
  os         TEXT,
  total      INTEGER,
  ok         INTEGER,
  skipped    INTEGER,
  failed     INTEGER,
  manual     INTEGER,
  status     TEXT,                        -- running|done|aborted|failed
  note       TEXT
);

CREATE TABLE restore_items (
  run_id           INTEGER NOT NULL REFERENCES restore_runs(id) ON DELETE CASCADE,
  tool_id          INTEGER NOT NULL,
  ord              INTEGER NOT NULL,
  action           TEXT NOT NULL,         -- install|download|extract|verify|skip|manual
  channel          TEXT,
  ref              TEXT,
  resolved_version TEXT,
  status           TEXT NOT NULL,         -- pending|running|ok|failed|skipped|manual
  exit_code        INTEGER,
  log              TEXT,
  started          INTEGER,
  finished         INTEGER,
  PRIMARY KEY (run_id, tool_id)
);
CREATE INDEX ix_ritems_status ON restore_items(run_id, status);

-- ── 遇到过的机器（多机合并 / 只还原"我装过的那台"）───────────────────────
CREATE TABLE hosts (
  id         INTEGER PRIMARY KEY,
  name       TEXT,
  os         TEXT,
  first_seen INTEGER,
  last_seen  INTEGER
);

ALTER TABLE tools ADD COLUMN install_dir TEXT;
ALTER TABLE tools ADD COLUMN host_id INTEGER REFERENCES hosts(id) ON DELETE SET NULL;
