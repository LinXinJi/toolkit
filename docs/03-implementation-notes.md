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

## 下一步（M1）待办

1. `crates/probe`：PE 头解析（arch / subsystem / `VS_FIXEDFILEINFO` 版本）—— 只读前 4KB
2. `crates/discover`：目录扫描器 + `file_cache` 增量指纹 + 进度事件流
3. 图标提取 → `data/icons/<key>.png`（不存 BLOB）
4. M1.5 Tauri 2 壳 + 工具型三栏 UI（虚拟滚动 + `Ctrl+K` 聚焦搜索）
5. 扫描性能验证：5 万 PE 文件 ≤ 60 s（rayon 并行 + 有界通道背压）
