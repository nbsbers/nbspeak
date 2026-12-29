# GigaEdge Enhance 资源目录

GigaEdge Enhance v1.0.0（Windows x64 ONNX）原样分发文件。

## 来源

| 项 | 值 |
| --- | --- |
| 分发包 | `gigaedge-enhance-windows-x64-onnx-v1.0.0.zip`（12,094,704 字节） |
| 分发包 URL | https://github.com/salute-developers/giga-edge-enhance/releases/download/v1.0.0/gigaedge-enhance-windows-x64-onnx-v1.0.0.zip |
| 分发包 SHA256 | `a2159f2a40abea8a28d9a7a526c902bfecf4488f999186801b3af67c7ed59cc1` |
| 模型 | `quality48` ONNX FP32（48 kHz） |
| 模型 URL | https://huggingface.co/ai-sage/GigaEdge-Enhance/resolve/main/quality48/onnx |
| `model.onnx` SHA256 | `ff227f44600ca71fb54b4902c5ebe698ce812a110c2d4b400f96d959a69dde85` |
| `config.yaml` SHA256 | `6f8fb18bd7b868d8079265c0c061778a0f5bdc55d942ae30c1c369aeaacb5309` |

## 布局

```text
bin/        fmt.dll、giga-edge-enhance.dll、onnxruntime.dll、onnxruntime_providers_shared.dll
include/    原包 include/（enhance/c_api.h 等）
lib/        giga-edge-enhance.lib、onnxruntime*.lib（导入库）
models/quality48/onnx/{config.yaml, model.onnx}
LICENSE.txt 原包 share/licenses/enhance/LICENSE.txt
checksums.sha256   本目录全部文件 SHA256
```

## 关键事实

- `giga-edge-enhance.dll` 使用动态 CRT（/MD，依赖 MSVCP140/VCRUNTIME140/UCRT）。垫片 `native/gigaedge_shim.c` 必须以 /MD 编译为独立 DLL 才能安全 `free` SDK 输出内存；Rust 侧保持 `+crt-static`。
- 错误码：`SUCCESS=0`；`1/2/3` 表示累积中（0 输出，合法）；负值为错误。
- `ProcessChunkFp` 输入采样数必须是 768 的倍数（quality48：`frame_size_ms: 32`、`frame_stride_ms: 16` @ 48 kHz）。
- `model_path` 相对值按进程 CWD 解析；运行时包装改写为绝对路径并生成临时配置，避免依赖 CWD。
- 调用顺序：`GigaEdgeEnhanceDenoiseInit` → `CreateContext` → `ProcessChunkFp` → `DestroyContext` → `DenoiseFree`。
