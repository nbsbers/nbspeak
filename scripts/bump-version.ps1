<#
.SYNOPSIS
  手动 bump workspace 版本号（Cargo.toml + Cargo.lock），打印提交与打 tag 步骤。

.DESCRIPTION
  发版流程（仅 main 分支，手动 bump）：
    1. pwsh -File scripts/bump-version.ps1 -Version 0.2.0
    2. git add Cargo.toml Cargo.lock && git commit -m "chore(release): v0.2.0"
    3. git tag v0.2.0 && git push origin main --tags
  推送 tag 后 .github/workflows/release.yml 会校验版本一致、构建产物并创建 GitHub Release。

.PARAMETER Version
  目标版本号，必须为 X.Y.Z 形式（不带 v 前缀）。

.PARAMETER NoCommitHint
  只改文件，不打印后续 git 步骤提示。
#>
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [switch]$NoCommitHint
)
$ErrorActionPreference = "Stop"

if ($Version -notmatch '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$') {
    throw "版本号必须是 X.Y.Z（不带 v 前缀），例如 0.2.0"
}

$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$cargoToml = Join-Path $root "Cargo.toml"
$content = [System.IO.File]::ReadAllText($cargoToml)

# 只替换 [workspace.package] 下的顶层 `version = "..."`（各成员使用 version.workspace = true，不会被匹配）
$pattern = '(?m)^(\[workspace\.package\][\s\S]*?^version = ")[^"]+(")'
if ($content -notmatch $pattern) { throw "Cargo.toml 中未找到 [workspace.package] 的 version 字段" }
$updated = [regex]::Replace($content, $pattern, "`${1}$Version`${2}", 1)
if ($updated -eq $content -and $content -match "(?m)^version = `"$([regex]::Escape($Version))`"$") {
    Write-Host "Cargo.toml 已是版本 $Version"
} else {
    [System.IO.File]::WriteAllText($cargoToml, $updated, [System.Text.UTF8Encoding]::new($false))
    Write-Host "已更新 Cargo.toml → $Version"
}

# 刷新 Cargo.lock 中 workspace 成员的版本（不联网、不编译）
Push-Location $root
try {
    cargo update --workspace --offline 2>$null
    if ($LASTEXITCODE -ne 0) { cargo update --workspace | Out-Null }
} finally {
    Pop-Location
}
Write-Host "已刷新 Cargo.lock"

if (-not $NoCommitHint) {
    Write-Host ""
    Write-Host "下一步："
    Write-Host "  git add Cargo.toml Cargo.lock"
    Write-Host "  git commit -m `"chore(release): v$Version`""
    Write-Host "  git tag v$Version"
    Write-Host "  git push origin main --tags"
}
