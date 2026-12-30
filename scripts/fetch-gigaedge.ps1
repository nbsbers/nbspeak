# 下载 GigaEdge Enhance v1.0.0 ONNX 分发包与 quality48 模型（SHA256 校验）到
# crates/nbspeak-client/resources/gigaedge/。
# 国内网络：-HfBase https://hf-mirror.com/ai-sage/GigaEdge-Enhance/resolve/main
param(
    [string]$HfBase = "https://huggingface.co/ai-sage/GigaEdge-Enhance/resolve/main",
    [string]$Root = (Join-Path $PSScriptRoot "..")
)
$ErrorActionPreference = "Stop"

$res = Join-Path $Root "crates/nbspeak-client/resources/gigaedge"
$work = Join-Path $env:TEMP "gigaedge-fetch"
New-Item -ItemType Directory -Force $work | Out-Null

function Get-PinnedFile {
    param([string]$Url, [string]$Dest, [string]$ExpectedSha256)
    if (Test-Path $Dest) {
        if ((Get-FileHash $Dest -Algorithm SHA256).Hash.ToLower() -eq $ExpectedSha256) {
            Write-Host "已存在且校验通过: $(Split-Path $Dest -Leaf)"
            return
        }
        Remove-Item -Force $Dest
    }
    curl.exe -fsSL --retry 3 --retry-delay 2 $Url -o $Dest
    if ($LASTEXITCODE -ne 0) { throw "下载失败: $Url" }
    $actual = (Get-FileHash $Dest -Algorithm SHA256).Hash.ToLower()
    if ($actual -ne $ExpectedSha256) {
        throw "SHA256 不匹配: $Dest`n  期望 $ExpectedSha256`n  实际 $actual"
    }
    Write-Host "下载并校验通过: $(Split-Path $Dest -Leaf)"
}

$zipOnnx = Join-Path $work "gigaedge-enhance-windows-x64-onnx-v1.0.0.zip"
Get-PinnedFile "https://github.com/salute-developers/giga-edge-enhance/releases/download/v1.0.0/gigaedge-enhance-windows-x64-onnx-v1.0.0.zip" $zipOnnx "a2159f2a40abea8a28d9a7a526c902bfecf4488f999186801b3af67c7ed59cc1"

$qualityDir = Join-Path $res "models/quality48/onnx"
New-Item -ItemType Directory -Force $qualityDir | Out-Null
Get-PinnedFile "$HfBase/quality48/onnx/config.yaml" (Join-Path $qualityDir "config.yaml") "6f8fb18bd7b868d8079265c0c061778a0f5bdc55d942ae30c1c369aeaacb5309"
Get-PinnedFile "$HfBase/quality48/onnx/model.onnx" (Join-Path $qualityDir "model.onnx") "ff227f44600ca71fb54b4902c5ebe698ce812a110c2d4b400f96d959a69dde85"

foreach ($d in "models/hybrid48", "models/quality48/tflite", "models/hybrid48/onnx", "models/hybrid48/tflite") {
    $extra = Join-Path $res $d
    if (Test-Path $extra) { Remove-Item -Recurse -Force $extra }
}

$unpackedOnnx = Join-Path $work "unpacked-onnx"
if (Test-Path $unpackedOnnx) { Remove-Item -Recurse -Force $unpackedOnnx }
Expand-Archive $zipOnnx -DestinationPath $unpackedOnnx -Force

foreach ($d in "include", "lib", "bin") {
    $dest = Join-Path $res $d
    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
}
Copy-Item -Recurse "$unpackedOnnx/include" "$res/include"
New-Item -ItemType Directory -Force "$res/lib" | Out-Null
Copy-Item "$unpackedOnnx/lib/*.lib" "$res/lib/"
New-Item -ItemType Directory -Force "$res/bin/onnx" | Out-Null
Copy-Item "$unpackedOnnx/bin/*.dll" "$res/bin/onnx/"
Copy-Item "$unpackedOnnx/share/licenses/enhance/LICENSE.txt" "$res/LICENSE.txt" -Force

$fail = 0
$total = 0
foreach ($line in (Get-Content "$res/checksums.sha256")) {
    if (-not $line.Trim()) { continue }
    $hash, $rel = $line -split "  ", 2
    $total++
    $path = Join-Path $res $rel
    if (-not (Test-Path $path)) {
        Write-Host "缺失: $rel"
        $fail++
    } elseif ((Get-FileHash $path -Algorithm SHA256).Hash.ToLower() -ne $hash) {
        Write-Host "不匹配: $rel"
        $fail++
    }
}
if ($fail -gt 0) { throw "GigaEdge 资源校验失败（$fail 项）" }
Write-Host "GigaEdge 资源就绪：$total 个文件校验通过"
