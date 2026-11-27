# 换机还原与按需安装（Restore / Provisioning）设计

> 回答：**保存了数据库，换机后能不能按需/全量装回来？**
> 结论：能，但必须把"来源(Provenance)"当成一等公民在扫描阶段就采集。裸路径数据库还原不了任何东西。

---

## 1. 结论与可行性边界

### 能做到的
| 能力 | 可行性 | 说明 |
| --- | --- | --- |
| 全量还原（一次性装回所有工具） | ✅ | 有来源记录的走自动化，无来源的进人工清单 |
| 按需还原（只装部分工具） | ✅ | `--only <名字/路径片段>` + `--tier A` 过滤；无 profile、无交互勾选（未实现） |
| 版本锁定还原（装回原来的版本，不是最新版） | ⚠️ 部分 | 依赖源站是否还托管旧版；有离线包则可 100% 锁定 |
| **离线全量还原（无网络，U 盘直装）** | ❌ v1 未实现 | 设计了“安装包仓库”（`data/pkgs/` 按 sha256 存），但 `cache.rs`／下载校验都还没写 |
| 还原前预演（先看清单再决定） | ✅ | **不加 `--yes` 就是预演**（没有 `--plan`／`--dry-run` 开关） |
| 中断续装（装到一半断电/失败） | ✅ | 状态机 + `restore_items` 逐项落库，`--resume <run_id>` |
| 还原后校验（版本对不对、能不能启动） | ❌ v1 未实现 | 目前只重扫比对“路径是否已存在” |
| 装回工具的配置文件/许可证/设置 | ❌ v1 不做 | 风险高（覆盖用户数据），列为 v2 |
| 还原驱动/系统组件/需要账号授权的商业软件 | ❌ | 只生成人工待办 |

### 覆盖率预期（决定"全量装回"到底有多全）
一台典型开发机上的工具分布大致是：

| 来源 | 占比 | 自动化程度 |
| --- | --- | --- |
| winget / scoop / choco 装 | 55~75% | 全自动 |
| 官方下载的 exe/msi（有 URL 记录） | 10~20% | 全自动下载 + 静默装（部分需点下一步） |
| 绿色/便携 zip | 5~15% | 自动下载解压；无 URL 的只能靠离线包 |
| Microsoft Store（MSIX） | 3~10% | 半自动（需登录商店账号） |
| 自编译 / 内部工具 / 无任何记录 | 5~15% | 人工清单 |

**现实结论：有来源采集的前提下，80% 左右可以无人值守装回，剩下 20% 走人工清单。** 这个数字必须提前告诉用户，不要承诺"一键全还原"。

### 三条硬前提
1. **扫描阶段采集来源**（注册表 `Uninstall` 键里的 `UninstallString`、`QuietUninstallString`、winget 的 `InstalledLocation`、scoop/choco 目录 = 天然来源）。
2. **数据库不单独带走**：便携模式下整个 `data/` 目录就是全部；非便携模式用 `toolkit export` 导出 `manifest.json`（只有清单，没有图标和安装包）。
   > 计划中的 `export --bundle`（`.tkbundle.zip` = 清单 + 图标 + 可选安装包）**未实现**，属 M2.5b。
3. **清单要能人读**：清单是 JSON（`toolkit.manifest/v1`），可以进 git、可以手改、可以在没有本软件的新机器上照着装。
   > 早期设计写的是 YAML；落地时改成 JSON（见 §9 末尾的说明）。

---

## 2. 核心模型：五个阶段

```text
Inventory(现有记录)  ──►  Provenance(来源)  ──►  Plan(差异计划)  ──►  Run(执行)  ──►  Verify(校验)
   换机导入 DB            扫描时/人工补齐         对比目标机实际       状态机可续        重扫+试启动
```

### 2.1 可重建性分级（Tier）—— 界面上用这个给每个工具打色
| Tier | 含义 | 典型特征 | 执行方式 |
| --- | --- | --- | --- |
| **A** | 包管理器可复现 | 有 winget id / scoop 包名 / choco 包名 | `winget install --id X -e --version Y --silent` 等，全自动 |
| **B** | 官方下载可复现 | 有 URL + 版本（有 sha256 更佳） | 下载 → 校验 → 静默装 → 失败则弹交互安装 |
| **C** | 便携包可复现 | zip/绿色版，有 URL 或本地离线包 | 下载/取包 → 校验 → 解压到目标目录 → 写回路径 |
| **D** | 商店应用 | MSIX / AppX AUMID | `winget install --id <store id>` 或生成商店链接人工点 |
| **E** | 不可自动复现 | 自编译、内部工具、无来源 | 生成人工清单：名称/版本/曾经的路径/备注/建议 |

Tier 判定是**可被用户覆盖**的（有人就喜欢用 scoop 重装官方 exe），覆盖结果记为 `verified=1`、`confidence=1.0`。

### 2.2 来源识别（Provenance Resolution）
新机导入 DB 后，逐条尝试解析来源，优先级：

```text
1. DB 里已有 install_sources        → 直接用（离线可用）
2. 本地包管理器清单反查              → 读 scoop/choco 目录、winget list --output json
3. 注册表 Uninstall 键 (ProductCode / UninstallString 的 URL 或包管理器路径)
4. 名字+版本匹配包管理器             → winget search / 本地缓存索引，产出 confidence
   · confidence ≥ 0.9 自动采纳
   · 0.6~0.9 标黄，进"人工确认队列"
   · < 0.6 不采纳，标 E
5. 文件内嵌信息（PE 的 CompanyName/ProductName/OriginalFilename）辅助匹配
6. AI 辅助匹配（给文件名/厂商/版本/README 片段，让它猜包管理器 id）
   —— AI 只在 confidence 区间内"提建议"，最终必须进确认队列，绝不直接执行
```

> 这套"匹配器 + 人工确认队列"是决定还原覆盖率的地方。建议把它做成一个可反复跑的**离线批处理界面**（左侧待确认、右侧候选、键盘快速确认），100 条一分钟能过完。

---

## 3. 两条路线

### 3.1 在线复现（默认）
```text
winget install --id 7zip.7zip -e --version 24.08 --silent --accept-package-agreements
scoop install git@2.45.0
choco install nodejs --version=20.11.0 -y
curl -L -o %TEMP%\x.exe <url> && certutil -hashfile x.exe SHA256 && x.exe /S
```
要点：
- **版本锁定优先**，源站无旧版时按 `version_fallback = latest | prompt | skip` 处理（设置可配，默认 `prompt`）。
- 每条安装都走**统一适配器**，把所有 shell/提权细节关在 `crates/install` 里。
- 中国网络环境：winget/官方源可能慢 → 允许配置镜像（`scoop` bucket 替换、`winget` 源替换），并支持"下载走代理，安装走直连"。

### 3.2 离线包仓（满足"U 盘换机、零网络"）—— ✅ 已实现（M2.6）
```text
data/pkgs/<sha256>.exe        # 安装器原件，按内容哈希命名，天然去重
data/pkgs/index.json          # 冗余索引，DB 损坏也能靠它救
```
- 触发时机：① 用户手动"缓存安装包"；② 设置里开"启动时自动补缓存"（对 Tier B/C 尝试下载）。
- 每次还原前按 sha256 校验，不匹配则拒绝执行并标红（防投毒/防半截下载）。
- 存储成本提示：一个开发机全量约 2~8 GB，UI 里显示占用并提供"只缓存 T4 以上常用的"策略。
- **合规提示**：缓存的安装包仅供**自己跨机重装**，不要随产品分发；UI 上明确写这句，避免用户打包发人（许可风险）。

### 3.3 交叉支持
- 支持“导出到另一台机器直接跑 CLI”：先 `toolkit import manifest.json` 把来源补回库，再 `toolkit restore`（不加 `--yes` 即预演）。
  > 设计稿里的 `restore --manifest x.yaml --plan` **没有实现**：`restore` 不接清单参数，清单只走 `import`。
- 支持“从清单反向重建 DB”（无 DB 也能装，装完扫描自动建库）—— 属后续计划，v1 未实现。

---

## 4. 数据模型增量（追加到 01-plan.md 的 schema）

```sql
-- 溯源：一个工具可以有多个来源（如既是 winget 装的，也有官网 URL）
CREATE TABLE install_sources(
  id            INTEGER PRIMARY KEY,
  tool_id       INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  channel       TEXT NOT NULL,   -- winget|scoop|choco|msstore|msi|url|zip|git|manual
  ref           TEXT,            -- winget id / 包名 / ProductCode / URL / repo
  version_pin   TEXT,            -- 期望装回的版本
  arch          TEXT,
  silent_args   TEXT,            -- 静默安装参数
  uninstall_ref TEXT,            -- 卸载串（供回滚）
  sha256        TEXT,            -- 安装包哈希
  size_bytes    INTEGER,
  tier          TEXT NOT NULL DEFAULT 'E',   -- A|B|C|D|E
  confidence    REAL NOT NULL DEFAULT 0,
  verified      INTEGER NOT NULL DEFAULT 0,  -- 人工确认过
  note          TEXT,
  updated_at    INTEGER NOT NULL
);
CREATE UNIQUE INDEX ux_src ON install_sources(tool_id, channel, ref);
CREATE INDEX ix_src_tier ON install_sources(tier, verified);

-- 离线安装包仓库（文件在 data/pkgs/，DB 只存元数据）
CREATE TABLE artifacts(
  id        INTEGER PRIMARY KEY,
  sha256    TEXT NOT NULL UNIQUE,
  tool_id   INTEGER REFERENCES tools(id) ON DELETE SET NULL,
  filename  TEXT NOT NULL,     -- data/pkgs/<sha256>.<ext>
  bytes     INTEGER,
  kind      TEXT,              -- installer|msi|zip|exe|other
  url       TEXT,
  fetched_at INTEGER,
  origin    TEXT               -- download|manual_import|usb
);

-- 还原清单 / 工作区（同一张表两用，kind 区分）
CREATE TABLE profiles(
  id INTEGER PRIMARY KEY,
  uid TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,          -- restore|workspace
  desc TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE profile_items(
  profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
  tool_id    INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
  sort       INTEGER DEFAULT 0,
  version_pin TEXT,
  optional   INTEGER DEFAULT 0,  -- 允许失败不阻塞整体
  PRIMARY KEY(profile_id, tool_id)
);

-- 还原运行与逐项状态（中断可续的核心）
CREATE TABLE restore_runs(
  id INTEGER PRIMARY KEY,
  profile_id INTEGER, mode TEXT,      -- full|subset|dry
  started INTEGER, finished INTEGER,
  host TEXT, os TEXT,
  total INTEGER, ok INTEGER, skipped INTEGER, failed INTEGER, manual INTEGER,
  status TEXT,                        -- running|done|aborted|failed
  note TEXT
);
CREATE TABLE restore_items(
  run_id     INTEGER NOT NULL REFERENCES restore_runs(id) ON DELETE CASCADE,
  tool_id    INTEGER NOT NULL,
  ord        INTEGER NOT NULL,
  action     TEXT NOT NULL,  -- install|download|extract|verify|skip|manual
  channel    TEXT, ref TEXT, resolved_version TEXT,
  status     TEXT NOT NULL,  -- pending|running|ok|failed|skipped|manual
  exit_code  INTEGER,
  log        TEXT,           -- 截断保留最后 8KB
  started    INTEGER, finished INTEGER,
  PRIMARY KEY(run_id, tool_id)
);
CREATE INDEX ix_ritems_status ON restore_items(run_id, status);

-- 遇到过的主机（多机合并/只还原"本机曾装过的"）
CREATE TABLE hosts(
  id INTEGER PRIMARY KEY, name TEXT, os TEXT,
  first_seen INTEGER, last_seen INTEGER
);
-- tools 追加列：
-- ALTER TABLE tools ADD COLUMN install_dir TEXT;
-- ALTER TABLE tools ADD COLUMN host_id INTEGER;
```

---

## 5. crates/install 设计

```text
crates/install/
  adapters/{winget,scoop,choco,msstore,msi,url,zip,git}.rs
  resolver.rs      来源识别 + 匹配器（含 confidence 打分）
  planner.rs       对比目标机现状 → Plan 项列表
  executor.rs      状态机执行（单线程串行，逐项事务落库）
  cache.rs         artifacts 包仓（下载/校验/导入/清理）
  manifest.rs      JSON 清单 读写（双向）—— 早期设计写的 YAML/JSON，落地只做 JSON
```

```rust
#[async_trait]
trait InstallerAdapter {
    fn channel(&self) -> Channel;
    fn probe(&self) -> Result<AdapterCaps>;        // 是否装了该包管理器/是否可用
    async fn resolve(&self, want: &Want) -> Result<Vec<SourceCandidate>>;
    async fn install(&self, item: &PlanItem, ctx: &ExecCtx) -> Result<Outcome>;
    async fn uninstall(&self, item: &PlanItem) -> Result<Outcome>;  // 回滚用
}
```

### 执行状态机
```text
pending ─► running ─► ok
                   ├─► failed ──(retry ≤ 2, 换 channel 降级)──► ok | failed
                   └─► manual（需要点击的安装器 / 缺来源）
```
- **串行执行**（不要并发装，winget/msi 会互相打架），每项一个 DB 事务，`restore_runs.status` 保持 `running`；进程崩溃后下次启动提示"检测到未完成的还原，从第 N 项续跑"。
- 每项执行前把**完整命令行写进日志并展示**，用户可拒绝该项。
- 提权：需要 UAC 时弹系统对话框，**逐项**提示，不合并、不静默。
- 失败降级链：`A(winget) → A(scoop) → B(url) → 人工`，可配置为 `manual-only` 保守模式。
- 装完不自动删除 `data/pkgs`（下次换机还要用）。

### CLI 契约（同时也兼容 GUI 内部调用）
```bash
# 与 cli/src/main.rs 的 clap 定义逐一对过（均为实际可用的开关）
toolkit restore                             # 只生成差异表，不动系统（预演）
toolkit restore --only 7z                  # 只处理名字/路径含该串的工具
toolkit restore --tier A --yes              # 真正执行（A 级 = 包管理器可复现；不加 --yes 仍是预演）
toolkit restore --manual-only               # 只出人工清单，不做自动安装
toolkit restore --include-present           # 把“路径已存在”的也列出来
toolkit restore --resume <run_id>           # 续跑某次未完成的还原
toolkit export [out.json]                   # 默认 data/manifest.json
toolkit import manifest.json                # 把来源补回库（不新建工具、不改确认状态）
```

> 设计稿里还写过 `--plan`／`--dry-run`／`--profile`／`--offline`／`--from-disk`／
> `--manifest`／`--with-pkgs`／`--bundle`，这些开关**都没有实现**，别照旧稿敲；
> 上表是与 `cli/src/main.rs` 的 clap 定义逐一对过的。

---

## 6. GUI 流程（工具型风格）

新机导入 DB → 自动跑一次 `resolve` → 进入**还原面板**：

```text
┌ 换机还原 ─────────────────────────────────────────────────┐
│ 目标机 · 检测到 142 项记录 · 已安装 31 · 缺失 98 · 版本不同 13 │
│ [全选 A 级(76)] [全选 A+B(95)] [仅勾选项] [手动模式]           │
├─────┬──────────┬────────┬────────┬────────────┬───────────┤
│ ✓   │ 名称      │ 记录版本│ 来源    │ 动作        │ 状态       │
│ ✓   │ 7-Zip    │ 24.08  │ winget │ 装 24.08    │ ● 待执行   │
│ ✓   │ Git      │ 2.45.0 │ winget │ 装 2.45.0   │ ● 待执行   │
│ ⚠   │ Node.js  │ 20.11  │ 推断   │ 装 20.11?   │ ● 待确认   │
│ ✗   │ 自研工具X │ 1.0    │ 无     │ 人工安装     │ ● 需手动   │
├─────┴──────────┴────────┴────────┴────────────┴───────────┤
│ 预计耗时 12~18 分钟 · 下载 1.8 GB · [预演] [开始还原]        │
└───────────────────────────────────────────────────────────┘
```
交互要点：`Space` 勾选、`Enter` 展开该项的命令与解释、`F` 只看失败、进度以"项"为单位（不是字节），完成后一键"重扫并校验版本"。

---

## 7. 安全与合规

1. **绝不静默安装**：即便 `--silent` 传给安装器，本软件层面也永远先给用户看清单和命令行。
2. **哈希校验**：Tier B/C 一律校验 sha256；无哈希的下载改走"下载后暂停、让用户确认再执行"。
3. **来源白名单**：默认只信 `winget/scoop/choco/msstore` + 官方域名直链；其他来源需显式放行。
4. **AI 不执行**：AI 只产出"候选来源建议 + confidence + 理由"，落进确认队列。
5. **回滚**：每项记录 `uninstall_ref`，提供"撤销本次还原"（尽力而为，不保证干净）。
6. **许可证**：缓存安装包仅限自用；UI 明示；将来的 `export --with-pkgs` 时提示不要分发（该开关尚未实现）。

---

## 8. 对里程碑与工期的影响

原 M2 之后插入 **M2.5 溯源与还原**（约 2 周），并把"来源采集"提前塞进 M1/M2（成本很低，扫描时顺手记录，但决定了后续上限）：

| 阶段 | 增量内容 | 增量工期 |
| --- | --- | --- |
| M1/M2（+0.5 周） | 扫描时顺手把 `Uninstall` 键、包管理器目录、URL 记录进 `install_sources` | +3~4 天 |
| **M2.5（新）** | `crates/install`：adapters(winget/scoop/choco) + resolver + planner + executor 状态机 + 差异面板 + CLI restore | 1.5~2 周 |
| M2.5b（可延后 v1.1） | 离线包仓 `artifacts` + bundle 导入导出 + 匹配器 ML/AI 增强 | +1 周 |
| M4（+0.5 周） | AI 参与来源匹配（只进确认队列） | +2~3 天 |

**建议裁剪**：v1.0 先交付 `A 级自动 + E 级人工清单 + dry-run 预演`（这是性价比最高的 70%），离线包仓和 AI 匹配放 v1.1。

---

## 9. 清单文件示例（`toolkit.manifest/v1`，JSON）

```json
{
  "schema": "toolkit.manifest/v1",
exported: 2026-06-18T10:22:00+08:00
host: { name: AIR-DESKTOP, os: Windows 11 23H2, arch: x64 }
tools:
  - uid: 01J9X3K2QW
    name: 7-Zip
    version: 24.08
    kind: exe
    install_dir: 'C:\Program Files\7-Zip'
    sources:
      - { channel: winget, ref: 7zip.7zip, version_pin: 24.08, tier: A, confidence: 0.99, verified: true }
      - { channel: url, ref: 'https://www.7-zip.org/a/7z2408-x64.exe',
          sha256: 6f1b4e...c02d, tier: B }
    artifact: { sha256: 6f1b4e...c02d, bytes: 1623552 }
    docs: ['C:\Program Files\7-Zip\7-zip.chm']
  - uid: 01J9X3M8RT
    name: 自研烧录工具
    version: 1.0.3
    tier: E
    note: '内网 git，需手动 clone 并 cmake 编译；旧机路径 D:\tools\flasher'
```

> 实现说明：v1 落地为 **JSON**（结构与本例一致，仅编码不同）。原因：不引入已停止维护的
> YAML 库，且 JSON 手改不会像 YAML 那样被缩进坑到。它依然可进 git、可 diff、可手改。
> 读取时按 `schema` 字段校验，不认识的 schema 直接拒绝。

用 `toolkit export` 生成、`toolkit import manifest.json` 把来源补回库
（只补来源，不新建工具、不改确认状态）。
