# 受控导入（Guided Add）与配置管理（Config Management）

> 需求来源：「我想往工具箱里加工具时能一步步引导，保证我足够熟悉、完全可控，
> 而不是生成一大堆我看不懂的东西」+「还要管理配置文件」

---

## 1. 两条铁律（后面所有设计都从这两条推导）

**铁律 A：没有我的点头，库里不新增任何东西。**
扫描、AI、自动发现都只能产出**草稿（pending）**。草稿与正式数据在同一个表里，
但用 `review_state` 隔开；默认查询只看 `confirmed`。

**铁律 B：每一步都要能看见"这条记录到底会写什么"。**
向导的每一步都显示：当前字段值 + **值从哪来**（文件名推测/PE 头/你手填）+ 写入后会变成什么。
最后一步给完整记录预览，取消则一个字节都不写。

> 这两条意味着要**回退 M1 的"扫完即入库"**：扫描结果全部改为 pending，
> 靠审核队列放行。代价是多一步操作，换来"库里每条都认识"。

---

## 2. 状态机

```text
                  ┌──────────── 拒绝（记录保留，可反悔重新确认）
                  ▼
scan / AI ──► pending ──────► confirmed
                 ▲  确认          │
                 │                │ 用户手动添加 / 向导
                 └────────────────┴──► confirmed
```

| 状态 | 含义 | 默认可见 |
| --- | --- | --- |
| `pending` | 扫描或 AI 生成的草稿，未确认 | ❌ 只在审核队列里 |
| `confirmed` | 你点过头的正式记录 | ✅ |
| `rejected` | 明确不要（保留记录 + 原因，避免下次扫描又冒出来） | ❌ |

**为什么保留 rejected 而不删除**：删了下次扫描又会把它加回队列，变成"打地鼠"。
`rejected` 是一个墓碑，扫描时遇到同 `path_key` 直接跳过。

---

## 3. 审核队列（把 3418 条变成可控的 3418 次点头）

`toolkit review`（GUI 里同一个流程）：

```text
┌ 待确认 128 条 ──────────────────────────────────────────────┐
│ [3/128] cmd.exe                                            │
│   版本 10.0.26100.9818   x64/console   签名 ✓  3.2 MB       │
│   描述 Windows Command Processor（来自 PE 资源）             │
│   来源 scan:C:\Windows                                      │
│   [a] 确认  [r] 拒绝  [s] 跳过  [e] 编辑后确认  [q] 退出      │
├────────────────────────────────────────────────────────────┤
│ A 确认本批剩余全部   R 拒绝本批剩余   只处理某来源             │
└────────────────────────────────────────────────────────────┘
```

配套的"少点头"手段（都是**你主动开启**，不是默认黑盒）：
- `--source scan:C:\Windows\System32` 只审一批
- `A`/`R` 批量处理**当前批次**
- 设置里可标记某目录为**可信目录**（`trusted_root`），此后该目录自动 confirmed

---

## 4. 添加工具向导（7 步，每步可返回/跳过/取消）

命令：`toolkit add <路径>`（**向导就是默认行为**，没有 `--wizard` 开关；`--yes` 才是跳过向导）。
GUI 的对应物是顶栏「手动导入」（右侧面板，一张表单代替 7 步，见 §4.1）。
每一步都显示「依据」和「将写入」，按 Enter 接受草稿，输入新值则覆盖。

| # | 步骤 | 草稿从哪来 | 你会看到 | 可写入字段 |
| --- | --- | --- | --- | --- |
| 1 | 确认路径 | 参数 / 拖拽 / 扫描候选 | 路径是否存在、大小、mtime | `path`, `path_key` |
| 2 | PE 与版本 | PE 头 + 版本资源 | 架构 / GUI-CLI / 版本 / 签名 / 指纹 | `version`, `arch`, `subsystem`, `head_hash` |
| 3 | 名称与别名 | 文件名词干（默认）/ 产品名 | 两种候选 + 为什么 | `name`, `desc_short` |
| 4 | 类型与启动方式 | 扩展名 + subsystem | 将执行的完整命令行 + 工作目录 | `kind`, `launch_spec` |
| 5 | 分类 / 标签 / 描述 | 无（留空），可继承 | 现有分类列表 | `category_id`, `tags`, `desc_short/long`, `desc_src` |
| 6 | 配置文件登记 | 同目录配置文件 + `%APPDATA%\<厂商>` 候选 | 每个候选的路径/大小/是否敏感，逐个勾选 | `tool_configs` |
| 7 | 最终预览 | — | **完整记录 + 将创建的文件清单** → 确认/返回/取消 | 全部 |

第 5 步的 AI 建议是**可选开关**：关闭时纯手填；打开时 AI 只填草稿并标 `desc_src=ai`，
仍然要你按 Enter 才写入。AI 现在产出**两段**：一句话（写 `desc_short`）+ 详细说明（写 `desc_long`），
两段在 GUI 里都能先改再点「采用」。

第 7 步必须明确列出副作用，例如：

```text
将写入：
  tools:            1 条新记录（pending→confirmed）
  tool_configs:     2 条登记
  data/configs/:    2 个快照目录（首次快照）
确认写入？ [y/n]
```

### 4.1 GUI 版：顶栏「手动导入」

扫描再好也总有漏网的：自己写的脚本、绿色软件、刚从压缩包解开的 exe。
顶栏「手动导入」就是给这类东西开的一扇正门，**不靠扫描、不猜**。

右键/拖拽都能进来：把文件从资源管理器**拖进窗口**即自动识别；也可以直接粘贴路径
（支持 `%VAR%`、带引号的“复制为路径”格式）。

| 面板元素 | 作用 | 来源标注 |
| --- | --- | --- |
| 「识别」按钮 | 只读文件头，不执行、不写库 | — |
| 状态行 | 是否存在 / 大小 / 指纹前 12 位 | 文件系统 |
| PE 信息 | 架构 / GUI·console / 有无签名 | PE 头 |
| 显示名称 | 默认文件名词干，可改 | 文件名 |
| 类型 | exe / cli / script / shortcut / msix / url / plugin | 扩展名 + PE 子系统 |
| 版本 | 默认 PE 版本资源，可手改 | PE 资源 / 你手填（`version_src=manual`）|
| 启动方式 | `none` 直接执行 / `cmd /c` / `powershell` | 扩展名推荐（`.bat|.cmd`→cmd，`.ps1`→powershell，`.py|.js|.vbs`→cmd 走关联）|
| 启动参数 | 空格分隔，带空格的参数用引号 | 你手填 |
| 工作目录 | 默认为程序所在目录 | 你手填 / 文件路径推导 |
| 将执行 | **实时拼出的完整命令行**（与 `toolkit_launch::command_of` 同一规则） | 上面所有字段 |
| 写入库 | 唯一写库点，写入即 `confirmed` | — |

行为约定：

- **预览不会执行任何东西**：`probe_import` 只读 PE 头，和扫描器用同一套代码。
- **同路径不重复**：库里已有同 `path_key` 时按钮变成「更新这条记录」，并显示旧记录 id/名称。
- **墓碑会被扶正**：之前被丢弃（`rejected`）或扫描进来的草稿，手动导入后显式抬成 `confirmed`
  ——因为 `upsert` 的 UPDATE 分支按设计不碰确认状态，不补这一下就会“导入了却搜不到”。
- **路径不存在也能登记**：状态标 `missing`，之后路径回来了照常启动。
- **不包含配置登记**：GUI 面板没有向导第 6 步（配置候选逐个勾选），配置文件仍走 CLI
  `toolkit add` 或 `toolkit config`。
- **一次一个文件**：拖进多个只取第一个并提示；整目录批量请用「扫描目录」。

---

## 5. 配置文件管理

### 5.1 能干什么
| 动作 | 说明 |
| --- | --- |
| 登记 | 一个工具可挂多个配置（`.gitconfig`、`settings.json`、整个 `%APPDATA%\Foo` 目录） |
| 预览 | 只读看内容 + 大小/mtime/哈希（敏感文件默认掩码） |
| 编辑 | ❌ 未实现：没有 `config edit`，`SnapshotReason::PreEdit` 定义了但从未被构造 |
| 快照 | 手动/自动，存到 `data/configs/<tool_uid>/<config_id>/snap[-.secret]-<ts>-<reason>.bak`（目录型是 `.dir`） |
| diff | 任意两个快照之间、或快照 vs 当前文件，行级 diff |
| 还原 | 还原前先给当前版本拍快照（`pre_restore`），永不丢状态 |

### 5.2 敏感文件策略（默认保守）
命中以下任一 → `sensitive=1`：
- 文件名含 `key|token|secret|credential|password|passwd|auth|\.env`
- 内容前 4KB 命中 `api_key|token|BEGIN PRIVATE KEY` 等模式

`sensitive=1` 的后果：
1. 列表与预览**默认掩码**（显示 `sk-****abcd`）
2. **不进入**任何导出包（`export --bundle` 本身还没实现；将来做了也要排除敏感快照）
3. 仍可快照（你自己机器上），但快照文件名变成 `snap.secret-<ts>-<reason>.bak` 并在 UI 上加红标

### 5.3 快照存放
```text
data/configs/<tool_uid>/<config_id>/snap-1795743843036-manual.bak        # 普通单文件
data/configs/<tool_uid>/<config_id>/snap.secret-1795743843036-manual.bak # 敏感单文件
data/configs/<tool_uid>/<config_id>/snap-1795743843036-manual.dir/       # 目录型配置
```
- 全部在便携 `data/` 里，随盘走、可离线还原（你选的方案）
- 保留策略：每个 config 最多 **20** 个快照（`KEEP_SNAPSHOTS`），超出按时间淘汰；
  > 早期设计写的“/ 90 天 + 可在设置改”**没有实现**：只按条数淘汰，没有时长策略，也没有设置项。
- 目录型配置是**裸目录拷贝**（`snap*.dir/`），不打包；
  > 设计稿里的 `.tar.zst` 没做（仓库里没有 tar/zstd 依赖）。
- 体积护栏：单文件 > 8MB 时**直接报错并中止**（`config snapshot` 退出码 1，不写任何快照记录）；
  错误文案里写的“只记录指纹”只是提示语，实际并没有落一条 fingerprint-only 的快照。

### 5.4 diff 实现
用 `similar` crate 做行级 Myers diff，输出统一格式 `@@` 分块的 unified diff，
CLI 直接打印；GUI 里按行着色。二进制文件只报 `size/hash 变化`，不做逐字节 diff。

---

## 6. 数据模型（迁移 0003）

```sql
ALTER TABLE tools ADD COLUMN review_state TEXT NOT NULL DEFAULT 'confirmed'; -- pending|confirmed|rejected
ALTER TABLE tools ADD COLUMN source TEXT;        -- scan:<root> | manual | import | ai
ALTER TABLE tools ADD COLUMN reviewed_at INTEGER;
ALTER TABLE tools ADD COLUMN review_note TEXT;
CREATE INDEX ix_tools_review ON tools(review_state);

CREATE TABLE tool_configs (
  id            INTEGER PRIMARY KEY,
  tool_id       INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  path          TEXT NOT NULL,
  path_key      TEXT NOT NULL,
  kind          TEXT NOT NULL DEFAULT 'file',   -- file|dir
  label         TEXT,                           -- "全局配置" / "项目模板"
  fmt           TEXT,                           -- json|ini|yaml|toml|xml|text|binary
  sensitive     INTEGER NOT NULL DEFAULT 0,
  auto_snapshot INTEGER NOT NULL DEFAULT 1,
  exists_flag   INTEGER NOT NULL DEFAULT 1,
  size_bytes    INTEGER, mtime INTEGER, sha256 TEXT,
  added_at      INTEGER NOT NULL, last_seen INTEGER
);
CREATE UNIQUE INDEX ux_config ON tool_configs(tool_id, path_key);

CREATE TABLE config_snapshots (
  id        INTEGER PRIMARY KEY,
  config_id INTEGER NOT NULL REFERENCES tool_configs(id) ON DELETE CASCADE,
  tool_id   INTEGER NOT NULL,
  taken_at  INTEGER NOT NULL,
  reason    TEXT NOT NULL,      -- manual|pre_edit|pre_restore|auto
  rel_path  TEXT NOT NULL,      -- 相对 data/ 的路径
  bytes     INTEGER, sha256 TEXT, note TEXT
);
CREATE INDEX ix_snap_config ON config_snapshots(config_id, taken_at DESC);
```

`UPDATE tools` **不改** `review_state`：扫描再次遇到已确认的工具时，不应把它打回 pending。

---

## 7. CLI 契约

```bash
# 受控添加
toolkit add <path>                   # 7 步向导，逐步确认（默认；没有 --wizard）
toolkit add <path> --yes             # 跳过向导（老行为，明确知情）
toolkit review                       # 交互式审核队列（一次取 500 条，循环续）
toolkit review --accept-all --source "scan:C:\Windows"   # 批量放行某来源

# 配置管理
toolkit config add <tool> <path> [--label L] [--sensitive]
toolkit config list [<tool>]
toolkit config show <config_id> [--raw]      # 敏感文件默认掩码
toolkit config snapshot <config_id> [--note 文本]
toolkit config snapshots <config_id>
toolkit config diff <config_id> [--from ID] [--to ID]
toolkit config restore <config_id> <snap_id> # 先自动快照当前状态
toolkit config candidates <tool>             # 猜出的配置候选（只读，不写）
```

> **不是**所有写命令都有 `--dry-run`：只有 `scan` / `discover` / `launch` /
> `restore`（靠不加 `--yes` 预演）支持。`add`、`config add|snapshot|restore` 没有该开关。

---

## 8. 与 AI 的关系（保持"可控"不被 AI 破坏）

| 场景 | AI 允许做 | 禁止 |
| --- | --- | --- |
| 填描述/分类建议 | 产出草稿字段 + `desc_src=ai` + 理由 | 直接写入 confirmed |
| 配置文件候选 | 给候选路径 + 置信度 | 自动登记 |
| 向导第 5 步 | 提供 3 个建议供你挑 | 代替你做决定 |

所有 AI 产出都带 **来源标记**，UI 上一律以"建议"样式呈现（虚线框 + 可一键清除）。

---

## 9. 对里程碑的影响

| 阶段 | 变化 |
| --- | --- |
| **M1.6（新增，本次做）** | `review_state` + 审核队列 + 7 步向导 + 配置登记/快照/diff/还原 |
| M1（已完成的扫描器） | 写入时改为 `review_state='pending'`、`source='scan:<root>'` |
| M1.5 GUI | 向导与审核队列的图形版（同一套 store API） |
| M4 AI | 建议值一律入 `pending`/草稿，不允许直写 |

---

## 10. 实现状态（M1.6，已完成）

| 条目 | 状态 |
| --- | --- |
| `review_state` 三态 + 扫描写 pending | ✅ |
| `toolkit review` 逐条审核（a/r/s/e/A/R/q） | ✅ |
| 7 步向导（每步显示依据、可返回、可取消、末步预览副作用） | ✅ CLI |
| 配置登记 / 预览（掩码）/ 快照 / diff / 还原 / 候选探测 | ✅ |
| 敏感文件：路径 + 内容双判定，diff 也掩码 | ✅ |
| 快照存放在 `data/configs/`，保留 20 个、>8MB 直接报错 | ✅ |
| 可信目录白名单（`trusted_roots` 表已建，逻辑待接） | ⬜ M2 |
| GUI 版审核队列（待确认视图 + 确认/拒绝） | ✅ M1.5 |
| GUI 版手动导入（表单 + 拖拽 + 预览命令行，不带配置登记） | ✅ |
| GUI 版添加向导（7 步完整版） | ⬜ 未开始 |
| 配置管理 GUI（登记/快照/diff） | ⬜ M1.5c |

CLI 示例：
```bash
toolkit add "C:\Tools\7zFM.exe"      # 走向导（默认）；--yes 跳过
toolkit review --source "scan:C:\Windows"
toolkit config add 3 "C:\Users\me\.gitconfig" --label 全局配置
toolkit config snapshot 1 && toolkit config diff 1
```

---

## 11. 扫描噪音忽略规则（可编辑）

前面的铁律解决了“未经确认不入库”，但没解决**入队量**：一台装过 Python 的机器，
`%PATH%` 一扇就多出几百条 `activate.bat` / `site-packages` 里的包脚本 / `unins000.exe`，
审阅成本远大于收益。所以扫描端加一层**看得见、改得动**的规则。

### 11.1 存在哪、怎么改

| 项 | 值 |
| --- | --- |
| 存储 | `settings` 表，键 `scan.ignore`，JSON：`{dirs, names, paths}`（不新增迁移） |
| 读 | `toolkit_discover::ignore::load(&store)`；没存过、或 JSON 坏了 → 用默认值并 warn（不让扫描失败） |
| 写 | `toolkit_discover::ignore::save`（GUI 走 `set_ignore_rules`） |
| 改 | GUI 顶栏「手动导入」→「扫描忽略规则」页签：三块多行文本框 + 「保存规则」/「恢复默认」 |
| 生效 | **下一次扫描**；已入库的旧噪音用面板里「清理命中的待确认」一次性处理 |

### 11.2 三类规则与匹配语义

| 列表 | 匹配对象 | 命中后果 | 通配 |
| --- | --- | --- | --- |
| `dirs` | 目录名 | 整棵子树**不遍历**（最省 IO） | `*` `?` |
| `names` | 文件名，同时试 `x.exe` 与 `x` | 该文件不探测、不入队 | `*` `?` |
| `paths` | 绝对路径前缀（`C:\ProgramData\miniconda3`） | 整片不遍历 | 无（前缀） |

匹配一律**大小写不敏感**，并把 `\\` 与 `/` 等价；空行/空白行不会变成“匹配一切”的通配。

默认规则（可在界面上一键恢复，也可以全删掉）：

```text
dirs : winsxs, installer, $recycle.bin, system volume information,
       node_modules, .git, site-packages, dist-packages, __pycache__,
       pkgs, conda-meta, .venv, venv, .rbenv, .pyenv
names: activate*, deactivate*, _conda_*, conda-unpack*,
       unins*.exe, uninstall*.exe, vc_redist*.exe, vcredist*.exe
paths: （空，由你自己填，比如整个 conda 根目录）
```

> 默认值只为了“少噪音”，不是硬编码白名单：扫描统计里会把命中数单独计成
> `noise`（`seen=… ignored=… noise=… cached=…`），你能直接看出规则到底拦了多少。

### 11.3 「清理命中的待确认」到底是什么操作

- 只处理仍为 `pending` 的草稿，**碰不到 confirmed 里的任何东西**。
- 命中规则 → 写成 `review_state=rejected` + `review_note='忽略规则'`。
- 墓碑保留：随时可在「已丢弃」视图里恢复为待确认（docs/04 §2 的“打地鼠”结论仍适用）。
- 先给数字再动手：面板显示 `命中 N / 待确认 M`，N=0 时按钮直接禁用。
