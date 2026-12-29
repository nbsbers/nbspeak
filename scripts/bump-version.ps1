# 手动 bump 客户端或服务端版本号（Cargo.toml + Cargo.lock）。
# 例：bump-version.ps1 -Package client -Version 0.2.0 → commit → git tag client-v0.2.0 → push --tags
param(
    [Parameter(Mandatory = $true)][ValidateSet("client", "server")][string]$Package,
    [Parameter(Mandatory = $true)][string]$Version,
    [switch]$NoCommitHint
)
$ErrorActionPreference = "Stop"

if ($Version -notmatch '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$') {
    throw "版本号必须是 X.Y.Z（不带 v 前缀），例如 0.2.0"
}

$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$crate = "nbspeak-$Package"
$manifest = Join-Path $root "crates/$crate/Cargo.toml"
$content = [System.IO.File]::ReadAllText($manifest)

# 仅替换该 crate [package] 下的 version
$pattern = '(?m)^(\[package\][\s\S]*?^version = ")[^"]+(")'
if ($content -notmatch $pattern) { throw "$manifest 中未找到 [package] 的 version 字段" }
$updated = [regex]::Replace($content, $pattern, "`${1}$Version`${2}", 1)
if ($updated -eq $content -and $content -match "(?m)^version = `"$([regex]::Escape($Version))`"$") {
    Write-Host "$crate 已是版本 $Version"
} else {
    [System.IO.File]::WriteAllText($manifest, $updated, [System.Text.UTF8Encoding]::new($false))
    Write-Host "已更新 $crate → $Version"
}

Push-Location $root
try {
    cargo update --workspace --offline 2>$null
    if ($LASTEXITCODE -ne 0) { cargo update --workspace | Out-Null }
} finally {
    Pop-Location
}
Write-Host "已刷新 Cargo.lock"

if (-not $NoCommitHint) {
    $tag = "$Package-v$Version"
    Write-Host "  git add Cargo.lock crates/$crate/Cargo.toml"
    Write-Host "  git commit -m `"chore(release): $tag`""
    Write-Host "  git tag $tag"
    Write-Host "  git push origin main --tags"
}
