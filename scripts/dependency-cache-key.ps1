# 生成 Rust 依赖缓存键：忽略工作区包自身版本号，只随实际依赖/工具链配置变化。
# 供 release.yml / warm-client-cache.yml 的 Swatinem/rust-cache 使用。
param(
    [string]$Root = (Join-Path $PSScriptRoot "..")
)
$ErrorActionPreference = "Stop"

$lockPath = Join-Path $Root "Cargo.lock"
$lock = Get-Content $lockPath -Raw
if (-not $lock) { throw "无法读取 Cargo.lock" }

# 规范化工作区包版本号，避免客户端/服务端 bump 导致缓存键变化。
$normalized = [regex]::Replace(
    $lock,
    '(?ms)(name = "nbspeak-(?:client|server)"\r?\n)version = "[^"]+"',
    '${1}version = "0"'
)

$extra = @()
foreach ($relative in @(".cargo/config.toml", "rust-toolchain.toml")) {
    $path = Join-Path $Root $relative
    if (Test-Path $path) {
        $extra += "$relative`n" + (Get-Content $path -Raw)
    }
}
$material = ($normalized + "`n" + ($extra -join "`n")).Replace("`r`n", "`n")
$bytes = [System.Text.Encoding]::UTF8.GetBytes($material)
$hash = [System.Convert]::ToHexString(
    [System.Security.Cryptography.SHA256]::HashData($bytes)
).ToLowerInvariant().Substring(0, 16)

if ($env:GITHUB_OUTPUT) {
    "value=$hash" | Out-File -Append -FilePath $env:GITHUB_OUTPUT -Encoding utf8
} else {
    Write-Output $hash
}
