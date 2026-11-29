# Toolkit v0.2.1 —— 便携版

> 相比 v0.2.0 只有两个修复，没有新功能。**已经在用 0.2.0 的话可以按需更新**。

---

## 下载与安装

```text
https://github.com/LinXinJi/toolkit/raw/v0.2.1/packages/toolkit-0.2.1-win64-portable.zip
```

解压到任意目录（例如 `D:\Toolkit`）→ 双击 `toolkit-gui.exe`。

- **更新旧版**：关掉 GUI → 把 zip 解压覆盖到原目录（`-Force`）→ `data\` 不会被覆盖
- **校验**：`packages\SHA256SUMS.txt`（`Get-FileHash -Algorithm SHA256` 比对）

```powershell
powershell -Command "Expand-Archive .\toolkit-0.2.1-win64-portable.zip D:\Toolkit -Force"
D:\Toolkit\toolkit.exe doctor      # 确认数据目录与库状态
```

---

## 本版修复

### 1. 「左栏显示 1826 条待确认，点进去却是空的」

不是没数据，是**两个数字口径不同 + 筛选条件看不见**：

- 左栏「视图」的数字是全库统计（`count(*) where review_state='pending'`），**不随筛选变化**
- 列表则同时套了「视图 + 搜索词 + 类型筛选」

搜索框里残留的词会把该视图筛空，而界面上没有任何提示。现在：

- **筛选条显形**：只要搜索词或类型筛选生效，扫描条下面会显示
  `当前筛选 [搜索：xxx ✕] [类型：xxx ✕]  …  [清除全部]`，并注明"左栏数字是全库统计"
- **空状态说真话**：视图里其实有 N 条却被筛空时，卡片直接写
  「有 N 条，但当前筛选一条都不剩」并给「清除筛选」按钮，不再骗你说"没有待确认的草稿"

### 2. 开了机点 `target\debug` 里的 exe 提示「无法访问此页面」

那是**开发构建**（界面来自 Vite 开发服务器 `127.0.0.1:1420`），开机后 Vite 没跑，所以只有错误页。
现在 debug 构建探测不到 1420 时会**弹一个原生对话框**说明原因与两种正确做法，点掉即退出，
不再给一张白窗。

> 日常请用发布版（`D:\Toolkit\toolkit-gui.exe` 或桌面快捷方式）；开发调试才用 `scripts\gui.ps1`。

---

## v0.2.0 的内容（首次包含在本版发行物中）

手动导入（拖拽 exe/脚本）、可编辑的扫描忽略规则、配置页签（登记/掩码预览/快照/diff/还原）、
AI 描述改「证据优先」（`--help` > README > 来源 > 目录清单 + 两段式 + 依据 + 跳缓存重生成 +
文档手动添加）、星标（按钮 / `s` / `toolkit fav`）、深色视觉系统、按类型计数改后端 `GROUP BY`。

## 已知问题

- 便携包未签名：首次运行会被 SmartScreen 拦一次
- 没有安装程序（NSIS/MSI），只发便携 zip
- `crates/store/tests/m0.rs::fts_is_updated_on_rename` 为已知红灯（LIKE 补查命中 `path` 旧名），
  分析见 `docs/03-implementation-notes.md`
- 配置文件不支持在应用内编辑（改前请先拍快照）

## 关于分发方式

Release 附件走 `uploads.github.com`，在只能经加速器访问 GitHub 的环境里传不上去，
所以产物提交在仓库 `packages\`，用 raw 直链分发。详见 [packages/README.md](../packages/README.md)。
