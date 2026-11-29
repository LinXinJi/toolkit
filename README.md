# Toolkit

可移植 · 高性能 · AI 辅助的本机工具索引工具箱。
用 SQLite 管理本机所有工具（路径 / 版本 / 描述 / 文档），并支持换机还原。

> **下载 v0.2.2**：[toolkit-0.2.2-win64-portable.zip](https://github.com/LinXinJi/toolkit/raw/v0.2.2/packages/toolkit-0.2.2-win64-portable.zip)
> （解压即用；校验和见 [packages/SHA256SUMS.txt](packages/SHA256SUMS.txt)，说明见 [发布说明](docs/release-notes-v0.2.2.md)。
> ⚠️ v0.2.0/v0.2.1 的包是 dev 模式构建，会去连 Vite —— 请用 0.2.2 及以上）
> 部署/更新/重置步骤见 [docs/06 §2](docs/06-tutorial.md#2-安装与部署)）

- 方案：[docs/01-plan.md](docs/01-plan.md)
- 换机还原：[docs/02-restore-and-provisioning.md](docs/02-restore-and-provisioning.md)
- 实现笔记与实测基线：[docs/03-implementation-notes.md](docs/03-implementation-notes.md)
- **使用教程**：[docs/06-tutorial.md](docs/06-tutorial.md)
- **验收清单**：[docs/05-acceptance.md](docs/05-acceptance.md)
- 受控导入与配置管理设计：[docs/04-guided-add-and-configs.md](docs/04-guided-add-and-configs.md)

## 当前进度

| 阶段 | 状态 |
| --- | --- |
| M0 地基（workspace / DB 迁移 / 便携判定 / 介质自适应 / 单写者 actor / CLI） | ✅ 完成 |
| M1 索引内核（PE 解析 / 目录扫描 / 增量指纹 / 中文 FTS / DSL） | ✅ 完成 |
| M1.6 受控导入（审核队列 / 7 步向导 / 配置管理：登记·快照·diff·还原） | ✅ 完成 |
| M1.5 GUI 骨架（Tauri 2 + 三栏界面 + IPC） | ✅ 完成 |
| M1.5b GUI 图标 + 扫描进度流 | ✅ 完成 |
| M1.5c GUI 配置页 ✅ / 设置页 | ⬜ |
| M2 发现与启动（注册表 / App Paths / PATH / 启动器） | ✅ 完成 |
| M2b 开始菜单 .lnk / UWP 发现 | ✅ 完成 |
| M2c 盘符漂移重定位 | ⬜ |
| M2.5 换机还原（计划/执行/续跑/清单导入导出） | ✅ 完成 |
| M2.6 离线包仓（U 盘换机零网络还原） | ✅ 完成 |
| M3 文档索引（README/手册/`--help` 全文检索） | ✅ 完成 |
| M4 AI 辅助（描述补全 / NL→DSL 检索 / 文档问答） | ✅ 完成 |
| M3b/M4b GUI 文档预览 + AI 面板 | ✅ 完成 |
| M6 GUI 手动导入（表单 + 拖拽 + 可编辑扫描忽略规则） | ✅ 完成 |
| M5 打磨（性能基准 / 发布产物 / 诊断包） | ✅ 完成 |

## 图形界面（Tauri 2）

一条命令（推荐，脚本会自动处理前端依赖/Vite/端口）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\gui.ps1
```

想跳过开发服务器、直接用已构建的前端（更接近最终产物）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\gui.ps1 -Release
```

手动方式（两件事必须对上）：

| 构建类型 | 前端来源 | 需要 Vite 吗 |
|---|---|---|
| `cargo run -p toolkit-gui`（debug） | `devUrl` → `http://127.0.0.1:1420` | **需要**：另一终端先跑 `npm --prefix ui run dev`（没起时程序会在控制台说明原因并退出，不再给你白窗） |
| `cargo run --release -p toolkit-gui` | `ui/dist` 静态文件 | 不需要 |

> ⚠️ **两种"拒绝"含义完全不同，别混**：
>
> | 报错 | 真正原因 | 处理 |
> |---|---|---|
> | WebView 里「拒绝连接 / 无法访问此页面」 | debug 构建要连 `devUrl`，但 Vite 没起；或 Vite 只监听了 IPv6 `::1` 而 WebView 连 `127.0.0.1` | 用 `scripts\gui.ps1`，或 `-Release`。Vite 已固定 `host: 127.0.0.1` |
> | 终端里 `拒绝访问 (os error 5)` | **旧的 toolkit-gui.exe 还在运行**，锁住了 `target\debug\toolkit-gui.exe`，cargo 无法覆盖 | 关掉窗口；脚本会自动清理残留进程 |
> | `'tsc' 不是内部或外部命令` | `node_modules` 是在 WSL 里用 Linux npm 装的，缺 `.cmd` 垫片 | 删掉 `ui/node_modules`，用 Windows 的 npm 重装 |

> ⚠️ **GUI 前端的所有 npm 命令一律在 Windows 侧执行**（`cmd /c "npm --prefix ui run …"`）。
> WSL 的 npm 装的 `node_modules` 在 Windows 上跑不起来，反之亦然。原始症状：
> Linux 装的 `node_modules/.bin` 是符号链接、没有 `.cmd`，Windows 侧会报
> `'tsc' 不是内部或外部命令`、Vite 也起不来。要么全程在 Windows 做前端，
> 要么删掉 `ui/node_modules` 用 Windows npm 重装。

界面三栏：左分类/类型 · 中虚拟滚动列表 · 右详情；`Ctrl+K` 搜索，`↑↓` 选择，
`Enter` 预览命令，`Ctrl+Enter` 执行。数据目录与 CLI 完全共用。

* **图标**：从 exe 提取真实图标（GDI → 32×32 BMP，预乘深色底），缓存到 `data/icons/`
* **视觉**：深色四级表面 + 单一强调色（只用于选中/主按钮/进度）；类型用彩色胶囊区分；
  所有文字对比度 ≥ 4.5:1；120ms 过渡且尊重「减少动效」
* **进度**：发现/扫描在后台线程跑，按阶段用事件推进度（进度条 + 实时计数 + 已用秒数），不再"点了没反应"
* **可取消**：扫描期间可随时「取消扫描」，遍历 250ms 内退出（已写入的草稿保留）
* **目录扫描**：界面上直接填路径扫描（不用记命令行）
* **手动导入**：顶栏「手动导入」——把 exe / 自己写的脚本拖进窗口（或粘贴路径），
  先识别（PE 头 + 指纹，不执行），填名称/参数/工作目录/shell，实时预览完整命令行再写入；
  写入即 `confirmed`，同路径不会重复。设计见 [docs/04 §4.1](docs/04-guided-add-and-configs.md)
* **扫描忽略规则**（同一面板的第二个页签）：`activate*.bat`、`site-packages`、`unins*.exe`
  这类噪音按规则直接不进待确认队列；规则可编辑、可恢复默认，还能把已经入队的噪音一次性清成墓碑。
  设计见 [docs/04 §11](docs/04-guided-add-and-configs.md)

排查"为什么某个工具没图标"：

```bash
toolkit icon <工具> D:/tmp/x.bmp     # 输出路径是位置参数（没有 --out），单独提取一次看是否成功
```

## 构建与运行（CLI）

需要 Rust（MSVC toolchain）。Windows 上：

```bash
cargo build --release
./target/release/toolkit.exe doctor    # 看数据目录 / 介质判定 / journal 决策
./target/release/toolkit.exe doctor --bundle          # 生成脱敏诊断包（反馈问题用）
./target/release/toolkit.exe bench                    # 性能基准（写入/检索/冷启动）
./target/release/toolkit.exe add "C:\Tools\7z\7zFM.exe"   # 7 步向导，逐步确认（默认）
./target/release/toolkit.exe discover                      # 自动发现（注册表/App Paths/.lnk/UWP/PATH 全跑）
./target/release/toolkit.exe discover --start-menu --apps   # 只扫开始菜单与 UWP
./target/release/toolkit.exe review                        # 审核扫描产生的草稿
./target/release/toolkit.exe launch curl --capture -- --version   # 真正启动并捕获输出
./target/release/toolkit.exe sources curl                   # 看记录的安装来源（换机还原用）
./target/release/toolkit.exe restore                        # 换机还原计划（只出计划，不执行）
./target/release/toolkit.exe export                         # 导出人读清单 manifest.json
./target/release/toolkit.exe import manifest.json           # 换机后把来源补回库
./target/release/toolkit.exe doc discover --all --yes       # 索引 README/手册/--help
./target/release/toolkit.exe doc search 解压                  # 跨工具全文检索文档
./target/release/toolkit.exe ai config --key <DEEPSEEK_KEY>   # 配置 AI（默认 DeepSeek）
./target/release/toolkit.exe ai search 那个能解压的命令行工具     # 自然语言 → DSL → 本地执行
./target/release/toolkit.exe ai ask 怎么批量解压 7z            # 基于本地文档作答（带引用）
./target/release/toolkit.exe pkg import setup.msi --tool 7z   # 把安装包缓存进包仓
./target/release/toolkit.exe pkg list                        # 看包仓占用
./target/release/toolkit.exe restore --offline               # 完全离线还原（U 盘换机）
./target/release/toolkit.exe config list                   # 看登记的配置文件
./target/release/toolkit.exe config snapshot <id>          # 拍快照
./target/release/toolkit.exe config diff <id>               # 最近快照 → 当前
./target/release/toolkit.exe config restore <id> <snap>     # 还原（还原前自动备份）
./target/release/toolkit.exe scan "C:\Program Files"   # 扫描（结果进待确认队列）
./target/release/toolkit.exe scan "C:\Windows" --dry-run  # 只统计不写库
./target/release/toolkit.exe demo -c 50000   # 生成 5 万条假数据做写入性能验证
./target/release/toolkit.exe search 解压
./target/release/toolkit.exe search "kind:cli git" -l 5
./target/release/toolkit.exe backup
./target/release/toolkit.exe stats
```

WSL 下也可直接用 `cargo.exe`（Windows 目标），产物在 `target/release/toolkit.exe`。

## 便携模式

数据目录判定顺序（`doctor` 会显示命中的原因）：

1. `TOOLKIT_DATA_DIR` 环境变量
2. `--data-dir <路径>`
3. `--portable` 参数 → exe 同级 `data/`
4. exe 同级有 `toolbox.portable` 标记文件
5. exe 目录可写（默认，U 盘解压即用的情形）
6. 兜底 `%LOCALAPPDATA%\Toolkit`

```text
Toolkit.exe
toolbox.portable        # 可选标记
data/
  toolkit.db
  icons/  logs/  backup/  pkgs/  configs/   # configs/ 放配置快照，删了就没法还原
```

`journal_mode` 按介质自动决定并留痕在 `meta`（NTFS 本地盘 → WAL；FAT32/exFAT/可移动/网络盘 → TRUNCATE + FULL）。

## 发布

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

> ⚠️ 发布构建**必须**带 `--features custom-protocol`（脚本已处理）。Tauri 2 用这个特性区分
> dev/prod：缺了它即使 `--release` 也处于 dev 模式，WebView 会去连 `devUrl`（1420），
> 在别人机器上就是一张"无法访问此页面"。

产出 `dist\toolkit-<版本>-win64-portable.zip`（5.1 MB，含 CLI 5.0 MB + GUI 7.0 MB + 文档 + 便携标记）
与 `dist\SHA256SUMS.txt`。解压即用；GUI 依赖系统 WebView2（Win10 1903+/Win11 自带）。

部署 / 更新 / 重置（详细版见 [docs/06 §2](docs/06-tutorial.md#2-安装与部署)）：

```powershell
# 部署：解压即用，data\ 由首次运行创建
powershell -Command "Expand-Archive dist\toolkit-0.1.0-win64-portable.zip D:\Toolkit -Force"
D:\Toolkit\toolkit.exe doctor        # 期望：模式 portable（存在标记文件）；数据目录 D:\Toolkit\data

# 更新：先关 GUI（否则覆盖时报"访问被拒绝"），再 -Force 覆盖；zip 不含 data\，库不会被覆盖
Get-Process toolkit-gui -ErrorAction SilentlyContinue | Stop-Process -Force

# 重置：删（或改名）data\ 即回到空库
```

实测基线（release，5 万条库）：写入 **10 795 条/秒**、检索 p95 **27 ms**、
冷启动打开库 **11 ms**、库 **39 MB**。

## 测试与验收

```bash
cargo test          # 148 个单元/集成测试（147 通过；1 个已知红灯 fts_is_updated_on_rename，见 docs/03）
```

```powershell
# 26 项自动冒烟（不碰你的真实数据，只在 target\acceptance 下操作）
powershell -ExecutionPolicy Bypass -File scripts\smoke.ps1
```

手工验收步骤见 [docs/05-acceptance.md](docs/05-acceptance.md)。

## 结构

```text
crates/platform   便携模式判定 + 介质自适应 + 用户输入路径清洗（无第三方依赖）
crates/core       领域模型 + 中文 bigram 分词 + 检索 DSL（不依赖 tauri/sqlite）
crates/probe      PE 头解析 + VS_VERSIONINFO 读取（只读必要字节）
crates/store      SQLite：迁移 / 单写者 actor / 读连接池 / FTS / 仓储
crates/discover   目录扫描器 + 增量指纹（walk → probe → store）+ 噪音忽略规则 + docs 模块（文档发现/正文抽取/--help）
crates/manual     手动导入：草稿→记录（预览/校验/落库，GUI 与壳共用的业务逻辑）
crates/launch     启动器：LaunchSpec → 真实进程（含输出捕获与启动历史）
crates/config     配置文件管理：登记/快照/diff/还原/敏感掩码/候选探测
crates/ai         AI 辅助：OpenAI 兼容客户端(curl)、缓存、预算、脱敏、DSL 净化
crates/install    换机还原：差异计划/适配器(winget·scoop·choco)/可续执行/清单导入导出
src-tauri         Tauri 2 壳 + IPC（薄层：不写业务逻辑，复用 store）
ui                React + TS + Vite 三栏界面
cli               toolkit 命令行（main + wizard 向导/审核 + configcmd）
```
