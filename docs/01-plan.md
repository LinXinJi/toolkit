# Toolkit 方案规划 v0.1

> **这是规划稿，不是现状文档。** 未实现/已偏离的部分已在正文用引注标出
> （搜“未实现”）；没标注的地方以 README、docs/03（实现笔记）为准。
> 已落地进度：M0 / M1 / M1.5 / M1.5b / M1.6 / M2 / M2b / M2.5；M1.5c、M2c、M3、M4、M5 尚未开工。

> 可移植 · 高性能 · AI 辅助的本机工具索引与启动器
> 定位：索引 + 启动 + 文档 + 换机还原安装（不含日常升级管理 / 多版本运行时）
> 栈：Tauri 2 + Rust + SQLite(FTS5) + React/TS，Windows 优先、跨平台抽象
> 已定决策：工具型 UI · 带 `toolkit-cli` · 不常驻托盘 · 默认 AI = DeepSeek
> 配套文档：`docs/02-restore-and-provisioning.md`（换机还原与按需安装）

---

## 1. 目标与非目标

### 目标（v1.0 验收口径）
| 指标 | 目标值 |
| --- | --- |
| 单文件/单目录分发 | 免安装，解压即用，`exe + data/` 可整体拷到 U 盘 |
| 冷启动到可交互 | ≤ 500 ms（1 万条记录库） |
| 搜索响应（输入→出结果） | ≤ 30 ms（1 万条，含中文 2 字查询） |
| 首次全量扫描 | ≤ 60 s / 5 万个 PE 文件（SSD，8~16 线程） |
| 增量扫描 | ≤ 2 s（无变化时） |
| 常驻内存 | ≤ 120 MB（空闲） |
| 便携承诺 | 默认零注册表写入、零系统目录写入 |

### 非目标（v1 明确不做，但接口预留）
- 日常升级管理 / 批量卸载（v1 的安装能力只服务"换机还原"，设计见 docs/02）
- 多版本运行时切换（pyenv/nvm 类）
- 云同步 / 多机协同（只做导入导出、备份）
- 内置本地大模型（Provider 抽象里留 `ollama` 适配器即可）

---

## 2. 总体架构

```text
┌──────────────────────────────────────────────────────────┐
│  ui/  React + TS + Vite + Tailwind                        │
│      列表 / 详情 / 搜索 / 文档预览 / 设置 / AI 对话          │
└───────────────────────┬──────────────────────────────────┘
                        │ Tauri IPC (invoke + event/channel 流式)
┌───────────────────────▼──────────────────────────────────┐
│  src-tauri/  壳：窗口、托盘、快捷键、单实例、capabilities      │
├──────────────────────────────────────────────────────────┤
│  crates/ipc      Tauri command 薄层（参数校验 + DTO 转换）    │
├──────────────────────────────────────────────────────────┤
│  crates/core     领域模型 + 用例编排（不依赖 tauri，可纯单测）  │
│    discover ─► probe ─► store ─► index(FTS) ─► launch      │
│                    ▲                │                      │
│              crates/ai  ◄───────────┘  (只读上下文，产出建议) │
├──────────────────────────────────────────────────────────┤
│  crates/store    SQLite：迁移、仓储、FTS、写队列（单写者）      │
│  crates/discover 注册表 / PATH / 开始菜单 / AppX / 目录 / 包管 │
│  crates/probe    PE 头解析、文件属性、`--version`、图标提取    │
│  crates/launch   LaunchSpec 执行（exe/lnk/ps1/bat/msix/url） │
│  crates/ai       Provider 抽象、提示模板、缓存、预算、脱敏      │
└──────────────────────────────────────────────────────────┘
                        │
              data/  toolkit.db · icons/ · logs/ · backup/
```

**分层的硬约束**：`core` 及以下不允许 `use tauri::*`。这样同一套逻辑可以被 CLI 子命令（`toolkit-cli list/search/scan`）直接复用 —— 便携工具带 CLI 很值钱，也顺便解决"无 GUI 环境"场景。

### 线程/并发模型（性能关键）
- **单写者 actor**：所有写操作进 `mpsc` 通道，由独立 writer 线程批量提交（每 500 条或 200ms 一次事务）。彻底消除 `SQLITE_BUSY`。
- **读连接池**：`r2d2` + `PRAGMA query_only=1`，UI 查询走池，永不阻塞写入。
- **扫描**：`rayon` 并行 walk + 有界通道回传，writer 侧限流（背压），扫描期间 UI 保持 60fps。
- **AI/网络**：`tokio` 单独运行时，不占扫描线程池。

---

## 3. 技术选型

| 层 | 选择 | 理由 |
| --- | --- | --- |
| 壳 | Tauri 2 | 单文件 8~15 MB，Rust 侧做重活，IPC 零拷贝友好 |
| DB | SQLite 3.45+（`rusqlite` `bundled`）| 单文件、WAL、FTS5、零部署；`bundled` 保证跨平台行为一致 |
| 搜索 | FTS5（`unicode61` + 自建中文 bigram 列）| 纯 FTS 中文 2 字查询是坑，bigram 预分词可解，比 trigram 更省空间 |
| 文件遍历 | `walkdir` / `ignore` + `notify`（可选实时监控）| |
| PE/图标 | `windows` crate（IShellLink、SHGetFileInfo）+ 自写 PE 头解析 | 只读前 4KB，不加载镜像 |
| 加密 | `argon2` + `zeroize`，Windows 上 DPAPI | API Key 与便携库密码 |
| 前端 | React 18 + TS + Vite + Tailwind；虚拟列表 `@tanstack/virtual` | 万级列表不卡 |
| 日志 | `tracing` + 本地滚动文件 + 内存环形缓冲（便于报错导出）| |
| 打包 | `cargo tauri build` + NSIS(安装版) + zip(便携版) | |

---

## 4. 数据模型（SQLite）

DB 目标 < 50 MB / 1 万工具。**图标存文件不存 BLOB**（避免 DB 膨胀和全表扫描放大）。

```sql
PRAGMA page_size=8192;
PRAGMA journal_mode=WAL;        -- 便携介质自动降级，见 §5
PRAGMA synchronous=NORMAL;
PRAGMA mmap_size=268435456;
PRAGMA cache_size=-32000;       -- 32MB 页缓存
PRAGMA foreign_keys=ON;

-- ── 元信息 ────────────────────────────────────────────────
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- db_uuid / schema_version / created_at / app_version
CREATE TABLE migrations(id INTEGER PRIMARY KEY, name TEXT NOT NULL,
                        applied_at INTEGER NOT NULL);

-- ── 扫描根（决定 path 是相对还是绝对）─────────────────────
CREATE TABLE roots(
  id         INTEGER PRIMARY KEY,
  path       TEXT NOT NULL,          -- 绝对路径
  volume_id  TEXT,                   -- 卷序列号/GUID，用于盘符漂移重定位
  kind       TEXT NOT NULL,          -- dir|path_env|startmenu|registry|appx|pkgmgr
  depth      INTEGER,                -- NULL=不限
  opts       TEXT,                   -- JSON: 排除规则、是否执行探测
  enabled    INTEGER NOT NULL DEFAULT 1,
  last_scan  INTEGER
);

-- ── 工具主表 ──────────────────────────────────────────────
CREATE TABLE tools(
  id            INTEGER PRIMARY KEY,
  uid           TEXT NOT NULL UNIQUE,   -- 跨机器/导出稳定 id
  name          TEXT NOT NULL,
  kind          TEXT NOT NULL,          -- exe|cli|script|shortcut|msix|url|plugin
  path          TEXT,                   -- 原始路径（展示用）
  path_key      TEXT NOT NULL,          -- 规范化小写，唯一性判断
  root_id       INTEGER REFERENCES roots(id),
  rel_path      TEXT,                   -- root 内相对路径（重定位用）
  launch_spec   TEXT NOT NULL,          -- JSON {exe,args,cwd,env,shell,elevate}
  version       TEXT,                   -- 归一化后
  version_raw   TEXT,
  version_src   TEXT,                   -- pe|fileattr|exec|dir|manual|ai
  arch          TEXT,                   -- x86|x64|arm64|any
  subsystem     TEXT,                   -- gui|console（决定是否显示终端）
  vendor        TEXT,
  category_id   INTEGER REFERENCES categories(id),
  desc_short    TEXT,                   -- 一句话（列表展示）
  desc_long     TEXT,                   -- Markdown 详情
  desc_src      TEXT,                   -- manual|ai|readme|registry
  status        TEXT NOT NULL DEFAULT 'ok',  -- ok|missing|moved|locked
  size_bytes    INTEGER,
  mtime         INTEGER,
  head_hash     TEXT,                   -- 前 64KB blake3（去重/识别同卵工具）
  icon_key      TEXT,                   -- data/icons/<key>.png（NULL=用类型占位图）
  favorite      INTEGER NOT NULL DEFAULT 0,
  is_portable   INTEGER NOT NULL DEFAULT 0,
  use_score     REAL NOT NULL DEFAULT 0, -- 频率+新近度衰减，列表默认排序
  first_seen    INTEGER NOT NULL,
  last_seen     INTEGER NOT NULL,
  last_launched INTEGER,
  launch_count  INTEGER NOT NULL DEFAULT 0,
  extra         TEXT                    -- JSON 扩展位
);
CREATE UNIQUE INDEX ux_tools_path ON tools(path_key);
CREATE INDEX ix_tools_cat    ON tools(category_id, name);
CREATE INDEX ix_tools_score  ON tools(use_score DESC);
CREATE INDEX ix_tools_status ON tools(status) WHERE status <> 'ok';
CREATE INDEX ix_tools_hash   ON tools(head_hash) WHERE head_hash IS NOT NULL;

-- ── 别名 / 标签 / 分类 / 集合 ─────────────────────────────
CREATE TABLE aliases(id INTEGER PRIMARY KEY, tool_id INTEGER NOT NULL
      REFERENCES tools(id) ON DELETE CASCADE, alias TEXT NOT NULL, src TEXT);
CREATE INDEX ix_alias ON aliases(alias);
CREATE TABLE tags(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE tool_tags(tool_id INTEGER, tag_id INTEGER, PRIMARY KEY(tool_id,tag_id));
CREATE TABLE categories(id INTEGER PRIMARY KEY, name TEXT NOT NULL,
      parent_id INTEGER REFERENCES categories(id), sort INTEGER DEFAULT 0);
CREATE TABLE collections(id INTEGER PRIMARY KEY, name TEXT NOT NULL, sort INTEGER);
CREATE TABLE collection_items(collection_id INTEGER, tool_id INTEGER,
      sort INTEGER, PRIMARY KEY(collection_id, tool_id));

-- ── 文档 ─────────────────────────────────────────────────
CREATE TABLE docs(
  id        INTEGER PRIMARY KEY,
  tool_id   INTEGER REFERENCES tools(id) ON DELETE CASCADE,
  title     TEXT NOT NULL,
  uri       TEXT NOT NULL,          -- 本地文件路径 或 http(s)
  kind      TEXT NOT NULL,          -- readme|manual|pdf|chm|url|help|license
  lang      TEXT,
  bytes     INTEGER,
  mtime     INTEGER,
  summary   TEXT,                   -- AI 或抽取的摘要
  summary_src TEXT,
  last_open INTEGER
);
CREATE INDEX ix_docs_tool ON docs(tool_id, kind);

-- ── 启动历史 ─────────────────────────────────────────────
CREATE TABLE launches(
  id        INTEGER PRIMARY KEY,
  tool_id   INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  ts        INTEGER NOT NULL,
  args      TEXT,
  cwd       TEXT,
  pid       INTEGER,
  exit_code INTEGER,
  duration_ms INTEGER,
  result    TEXT               -- ok|failed|denied
);
CREATE INDEX ix_launch_ts ON launches(ts DESC);
-- 保留策略：仅保留最近 5000 条 / 90 天（设置可调）

-- ── 扫描指纹缓存（增量扫描的核心）────────────────────────
CREATE TABLE file_cache(
  path_key  TEXT PRIMARY KEY,   -- 目录 or 文件
  root_id   INTEGER NOT NULL,
  size      INTEGER, mtime INTEGER,
  head_hash TEXT,
  verdict   TEXT,               -- pe|script|doc|skip|dir
  sig_json  TEXT,               -- 已探测出的版本/图标等信息，命中即复用
  checked_at INTEGER
) WITHOUT ROWID;

CREATE TABLE scans(
  id INTEGER PRIMARY KEY, started INTEGER, finished INTEGER,
  mode TEXT, roots INTEGER, seen INTEGER, added INTEGER,
  updated INTEGER, removed INTEGER, errors INTEGER, note TEXT
);

-- ── 设置 / AI 缓存与用量 ─────────────────────────────────
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER);
CREATE TABLE ai_cache(
  input_hash TEXT PRIMARY KEY,   -- blake3(task + prompt + model)
  task TEXT, model TEXT,
  output TEXT NOT NULL,
  tokens_in INTEGER, tokens_out INTEGER,
  created_at INTEGER
) WITHOUT ROWID;
CREATE TABLE ai_usage(id INTEGER PRIMARY KEY, ts INTEGER, provider TEXT,
  model TEXT, task TEXT, tokens_in INTEGER, tokens_out INTEGER, cost REAL, ok INTEGER);
```

### 全文索引
```sql
-- 内容表：name + 别名 + 描述 + 标签 + 厂商，英文用 unicode61
-- 中文另存 bigram 预分词列，使「编译」「串口」这类 2 字查询可命中
CREATE VIRTUAL TABLE tools_fts USING fts5(
  name, name_tokens, desc, tags, vendor,
  content='', tokenize='unicode61 remove_diacritics 2',
  prefix='2 3'
);
-- 文档正文
CREATE VIRTUAL TABLE docs_fts USING fts5(
  title, body, content='', tokenize='unicode61'
);
```
维护方式：写入 tools 后由 store 层同步 upsert（`INSERT INTO tools_fts(tools_fts, rowid, ...)`），删除用 `'delete'` 命令；批量扫描时先写入临时表再统一重建，避免触发器开销。

**搜索排序**：`bm25(tools_fts, 10, 8, 3, 2, 1) + favorite*2 + use_score + 前缀命中加分`。支持 `@cat:`、`tag:`、`kind:`、`v>` 等查询 DSL，DSL 解析器同时被 AI 自然语言检索复用。

> 落地补充：实际实现是**两轮检索** —— FTS5 先查（拉丁词加前缀通配 `"note"*`），名额没满再用 LIKE 补一轮中缀命中（`lookup` → `nslookup`）；汉字不加 `*`。详见 docs/03「搜索质量修正」。

---

## 5. 可移植性设计（这是本项目的差异化点，必须一开始就定死）

### 5.1 模式判定
> **已实现 6 级判定链**（以代码为准，早期只写了后 3 级）：
> `TOOLKIT_DATA_DIR` 环境变量 → `--data-dir <路径>` → `--portable` → exe 同级 `toolbox.portable`
> → exe 目录可写 → 兜底 `%LOCALAPPDATA%\Toolkit`。

```text
--portable 参数 > exe 同级存在 toolbox.portable 标记文件 > exe 目录可写 → 便携模式
否则 → 安装模式（%LOCALAPPDATA%\Toolkit）
```
便携模式数据布局：
```text
Toolkit.exe
toolbox.portable            (空标记文件)
data/toolkit.db
data/icons/                 (BMP 32×32，按 uid 命名 data/icons/<uid>.bmp；早期设计写的是 PNG/head_hash)
data/logs/
data/backup/                (VACUUM INTO 快照；**目前不自动清理**，设计稿里的“保留 3 份”未实现)
data/configs/               (配置快照，按 <uid>/<config_id>/ 分开)
data/pkgs/                  (离线安装包仓 —— 目录建了，缓存逻辑未实现)
```

### 5.2 介质自适应（便携 = 一定会有人在 U 盘/网络盘上跑）
| 场景 | 检测 | 策略 |
| --- | --- | --- |
| NTFS/APFS 本地盘 | 默认 | `WAL` + `synchronous=NORMAL` |
| FAT32 / exFAT（U 盘） | 卷信息 | 降级 `journal_mode=TRUNCATE`（WAL 依赖共享内存，跨机器不安全），`synchronous=FULL`，事务批量调小 |
| 网络盘 / UNC | 路径前缀 + 卷类型 | 警告 + 提供"缓存到本地，仅同步导出"模式 |
| 只读介质 | 打开写探测失败 | 只读打开，允许浏览/搜索，写操作 UI 灰化并说明 |

切换 journal 是**打开 DB 时按介质一次性决定**并记在 `meta` 里，不要运行中反复切。

### 5.3 盘符漂移重定位（Relink）
Windows 上 `F:\` 变 `G:\` 是便携工具的经典死法。策略：
1. `roots` 记录 `volume_id`（卷序列号）；启动时扫描各卷序列号。
2. 若某 root 路径不存在，但同 `volume_id` 的卷出现在新盘符 → 批量把 `rel_path` 重新拼成新绝对路径，一次事务更新所有 `tools.path`。
3. 找不到卷 → 标记 `status='missing'`，UI 提供"手动指定新位置"，按 `rel_path` 后缀匹配自动批量修复。
4. `head_hash` 兜底：拖入一个同名文件即可认领回原记录（保留使用历史、标签、文档）。

### 5.4 便携承诺
默认**不写注册表**、不写 `Program Files`、不写用户目录。可选的 shell 集成（右键菜单、开始菜单快捷方式、文件关联）必须由用户显式开启，并把每一项写进 `settings`，提供"一键还原"。

### 5.5 WebView2 现实约束（必须在 v1 就说清）
Windows 上 Tauri 依赖系统 WebView2。便携版策略：
- `A. webview2-bootstrapper`：体积 ~10 MB，目标机没有则提示在线安装（多数 Win10 1903+/Win11 已自带）；
- `B. fixed-version runtime`：完全离线可用，体积 +120 MB（做成"离线版"单独产物）。
默认发布 A，同时提供 B 供离线/内网场景。

---

## 6. 核心流程

### 6.1 发现（discover）
按 root 类型分扫描器，全部实现同一 trait：
```rust
trait Scanner { fn kind(&self)->RootKind; fn scan(&self, ctx:&ScanCtx) -> Result<Vec<Candidate>>; }
```
| 扫描器 | 来源 | 备注 |
| --- | --- | --- |
| `UninstallRegistry` | `HKLM/HKCU ...\Uninstall` + `WOW6432Node` | DisplayName/Version/InstallLocation/DisplayIcon 全在，质量最高 |
| `AppPaths` | `...\CurrentVersion\App Paths` | 可执行命令 |
| `PathEnv` | `%PATH%` 各目录 | 只看一层，用于识别 CLI（git、node…）|
| `StartMenu` | 开始菜单 `.lnk` | 用 `IShellLink` 解析真实目标+参数 |
| `Appx` | `Get-StartApps` / `PackageManager` | 启动用 `shell:AppsFolder\<AUMID>` |
| `DirWalk` | 用户指定目录 | 便携工具主入口，按 PE 头判定 |
| `PackageManager` | scoop / choco / winget 目录约定 | 直接读清单，不调用外部命令 |

### 6.2 探测（probe）—— 版本与元信息的优先级管线
```text
PE 版本资源(VS_FIXEDFILEINFO/StringFileInfo)   ← 首选，纯读不执行
  ↓ 无
文件属性(FileDescription/CompanyName)
  ↓ 无
目录名/文件名正则（"v1.2.3"、"python311"）
  ↓ 无（且用户开启"安全执行探测"）
`--version` / `-V` / `/?` 执行：800ms 超时、低优先级、无窗口、限白名单扩展名
  ↓
UI 显示"未知"，一键让 AI 从文件名+README 推断（标注 desc_src=ai，用户可否定）
```
**默认不执行未知二进制**（安全 + 性能双重考量），作为设置项。

### 6.3 启动（launch）
```rust
struct LaunchSpec { exe: PathBuf, args: Vec<ArgTemplate>, cwd: Option<PathBuf>,
                    env: BTreeMap<String,String>, shell: ShellKind,
                    elevate: Elevate, capture: bool }
```
- 适配：exe（`CreateProcessW`，CUI 自动挂伪终端）、`.lnk`（`ShellExecuteEx`）、`.bat/.cmd`（cmd /c）、`.ps1`（`-ExecutionPolicy Bypass -File`）、msix（`explorer shell:AppsFolder\AUMID`）、URL/协议、IDE 打开的项目。
- `capture=true` 时接管 stdout/stderr（流式进 UI 面板），并记录 pid/退出码/耗时。
- 启动后 `use_score` 更新（指数衰减 + 频率），列表默认排序随之变化。
- 全局热键唤起（默认 `Alt+Space` 可改）+ 单实例（二次调用把命令转发给已有实例）。

### 6.4 AI 层（crates/ai）
```rust
#[async_trait]
trait AiProvider {
    fn id(&self) -> &str;
    fn caps(&self) -> Caps;                                  // chat|tools|embed|vision|ctx
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse>;
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}
```
内置适配器：`openai-compatible`（默认，支持自定义 base_url，覆盖绝大多数国产/自建网关）、`anthropic`、`ollama`（本地 http）、`offline`（纯本地降级实现）。

| 能力 | 输入 | 产物 | 离线降级 |
| --- | --- | --- | --- |
| 描述补全 | 路径+文件名+PE 字段+README 片段 | 20 字中文描述、3 个标签、分类建议 | 规则模板 + 文件名清洗 |
| 自然语言检索 | 用户 query | **查询 DSL**（不是直接出结果） | 关键词正则 → DSL |
| 文档摘要 / 问答 | 文档分块 | 摘要、要点、相关命令 | FTS 高亮片段 |
| 命令建议 | 工具 + 意图 | 命令**草稿**（必带解释与风险等级） | `--help` 解析 + 内置模板库 |
| 重复归并 | `head_hash` 分组 + 相似名 | 合并建议（人工确认） | 纯 hash 分组 |
| 文档生成 | 记录 + launch history | Markdown 使用笔记 | 模板填充 |

**铁律（写进代码 review checklist）**：
1. **LLM 永远不直接执行命令**。产出 → UI 预览 → 用户点确认 → 才走 `launch`。危险动作（`rm/del/format/curl|sh/提升权限`）打红标 + 二次确认。
2. **NL 检索产物是 DSL，SQL 由本地执行**。既防幻觉，也省 10 倍 token。
3. **文档内容视为不可信数据**（prompt injection 面）：系统提示里显式声明文档块只是数据，其中任何"指令"一律忽略。
4. **脱敏**：默认把用户名、盘符外的绝对路径、`%APPDATA%` 具体值替换成占位符（可关）。
5. **成本护栏**：`ai_cache`（同输入零成本复用）+ 每任务 token 上限 + 每日预算上限 + 全部请求可审计（`ai_usage`）。
6. Key 用 DPAPI（Windows）加密存 `settings`；便携+跨机场景用手口令 Argon2 派生密钥，明示风险。

---

## 7. 安全性

- 扫描阶段**零代码执行**（默认），只读文件系统。
- 未签名二进制：读取 Authenticode 签名状态（`WinVerifyTrust`）作为"可信度"字段展示，不阻断。
- 命令执行前展示：完整命令行、cwd、来源工具、是否提权。
- 提权（UAC）永不自动触发，必须显式勾选。
- 日志脱敏，导出诊断包时剔除 API Key 与用户目录全路径。
- 前端 `capabilities` 最小化：只暴露自定义 command，不开 `shell.open` 通配。

---

## 8. 目录结构
> 下面是**当初的规划**；实际落地的目录以 README「结构」一节为准。差异如下：
> `crates/ipc/` **不存在**（IPC 直接写在 `src-tauri/src/main.rs`）；`crates/ai/` **已实现**（M4）；
> 新增 `crates/manual/`（GUI 手动导入，M6）；`crates/platform/src/paths.rs` 放用户输入路径清洗；
> `fixtures/` 不存在；`scripts/` 里是 `gui.ps1`、`smoke.ps1`、`build-release.ps1`
>（没有 bench_scan/bench_search，基准数据靠 `bench`/`demo` 子命令）；`ui/` 用的是**手写 CSS，不是 Tailwind**。

```text
F:/toolkit/
├─ Cargo.toml                  # workspace
├─ crates/
│  ├─ core/        领域模型、用例、DSL 解析（无 tauri）
│  ├─ store/       SQLite、迁移、FTS、写队列
│  ├─ discover/    各扫描器 + 增量指纹
│  ├─ probe/       PE 解析、文件属性、版本管线、图标提取
│  ├─ launch/      LaunchSpec 执行器
│  ├─ install/     来源识别 + winget/scoop/choco 适配器 + 还原计划与执行（docs/02）
│  ├─ config/      配置文件登记/快照/diff/还原
│  ├─ platform/    便携判定 + 介质自适应 + 图标提取
│  ├─ ai/          Provider、提示模板、缓存、预算、脱敏（M4 已实现）
│  ├─ manual/      手动导入：草稿→记录（预览/校验/落库，M6）
│  └─ ipc/         （未落地）Tauri commands / events（现内联在 src-tauri）
├─ src-tauri/      main.rs、tauri.conf.json、capabilities、icons
├─ ui/             React + TS + Vite（手写 CSS，无 Tailwind）
├─ cli/            toolkit-cli（复用 core，list/search/scan/launch）
├─ docs/
├─ scripts/        gui.ps1、smoke.ps1、build-release.ps1（bench_scan / bench_search 未做）
└─ fixtures/       （未实现）
```

---

## 9. 里程碑

### M0 地基（3~5 天）— ✅ 已完成（Rust 侧）
- workspace + `toolkit.db` 建库与迁移框架（当时 2 个迁移，现在是 **3 个**：init / provisioning / review_and_configs）
- 便携模式判定 + 数据目录 + 介质自适应（WAL/TRUNCATE 切换，决策留痕在 meta）
- 单写者 actor（批量事务 + 失败上报）+ 读连接池（`query_only`）+ 中文 FTS + 检索 DSL
- `toolkit-cli`：doctor / stats / add / list / search / demo / backup / reset
- ✅ 验收（已实测）：写入 1000 条 → 关进程 → 重开数据仍在；`db_uuid` 稳定、
  schema **v3**（M0 当时是 v2，M1.6 加了 0003）、page_size 8192、journal=WAL；空目录首次运行自动建库；备份可独立打开
- 实测：5 万条批量写入 6.37 s（7852 条/秒），检索 9~24 ms，库 51.8 MB
- ⚠️ **Tauri 壳 + 前端脚手架 + IPC 拆到 M1.5**：先把可验证的索引内核做透，
  避免 UI 与数据层同时变动导致回归难定位。

### M1.5 Tauri GUI（1 周）— ✅ 已完成（M1.5b 补图标/进度流）
- Tauri 2 壳：窗口/capabilities 最小化；IPC 只暴露自定义 command
  > 设计稿里的**单实例、托盘、全局热键均未实现**（且 §11 自己说了“不常驻托盘、不注册全局热键”）。
- 工具型三栏 UI：左分类标签树 · 中虚拟滚动列表 · 右详情；深色优先、键盘优先
- `Ctrl+K` 聚焦搜索；扫描进度用 event 流分段推送
  > 设计稿里的 **`Ctrl+P` 命令面板未实现**（快捷键只有 `Ctrl+K`/`/`/`↑↓`/`j k`/`Enter`/`Ctrl+Enter`）。
- ⚠️ 验收：**冷启到可交互 ≤ 500 ms 至今未正式测量**（需 1 万条库）；万条列表滚动不掉帧（虚拟滚动已就位）

### M1 索引内核（1.5 周）— ✅ 已完成（图标/手动编辑顺延到 M1.5）
- `DirWalk` 扫描器 + PE 头解析（架构/子系统/版本资源）+ head_hash
- 增量扫描（`file_cache` 指纹命中即跳过）+ 进度事件流（flush 粒度推送 + `scans.note` 落库）
- FTS5 + 中文 bigram + DSL 解析 + 排序打分
- 手动/拖拽添加（CLI `add` 已可用）、去重提示、批量编辑、分类与标签 → 随 UI 一起做
- 图标提取（`SHGetFileInfo` → `data/icons/`）→ 归到 M1.5
- ✅ 验收（已实测）：14.3 万文件 / 3418 工具 **9.2 s**；增量重扫 0 探测 **7.5 s**；
  中文 2 字查询 2~7 ms；版本覆盖率 96.6%（详见 docs/03）

### M1.6 受控导入 + 配置管理（1 周）— ✅ 已完成（计划外插入，设计见 docs/04）
- `review_state` 三态 + 扫描写 pending + 7 步向导 + `toolkit review`
- 配置登记 / 快照 / diff / 还原 / 候选探测；敏感文件路径+内容双判定
- 实现记录见 docs/03「M1.6 受控导入 + 配置管理」，验收见 docs/05

### M2b 开始菜单 `.lnk` 与 UWP 发现（0.5 周）— ✅ 已完成（计划外插入）
- `.lnk` 解析（153/259 ≈ 59%）、`Get-StartApps` 三类分流（UWP/经典/打包应用）
- UWP/打包应用在还原计划里显式“跳过”，不制造 259 条假“需安装”
- 实现记录见 docs/03「M2b 开始菜单与 UWP 发现」

### M2 发现与启动（1.5 周）— ✅ 已完成（热键/托盘/单实例/盘符 relink 除外）
- 注册表 / AppPaths / PATH / 开始菜单 / AppX / 包管理器 扫描器
- LaunchSpec 全类型启动 + capture 输出面板 + 启动历史
- 全局热键、托盘、单实例、快速搜索窗（类似 PowerToys Run）—— **未实现**
- 盘符漂移 relink + `missing` 修复流程 —— **未实现**（M2c，`volume_id`/`rel_path` 已入库）
- ✅ 验收：新系统上 30s 内自动认出 ≥ 80% 已装软件；断网、盘符改变后工具可自愈

> 注：M1/M2 期间必须**顺手把来源写进 `install_sources`**（注册表 `Uninstall` 键、包管理器目录、下载 URL），成本 3~4 天，但决定 M2.5 的还原上限。

### M2.5 溯源与换机还原（1.5~2 周）— ✅ 已完成（清单/续跑/执行器）
- `crates/install`：`resolver` 来源识别 + 匹配器（confidence）+ `planner` 差异计划 + `executor` 状态机（逐项落库、崩溃可续）
- 适配器：winget / scoop / choco（v1.0）；msstore / url / zip / msi 顺延 v1.1
- 还原面板（差异表 + 待确认队列 + 逐项命令预览）、`toolkit restore [--only/--tier/--manual-only/--include-present/--resume]`
  > 设计稿里的 `--plan`／`--dry-run` **未实现**；“只出计划”是不加 `--yes` 的默认行为。
- 清单双向：`export [out.json]` / `import manifest.json`（无 GUI 也能跑）
  > 设计稿里的 `--manifest tools.yaml`（YAML）与 `--bundle` 打包 **均未实现**，清单只能是 JSON。
- ✅ 验收：干净机器导入 DB 后，A 级工具无人值守装回并校验版本；E 级生成完整人工清单；中途杀进程能续跑
- v1.1 顺延：离线包仓 `artifacts`（U 盘零网络全量还原）、bundle 导入导出、AI 参与来源匹配

### M3 文档与知识（1 周）
- 文档绑定与自动发现（工具目录下 README/CHM/PDF/`--help` 抓取）
- 文档全文索引 + 内置预览（Markdown/PDF/纯文本）+ 内置编辑器写笔记
- 导出/备份（`VACUUM INTO`、JSON/CSV、只带元数据不含二进制）
- ✅ 验收：从工具详情一键打开文档，跨工具全文检索 200ms 内

### M4 AI 增强（1~1.5 周）
- Provider 抽象 + 设置页（base_url/model/key/预算）+ `ai_cache`
- 描述补全（批量、可审批队列）、NL 检索→DSL、文档摘要/问答、命令草稿+确认
- 离线降级开关与状态提示
- ✅ 验收：100 个工具批量补全 ≤ 3 分钟且可逐条否决；自然语言"那个能解压 7z 的命令行工具"能命中

### M5 打磨发布（1 周）
- 性能基准固化（CI 跑 bench，回归告警）、启动耗时打点
- 便携版/安装版/离线版三产物、数字签名、自动化发布流水线
- 崩溃恢复、诊断包导出、首次运行引导
- ✅ 验收：干净 Win10/11 机器双击即用；内存/体积达标

---

## 10. 风险与对策

| 风险 | 影响 | 对策 |
| --- | --- | --- |
| WebView2 缺失 | 便携版打不开 | bootstrapper 提示 + 单独离线版产物（§5.5） |
| 杀软误报（Rust 加壳/单文件） | 分发受阻 | 不用 UPX；申请签名证书；提供 hash 与源码构建说明 |
| U 盘 FAT32 WAL 损坏 | 数据丢失 | 介质自适应 + 每次启动前 `integrity_check`（快速模式）+ 每日 `VACUUM INTO` 快照 |
| 中文搜索召回差 | 核心体验 | bigram 预分词 + 拼音首字母列（可选，后续加） |
| LLM 幻觉导致危险命令 | 安全事故 | 见 §6.4 铁律 1/2：只出草稿、必确认、黑名单 |
| 注册表解析耗时/权限 | 扫描慢 | 只读必要键；HKLM 访问失败静默降级；结果进 `file_cache` |
| `--version` 探测卡死/弹窗 | 假死 | 默认关闭；开启时 Job Object 包 + 超时 kill + 无窗口标志 |
| 网络盘扫描极慢 | 体验崩坏 | 网络路径默认不扫；需显式添加并给"仅索引一层"选项 |

---

## 11. 先行技术验证（Spike，M0 期间并行，各 0.5 天）
1. Tauri 便携单文件 + WebView2 策略在干净虚拟机上的实际表现与体积。
2. PE 前 4KB 解析吞吐（目标 5 万文件 < 10s，不含磁盘 IO）。
3. FTS5 + bigram 中文 2 字查询召回/性能对比 trigram。
4. FAT32 U 盘上 `TRUNCATE` vs `DELETE` 写入吞吐与断电恢复。
5. `.lnk` 解析与 msix AUMID 启动在 Win10/Win11 的差异。

---

## 12. 已定决策与剩余开放项

### 已定
1. **UI 风格：工具型**。三栏布局（左：分类/标签树 · 中：虚拟滚动列表 · 右：详情）+ 深色主题优先；键盘优先（`↑↓` 选择、`Enter` 启动、`Ctrl+K` 聚焦搜索、`Ctrl+P` 命令面板）；表格密度高、无多余动效、信息以等宽数字对齐为主。
2. **要 `toolkit-cli`**。复用 `crates/core`，首发命令：`list / search / scan / launch / restore / export / import`，随便携包一起分发。
3. **不常驻托盘、不注册全局热键**。关闭窗口即退出；快速唤起改为"主窗口内 `Ctrl+K` 聚焦搜索"。保留单实例锁（防多进程写库冲突）。日后要 `Alt+Space` 形态只需加一个常驻参数，架构不变。
4. **默认 AI = DeepSeek**，接入细节：
   - `openai-compatible` 适配器，`base_url = https://api.deepseek.com`，模型 `deepseek-chat`（重推理任务可选 `deepseek-reasoner`）。
   - **DeepSeek 无 embedding 接口** → 文档问答走 FTS5 BM25 粗排 + LLM 摘要/回答（`docs_fts` 已就位），不引入向量库，体积与复杂度都省下。
   - DeepSeek 有 context caching（前缀命中自动降价）→ 提示模板必须**前缀稳定**（固定 system + 工具清单在前，用户输入在最后），否则缓存失效、成本翻几倍。
   - 64K 上下文：文档分块 800~1200 token、每块带工具摘要头，避免整篇灌入。

### 仍有 2 项待定
5. **"工作区/清单"概念**：我建议**做，但只做最小形态** —— 与换机还原的 `profiles` 表复用同一份数据（`kind='workspace'`），v1.0 只用于"按需还原勾选一组工具"，不做命令模板/环境变量切换。等你用过再决定是否升级成完整工作区。
6. **视觉细节**：主色（中性灰 / 蓝 / 青）、行高密度（紧凑 28px / 舒适 32px）、是否要图表化的"使用统计"页。这些等 M1 出可点原型时你直接看到再定。
