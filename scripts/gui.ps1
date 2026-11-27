<#
.SYNOPSIS
    一条命令打开 Toolkit 图形界面
.DESCRIPTION
    Tauri 的 debug 构建会去连 http://localhost:1420（Vite 开发服务器）。
    这个脚本负责把这些琐事处理掉：缺依赖就装、缺 dist 就构建、按需起 Vite、
    退出时清理后台进程。
.PARAMETER Release
    用 release 构建 + ui/dist，不需要 Vite（更接近最终产物，首次编译较慢）
.PARAMETER Force
    强制重新构建前端
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\gui.ps1
    powershell -ExecutionPolicy Bypass -File scripts\gui.ps1 -Release
#>
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
try { chcp 65001 > $null } catch {}
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
$vite = $null

try {
    # 残留的 GUI 进程会锁住 target\debug\toolkit-gui.exe，
    # 让 cargo 直接报「拒绝访问 (os error 5)」——先清掉
    $stale = Get-Process -Name toolkit-gui -ErrorAction SilentlyContinue
    if ($stale) {
        Write-Host ("关闭残留 GUI 进程 " + $stale.Count + " 个（否则 cargo 会报拒绝访问）…") -ForegroundColor Yellow
        $stale | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 600
    }

    if (-not (Test-Path 'ui\node_modules')) {
        Write-Host '安装前端依赖（首次较慢，约 1~4 分钟）…' -ForegroundColor Cyan
        npm --prefix ui install
        if ($LASTEXITCODE -ne 0) { throw 'npm install 失败' }
    }

    $needBuild = $Release -or $Force -or -not (Test-Path 'ui\dist\index.html')
    if ($needBuild) {
        Write-Host '构建前端…' -ForegroundColor Cyan
        npm --prefix ui run build
        if ($LASTEXITCODE -ne 0) { throw '前端构建失败' }
    }

    if ($Release) {
        Write-Host '启动 GUI（release，使用 ui\dist，无需 Vite）…' -ForegroundColor Green
        cargo run --release -p toolkit-gui
    }
    else {
        Write-Host '启动 Vite 开发服务器…' -ForegroundColor Cyan
        $vite = Start-Process -PassThru -FilePath 'npm.cmd' `
            -ArgumentList '--prefix', 'ui', 'run', 'dev' `
            -WorkingDirectory $root -WindowStyle Hidden

        $ready = $false
        for ($i = 0; $i -lt 60; $i++) {
            try {
                $r = Invoke-WebRequest -Uri 'http://127.0.0.1:1420' -TimeoutSec 1 -UseBasicParsing
                if ($r.StatusCode -eq 200) { $ready = $true; break }
            }
            catch { Start-Sleep -Milliseconds 500 }
        }
        if (-not $ready) {
            throw 'Vite 在 30 秒内没有就绪（端口 1420 无响应）。可改用 -Release 跳过开发服务器。'
        }
        Write-Host 'Vite 就绪，启动 GUI（关窗口即可退出）…' -ForegroundColor Green
        cargo run -p toolkit-gui
    }
}
finally {
    if ($vite) {
        # 连同 npm 子进程一起收掉，避免端口 1420 被占住。
        # taskkill 在"进程已自己退出"时会返回非 0 并在 PS 5.1 下抛 NativeCommandError，
        # 这里临时降级并吞掉输出——它只是个清理动作，不是错误。
        $prev = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try { & taskkill /PID $vite.Id /T /F 2>&1 | Out-Null } catch {}
        $ErrorActionPreference = $prev
        Write-Host '已关闭 Vite。' -ForegroundColor DarkGray
    }
    Pop-Location
}
