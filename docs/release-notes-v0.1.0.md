# Toolkit v0.1.0 —— 首个便携版

可移植 · 高性能 · AI 辅助的**本机工具索引工具箱**。一个 SQLite 库管住你机器上所有工具
（路径 / 版本 / 描述 / 文档 / 配置文件），换机时能按清单还原。

**这一版是便携版：下载 zip → 解压 → 双击就用。** 没有安装程序，不写注册表，不碰系统目录。

---

## 下载与安装

产物随仓库分发（原因见文末「关于分发方式」），两个等价入口：

```text
https://github.com/LinXinJi/toolkit/raw/v0.1.0/packages/toolkit-0.1.0-win64-portable.zip
```

或者 `git clone` 后直接取 `packages\toolkit-0.1.0-win64-portable.zip`。

1. 下载并解压到任意目录（例如 `D:\Toolkit`）
2. 双击 `toolkit-gui.exe` 打开图形界面

> ⚠️ 别把 exe 单独拷到不存在的目录：`copy toolkit.exe D:\Toolkit` 在 `D:\Toolkit` 不是目录时
> 会生成一个叫 `Toolkit` 的 5 MB 文件（然后"双击没反应"）。用解压，或先 `mkdir`。

命令行自检（确认数据目录落在哪、库是不是空的）：

```powershell
D:\Toolkit\toolkit.exe doctor
```

```text
数据目录   D:\Toolkit\data
模式       portable（存在标记文件 toolbox.portable）
数据库     D:\Toolkit\data\toolkit.db
schema     v3
工具数     已确认 0 / 待确认 0
```

**系统要求**：Windows 10 1903+ / Windows 11，x64。GUI 依赖系统 WebView2（Win11 自带，
Win10 多数已随 Edge 安装；缺失时装一次 Microsoft Edge WebView2 Runtime）。CLI 无额外依赖。

**卸载**：删掉那个目录。想保留数据就留 `data\`，它是全部状态。

---

## 这一版里有什么

| 能力 | 入口 |
| --- | --- |
| 扫描/发现本机工具（注册表卸载表、开始菜单 .lnk、UWP App 列表、`%PATH%`、任意目录） | GUI 顶栏 / `toolkit scan` `toolkit discover` |
| **手动导入**自己写的脚本或绿色 exe（拖进窗口即可，先看预览再写入） | GUI 顶栏「手动导入」/ `toolkit add` |
| **可编辑的扫描忽略规则**（conda 的 `activate*.bat`、`site-packages`、`unins*.exe` 不再进队列） | 手动导入 →「扫描忽略规则」页签 |
| 审核队列：扫描只会产出**草稿**，你点头才入库（含墓碑，重扫不会反复冒出来） | GUI「待确认」视图 / `toolkit review` |
| PE 静态探测：架构 / GUI·命令行 / 版本资源 / 厂商 / 签名 / 指纹（只读，不执行） | 自动 |
| 中文全文检索（bigram 切片）+ DSL 过滤（`kind:` `tag:` `review:` `fav:` …） | 搜索框 / `toolkit search` |
| 启动器：永远先显示将执行的完整命令行，`Ctrl+Enter` 才真跑 | 详情页 / `toolkit launch` |
| 文档索引：自动发现 README/手册并支持对 `--help` 抓取，跨工具全文检索 | GUI「文档」页签 / `toolkit doc` |
| AI 辅助：描述补全（草稿，点「采用」才写库）、自然语言 → 检索 DSL、基于本地文档问答（带引用） | GUI「AI」页签 / `toolkit ai` |
| 配置文件管理：登记 / 快照 / diff / 还原，敏感文件默认掩码 | `toolkit config` |
| 换机还原：差异计划 + winget/scoop/choco 适配器 + 离线包仓（U 盘零网络） | `toolkit restore` `toolkit pkg` |

设计铁律：**扫描和 AI 都只能产出「待确认草稿」，不会直接进你的库**；启动器永远先给你看命令行。

---

## 校验

`packages\SHA256SUMS.txt` 里有对应哈希：

```powershell
Get-FileHash .\toolkit-0.1.0-win64-portable.zip -Algorithm SHA256
# 与 packages\SHA256SUMS.txt 第一列比对（发布后请以该文件为准）
```

## 已知问题

- **便携包未签名**：首次运行会被 SmartScreen 拦一次（"更多信息 → 仍要运行"）。
- **还没有安装程序**（NSIS/MSI）：`tauri.conf.json` 里 `bundle.active = false`，本版只发便携 zip。
- **一个已知红灯测试**：`crates/store/tests/m0.rs::fts_is_updated_on_rename` —— LIKE 补查会命中
  `path` 里的旧名，导致"改名后旧词不再命中"这个断言不成立。分析见 `docs/03-implementation-notes.md`
  「搜索质量修正」，待定：改断言（旧名保留可检索）或 LIKE 只查 `name`。
- **盘符漂移不会自动重定位**：换了盘符需要重扫（`volume_id` / `rel_path` 已入库，GUI 未接）。
- `.lnk` 目标解析率约 59%，其余降级为"启动 .lnk 本身"。

## 文件清单

| 文件 | 说明 |
| --- | --- |
| `toolkit.exe` | 命令行（5.0 MB，SQLite 静态编入） |
| `toolkit-gui.exe` | 图形界面（7.0 MB，前端已内嵌，无需 Node） |
| `README.md` / `docs\` | 文档（含完整教程 `docs\06-tutorial.md`） |
| `toolbox.portable` | 空标记文件：数据放 exe 同级 `data\` |

细节都在 `docs\06-tutorial.md`（安装、工作流、命令参考、FAQ）。

## 关于分发方式

GitHub Release 的**附件**上传走 `uploads.github.com`，而本次发布环境只能通过本机加速器
访问 GitHub（`github.com` / `api.github.com` 可代理，`uploads.github.com` 返回 502，
直连真实 IP 被墙）。所以同一份 zip 同时提交进了仓库 `packages\`，用 raw 直链分发——
下载体验没有区别，而且每个 tag 都自带可运行的产物。详见 [packages/README.md](../packages/README.md)。
