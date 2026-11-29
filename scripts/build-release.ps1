<#
.SYNOPSIS
    构建发布产物：便携版 zip（CLI + GUI）
.DESCRIPTION
    1) 用 Windows npm 构建前端
    2) cargo build --release
    3) 打包 dist\toolkit-<版本>-win64-portable.zip（含两个 exe、文档、便携标记）
    4) 生成 SHA256SUMS.txt
.PARAMETER SkipBuild
    跳过编译，只重新打包（调试用）
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
#>
[CmdletBinding()]
param([switch]$SkipBuild)

$ErrorActionPreference = 'Stop'
try { chcp 65001 > $null } catch {}
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root

try {
    # 残留的 GUI 进程会锁住 target 里的 exe
    $stale = Get-Process -Name toolkit-gui -ErrorAction SilentlyContinue
    if ($stale) { $stale | Stop-Process -Force; Start-Sleep -Milliseconds 500 }

    if (-not $SkipBuild) {
        Write-Host '[1/3] 构建前端…' -ForegroundColor Cyan
        npm --prefix ui run build
        if ($LASTEXITCODE -ne 0) { throw '前端构建失败' }

        Write-Host '[2/3] 编译 release（必须带 custom-protocol，否则打出来的是 dev 模式，会去连 Vite）…' -ForegroundColor Cyan
        # --features custom-protocol 是 Tauri 2 的「发布模式」开关：
        # 没有它 tauri::is_dev() 返回 true，WebView 会去加载 devUrl 而不是内嵌资源。
        cargo build --release --features custom-protocol
        if ($LASTEXITCODE -ne 0) { throw 'cargo build 失败' }
    }

    $version = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"(.+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
    $name = "toolkit-$version-win64-portable"
    $stage = Join-Path $root "dist\$name"
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    Write-Host '[3/3] 打包…' -ForegroundColor Cyan
    Copy-Item 'target\release\toolkit.exe' $stage
    Copy-Item 'target\release\toolkit-gui.exe' $stage
    Copy-Item 'README.md' $stage
    if (Test-Path 'docs') { Copy-Item 'docs' $stage -Recurse }
    # 便携标记：数据写到 exe 同级 data\（见 docs/01 §5.1）
    New-Item -ItemType File -Path (Join-Path $stage 'toolbox.portable') | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $stage 'data') | Out-Null

    $zip = Join-Path $root "dist\$name.zip"
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Compress-Archive -Path "$stage\*" -DestinationPath $zip -CompressionLevel Optimal

    # 校验和
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    $sums = Join-Path $root 'dist\SHA256SUMS.txt'
    "$hash  $name.zip" | Set-Content -Path $sums -Encoding ascii

    # 仓库内分发副本：GitHub 的附件上传走 uploads.github.com，在只能经加速器上网的
    # 机器上会 502，所以同时把产物放进 packages/，用 raw 链接直接下载（见 packages/README.md）
    $pkgDir = Join-Path $root 'packages'
    New-Item -ItemType Directory -Force -Path $pkgDir | Out-Null
    Copy-Item $zip $pkgDir -Force
    Copy-Item $sums $pkgDir -Force

    $sizeMb = [math]::Round((Get-Item $zip).Length / 1MB, 1)
    Write-Host ''
    Write-Host "✔ 产物：$zip（$sizeMb MB）" -ForegroundColor Green
    Write-Host "  SHA256：$hash"
    Write-Host "  内容：toolkit.exe + toolkit-gui.exe + README.md + docs/ + toolbox.portable"
    Write-Host "  已同步到包仓目录：packages\$name.zip（供仓库内 raw 下载分发）"
    Write-Host ''
    Write-Host '提示：GUI 依赖系统 WebView2（Win10 1903+ / Win11 自带；缺失需装 Bootstrapper）。' -ForegroundColor DarkGray
}
finally {
    Pop-Location
}
