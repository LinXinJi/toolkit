# 实现笔记与实测基线

## M0 落地后的三个设计修正（比 paper 方案更准的部分）

### 1. 中文检索：FTS5 MATCH 表达式必须"分层 AND/OR"
方案里写的是"bigram 用 OR"，实现时发现纯 OR 精度不够：
查询 `解压工具0000` 会命中所有含「解压」的 100+ 条（因为 `0000` 在 OR 里被稀释）。

最终策略（`crates/core/src/text.rs::match_expr`）：
```text
拉丁/数字词 → AND     "0000"
汉字 bigram  → OR     ("解压" OR "压工" OR "工具")
两组之间    → AND     "0000" AND ("解压" OR "压工" OR "工具")
```
理由：拉丁词是"完整词"，AND 能立刻收窄；汉字 bigram 是"碎片"，多字查询里
用户敲的每个字组合不一定同时出现在目标串里（`解压好的工具` 只命中 `解压`），
所以只能 OR 保召回，精度交给 bm25 + 精确名加分。

### 2. FTS 用 contentless + contentless_delete
`content=''` 省一半空间，但不支持 `UPDATE`，删除需要提供原始列值。
`contentless_delete=1`（SQLite ≥ 3.43）让"先 DELETE 后 INSERT"成为幂等 upsert，
不用给 `tools` 表挂触发器 —— 批量扫描时触发器是性能杀手。

### 3. `WriteCmd::Fn` 必须在事务外执行
最初把自定义写闭包也放进批量事务，导致 `VACUUM INTO` 直接报
`cannot VACUUM from within a transaction`。现在 Fn 是**屏障命令**：
先提交前面的 pending，再在自动提交模式下单独跑。

配套：写失败不能静默。`WriterHandle` 收集错误，`Store::upsert_many` /
`Store::backup` 会取第一条上报；`backup` 还会清理 VACUUM 失败留下的 0 字节残文件。

## 实测基线（release，NTFS 本地盘，x86_64）

| 场景 | 结果 | 方案目标 |
| --- | --- | --- |
| 批量写入 5 万条 | 6.37 s（**7 852 条/秒**） | — |
| 批量写入 1 000 条 | 166 ms | — |
| 检索 `解压`（50k 库，命中 6250） | 21.9 ms | ≤ 30 ms @10k |
| 检索 `git`（50k 库，命中 3125） | 9.1 ms | 同上 |
| 检索 `kind:exe 串口`（50k 库） | 23.7 ms | 同上 |
| 库体积 5 万条 | 51.8 MB（≈1 KB/条） | 1 万条 < 50 MB ✅ |
| CLI 单文件（含 SQLite） | 3.2 MB（M0 时期）→ 现在 5.0 MB（5 057 024 B，功能变多了） | — |

结论：检索延迟与库体积已达标；M1 加"只读表 + 预生成摘要列"后可再降一档。

## M0 交付的东西

* `crates/platform`：便携模式判定（6 级判定链 + reason 留痕）、介质自适应
  （NTFS→WAL / FAT32·exFAT·可移动·网络→TRUNCATE）、卷序列号（盘符漂移 relink 前置）
* `crates/core`：`Tool`/`LaunchSpec` 等领域模型、中文 bigram 分词、检索 DSL
  （`tag:` `kind:` `cat:` `status:` `fav:`）、`use_score` 时效衰减
* `crates/store`：顺序迁移框架（2 个迁移，含 docs/02 的还原表）、单写者 actor
  （批量事务 + 错误上报）、读连接池（`query_only`）、FTS upsert、`VACUUM INTO` 热备
* `cli`：`doctor / stats / add / list / search / demo / backup / reset`

## M1 交付与实测（PE 解析 + 目录扫描 + 增量指纹）

### 实测数据（release / NTFS / i5 级桌面机）

| 场景 | 文件数 | 工具数 | 耗时 | 备注 |
| --- | --- | --- | --- | --- |
| `C:\Windows`（跳 WinSxS） | 62 864 | 1 701 | 4.0 s | 首跑 9.0 s |
| `C:\Program Files` | 42 812 | 718 | 1.8 s | 冷缓存首次 65 s（见下） |
| `C:\Program Files (x86)` | 37 539 | 999 | 3.4 s | |
| 三根合计（单进程） | 143 215 | 3 418 | **9.2 s** | 方案目标：5 万文件 ≤ 60 s ✅ |
| **增量重扫**（同三根） | 143 215 | 0 新探测 | **7.5 s** | 全部命中指纹，0 次 PE 读取 |
| `C:\Windows\System32` 首扫 | 4 637 | 638 | 614 ms | |
| 同目录增量 | 4 637 | 0 新探测 | 70 ms | |

元数据覆盖率（638 个 System32 工具实测）：版本 **96.6%**、厂商 96%、
描述 96%、头部指纹 100%。抽样正确性：

```text
cmd.exe      cli  10.0.26100.9818  x64/console  Windows Command Processor
notepad.exe  exe  10.0.26100.9818  x64/gui      Notepad
curl.exe     cli  8.22.0           x64/console  The curl executable   signed:true
```

> ⚠️ **测量陷阱（自己踩到了）**：同一命令首次跑出 140 s，第二遍 9.2 s，差 15 倍。
> 原因是冷缓存下 `C:\Program Files` 的 4 万条目元数据首次触碰（含 Defender 实时扫描）。
> 教训：扫描类指标必须报“冷/热”两个数，否则会误判成代码问题（当时差点去查
> `upsert_tool` 和 FTS）。定位手法：先跑 `--dry-run` 把“遍历”与“写库”分开——
> dry-run 3 s、全流程 65 s，立刻证明慢在那一段。

### 三个实现决策

1. **用 PE 的 subsystem 判 CLI/GUI，不用扩展名**
   `cmd.exe`、`curl.exe` 的 subsystem=console → `ToolKind::Cli`；`notepad.exe` = gui → `Exe`。
   这比按文件名/扩展名猜可靠得多，也直接服务 M2“要不要挂终端”。
2. **指纹 = size + mtime，预载成 HashMap**
   5 万文件逐条查库，光查询就赢掉扫描预算；一次 `SELECT` 把整个 root 载入内存。
   读失败（权限）**不写指纹**，下次仍会重试，避免把暂时读不到的文件永久标成死文件。
3. **产品名/签名状态进 `extra` JSON，不占正式列**
   `product_name`（如 cmd.exe → "Microsoft® Windows® Operating System"）和
   `signed`（证书表非空）都不进 schema，避免为了两个可选字段再迁移一次。

### 待补

* 图标提取（M1.5b 已落地：**BMP** 32×32，按 `uid` 命名 `data/icons/<uid>.bmp`，不是 PNG/head_hash）
  与 `--depth` 之外的白名单/黑名单（白名单仍未做）
* 失效清理：`list_by_status` / `repo::list_by_status` 已就位，阈值策略待 M2 一起定
* 61 个读/解析失败全部是无权限目录（WindowsApps 等），建议 UI 上汇总成“跳过 N 项”

## 下一步（M1.5）

1. Tauri 2 壳 + 工具型三栏 UI（左分类树 · 中虚拟滚动列表 · 右详情），深色优先
2. `Ctrl+K` 聚焦搜索；扫描进度用事件流分段推送（后端按 batch 发 event）
3. 图标提取（用 `SHGetFileInfo`，写 BMP 到 `data/icons/<uid>.bmp`）
4. 冷启 ≤ 500 ms 达标验证（1 万条库）


## M1.6 受控导入 + 配置管理（实测）

设计见 `docs/04-guided-add-and-configs.md`。落地后有三条**实测出来的教训**，
都不是设计阶段能想到的：

### 1. "扫描即入库"必须真的改掉，否则"可控"是假的
扫描器原来直接写 `tools`。现在写 `review_state='pending'` + `source='scan:<root>'`，
默认查询过滤 `confirmed`。改动最小的关键决策：**待确认与正式数据同表**，
只加一列而不是另起一张 staging 表 —— 这样审核队列直接复用 FTS/排序/过滤。

副产品：扫描**再次遇到已确认工具时不会打回 pending**（`UPDATE` 语句不碰 review_state）。
实测验证过：`wiz/` 里的 demo.exe 已确认，重扫后仍然 confirmed，待确认数为 0。

### 2. 向导第 2 步展示了 PE 事实，却没写进记录（真 bug）
第一次跑向导，第 7 步预览里 `架构 - / -`、版本 `-`，而第 2 步明明打印了 `x64 / console`。
原因：`probe` 结果只用于展示，忘了应用回 `Tool`。修法是加 `apply_probe()`，
**只填空字段、不覆盖用户已改的值**，并在改路径后重新应用一次。
> 教训：预览页要展示最终记录本身，而不是展示"来源素材"——否则这类断层看不出来。

### 3. 敏感判定只看文件名是漏的
`settings.json` 文件名不含任何敏感词，但内容里是 `"api_key": "sk-..."`，
第一次 `config show` 直接明文打出来了。补了两层：
* 登记时 `sniff_sensitive()` 嗅探前 4KB 内容，命中 `api_key/token/secret/password/...` 就落库标敏感
* 预览/`diff` 用 `effective_sensitive()` 现场复核，diff 两侧都掩码（避免终端里留明文）

### 配置管理实测行为
```text
config show 1     → api_key 那一行变成 ****（已掩码），非敏感行原样保留
config snapshot 1 → data/configs/<uid>/<config_id>/snap-<ts>-manual.bak
config diff 1     → --- 快照#2 / +++ 当前，行级 unified diff
config restore 1 2→ 先自动拍 pre_restore 快照(#3)，再还原；#3 可把这次还原退回去
```
约束验证：超过 8MB 拒拍快照、每个 config 只留 20 个快照（实测剪枝生效）、
目录型配置递归快照/还原、`config candidates` 只读不写库。

### 一个语义上的坑：`count()` ≠ 列表可见条数
`Store::count()` 是原始行数（含草稿），`stats().total` 只算 confirmed。
第一次写测试把两者混用，导致"库里有 2 条但列表为空"的误解。
现在 CLI 明确分成 `已确认 N / 待确认 M` 两个数显示。

## M2 自动发现 + 启动器（实测）

### 做的事
* `crates/platform/src/registry.rs`：自写 advapi32 FFI（Open/Enum/Query/Close/ExpandEnv 五个函数）
* `crates/discover/src/registry.rs`：卸载信息表 + App Paths 扫描，产物一律 `pending`
* 顺手落 **安装来源**（`install_sources`）：scoop/choco 目录特征 → `A`、msi ProductCode → `D`、
  官网 URL → `B`、仅卸载命令 → `E`
* `crates/launch`：`LaunchSpec` → 真实进程，含 `--capture` 输出捕获与启动历史
* CLI：`discover` / `launch` / `sources`

### 实测数字（真实机器）

| 场景 | 结果 |
| --- | --- |
| 卸载信息表条目 | 358 条 |
| 识别为工具 | 105 次发现 → **102 条唯一草稿**（3 条路径重复已合并） |
| 跳过 | 211（系统组件/补丁/ReleaseType） |
| 无可用路径 | 42（只有名字没有位置，如实丢弃） |
| 分档 | `E registry 51` / `B url 39` / `D msi 15` |
| 元数据覆盖 | 版本 91%、厂商 99%、描述 92% |
| 耗时 | 冷 4319 ms / 热 **267 ms** |
| `%PATH%` 扫描 | 2841 文件 → 1334 发现 → 1326 草稿 |
| 真实启动 | `launch curl --capture -- --version` → exit 0 / 1364 ms，`launches` 表落库，`use_score` 1.0 |

> 又一次冷/热差异（4319 → 267 ms，16 倍）。和 M1 的教训一致：注册表/文件系统首次触碰
> 都很贵，性能指标必须报两个数。

### 三个实现决策

1. **注册表自己写 FFI 而不引 `winreg`/`windows` crate**
   只需要 5 个函数，自己声明不受 Windows SDK 版本漂移影响；`unsafe` 全部收在一个文件里。
2. **`resolve_exe` 三级兜底**（这是识别率的关键）
   `DisplayIcon`（去掉 `,0` 后缀）→ `InstallLocation` 里的主程序（与目录同名优先，**排除 uninstall/MSI 助手**）
   → 卸载命令里抠路径。三级都拿不到就记"无可用路径"，**不硬凑**。
3. **发现次数 ≠ 入库条数，必须在输出里交代**
   105 次发现最终 102 条，因为同一路径在 HKLM/HKCU/WOW6432Node 出现多次。
   第一次输出只写"发现 105 项"，用户会怀疑少了的 3 条去哪了。
   改成用「待确认条数的增量」报新增，并显式写出"其中 3 项因路径重复已合并"。

### 修掉的 bug

`review --accept-all` 只处理 500 条就停了（`list_pending(500)` 的批次上限没循环）。
实测 1326 条草稿只确认了 500 条，剩下 826 条静默留着。改为循环取批直到为空。

### 还没做（M2b）
* 开始菜单 `.lnk` 解析（IShellLink COM）与 UWP/AppX
* 盘符漂移自动重定位（`roots.volume_id` + `tools.rel_path` 已入库，缺匹配逻辑）
* 提权启动（刻意保留"永不自动提权"）

## M2.5 换机还原（实测）

### 做的事
* `crates/install`：`resolver`（差异计划）→ `executor`（可续执行）→ 适配器（winget/scoop/choco）
  → `manifest`（人读清导入导出）
* 存储：`restore_runs` / `restore_items` 读写接口（建表早在 0002 就有了，这次才真正用上）
* CLI：`restore`（计划/执行/续跑）/ `export` / `import`

### 关键设计决策

1. **判据只有一个：记录的路径在这台机器上存在吗**
   不做"猜这台机器装没装"这种模糊判断。路径不存在 = 缺，再看有无可复现来源。
   这样行为完全可预测，也和你库里的事实一致。
2. **来源分级决定动作**
   A/B/C/D → 可自动安装；E（或无来源）→ 进人工清单。
   `--tier A` 是"最安全"用法：只用包管理器，装错了也能 `winget uninstall` 干净退回。
3. **命令用参数数组，不拼 shell 字符串**
   单测里专门断言生成的命令行不含 `&&` `|` `;`。避免注入，也避免引号地狱。
4. **可续是硬要求**
   装 50 个工具中途断网/关窗口是常态。整张计划先落成 `pending` 行，
   每跑一项更新一项；`--resume` 只捞 pending 重跑。单测覆盖"失败后停止 →
   第二项仍 pending → 续跑只跑那一条"。
5. **清单用 JSON 而不是 YAML**
   docs/02 原稿画的是 YAML。实现时决定用 JSON：不想为一层数据结构引入
   已停止维护的 YAML 库；JSON 手改不会被缩进坑到。结构保持 `toolkit.manifest/v1`，
   并在 `read()` 里校验 schema。文档已同步改口。
6. **`import` 只补来源，不新建工具**
   清单不能把库塞成你不认识的样子。匹配不上就逐条列出来（单测断言 unmatched 非空时不静默）。

### 实测（本机）
| 项 | 结果 |
| --- | --- |
| 包管理器探测 | 探测到 `winget` + `choco`（真实探测，非硬编码假定） |
| 计划生成 | 5 项 → 可自动 1 / 人工 4 / 跳过 0 |
| 命令预览 | `winget install --id 7zip.7zip -e --silent ... --version 24.08` |
| 清单导入 | 2 个工具：按名字匹配 1 个并补 1 条来源，未匹配 1 个明确报出 |
| 导出 | 5 个工具按等级分组（A 1 / E 4），含 host/db_uuid |
| 测试 | 19 个新增（适配器命令构造 / 计划分级 / 执行器状态机 / 续跑 / 清单往返） |

> 本轮**没有真的安装任何软件**：验证只做到“不加 `--yes` 的预演计划”（当时没有 `--plan`／`--dry-run` 这两个开关，现在也没有），
> 执行路径由注入 Fake 适配器的单测覆盖。`--yes` 请你自己在需要时用。

### 还没做（v1.1）
* 离线包仓（`artifacts` 表已就绪）：U 盘换机零网络还原
* `msstore` / `msi` 适配器：把 D 级也变成半自动
* 来源匹配器（名称+版本去 winget 索引里反查），提升"无来源工具"的可还原率

## M2b 开始菜单与 UWP 发现（实测）

### 实测数字（真实机器）

| 来源 | 输入 | 结果 |
|---|---|---|
| 开始菜单 `.lnk` | 259 个快捷方式 | 解析出目标 153 / 降级启动 77（跳过 29 个卸载项等）→ 230 工具 |
| `Get-StartApps` | 321 项 | UWP 66 / 桌面 53 / 打包 193（跳过 9）→ 312 工具 |
| 合并去重 | 542 次发现 | **467 条唯一草稿**（75 条路径重复已合并） |
| 类型分布（修过滤后） | — | exe 111 / shortcut 77 / cli 10 —— 无 url/plugin 污染 |
| 耗时 | — | `.lnk` 冷 4563ms / 热 221ms；App 列表 2442ms |

顺手捞到的价值：从路径里认出 **scoop 安装的 5 个工具**（7-Zip、Calibre 系列），
直接给了 A 级来源 —— 这些工具换机时能自动装回来。

### 四个实现决策

1. **自己解析 `.lnk` 二进制格式（MS-SHLLINK），不用 `IShellLink` COM**
   COM 要在调用线程初始化 apartment，后台/CLI 里很容易漏；解析器是纯函数，
   可以构造字节测（含"任意长度截断都不 panic"），零 `unsafe`。
   代价：解析率 153/259 ≈ 59%，剩下的没有 LinkInfo（只有 IDList）。
2. **解析不出目标不丢弃、也不编造** —— 降级为 `cmd /c start "" x.lnk`。
   77 条走这条路：能启动、能搜到，只是没有版本/架构。
3. **`Get-StartApps` 三类分开处理**（实测 321 项的形状）
   * `AppID` 含 `!` → UWP，66 项，`explorer shell:AppsFolder\<AUMID>`
   * `AppID` 是可执行文件路径 → 经典程序，53 项，按普通工具处理（能读 PE）
   * 其余（`com.aionui.app` 这种）→ 打包应用，193 项，同样用 `shell:AppsFolder\`
4. **UWP 在还原计划里显式"跳过"而不是"缺"**
   第一次接上就发现：259 个 `msix` 会让还原计划变成 259 条"需安装"。
   `shell:` 前缀和 `Msix` 类型现在直接标"UWP/商店应用，不参与还原" ——
   实测 467 项计划全部正确跳过。

### 修掉的数据质量问题
第一版把 `.lnk` 指向的 `.chm`/`.pdf` 也当工具收了，产生 14 条 `url`/`plugin`
污染记录。现在只接受可执行类目标（exe/com/bat/cmd/ps1），其余降级。
修完类型分布从"259 msix + 121 exe + 63 shortcut + 10 cli + 7 url + 7 plugin"
变成干净的"exe 111 / shortcut 77 / cli 10"。

### 还没做
* 盘符漂移重定位（M2c）
* `.lnk` 的 IDList 解析（能再提约 30% 解析率，但要实现 shell item 格式，收益低于成本）
* `.url` 文件（INI 格式，很简单，但价值有限）

## M1.5 GUI 第一版（实测）

### 做了什么
* `src-tauri`：Tauri 2 壳 + **7 个** IPC 命令（env_info / search / pending / tool_detail /
  review / launch_tool / discover）
  > **现状（M1.5b 之后）是 11 个**：env_info / search / pending / tool_detail /
  > icon_for / icons_available / review / launch_tool / start_discover / start_scan / cancel_scan。
  > 原来的 `discover` 已拆成 `start_discover`（带进度事件），目录扫描后来补了 `start_scan` 与 `cancel_scan`；
  > 注册表在 `src-tauri/src/main.rs` 的 `generate_handler!`。
* `ui`：React + TS + Vite，三栏深色界面，虚拟滚动（`@tanstack/react-virtual`），
  `Ctrl+K` 搜索、`↑↓` 选择、`Enter` 预览命令、`Ctrl+Enter` 执行
* 图标：脚本生成 64×64 32bpp ICO（不引外部工具链）
* 产物：JS 190 KB / CSS 3.3 KB（gzip 60 KB / 1.2 KB）
  > 现在（含图标与滚动条样式）：JS 193 531 B / CSS 5 296 B（gzip 62 269 B / 1 637 B）

### 三个决策
1. **IPC 层不写业务逻辑**
   每个命令全是“解析参数 → 调 store/discover/launch → 转 DTO”（当时 7 个，现在 11 个）。
   好处是界面行为与 CLI 不可能分叉（同一套 API），代价是复杂交互要在前端编排。
2. **执行前必须先看到命令行**
   `Enter` 只做 `launch_tool(dry_run=true)` 并把命令行贴到详情区；
   `Ctrl+Enter` 才真的跑。这是把 CLI 的"AI 永不直接执行"原则搬到了界面。
3. **待确认视图直接复用审核动作**
   列表里选一条 → 右侧「确认入库 / 拒绝」，走的是 `store.set_review`，
   与 `toolkit review` 完全同一路径（包括"拒绝是墓碑"的语义）。

### 踩到的坑
* `tauri-build` 强制要求 `icons/icon.ico`，缺了直接构建失败。
  没有图形工具链 → 用 Python 手写 ICO（ICONDIR + BITMAPINFOHEADER + BGRA + AND 掩码）。
* Tauri 2 的 `generate_context!` 在**编译期**读 `frontendDist`，
  所以 `ui/dist` 必须先存在。`dist/`、`node_modules/` 都在 .gitignore 里
  → 新克隆必须先 `npm install && npm run build` 才能 `cargo run -p toolkit-gui`（README 已写明）。

### 验证
* `npm run build`：tsc 通过（strict + noUnusedLocals），vite 构建成功
* `cargo build -p toolkit-gui`：0 警告
* 启动冒烟：进程存活 6 秒无 stderr → 窗口正常打开（尚无 UI 自动化，交互部分需人工验收）

### 还没做（M1.5b）
* ~~图标提取（`SHGetFileInfo` → `data/icons/`）与列表图标~~ —— **已落地**（GDI 取 32×32 BMP）
* ~~扫描进度：后端按 batch 发 event，前端显示进度条~~ —— **已落地**（`tk://progress` 事件流，见下文「开始扫描为什么像没反应」）
* 配置页（`toolkit config` 的图形版）、设置页（AI provider/预算）—— 仍待做（M1.5c）
* 冷启动 ≤ 500 ms 的正式测量（1 万条库）—— 仍待做

## 一个跨平台陷阱：WSL 装的 node_modules 在 Windows 侧不可用

**现象**：`cargo run -p toolkit-gui` 打开窗口显示「拒绝连接」；
`npm --prefix ui run build` 报 `'tsc' 不是内部或外部命令`。

**根因**（两层）：
1. Tauri 的 **debug 构建走 `devUrl: http://127.0.0.1:1420`**（早期写的是 `localhost`，会先解析到 `::1`），必须有 Vite 在跑；
   release 构建才用 `frontendDist`（`ui/dist`）。
2. `ui/node_modules` 是在 **WSL 里用 Linux npm** 装的，`.bin/` 下是 Unix 符号链接，
   没有 `tsc.cmd` / `vite.cmd` 这些 Windows 垫片 → Windows 侧 npm 找不到可执行文件，
   Vite 起不来 → 窗口就连不上。

**解决**：删掉 `ui/node_modules`，用 **Windows 的 npm** 重装。

**顺带踩到 npm 11 的新行为**：`npm install` 会拦下 esbuild 的 postinstall
（`allowScripts` 白名单）。实测本项目不受影响（esbuild 的平台二进制来自
optional dependency，构建正常 876ms），但换别的依赖时可能要在
`npm install-scripts approve` 里放行。

**预防**：GUI 相关的 npm 命令一律在 Windows 侧执行；`scripts/gui.ps1`
就是为了把"起 Vite → 等端口 → 跑 GUI → 收进程"这套动作固化下来，
并修正 README 里那条根本不存在的 `--features dev` 用法。

### 补充：两种"拒绝"其实是两码事（第二次踩）

现象一：窗口里「拒绝连接 / 无法访问此页面」 → **网络层**
现象二：终端里 `拒绝访问 (os error 5)` → **文件锁**

分别查出来的根因：

1. **Vite 只监听了 IPv6**
   `Get-NetTCPConnection -LocalPort 1420` 显示 `LocalAddress = ::1`。
   Node 17+ 里 `server.host` 默认 `'localhost'` 会优先解析成 `::1`；
   而 WebView2 连的是 `127.0.0.1` → 拒绝连接。
   修复：`vite.config.ts` 显式 `host: "127.0.0.1"`，`devUrl` 也写成
   `http://127.0.0.1:1420`（绕开名称解析）。
   > 顺带教训：用 PowerShell 的 `Invoke-WebRequest http://localhost:1420`
   > 探活会**骗过你**（它走 IPv6 成功），必须探 `127.0.0.1`。

2. **旧进程锁住 target 二进制**
   `cargo build -p toolkit-gui` 直接 `拒绝访问 (os error 5)`：上一次的
   `toolkit-gui.exe` 还活着，Windows 不允许覆盖正在运行的可执行文件。
   修复：构建前先杀掉残留进程；`scripts/gui.ps1` 现在会自动做这一步。

验证方法（不依赖"看窗口"）：启动 GUI 后用
`Get-NetTCPConnection -RemotePort 1420 -State Established` 看是否有来自
`toolkit-gui.exe` 的已建立连接——这能证明 WebView 真的把页面拉下来了。

### GUI 交互修正（用户反馈）

**问题**：点「待确认」后点类型「脚本」→ 列表空，但计数显示 47。

**根因**：前端把「视图」和「类型」做成了**互斥的单一状态**，
点类型就覆盖了 pending 上下文；而 `search` 默认只查 `confirmed`，
于是 `kind:script` 把待确认的脚本全过滤掉了。

**验证**（CLI 直接对照）：

| 查询 | 结果 |
|---|---|
| `review:pending` | 4 条 ✓ |
| `review:pending kind:script` | 4 条 ✓ |
| `kind:script`（旧界面实际发的） | 0 条 ✗ |

**修复**：拆成两个独立维度求交 —— `view`（全部/待确认/星标）+ `kindFilter`（类型），
查询串由 `buildQuery()` 拼装：
```ts
[text, view==="pending" ? "review:pending" : "", kindFilter ? `kind:${kindFilter}` : ""]
```
配套：
* 类型计数：**现在是后端 `count_by_kind` 的真值**（见下文「按类型计数」），
  以前是前端拿 `search(limit=500)` 的返回自己累加，会数少
* 类型项再点一次取消筛选，侧栏标题右侧提供「清除」
* 空状态区分场景：说明"当前视图里没有 X 类型"，而不是笼统的"没有匹配"

**滚动条**：WebView2 是 Chromium，用 `::-webkit-scrollbar` 收窄到 10px、
做成半透明在悬停时变亮，避免深色界面里默认滚动条又亮又粗。

> 又一次踩到 WSL/Windows 双 npm 的坑：`node_modules` 现在由 **Windows** npm 安装，
> 从 WSL 跑 `npm run build` 会因为 rollup 的 win32 原生模块加载失败而报 `MODULE_NOT_FOUND`。
> 结论：GUI 前端的所有 npm 命令**都走 Windows**（`cmd /c "npm --prefix ui run …"`）。

### 搜索质量修正（用户反馈"搜索是不是没做好"）

结论：功能是通的，但**只有词级匹配**，两个真实缺口：

| 查询 | 修复前 | 修复后 |
| --- | --- | --- |
| `note`（想找 notepad） | 0 条 | 2 条（notepad 第一） |
| `lookup`（想找 nslookup） | 0 条 | 1 条 |
| `cmd` | cmd 第一 | cmd 仍第一（排序没退化） |
| `powershell` / `7z` | 0 | 仍 0（System32 里本来就没有这两个，属数据问题不是搜索问题） |

**修法（两轮检索）**：
1. 拉丁词加前缀通配 `"note"*` —— 解决"只打一半"
2. FTS 之后若名额没满，再用 LIKE 补一轮 —— 解决"词在中间"（`lookup`→`nslookup`）
3. 汉字不加 `*`：bigram 已是碎片，加前缀只会放大噪音

> **已知副作用（测试看到的）**：LIKE 那一轮匹配的是 `lower(name)` 和 `lower(path)`，
> 所以“改名后旧词不再命中”这个前提对**路径里的旧名**不成立（`crates/store/tests/m0.rs`
> 的 `fts_is_updated_on_rename` 因此报红）。
> 实测是**必现不是偶发**（单跑 3 次 3 红，`fake_tool` 的 path 就带着旧名 `C:\Fake\tools\alpha工具\alpha工具.exe`）；
> 617a6ff 的 commit message 里“连跑 5 次全通过、属误报”的说法不对。
> 二选一：改成“旧名保留可检索”（改断言），或 LIKE 只查 `name`（放弃按路径搜）。等定了再同步本节。

**实测性能**（release）：
* 638 条库：8~12ms
* 5 万条库：命中 35~49ms；完全搜不到（触发 LIKE 全表）63ms
  → 可接受，但这是后续如果要再快就得上的地方（trigram 索引或 FTS5 的 `trigram` tokenizer）

**顺带修掉的 UX 陷阱**：草稿不参与搜索，但界面此前没有任何提示——
搜不到东西时不知道是"真没有"还是"有但没审核"。
现在空结果区会显示「还有 N 条草稿未确认」并给一个"去待确认里看看"的按钮。

**教训**：`search()` 原来把"过滤条件拼装"和"排序"写在一个函数里，
第二次要加查询路径时只能复制粘贴。这次拆成 `search()`（调度两轮）+ `run_query()`（一次具体查询），
顺手把"排除已出现 id"做成参数。

### 「开始扫描」为什么像没反应（用户反馈）

查下来是三个叠加因素，都不是"扫描坏了"：

1. **扫描产物是草稿，而列表默认只看已确认**
   扫完 200 条，列表纹丝不动 —— 这是"完全可控"设计的副作用（docs/04 铁律 A）。
   修法不是改设计，而是**扫完自动切到「待确认」视图**（后端在 `done` 事件里带上 `added`，
   前端 `added > 0` 就切视图），让"做了事"立刻可见。

2. **重扫同一目录天然 0 新增**
   指纹缓存命中会全部跳过，旧版只打印"工具 0"，看着像失败。
   现在按情况给出不同措辞：「都已在库中（跳缓存 4217），没有新增」/「没有可识别的工具」。

3. **潜在的死锁式卡住**
   如果扫描线程 panic，`done` 事件就不会发出来，前端永远停在 `running`，
   两个按钮一起变灰 —— 这才是真正的"用不了"。
   修法：线程体用 `catch_unwind` 包住，**无论如何都发 `done`**；
   前端再加 120 秒超时兜底解锁。

顺带把路径输入做宽容（抽成 `clean_scan_path()` 并单测 4 个用例）：
去引号、去尾分隔符、保留盘符根 `C:\`、展开 `%USERPROFILE%` 这类变量、
未知变量原样保留。

### 「一直显示进行中」的根因（用户反馈）

扫描器原来只在**凑满 500 个候选**时才回调一次进度。对于"文件极多但可执行文件很少"的
目录（`C:\`、数据盘、含大量 node_modules 的工程），可能几分钟都不触发一次回调 ——
界面就只有一行静止的「进行中…」，看起来完全卡死。

**修法三层**：

1. **遍历阶段按时间上报**（发现侧）
   `scan_path` 的 walk 循环里每 250ms 调一次 `on_progress` 并检查取消令牌，
   不再依赖"凑够一批"。
2. **界面加进度条**
   * 目录扫描：总文件数未知 → 不定长滚动条 + 实时计数 + 已用秒数
   * 发现：阶段数已知 → 按已完成阶段算百分比
3. **加取消能力**
   `ScanOptions.cancel: Option<Arc<AtomicBool>>`，walk 每 250ms 检查一次；
   IPC 新增 `cancel_scan`；界面在扫描时显示「取消扫描」按钮。
   取消不会回滚已写入的草稿（那本来就是要审核的东西），只是尽快停止遍历。

**顺带修的一个借用冲突**：`flush` 原来是捕获 `on_progress` 的闭包，
循环里再调用 `on_progress` 就会 `cannot borrow as mutable more than once`。
改成"内部函数 + 把回调作为参数传入"，语义更清楚也不会再冲突。

**测试补充**：`clean_scan_path()` 4 个用例（引号、尾部反斜杠、盘符根、`%VAR%`）。

### 「后台任务超过 120 秒没有任何进展」——缺 capabilities 权限

这条提示是 120 秒兜底超时打出来的。查下来根因不在扫描，而在**事件通道根本没通**：

```text
src-tauri/gen/schemas/capabilities.json  →  {}
```

Tauri 2 里前端调用 `event.listen()` 属于 **core API，需要 ACL 授权**；
项目从头到尾没建 `src-tauri/capabilities/` 目录，等于一个权限都没授予。
`listen()` 返回的 promise 被拒，而代码里没接 `.catch` —— 于是**静默失败**：
后端照常 `emit`，前端一个事件都没收到，界面自然永远停在"进行中"。

对比为什么 `invoke` 却能work：自定义命令（`generate_handler!` 注册的）
默认放行，只有 core/plugin API 受 ACL 管。所以"搜索能用、进度不动"这个组合是自洽的。

**修法**：
1. 新建 `src-tauri/capabilities/default.json`，授予 `core:default`
   （其中包含 `core:event:default` → allow-listen/unlisten/emit/emit-to）
2. 前端把 `listen()` 的失败**显式暴露**：拒了就弹提示并写明"检查 capabilities"，
   状态栏再加一个「事件通道 ✓/✗」指示器

**教训**：Tauri 2 的权限拒绝是"静默"的，`.catch` 是必须的工程习惯，
否则表现就是"功能看起来挂了但没有任何报错"。

### 「扫描完成了，进度条还在闪」

capabilities 修好、事件通了之后紧接着的第三个反馈：活干完了，条还在无限滚动。

**根因**：进度条用 `expectedStages === 0` 判断"不定长"。而**目录扫描本来就没有阶段数**
（`expectedStages` 恒为 0），完成后这个值也不清零 —— 于是"已完成"的条仍套着
indeterminate 的无限循环动画。

**修法**：把"长什么样"从**单一条件**改成**显式三态**，且把"运行中"和"已完成"分开判：

| 状态 | 判定 | 视觉 |
| --- | --- | --- |
| 运行中 · 目录扫描 | `running && runningKind === "scan"` | 不定长滚动条（总文件数事先不知道） |
| 运行中 · 自动发现 | `running && expectedStages > 0` | 按已完成阶段算百分比 |
| 已完成 | `!running` | 静态满条（绿色），`animation: none` |

顺带加了**「收起」按钮**（只在完成后出现）：进度面板不必常驻，收起即清空阶段列表
（`setStages([])`，不影响已写入的库）。「取消扫描」只在扫描运行中出现，两者不共存。

**教训**：用"某个数值等于 0"来表达状态，总会在"这个数值本来就是 0"的场景里翻车；
状态该有名字就给它一个名字（`running` + `runningKind`），而不是从别的字段反推。

## M2.6 离线包仓（实测）

### 做的事
* `crates/install/src/artifact.rs`：按 sha256 落盘、下载（系统 `curl`）、校验、清理
* `FileInstaller` 适配器（channel = `artifact`）：`.msi` → `msiexec /i /qb`；`.exe` → 交互式
* `PlanFilter.prefer_local` + `PlanItem.local_file`：`restore --offline`
* CLI：`pkg list|import|fetch|verify|prune`

### 三个设计取舍
1. **文件名就是 sha256**：天然去重，不怕同名覆盖；`artifacts.sha256` 上有 UNIQUE 约束
2. **下载用系统 `curl.exe`**（Win10 1803+ 内置），不引 reqwest/openssl 那一坨依赖
3. **校验永远重算哈希**，不信 DB 里的字节数——防半截文件、防被替换
4. `.exe` 安装器**不猜静默参数**：各家 `/S`、`/silent`、`/VERYSILENT` 都不一样，
   猜错了可能装错组件甚至删东西。所以交互式跑，让用户点下一步

### 实测（真实命令）
| 步骤 | 结果 |
|---|---|
| `pkg import setup.msi --tool 1` | 落盘 `pkgs/<sha256>.msi`（16 B），DB 记录 id=1 |
| 同文件再 import | 不产生第二条（UNIQUE + 去重） |
| `pkg verify` | 1 个包 0 问题 |
| 篡改文件后 `pkg verify` | 报"1 个有问题"，**退出码 1** |
| `pkg prune --dry-run` / `pkg prune` | 报将删除 1 个 / 真删 1 个 |
| `restore --offline`（有包） | `安装 E artifact app — 离线包已缓存（16 字节）` |
| `restore --offline`（无包） | `人工 E - app — 离线模式：没有缓存的安装包` |

### 边界
* 缓存包**只给自己跨机重装**，不要随产品分发（许可风险），文档与 `--with-pkgs` 导出均有提示
* 压缩包（`.zip`）不自动装：解压到哪、算不算便携工具属于策略问题，留人工
* 离线还原目前一次只跑一个安装器（`.exe` 是交互式的，无法并发）

## M3 文档索引（第一版，实测）

### 做的事
* `crates/discover/src/docs.rs`：文档发现（README/md/txt/chm/pdf/docs 子目录）+ 正文抽取
  （md/txt 直读、html 去标签、**pdf/chm 按扩展名拒绝**）+ `--help` 抓取（3 秒超时）
* `store`：`docs` / `docs_fts` 读写（汉字 bigram，与工具检索同一套分词）
* 正文落盘 `data/docs/<id>.txt`，DB 只存元数据 + FTS 索引
* CLI：`doc discover|list|search|show|open|remove`

### 两个真实发现
1. **"假 PDF" 会被当文本抽取**
   测试用 `%PDF-1.4 fake` 这种纯 ASCII 内容，`extract_text` 原本会照单全收，
   把二进制垃圾索引进 FTS。改成**按扩展名黑名单**（pdf/chm/zip/exe/dll/png…）拒绝，
   比"看有没有 NUL 字节"可靠得多。
2. **一次误判**：`doc search 压缩` 只显示 1 篇，我以为 FTS 漏了；
   直接查库发现 `MATCH "压缩"` 返回 2 行——是我 `| head -4` 把第二条截掉了。
   **教训：验证输出别用会截断的管道**，否则会去修不存在的问题。

### 实测（真实目录）
| 步骤 | 结果 |
|---|---|
| `doc discover --tool app`（预览） | 识别 3 篇：readme / manual(docs/guide.md) / pdf |
| `--yes` 写入 | 索引 3 篇，其中 **2 篇有正文**（PDF 只登记） |
| `doc search 解压` | 命中 README.md，带上下文片段 |
| `doc search 压缩` | 命中 2 篇（README 的"解压缩" + guide 的"压缩"） |
| `doc show 1` | 元数据 + 前 40 行正文 |
| 重复 discover | 不产生重复条目（`tool_id + uri` 唯一） |

### 还没做（M3b）
* GUI 里的文档预览面板（现在只能 `doc open` 交给系统程序）
* 工具的"文档"页签、以及在详情里直接看 README
* AI 摘要（属于 M4：DeepSeek 无 embedding 接口，计划用 FTS 粗排 + LLM 摘要）

## M4 AI 辅助（第一版，无真实调用）

### 做的事
* `crates/ai`：OpenAI 兼容客户端（**系统 curl**）、`ai_cache`、每日 token 预算、`ai_usage`、脱敏、DSL 净化
* 三能力：`ai describe` / `ai search`（NL→DSL）/ `ai ask`（文档问答 + 引用）
* 默认 DeepSeek：`base_url=https://api.deepseek.com`、`model=deepseek-chat`

### 五个设计决策
1. **HTTP 用 curl**（与包仓下载一致）；API Key 走 curl `--config` 临时文件，**不进命令行参数**
2. **NL 检索只产出 DSL**，经白名单净化后交给本地 SQL —— AI 碰不到数据库
3. **文档问答不用向量**：DeepSeek 无 embedding → FTS5 BM25 粗排 + LLM 回答
4. **system 提示恒定**，可变内容全放 user，命中 prefix cache 降价
5. **降级优先于失败**：AI 不可用时 `ai search` 退化关键词，而不是整条命令崩掉

### 两个被测试抓到的真 bug
1. **脱敏只处理当前用户**：文档里提到别人的账户名（`C:\Users\alice\...`）会原样外发。
   改成扫描任意 `\Users\<名字>` 并替换为 `%USER%`。
2. **全角冒号把 DSL 整个吃掉**：模型回 `好的：kind:cli 解压`，按半角切分后整串被丢，
   DSL 变空。改成归一化全角标点 + **在 token 内扫描**已知前缀；顺带丢弃 `-rf` 这类参数。

### 实测（没有真实 Key）
| 场景 | 结果 |
|---|---|
| `ai status`（无 Key） | `已配置 否` + 配置指引 |
| `ai search --no-ai` | 走本地关键词，打印 `查询 DSL：…` |
| 假 Key + 不可达地址 → `ai search` | `curl (7) Could not connect` → **自动退化关键词** |
| 假 Key + 不可达地址 → `ai ask` | 报 HTTP 失败，不崩 |
| `ai config --clear-key` | 清空并回到未配置 |

> ⚠️ **没做过真实 API 调用**（手上没有 Key）。待验证三点：鉴权头、DeepSeek 响应结构解析、
> 真实计费与 prefix cache 命中率。验收清单 2.12 里给了逐步验证命令。

### 还没做（M4b）
* GUI 的 AI 面板（批量描述审批队列、问答侧栏）
* 命令建议（草稿 + 危险命令红标 + 二次确认）
* 重复工具归并建议（按 `head_hash` 分组 + LLM 判断）

## M3b/M4b GUI 文档预览 + AI 面板

### 做的事
* 后端 8 个新 IPC：`tool_docs` / `doc_text` / `doc_open` / `doc_index_tool` /
  `ai_state` / `ai_describe` / `ai_apply_description` / `ai_ask`
* 前端拆出两个组件：`DocTab.tsx`（文档列表 + 正文预览）、`AiTab.tsx`（描述建议 + 问答）
* 详情区改为三页签：详情 / 文档 / AI；AI 引用可点击跳转到对应文档

### 三个设计决定
1. **正文预览限 400 行**：几十 MB 的手册塞进 WebView 会直接卡死；
   超限时提示"看全文请用系统程序打开"
2. **AI 描述必须点「采用」才写库** —— 页签里显示 `desc_src`，写错了能看出来源
3. **AI 未配置时给命令而不是空白**：直接显示 `toolkit ai config --key <KEY>`，
   避免"按钮点了没反应"

### 与 CLI 的关系
GUI 全部复用同一套 store/ai API，没有第二份业务逻辑：
* `ai_describe` 与 `toolkit ai describe` 同一实现（`tasks::describe`）
* `ai_ask` 与 `toolkit ai ask` 同一实现（FTS 粗排 + LLM）
* 区别只在"确认方式"：CLI 用 `--yes`，GUI 用「采用」按钮

### 验证
* `npm run build` 通过（tsc strict + noUnusedLocals）：JS 202 KB / CSS 8.3 KB
* `cargo build --release -p toolkit-gui` 0 警告；启动冒烟无 stderr
* 133 个 Rust 测试全绿，clippy 0 警告
* UI 交互仍需人工验收（清单 2.13），因为目前没有 UI 自动化

## M5 打磨（实测）

### 做的事
1. **`toolkit bench`**：写入吞吐 / 检索 p50·p95·max / 建库与重开耗时 / 库体积；
   在系统临时目录跑、自动清理；`--enforce` 未达阈值返回非 0，可进 CI
2. **`toolkit doctor --bundle`**：脱敏诊断包（JSON），含环境/介质/journal/库标识/
   完整性检查（`quick_check`）/计数/设置（密钥类显示 `***`）
3. **`scripts/build-release.ps1`**：前端 + release 编译 → 便携 zip + `SHA256SUMS.txt`
4. 冷启动测量：把"打开库"这一段单独量出来（见下表）

### 实测基线（release，5 万条库）
| 指标 | 结果 | 阈值 | 判定 |
|---|---|---|---|
| 写入吞吐 | **10 795 条/秒**（4632 ms / 5 万条） | ≥3000 | ✔ |
| 检索 p50 | 10.6 ms | — | — |
| 检索 p95 | **27.2 ms** | ≤60 | ✔ |
| 检索 max | 30.6 ms | — | — |
| 首次打开（建库+迁移） | 25.7 ms | — | — |
| **重开库（冷启动的库部分）** | **11.1 ms** | ≤500 | ✔ |
| 库体积 | 39.1 MB / 5 万条 | — | — |

> 之前方案里写的"冷启动 ≤500 ms"指的是**整个界面**（WebView 初始化 + 首批数据）。
> 现在能确定的是库这一侧只占 11 ms —— 剩余预算充裕。GUI 整体冷启动仍需人工计时。

### 发布包实测
| 项 | 结果 |
|---|---|
| 产物 | `dist/toolkit-0.1.0-win64-portable.zip`（5 358 453 B ≈ **5.1 MB**） |
| 内容 | `toolkit.exe` 5.0 MB / `toolkit-gui.exe` 7.0 MB / `docs`×6 / `README.md` / `toolbox.portable` |
| 校验和 | 写入 `dist/SHA256SUMS.txt`（本轮 `97f0d36e…3cf21f`） |
| 解压验证 | 用 `Expand-Archive` 解压到 `D:\Toolkit` → `doctor` 报 `模式 portable（存在标记文件 toolbox.portable）`、`数据目录 D:\Toolkit\data`、`已确认 0 / 待确认 0` |
| 前端内嵌 | GUI 的 `ui/dist` 在编译期嵌入；`touch ui/dist/index.html` 后再 `cargo build --release` 能强制重嵌（否则 cargo 认为没变、不重链） |
| 覆盖更新 | 实测：GUI 开着时 `Expand-Archive -Force` 报 `对路径 D:\Toolkit\toolkit-gui.exe 的访问被拒绝`；关掉后覆盖成功，`db_uuid` 仍是 `b56458ba…`、`data/` 原样 —— 所以 zip 里真的不含 `data/`（空目录也不会进 zip） |

### 诊断包脱敏验证
用真 key `sk-SUPER-SECRET-12345` 灌进设置后生成诊断包，检查原始文本：
* 密钥字符串：**未出现**（`settings` 里是 `***`）
* 用户名：**未出现**（路径换成 `%USERPROFILE%`）
* `integrity: ok`、schema/介质/journal/计数齐全

### 还没做
* 安装版（NSIS/WiX）—— 需要 Tauri bundler 与签名证书，发布到公网时再补
* 代码签名 —— 未签名 exe 会被 SmartScreen 提示
* GUI 冷启动的整体计时（需要人工点一次或用 WebView2 的 devtools 计时）

---

## 手动导入（GUI）与扫描噪音治理

### 为什么现在做
扫描器的取舍一直是"宁可多扫、让人审"。真实反馈是反过来的：`%PATH%` 里有 conda，
一扇就多出几百条 `activate.bat`、`site-packages` 里的包脚本、`unins000.exe`，
审阅成本远超收益——**降噪比多扫重要**。同时"我自己写的脚本"永远不会被目录扫描看见
（`is_tool_file` 只认 exe/com/bat/cmd/ps1，且自己写的脚本常放在 PATH 之外）。

### 三处改动
| 位置 | 内容 |
|---|---|
| `crates/discover/src/ignore.rs`（新） | `IgnoreRules{dirs,names,paths}` + 通配符匹配 + `load/save`（`settings.scan.ignore`） |
| `crates/discover/src/lib.rs` | `ScanOptions.skip_dirs` → `ScanOptions.ignore`；`ScanStats` 增 `noise`；遍历与文件两层拦截 |
| `crates/manual`（新 crate） | `Draft/Preview/shell_for/build_tool/import`：手动导入的业务逻辑（壳里只剩 IPC 翻译） |
| `crates/platform/src/paths.rs`（新） | `expand_env` / `clean_input_path`：原先在 `src-tauri/main.rs` 里的一份，CLI 也需要 |
| GUI | 顶栏「手动导入」抽屉：新建工具 / 扫描忽略规则两页签；拖拽走 `getCurrentWebview().onDragDropEvent` |

### 几个踩点
* **`upsert_tool` 的 UPDATE 分支不写 `review_state`/`source`**。手动导入撞上已存在的
  墓碑或扫描草稿时，不补一次 `set_review(Confirmed)` 就会"导入了却搜不到"。
  这条是 `crates/manual` 里 `import_resurrects_rejected_tombstone` 测试钉住的。
* **HTML5 drop 不可用**：Tauri 的 webview 会拦掉 `ondrop`，必须用原生的
  `onDragDropEvent`（payload `{type:'drop', paths}`）。它失败时只是拖拽不可用，粘贴路径仍在。
* **`.py/.vbs/.js` 不能直接 `CreateProcess`**：默认给 `cmd /c` 走文件关联，
  想固定解释器就 `shell=none` 并在参数最前面写解释器。预览里的命令行与
  `toolkit_launch::command_of` 是同一套拼装规则，不是"示意图"。
* **规则是数据不是代码**：默认值只是表单初始值，用户能删空、能恢复；
  空行/空白行在 `normalized()` 里被丢弃，否则空模式会退化成"匹配一切"。

### 验证
```powershell
cargo test -p toolkit-discover -p toolkit-manual -p toolkit-platform
cargo clippy --workspace --all-targets   # 无告警
cd ui; npm run build                     # tsc -b + vite 通过
```
新增测试：`ignore::*`（通配/默认规则/路径前缀/空行）、`tests::ignore_rules_keep_noise_out_of_queue`
（复现 conda 目录：`activate.bat`/`deactivate.bat`/`unins000.exe` 计数、清空规则后噪音回归）、
`manual::*`（预览不写库、导入即 confirmed、同路径幂等、墓碑扶正、脚本 shell、目录拒绝、缺失路径）。

> 已知遗留（与本次无关）：`crates/store/tests/m0.rs::fts_is_updated_on_rename` 在 master 上就红，
> 原因写在本文档"搜索质量修正"一节——LIKE 补查会命中 `path` 里的旧名，等拍板改断言或收窄 LIKE。

---

## GUI 视觉系统（深色）

界面是键盘优先的索引器，不是展示页，所以视觉目标只有三条：**一眼分清层级、选中态明确、长时间看不累**。

| 手段 | 做法 |
| --- | --- |
| 表面分层 | 4 档：`--bg`(0a0d12) → `--bg-panel`(0f141b) → `--bg-2`(18202a, hover) → `--bg-3`(1f2937, active) |
| 细线 | `--line`(212b37) / `--line-soft`(18202a)，只用 1px，不做重边框 |
| 强调色 | `--accent`(6ea8fe) 用在：主按钮、进度条、焦点环、分组标题刻度。**侧栏选中态改用行自己的颜色**（语义色/类型色），因为"当前在看哪个视图"和"当前筛哪个类型"本身就有颜色含义 |
| 类型区分 | 行内 `.kind` 胶囊按 kind 染色（cli 蓝 / script 绿 / shortcut 琥珀 / msix 紫 / url 青），文字与底色同色系 |
| 两个维度 | 左栏「视图 × 类型」是求交关系，所以**两组的颜色来源不同**：视图用**语义色**（绿=已收录 / 琥珀=待确认 / 红=已丢弃 / 金=星标），类型用**类型色**（cli 蓝 / 脚本绿 / 快捷方式琥珀 / UWP 紫 / 链接青）。形状也不同：视图 13.5px + 字形图标 + 选中左缘；类型 12.5px + 圆点 + 选中同色描边 |
| 颜色变量 | 每行只认三个变量 `--c`(饱和色) / `--c-text`(文字色，比 `--c` 亮一档) / `--c-bg`(选中淡底)，骨架 CSS 一份，两组只覆盖变量值——加新类型/新视图只需加 3 行 |
| 类型色两级 | 列表行的类型胶囊用低饱和色（贴底），左栏筛选项用同色系提亮一档（小字要更高对比）。实测：标签/面板 8.9~13.6:1，选中态 7.5~10.5:1，选中计数（深字压类型色）7.2~13.1:1 |
| 计数 | 一律用等宽小胶囊（`min-width:22px`），数字跳动时行宽不抖 |
| 状态栏 | 左「消息 + 状态圆点」，右「环境元信息」，中间 1px 竖线分栏；数据目录只显示末两段（完整路径进 `title`），否则 Portable 路径一长就把整条挤爆 |
| 文字四级 | `--fg`(eef3f9) / `--fg-dim`(b8c4d3) / `--fg-faint`(97a5b5) / `--fg-muted`(7b8899，只给占位符与分隔点)：**标签一律用 dim，不用 faint**——第一版把标签放在 faint 上，用户反馈"字灰灰的不明显" |
| 分组标题 | 「视图」「按类型」这类中文小标题：**12px / 700 / 0.04em 字距 / fg-dim**，前面加 3px 强调色刻度。不要用 `uppercase` + 0.14em 字距（那是拉丁小标题的写法，中文会被拆散），也不要用 faint 色（11.5px 中文在深色底上真的看不清） |
| 字号五档 | 10(键帽/角标) < 11.5(标签/提示/状态栏) < 12.5(版本/按钮/命令) < 13.5(正文) < 14(列表名) < 15(小节标题) < 21(详情标题)。层级靠"≥1.5px 递进 + 字重 500/600/700"双保险 |
| 焦点 | `:focus-visible` 统一 2px 环；鼠标点击不闪 |
| 动效 | 120ms 过渡 + `prefers-reduced-motion` 全部关掉 |

对比度实测（`node` 现算 WCAG 比值，背景 `#0f141b`）：正文 **16.6**、次要(dim) **10.5**、
弱(faint) **7.4**、装饰(muted) **5.1**、accent 7.7、命令行面板 10.8、主按钮文字 5.3。

> 第一版只有三级且都偏灰（次要 7.0 / 最弱 5.5），实测虽然过 AA，但**看起来就是一片灰**。
> 结论：对比度达标只是及格线，层级还得靠"比背景亮多少"和"相邻级差 ≥ 3:1"来拉。

**两个容易踩的耦合**：

1. 列表行高由 `.row { height }` 决定，**同时**必须改 `useVirtualizer({ estimateSize })`——两边不一致就会出现行重叠/空隙。
2. `.tabs` 改成分段控件（pill）后，`ImportPanel` 的 `.import-head` 里要显式 `flex: none`，否则会被拉满整行。

> 想预览调整效果：`scripts\gui.ps1`（Vite 热更新），改 `ui/src/styles.css` 即时生效。

---

## 按类型计数：为什么显示 1、点进去 142

用户实测反馈：左栏「按类型 → 脚本」显示 **1**，点进去 142 条。

**成因**：前端把 `search(q, 500)` 的返回按 `kind` 累加当计数。而列表按
`use_score DESC` 排序，脚本类得分普遍低：

```text
库内真实分布（1823 条示例库）       前 500 条里的分布
cli      770                     exe      238
exe      575                     msix     124
msix     259                     cli       78
script   142                     shortcut  59
shortcut  77                     script     1   ← 就这么来的
```

**修法**：计数必须由数据库算，且要和列表用**同一套过滤**。

* `repo::push_filters()` 从 `run_query` 里抽出来，`search` 与 `count_by_kind` 共用
  （否则两边的 `review:`/`tag:`/`fav:` 语义会慢慢漂移）
* `repo::count_by_kind(q)`：`SELECT kind, count(*) ... GROUP BY kind`，`kind:` 过滤要
  **跳过**（按 kind 分组时不能先用 kind 筛）
* 文本条件与 `search` 的两轮语义对齐：`FTS 命中 OR LIKE 命中`（`t.id IN (SELECT rowid
  FROM tools_fts WHERE tools_fts MATCH ?) OR lower(name) LIKE ? ...`）
* 新增 Tauri 命令 `kind_counts(q)`；前端只在「视图 + 搜索词」变化时刷新计数，
  不跟 `kindFilter` 走（否则选中一类后其它类会消失）
* 列表上限 500 → 2000（虚拟滚动无压力），免得"计数 770、列表 500"又是另一种不一致

**回归测试**：`crates/store/tests/m0.rs::count_by_kind_is_not_limited_by_page_size`
—— 300 个高分 exe + 40 个零分 script，断言前 100 条里 0 个 script、而计数仍是 40，
并验证文本查询与 `review:` 过滤下计数同样准确。

---

## AI 描述为什么"写不完整"

用户反馈："AI 描述实在是太差了，都无法生成完整描述"。查下来是**两个问题叠在一起**：

1. **提示词太小气**：system 里写的是"一句 12~30 字的说明"——模型完全照做，产出本来就短
2. **解析处硬截断**：`parse_describe` 里 `desc.chars().take(60)` 会把长输出**砍在句子中间，还不加省略号**。
   于是即使模型写满了，用户看到的也是半截话（这条是真正的"不完整"来源）

修法：

* 提示词改**两段式**：`summary`（一句话 40~80 字，必须是完整句子、不许以省略号结尾）+
  `detail`（2~4 句 120~240 字：功能点 / 常见用法 / 与同类差异 / 注意点）。
  并明确"信息不足也要把已知部分写完整"
* 解析器：兼容两代字段名（`summary`/`desc`、`detail`/`desc_long`），上限放到 160 / 600 字，
  **超限才截断并且加省略号**，绝不无声截断；`degraded` 只在 JSON 解析失败时置位
* `DescribeDraft` 增加 `desc_long`；GUI「AI」页签把两段都做成可编辑文本域（带实时字数），
  点「采用」一次写入 `desc_short` + `desc_long`，标签写 `extra.ai_tags`（与 CLI 一致）
* CLI `ai describe` 同步打印/写入详细描述

回归测试：`long_descriptions_are_not_silently_cut`（>60 字的样本必须原样保留）、
`parses_two_part_schema_and_legacy_desc`（两段式 + 老格式 + ```json 包裹）。

### 补丁：从"措辞"到"证据"（为什么之前描述不准）

改完两段式之后用户仍问"怎样才能精准"。查下来问题不在提示词，而在**证据没喂够**：

| 缺的东西 | 后果 | 现在 |
| --- | --- | --- |
| `--help` 抓下来的正文 | `ai_describe` 只挑 `kind=readme|manual`，把 `help` 文档整个漏了——而 `--help` 是 CLI 工具最权威的功能清单 | 优先喂 `help`，上限 1800 字 |
| 安装来源 | 不知道是 `scoop:7zip` 还是 `winget:Microsoft.PowerShell`，只能靠路径猜 | `install_sources` 取 channel:reference 一起喂 |
| 同目录清单 | 看不出是 GUI 套件 / 解释器 / 带插件目录 | 取同目录前 14 项（目录带 `/`） |
| 「重新生成」的语义 | 命中缓存返回**一模一样**的文本，用户以为按钮坏了 | `chat(..., force)` 跳过缓存读（仍写缓存），界面给「跳过缓存再生成」独立按钮 |
| 依据可追溯 | 无法判断模型是"看过 README"还是"纯靠文件名编" | 输出多一个 `basis` 字段，界面直接显示「依据：…」 |

提示词里把证据优先级写死（`--help` > README > 厂商/来源 > 目录清单 > 路径），并明确
"没有依据的具体功能一律不写"。这条比任何措辞技巧都有效——模型其实很听话，是你没给它材料。

### 「左边显示 1826 条待确认，点进去是空的」

用户反馈的这条其实是**两个数字口径不同**，加上筛选条件不可见：

* 左栏「视图」的数字来自 `stats`（`SELECT count(*) … WHERE review_state=?`），**全库、不受筛选影响**
* 列表走 `search(q)`，`q` 里除了 `review:pending` 还带着搜索框里的词和类型筛选

复现（CLI）：`toolkit search "piik review:pending"` → 0 条，而 `toolkit search "review:pending"` → 1825 条。
用户之前在搜索框里留了个词，切视图时它还在。

修法（不做"切视图就清空搜索"这种损功能的事）：

1. 筛选条件显形：搜索词 / 类型一旦生效，扫描条下方出现**筛选条**（可点 ✕ 单独清除，或「清除全部」），
   并注明"左栏数字是全库统计，不随筛选变化"
2. 空状态说真话：视图里其实有 N 条但被筛空时，卡片直接写「有 N 条，但当前筛选一条都不剩」
   并给「清除筛选」按钮，而不是骗你说"没有待确认的草稿"
3. `hiddenByFilter = filtersOn && viewTotal > 0` 这一条判断同时覆盖了搜索词与类型筛选两种情形
