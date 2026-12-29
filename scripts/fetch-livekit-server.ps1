# 下载 livekit-server v1.14.1 到 tools/（zip 与 exe 均校验 SHA256）
param(
    [string]$Version = "1.14.1",
    [string]$Root = (Join-Path $PSScriptRoot "..")
)
$ErrorActionPreference = "Stop"

if ($Version -ne "1.14.1") {
    throw "仅锁定 1.14.1 的哈希；升级版本时同步更新本脚本与 README"
}
$expectedZip = "e97e314cde8907ed0a99aebca43f569f9e1ddb0a04e995c37bd04c4acf202734"
$expectedExe = "7a01a65b6bda14cc832a309998c41976a290364b2d55df5615b25af461b7a9b9"

$tools = Join-Path $Root "tools"
New-Item -ItemType Directory -Force $tools | Out-Null
$exe = Join-Path $tools "livekit-server.exe"
if ((Test-Path $exe) -and ((Get-FileHash $exe -Algorithm SHA256).Hash.ToLower() -eq $expectedExe)) {
    Write-Host "livekit-server 已存在且校验通过"
    exit 0
}

$work = Join-Path $env:TEMP "livekit-fetch"
New-Item -ItemType Directory -Force $work | Out-Null
$zipName = "livekit_${Version}_windows_amd64.zip"
$zip = Join-Path $work $zipName
$url = "https://github.com/livekit/livekit/releases/download/v$Version/$zipName"
if (-not (Test-Path $zip) -or ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLower() -ne $expectedZip)) {
    curl.exe -fsSL --retry 3 --retry-delay 2 $url -o $zip
    if ($LASTEXITCODE -ne 0) { throw "下载失败: $url" }
}
if ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLower() -ne $expectedZip) {
    throw "livekit-server zip SHA256 不匹配: $zip"
}
Expand-Archive $zip -DestinationPath $tools -Force
if (-not (Test-Path $exe) -or ((Get-FileHash $exe -Algorithm SHA256).Hash.ToLower() -ne $expectedExe)) {
    throw "livekit-server.exe SHA256 不匹配"
}
Write-Host "livekit-server v$Version 就绪: tools/livekit-server.exe"
