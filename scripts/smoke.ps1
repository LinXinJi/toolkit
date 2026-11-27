<#
.SYNOPSIS
    toolkit 自动化冒烟验收（无需人工交互，逐项打印 PASS/FAIL）
.DESCRIPTION
    在 target\acceptance\ 下建一套独立的临时数据目录与夹具，绝不碰你的真实数据。
    任何一项失败都会以非 0 退出码结束。
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\smoke.ps1
    powershell -ExecutionPolicy Bypass -File scripts\smoke.ps1 -Keep
#>
[CmdletBinding()]
param(
    # 保留临时目录，方便自己进去看数据库和快照
    [switch]$Keep
)

$ErrorActionPreference = 'Stop'
# 中文输出在 GBK 控制台会乱码，尽量切到 UTF-8（失败也不影响逻辑）
try { chcp 65001 > $null } catch {}
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}

$root = Split-Path -Parent $PSScriptRoot
$exe  = Join-Path $root 'target\release\toolkit.exe'
if (-not (Test-Path $exe)) { $exe = Join-Path $root 'target\debug\toolkit.exe' }
if (-not (Test-Path $exe)) {
    Write-Host "找不到 toolkit.exe，先执行：cargo build --release" -ForegroundColor Red
    exit 2
}

$work = Join-Path $root 'target\acceptance'
if (Test-Path $work) { Remove-Item -Recurse -Force $work }
$data = Join-Path $work 'data'
$fx   = Join-Path $work 'fixtures'
New-Item -ItemType Directory -Force -Path $data, $fx | Out-Null

# ── 夹具：两个可执行文件 + 一个含机密的配置 + 一个普通配置 ──
Copy-Item $exe (Join-Path $fx 'demo.exe')
Copy-Item $exe (Join-Path $fx 'scanned.exe')
$cfgPath = Join-Path $fx 'settings.json'
Set-Content -Path $cfgPath -Value "{`n  `"theme`": `"dark`",`n  `"api_key`": `"sk-ACCEPT-TEST-1234`"`n}" -Encoding UTF8
Set-Content -Path (Join-Path $fx 'plain.ini') -Value "level=info" -Encoding UTF8

$script:pass = 0
$script:fail = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) {
        $script:pass++
        Write-Host ("  PASS  " + $name) -ForegroundColor Green
    } else {
        $script:fail++
        Write-Host ("  FAIL  " + $name) -ForegroundColor Red
        if ($detail) { Write-Host ("        → " + ($detail -replace "`n", " ").Substring(0, [Math]::Min(220, ($detail -replace "`n", " ").Length))) -ForegroundColor DarkGray }
    }
}
# 统一带 --data-dir 调用；PowerShell 的 @ 展开只能作用于单个数组，所以先拼好
function TkData {
    param([string[]]$tkArgs)
    $all = @('--data-dir', $data) + $tkArgs
    # native 程序的 stderr 会被 PS 当成 error record，临时降级避免误触发 Stop
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $out = (& $exe @all 2>&1 | Out-String) } finally { $ErrorActionPreference = $prev }
    $out
}

Write-Host "`n=== 0. 便携模式与介质判定 ===" -ForegroundColor Cyan
$doc = TkData @('doctor')
Check 'doctor 能打开库并报出模式' ($doc -match 'portable|installed|overridden') $doc
Check 'schema 版本为 v3' ($doc -match 'schema\s+v3') $doc
Check 'journal 决策已落库' ($doc -match 'journal=(WAL|TRUNCATE)') $doc
Check '数据目录在指定位置' ($doc -match [regex]::Escape($data)) $doc

Write-Host "`n=== 1. 写入 / 重启持久性 / 中文检索 ===" -ForegroundColor Cyan
$demo = TkData @('demo', '-c', '1000')
Check 'demo 写入 1000 条' ($demo -match '写入 1000 条') $demo
$stats = TkData @('stats')
Check '新进程能读回 1000 条（持久化）' ($stats -match '1000') $stats
$hit = TkData @('search', '解压', '-l', '5')
Check '中文 2 字检索有结果' ($hit -match '解压工具') $hit
$dsl = TkData @('search', 'kind:exe 数据库', '-l', '3')
Check 'DSL 过滤可用' ($dsl -match '数据库管理器') $dsl

Write-Host "`n=== 2. 扫描只产生草稿（铁律 A）===" -ForegroundColor Cyan
$scan = TkData @('scan', $fx)
Check '扫描报出待确认条数' ($scan -match '待确认') $scan
$pendingBefore = if ($scan -match '待确认\s+(\d+)') { [int]$Matches[1] } else { -1 }
Check '扫描产物落为草稿（待确认 > 0）' ($pendingBefore -gt 0) "待确认=$pendingBefore"
$vis = TkData @('search', 'scanned')
Check '草稿不出现在默认搜索里' ($vis -match '无结果') $vis

Write-Host "`n=== 3. 审核队列 ===" -ForegroundColor Cyan
$acc = TkData @('review', '--accept-all')
Check '批量确认成功' ($acc -match '已确认') $acc
$vis2 = TkData @('search', 'scanned', '-l', '5')
Check '确认后可见' ($vis2 -match 'scanned') $vis2
$doc2 = TkData @('doctor')
Check '确认后待确认归零' ($doc2 -match '待确认 0') $doc2

Write-Host "`n=== 4. 配置管理：登记 / 掩码 / 快照 / diff / 还原 ===" -ForegroundColor Cyan
$tid = $null
if ($vis2 -match '#?(\d+)\s+cli.*scanned') { $tid = $Matches[1] }
if (-not $tid) { $tid = ($vis2 | Select-String -Pattern '^\s*(\d+)' -AllMatches).Matches[0].Groups[1].Value }
$add = TkData @('config', 'add', "$tid", $cfgPath, '--label', '验收')
Check '登记配置文件' ($add -match '已登记') $add
$cid = if ($add -match '#(\d+)') { $Matches[1] } else { '1' }

$show = TkData @('config', 'show', $cid)
Check '敏感内容被掩码' (($show -match '已掩码') -and ($show -notmatch 'sk-ACCEPT-TEST-1234')) $show
Check '非敏感内容原样保留' ($show -match 'theme') $show

$snap = TkData @('config', 'snapshot', $cid, '--note', '验收基线')
Check '创建快照' ($snap -match '已创建快照') $snap
Check '快照文件真的落到 data/configs' (Test-Path (Join-Path $data 'configs')) 'target\acceptance\data\configs 不存在'

Set-Content -Path $cfgPath -Value "{`n  `"theme`": `"light`",`n  `"api_key`": `"sk-ACCEPT-TEST-1234`"`n}" -Encoding UTF8
$diff = TkData @('config', 'diff', $cid)
Check 'diff 能看出改动' (($diff -match 'theme') -and ($diff -match 'dark') -and ($diff -match 'light')) $diff
Check 'diff 里不出现明文密钥' ($diff -notmatch 'sk-ACCEPT-TEST-1234') $diff

$sid = if ($snap -match '#(\d+)') { $Matches[1] } else { '1' }
$rst = TkData @('config', 'restore', $cid, $sid)
Check '还原成功' ($rst -match '已还原') $rst
Check '还原前自动留了兜底快照' ($rst -match '快照#') $rst
$now = Get-Content $cfgPath -Raw
Check '文件内容确实还原了' ($now -match 'dark') $now

Write-Host "`n=== 5. 备份与库健康 ===" -ForegroundColor Cyan
$bk = TkData @('backup')
Check '备份生成非空快照' ($bk -match '已备份') $bk

Write-Host "`n=== 6. 交互向导（用管道喂输入，验证"取消不写库"）===" -ForegroundColor Cyan
$before = (TkData @('stats')) -replace '\s+', ' '
$cancelIn = "`n`n`n`n`n`n`n`n`n`n`n`n`n`n"
$cancelIn | & $exe --data-dir $data add (Join-Path $fx 'demo.exe') 2>&1 | Out-Null
$after = (TkData @('stats')) -replace '\s+', ' '
Check 'EOF/取消时库内条数不变' ($before -eq $after) "before=$before after=$after"

Write-Host ""
Write-Host ("通过 {0} 项，失败 {1} 项" -f $script:pass, $script:fail) -ForegroundColor $(if ($script:fail -eq 0) { 'Green' } else { 'Red' })
Write-Host "临时数据目录：$data"
if (-not $Keep) {
    Write-Host "（加 -Keep 可保留该目录以便自己翻看数据库/快照）"
}
if ($script:fail -eq 0) {
    Write-Host "`n冒烟验收通过。手工交互部分见 docs/05-acceptance.md" -ForegroundColor Green
    exit 0
} else {
    Write-Host "`n有失败项，请把上面的输出发我" -ForegroundColor Red
    exit 1
}
