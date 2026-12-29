# 手动 bump workspace 版本号（Cargo.toml + Cargo.lock）。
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

# 仅替换 [workspace.package] 下的 version（成员用 version.workspace = true）
$pattern = '(?m)^(\[workspace\.package\][\s\S]*?^version = ")[^"]+(")'
if ($content -notmatch $pattern) { throw "Cargo.toml 中未找到 [workspace.package] 的 version 字段" }
$updated = [regex]::Replace($content, $pattern, "`${1}$Version`${2}", 1)
if ($updated -eq $content -and $content -match "(?m)^version = `"$([regex]::Escape($Version))`"$") {
    Write-Host "Cargo.toml 已是版本 $Version"
} else {
    [System.IO.File]::WriteAllText($cargoToml, $updated, [System.Text.UTF8Encoding]::new($false))
    Write-Host "已更新 Cargo.toml → $Version"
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
    Write-Host "  git add Cargo.toml Cargo.lock"
    Write-Host "  git commit -m `"chore(release): v$Version`""
    Write-Host "  git tag v$Version"
    Write-Host "  git push origin main --tags"
}
