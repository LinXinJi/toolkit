# 实现笔记与实测基线

## M0 落地后的三个设计修正（比 paper 方案更准的部分）

### 1. 中文检索：FTS5 MATCH 表达式必须"分层 AND/OR"
方案里写的是"bigram 用 OR"，实现时发现纯 OR 精度不够：
查询 `解压工具0000` 会命中所有含「解压」的 100+ 条（因为 `0000` 在 OR 里被稀释）。

最终策略（`crates/core/src/text.rs::match_expr`）：
```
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
|---|---|---|
| 批量写入 5 万条 | 6.37 s（**7 852 条/秒**） | — |
| 批量写入 1 000 条 | 166 ms | — |
| 检索 `解压`（50k 库，命中 6250） | 21.9 ms | ≤ 30 ms @10k |
| 检索 `git`（50k 库，命中 3125） | 9.1 ms | 同上 |
| 检索 `kind:exe 串口`（50k 库） | 23.7 ms | 同上 |
| 库体积 5 万条 | 51.8 MB（≈1 KB/条） | 1 万条 < 50 MB ✅ |
| CLI 单文件（含 SQLite） | 3.2 MB | — |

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
|---|---|---|---|---|
| `C:\Windows`（跳 WinSxS） | 62 864 | 1 701 | 4.0 s | 首跑 9.0 s |
| `C:\Program Files` | 42 812 | 718 | 1.8 s | 冷缓存首次 65 s（见下） |
| `C:\Program Files (x86)` | 37 539 | 999 | 3.4 s | |
| 三根合计（单进程） | 143 215 | 3 418 | **9.2 s** | 方案目标：5 万文件 ≤ 60 s ✅ |
| **增量重扫**（同三根） | 143 215 | 0 新探测 | **7.5 s** | 全部命中指纹，0 次 PE 读取 |
| `C:\Windows\System32` 首扫 | 4 637 | 638 | 614 ms | |
| 同目录增量 | 4 637 | 0 新探测 | 70 ms | |

元数据覆盖率（638 个 System32 工具实测）：版本 **96.6%**、厂商 96%、
描述 96%、头部指纹 100%。抽样正确性：

```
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

* 图标提取（`data/icons/<key>.png`）与 `--depth` 之外的白名单/黑名单
* 失效清理：`list_by_status` / `repo::list_by_status` 已就位，阈值策略待 M2 一起定
* 61 个读/解析失败全部是无权限目录（WindowsApps 等），建议 UI 上汇总成“跳过 N 项”

## 下一步（M1.5）

1. Tauri 2 壳 + 工具型三栏 UI（左分类树 · 中虚拟滚动列表 · 右详情），深色优先
2. `Ctrl+K` 聚焦搜索；扫描进度用事件流分段推送（后端按 batch 发 event）
3. 图标提取（用 `SHGetFileInfo`，写 PNG 到 `data/icons/`）
4. 冷启 ≤ 500 ms 达标验证（1 万条库）

