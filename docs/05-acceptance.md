# 验收清单（M0 → M6：地基 / 索引 / 受控导入 / 发现 / 还原 / 文档 / AI / GUI / 手动导入 / 发布）

> 两部分：**自动冒烟**（26 项，30 秒）+ **手工验收**（需要你动手，覆盖自动脚本测不了的东西）。
> 全程只在 `target\acceptance\` 下操作，不碰你的真实数据。

---

## 0. 准备

```powershell
cd F:\toolkit
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1   # 前端 + release + 打包 zip（增量约 2 分钟；首次全量 3~5 分钟）
# 只想要 exe：cargo build --release → target\release\toolkit.exe（5.0 MB）+ toolkit-gui.exe（7.0 MB）
```

---

## 1. 自动冒烟（26 项）

```powershell
powershell -ExecutionPolicy Bypass -File scripts\smoke.ps1
```

预期最后四行（不加 `-Keep` 时会多一行提示）：

```text
通过 26 项，失败 0 项
临时数据目录：F:\toolkit\target\acceptance\data
（加 -Keep 可保留该目录以便自己翻看数据库/快照）
冒烟验收通过。手工交互部分见 docs/05-acceptance.md
```

它覆盖：便携/介质判定、schema 版本、写入与重启持久化、中文 2 字检索、DSL 过滤、
扫描只产草稿、审核通过后可搜、配置登记/掩码/快照/diff/还原、备份、向导取消不落库。

> 想自己翻库和快照目录：`scripts\smoke.ps1 -Keep`，然后去
> `target\acceptance\data\` 看 `toolkit.db`、`configs\`、`backup\`。

---

## 2. 手工验收

### 2.1 可移植（便携承诺）

```powershell
# 造一个"U 盘"目录，把 exe 拷进去直接跑
mkdir F:\fakeusb; copy target\release\toolkit.exe F:\fakeusb\
F:\fakeusb\toolkit.exe doctor
```

逐项确认：

- [ ] `数据目录` 指向 **`F:\fakeusb\data`**（不是 C 盘用户目录）
- [ ] `模式  portable（exe 目录可写）` —— 括号里是判定原因
- [ ] `介质 fs=NTFS drive=fixed journal=WAL`
- [ ] 再运行一次 `add`/`scan` 后，`F:\fakeusb\data\toolkit.db` 存在且变大
- [ ] **把整个 `F:\fakeusb` 改名为 `F:\fakeusb2` 再跑** → 数据还在（数据跟着 exe 走）
- [ ] 全程没有在 `%LOCALAPPDATA%` 下产生 `Toolkit` 目录（便携承诺：不写用户目录）

> 如果你手上有 U 盘，插上后同样跑一遍：预期 `drive=removable`、**`journal=TRUNCATE`**
> （可移动介质强制降级，避免拔盘留下 `-shm` 脏状态）。

### 2.2 高性能

```powershell
$d = 'F:\accept-bench'
.\target\release\toolkit.exe --data-dir $d demo -c 50000
.\target\release\toolkit.exe --data-dir $d scan "C:\Windows" --depth 1
.\target\release\toolkit.exe --data-dir $d scan "C:\Windows" --depth 1   # 增量
```

- [ ] 5 万条写入 **≤ 10 秒**（参考：6.4 s / 7852 条每秒）
- [ ] 检索延迟打印出来是 **个位数到 20 毫秒**级
- [ ] 二次扫描 `跳缓存` 数量接近上次探测数、探测数为 0（增量生效）
- [ ] 库体积：5 万条约 **50 MB**（`doctor` 里的 `库大小`）

### 2.3 添加工具向导（本次重点，需要你亲自感受）

```powershell
copy target\release\toolkit.exe F:\wiz\my-tool.exe    # 先造个假工具
'{"theme":"dark","api_key":"sk-REAL-SECRET-9999"}' | Set-Content F:\wiz\settings.json
.\target\release\toolkit.exe --data-dir F:\accept-wiz add F:\wiz\my-tool.exe
```

逐步确认（每步都应看到「值从哪来」，`b` 返回、`q` 取消）：

- [ ] 步骤 1：显示路径、存在状态、大小；若同路径已存在会提示"将继续更新该记录"
- [ ] 步骤 2：显示 **架构/子系统/头部指纹**，并有一行"依据：这些值直接读自 PE 资源，不是猜的"
- [ ] 步骤 3：给出"候选 A 文件名 / 候选 B 产品名"两个来源
- [ ] 步骤 4：结尾打印 **`将执行：...`** 完整命令行（含 shell 前缀）
- [ ] 步骤 6：列出 `settings.json` 候选，**默认是 n**（不替你决定）
- [ ] 步骤 7：完整记录预览 + **副作用清单**（tools 几条 / tool_configs 几条 / 快照几个）
- [ ] 中途按 `q` → 打印"已取消，未写入任何数据"，且 `doctor` 里条数不变
- [ ] 最后 `y` → 打印写入了什么、快照落在 `data\configs\` 下

**关键判断**：整个过程有没有任何一步"你没看懂就被写进去了"？这是本次重构的唯一目标。

### 2.4 配置管理

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-wiz config list
.\target\release\toolkit.exe --data-dir F:\accept-wiz config show 1
```

- [ ] `show` 里 `api_key` 那行变成 `****（已掩码）`，`theme` 原样可见
- [ ] `config show 1 --raw` 才显示明文（明确知情才看）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-wiz config snapshot 1 --note 基线
# 手改 F:\wiz\settings.json 把 dark 改成 light
.\target\release\toolkit.exe --data-dir F:\accept-wiz config diff 1
.\target\release\toolkit.exe --data-dir F:\accept-wiz config restore 1 <快照号>
```

- [ ] `diff` 显示 `--- 快照#N / +++ 当前`，含 `- dark` / `+ light`，且**不出现明文密钥**
- [ ] `restore` 打印"还原前的状态已备份为 快照#M"，文件确实回到 `dark`
- [ ] 用 `快照#M` 再还原一次 → 又能回到 `light`（往返可逆）

### 2.5 审核队列（控制权）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-scan scan "C:\Program Files" --depth 2
.\target\release\toolkit.exe --data-dir F:\accept-scan search 任意词
.\target\release\toolkit.exe --data-dir F:\accept-scan review
```

- [ ] 扫描结尾打印 `库内：已确认 X 条 / 待确认 Y 条`，并提示草稿不会出现在搜索里
- [ ] `search` **看不到**刚才扫出来的东西
- [ ] `review` 逐条卡片显示 版本/架构/描述/来源，按键 `a/r/s/e/A/R/q` 都能生效
- [ ] 按 `a` 确认后再 `search` → 能看到了
- [ ] 对某条按 `r` 拒绝，然后**重扫同一目录** → 它不会再回到待确认队列（墓碑生效）

### 2.6 自动发现与启动（M2）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-m2 discover --dry-run
.\target\release\toolkit.exe --data-dir F:\accept-m2 discover --registry
.\target\release\toolkit.exe --data-dir F:\accept-m2 review --accept-all --source registry
.\target\release\toolkit.exe --data-dir F:\accept-m2 search DBeaver
.\target\release\toolkit.exe --data-dir F:\accept-m2 sources DBeaver
.\target\release\toolkit.exe --data-dir F:\accept-m2 launch curl --dry-run -- --version
.\target\release\toolkit.exe --data-dir F:\accept-m2 launch curl --capture -- --version
```

- [ ] dry-run 打印「条目 N → 工具 M（跳过/无路径）」且**不写库**
- [ ] 真跑后提示「本次新增草稿 X 条（发现 M 项，其中 M-X 项因路径重复已合并）」
- [ ] `search` 此时**搜不到**（草稿不可见）
- [ ] `review --accept-all --source registry` 一次确认完（条数应等于待确认总数，不该停在 500）
- [ ] `sources` 显示渠道/等级/置信度/卸载命令
- [ ] `launch --dry-run` 打印完整命令行且不执行
- [ ] `launch --capture` 真的输出内容并报「退出码 / 耗时」
- [ ] `doctor` 的启动记录数 +1（启动历史落库）

### 2.7 换机还原（M2.5）

```powershell
# 造一个"老机器"的库：5 个假工具 + 一份带来源的清单
.\target\release\toolkit.exe --data-dir F:\accept-m25 demo -c 5
.\target\release\toolkit.exe --data-dir F:\accept-m25 import <清单路径>
.\target\release\toolkit.exe --data-dir F:\accept-m25 restore
.\target\release\toolkit.exe --data-dir F:\accept-m25 restore --tier A
.\target\release\toolkit.exe --data-dir F:\accept-m25 export
```

- [ ] `restore` 打印最新行「可用包管理器：…」（本机探测结果，不是写死的）
- [ ] 计划表里区分「安装 / 人工 / 跳过」，并给出理由（如"没有任何安装来源记录"）
- [ ] 结尾明确提示「仅出计划，未执行。加 --yes 才会真的安装」
- [ ] `--tier A` 把高等级来源降级成人工（不会偷偷装 D 级）
- [ ] `export` 生成 `manifest.json`，含 schema / host / tools / 分级统计
- [ ] `import` 对匹配不上的工具**逐条报出**，不静默丢弃
- [ ] 真装（可选，会真的动系统）：`restore --tier A --yes`，中途 Ctrl-C 后再 `restore --resume <ID>` 能接着跑

### 2.10 离线包仓（M2.6）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-pkg pkg import <某个.msi> --tool 1
.\target\release\toolkit.exe --data-dir F:\accept-pkg pkg list
.\target\release\toolkit.exe --data-dir F:\accept-pkg pkg verify
.\target\release\toolkit.exe --data-dir F:\accept-pkg restore --offline
```

- [ ] `pkg import` 后 `data/pkgs/` 下出现以 sha256 命名的文件
- [ ] 同一文件再 import 一次 → 不产生第二条记录（去重）
- [ ] 篡改包文件后 `pkg verify` 报"有问题"且**退出码非 0**
- [ ] 删掉包文件后 `pkg prune --dry-run` 报将删除、`pkg prune` 真删
- [ ] `restore --offline` 对有缓存的工具显示"安装 / 离线包已缓存"
- [ ] 没有缓存的工具显示"人工 / 离线模式：没有缓存的安装包"（不许假装能装）

### 2.8 开始菜单与 UWP 发现（M2b）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-m2b discover --start-menu
.\target\release\toolkit.exe --data-dir F:\accept-m2b discover --apps
```

- [ ] `.lnk` 扫描输出「快捷方式 N → 解析出目标 X / 降级启动 Y（跳过 Z）」
- [ ] 降级项的 `launch_spec` 是 `cmd /c start "" <路径>.lnk`（能启动、不编造目标）
- [ ] `.lnk` 指向 `.chm`/`.pdf` 的不被建成工具（类型里不该出现 url/plugin 污染）
- [ ] App 扫描输出「UWP 66 / 桌面 53 / 打包 193」这类分类
- [ ] UWP 记录的路径形如 `shell:AppsFolder\...`，`launch --dry-run` 显示 `explorer.exe shell:AppsFolder\...`
- [ ] `review --accept-all` 后跑 `restore`：UWP 全部标为**跳过**（理由「UWP/商店应用…不参与还原」），
      不该出现在"需人工/可安装"里

### 2.9 图形界面（M1.5 第一版）

```powershell
cd F:\toolkit\ui; npm install; npm run build; cd ..
cargo run -p toolkit-gui
```

- [ ] 窗口打开，顶部显示「已确认 / 待确认 / journal · 库大小」
- [ ] `Ctrl+K` 聚焦搜索，输入「解压」列表实时过滤
- [ ] 左栏四个视图：已收录 / 待确认 / 已丢弃 / 星标，各自后面有正确计数
- [ ] 点「待确认」→ 列表只剩草稿；再点「按类型 · 命令行」→ 是两者的交集（不是空）
- [ ] 在「待确认」里点「丢弃」→ 该条从待确认消失、出现在「已丢弃」，两边计数各变动 1
- [ ] 在「已丢弃」里选中它 → 有「恢复为待确认」按钮，点了能回到待确认队列
- [ ] 搜索框不写 `review:` 时，草稿和墓碑都不出现（默认只查已收录）
- [ ] 视图与类型**求交**：在「待确认」下点类型「脚本」，列表仍是待确认的脚本（不是空列表 + 计数 47）
- [ ] 再点一次已选中的类型 → 取消类型筛选；侧栏标题右侧有「清除」按钮
- [ ] 搜一个确实没有的词 → 空结果区提示「还有 N 条草稿未确认」并给「去待确认里看看」按钮
- [ ] 选中一条 → 右栏显示版本/架构/厂商/来源/指纹
- [ ] 按 `Enter` → 右栏出现完整命令行，**程序没有被启动**
- [ ] 按 `Ctrl+Enter` → 真的启动，底部提示「已启动（pid=…）」
- [ ] 草稿条目右栏有「确认入库 / 拒绝」，点确认后它进入默认列表
- [ ] 点「发现已装软件」→ 底部显示新增草稿数，待确认计数变大
- [ ] 底部状态栏显示数据目录与便携判定原因（应与 `toolkit doctor` 一致）
- [ ] 列表左侧显示**真实图标**（不是色块）；UWP 条目显示类型徽标而不是空白
- [ ] 底部状态栏「图标 N」在浏览后增大（说明缓存到 `data/icons/` 了）
- [ ] 点「发现已装软件」→ 顶部出现分阶段进度（逐条打勾并给结论）
- [ ] 进度期间**界面仍可操作**（能滚动、能搜索、能点条目）
- [ ] 「扫描目录」填 `C:/Program Files` → 进度显示实时探测数 → 结束提示新增草稿数
- [ ] 底部状态栏显示「事件通道 ✓」（若显示 ✗ 说明 capabilities 权限被拒，进度永远收不到）
- [ ] 扫描期间顶部有**滚动进度条** + 实时计数（文件数在涨）+ 已用秒数
- [ ] 扫描期间点「取消扫描」→ 250ms 内停止，提示「已取消：看了 N 个文件…」
- [ ] 跑完后面板标题变成「已完成」，进度条是**静态满条**（不再闪），并出现**「收起」**按钮
  （旧 bug：扫描的 `expectedStages` 恒为 0，完成后仍按“不定长”无限滚动）
- [ ] 扫描结束后**界面自动跳到「待确认」**并能看到新条目（否则会以为没反应）
- [ ] 再扫同一目录 → 提示「都已在库中（跳缓存 N）」而不是空白/无反应
- [ ] 填带引号的路径 `"C:\Windows\System32\"` 也能扫（路径清洗）
- [ ] 填一个不存在的目录 → 明确报「不是目录：…」而不是静默失败
- [ ] `toolkit icon <工具> D:/tmp/x.bmp` 能生成可打开的图（排查用；输出路径是**位置参数**，没有 `--out`）

### 2.11 文档索引（M3）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-doc doc discover --tool <工具>
.\target\release\toolkit.exe --data-dir F:\accept-doc doc discover --tool <工具> --yes --help-text
.\target\release\toolkit.exe --data-dir F:\accept-doc doc search <关键词>
```

- [ ] `doc discover` 默认**只预览**（列出候选 + 大小），不加 `--yes` 不写库
- [ ] `--yes` 后 `data/docs/` 下出现 `<id>.txt`
- [ ] `doc list` 里 PDF/CHM 显示"仅登记"，md/txt 显示"已抽取"
- [ ] 中文关键词能命中，并打印上下文片段
- [ ] 同一工具重复 discover 不产生重复条目
- [ ] `doc show` 显示元数据 + 正文前 40 行

### 2.12 AI 辅助（M4）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-ai ai status
.\target\release\toolkit.exe --data-dir F:\accept-ai ai config --key <你的 DeepSeek Key>
.\target\release\toolkit.exe --data-dir F:\accept-ai ai describe <工具>
.\target\release\toolkit.exe --data-dir F:\accept-ai ai search 能解压的命令行工具
.\target\release\toolkit.exe --data-dir F:\accept-ai ai ask 怎么解压 7z
```

- [ ] 未配 Key 时 `ai status` 显示"已配置 否"并给出指引
- [ ] `ai describe` **只打印草稿**，不加 `--yes` 不写库
- [ ] `--yes` 后 `search` 能看到新描述，`desc_src` 为 `ai`
- [ ] `ai search` 第一行打印"查询 DSL：…"，且只含 `kind:/tag:/cat:` 与普通词
- [ ] 断网或 Key 错误时 `ai search` **自动退化为关键词检索**，不崩
- [ ] `ai ask` 答案带 `[1][2]` 引用，`doc show <id>` 能核对原文
- [ ] 同一问题问两遍 → 第二次提示"命中本地缓存，未产生费用"
- [ ] 超过 `--budget` 后拒绝调用并说明原因

### 2.13 GUI 文档预览 + AI 面板（M3b/M4b）

```powershell
.\target\release\toolkit.exe --data-dir F:\accept-gui doc discover --tool <工具> --yes
powershell -ExecutionPolicy Bypass -File scripts\gui.ps1 -Release
```

- [ ] 选中工具 → 右侧出现「详情 / 文档 / AI」三个页签
- [ ] 「文档」页签列出 README/手册，PDF 显示"仅登记"、md/txt 显示"可检索"
- [ ] 点某个文档 → 下方显示正文；超过 400 行时提示"只显示前 400 行"
- [ ] 没有索引时点「建立索引」→ 提示索引了几篇，并刷新列表
- [ ] 「用系统程序打开」能真的用系统默认程序打开文件
- [ ] 「AI」页签未配 Key 时显示配置指引（不是空白或报错）
- [ ] 配好 Key 后点「AI 生成描述」→ 显示草稿 + 标签/分类；**点「采用」前不会写库**
- [ ] 「采用」后回到「详情」页签，描述已更新且来源显示 `ai`
- [ ] 「问文档」输入问题 → 答案带引用；点引用自动跳到「文档」页签并定位到那篇

### 2.15 GUI 手动导入 + 扫描忽略规则

```powershell
# 造一个“扫描永远看不见”的东西：自己写的脚本
New-Item -ItemType Directory -Force F:\accept-manual | Out-Null
"Write-Host hello" | Set-Content F:\accept-manual\hello.ps1
powershell -ExecutionPolicy Bypass -File scripts\gui.ps1 -Release
```

手动导入：

- [ ] 顶栏点「手动导入」→ 右侧出现「新建工具 / 扫描忽略规则」两个页签
- [ ] 把 `hello.ps1` **拖进窗口** → 自动识别（面板自己打开，名称 `hello`、类型 script）
- [ ] 只粘贴路径（带引号或 `%USERPROFILE%` 形式）+ 点「识别」→ 同样能识别
- [ ] 识别时**不发散任何执行**：面板显示架构/子系统/签名/指纹，同时文件没被跑起来
- [ ] 改启动参数/工作目录/启动方式 → 最下面「将执行」命令行即时跟着变
- [ ] `.ps1` 默认 `powershell -NoProfile … -File <路径>`；手改成 `cmd` 后命令行同步变化
- [ ] 拖入一个目录 → 提示“这是目录”，且「写入库」按钮禁用
- [ ] 路径不存在（如 `D:\no\such\x.exe`）→ 有告警但仍可写入，列表里标缺失
- [ ] 点「写入库」→ 提示已写入 `#id`；Esc 关面板后详情区就是它，来源 `manual`、状态 `confirmed`
- [ ] 同一条再导一次（或改个名再导）→ 按钮变成「更新这条记录」，库里不新增条目
- [ ] 把一个已在「已丢弃」里的工具手动导入 → 回到「已收录」（墓碑被扶正）

忽略规则：

- [ ] 切到「扫描忽略规则」页签 → 三块文本框已填默认值，下方显示 `命中 N / 待确认 M`
- [ ] 把整个 conda 根目录填进「绝对路径前缀」→ 保存 → 命中数变大（已入队的旧噪音被算进去）
- [ ] 点「清理命中的待确认」→ 提示剩余待确认数；去「已丢弃」能看到它们，并且**可以恢复**
- [ ] 扫描一个 conda 目录（或在 PATH 里）→ 进度里的「清音」计数 > 0，待确认里不再出 `activate*.bat`
- [ ] 清空三块文本框并保存 → 重扫同样目录，清音=0、`activate.bat` 重新出现（证明是规则在拦）
- [ ] 「恢复默认」→ 又变回默认规则（只是填回文本框，还得点「保存规则」）
- [ ] 重启 GUI → 规则还在（存 `settings.scan.ignore`，与 CLI 共用）

### 2.14 打磨交付（M5）

```powershell
.\target\release\toolkit.exe bench --tools 50000 --enforce
.\target\release\toolkit.exe --data-dir F:\accept-m5 doctor --bundle
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

- [ ] `bench` 输出六项指标，且「✔ 全部指标在阈值内」
- [ ] `bench --enforce` 退出码为 0（未达标时会变 1）
- [ ] `bench` 跑完临时目录自动清理（`%TEMP%\tk-bench-*` 不残留）
- [ ] `doctor --bundle` 生成 JSON，含 `integrity: ok`、计数、介质/journal
- [ ] 诊断包里搜不到 API Key 原文与用户名（用 `ai config --key` 灌一个假 key 后试）
- [ ] `build-release.ps1` 产出 `dist\toolkit-<版本>-win64-portable.zip` 与 `SHA256SUMS.txt`
- [ ] 把 zip 解压到干净目录运行 `toolkit.exe doctor` → 显示 `模式 portable（存在标记文件…）`

### 2.16 发布产物与部署（像用户那样装一份）

```powershell
cd F:\toolkit
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
powershell -Command "Expand-Archive dist\toolkit-0.1.0-win64-portable.zip D:\Toolkit -Force"
D:\Toolkit\toolkit.exe doctor
```

- [ ] `build-release.ps1` 三步全绿，产出 `dist\toolkit-0.1.0-win64-portable.zip`（≈5.1 MB）+ `SHA256SUMS.txt`
- [ ] `Expand-Archive` 解压后目录里是 `toolkit.exe / toolkit-gui.exe / README.md / docs\ / toolbox.portable`，**没有** `data\`
- [ ] `doctor` 第一行是 `数据目录 D:\Toolkit\data`，模式 `portable（存在标记文件 toolbox.portable）`
- [ ] 首次运行后 `data\` 自动出现（`toolkit.db` 576 KB + `backup/ configs/ icons/ logs/ pkgs/`），工具数 0 / 0
- [ ] 双击 `D:\Toolkit\toolkit-gui.exe` 能起窗口（不需要 Vite/Node，release 版前端已内嵌）
- [ ] 再跑一次 `build-release.ps1` + `Expand-Archive -Force`：**GUI 开着时报"对路径 …\toolkit-gui.exe 的访问被拒绝"**
- [ ] 关掉 GUI 后覆盖成功；`doctor` 的 `db_uuid` 与 `data\` 内容都不变（库没被覆盖）
- [ ] 把 `D:\Toolkit\data` 改名后重启 → 重建空库；改回名字 → 数据回来（`data\` 就是全部状态）
- [ ] 整个 `D:\Toolkit` 拷到 U 盘/另一台机器运行 → `doctor` 仍报 `portable`，数据跟着走
- [ ] `copy toolkit.exe D:\Toolkit`（目录不存在时）会得到一个叫 `Toolkit` 的 5 MB 文件 —— 这是 Q14 的坑，不该被误认为"部署成功"

---

## 3. 明确不在本次验收范围

| 项 | 状态 | 说明 |
| --- | --- | --- |
| AI 图形面板 | ✅ 已实现 | M4b：GUI「AI」页签（生成描述 / 问文档，带引用） |
| 离线包仓 / U 盘零网络还原 | ✅ 已实现 | M2.6：`pkg import/list` + `restore --offline` |
| msstore / msi 自动安装 | 未实现 | D 级目前只出人工清单 |
| GUI 图标 / 扫描进度流 | ✅ 已实现 | M1.5b（图标、`tk://progress`、界面内扫描） |
| GUI 设置页 | 未实现 | M1.5c 剩这一半（配置页已做） |
| 冷启动耗时未正式测量 | 未做 | 需 1 万条库上实测（M1.5b 的图标/进度部分已验收） |
| WindowsApps 目录 | 部分跳过 | 系统权限原因读不到，报"失败 N 个文件"属正常 |
| 盘符漂移自动重定位 | 未实现 | M2c（`volume_id`/`rel_path` 已入库） |
| 提权启动 | 刻意不做 | 保持"永不自动提权" |

---

## 4. 发现问题怎么反馈

按这个格式贴给我，我不用再问一遍：

```powershell
哪一项：[如 2.3 步骤 4]
命令：  .\toolkit.exe --data-dir F:\accept-wiz add F:\wiz\my-tool.exe
实际：  "将执行：my-tool.exe"（少了工作目录）
预期：  应该显示完整路径 + 工作目录
```

或者直接把 `scripts\smoke.ps1` 的完整输出贴过来（含失败项那一行）。

---

## 5. 附：直接查库核对（可选）

```powershell
# 用 Python 直连（WSL/Windows 都行，路径按需改）
python -c "import sqlite3;db=sqlite3.connect(r'F:\accept-wiz\data\toolkit.db');print(db.execute(\"select name,kind,version,arch,subsystem,review_state,source from tools\").fetchall())"
```

核对点：`review_state` 只有 `confirmed/pending/rejected` 三种；
`source` 是 `scan:<路径>` 或 `wizard`/`manual`；`version_src` 是 `pe`/`manual`/`ai`。
