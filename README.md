# nbspeak

Windows 游戏连麦工具：`nbspeak-client`（Rune + LiveKit + cpal + GigaEdge 降噪）与 `nbspeak-server`（令牌签发）。

## 前置条件（Windows x64）

- Rust `1.99.1` / `x86_64-pc-windows-msvc`（`rust-toolchain.toml` 自动选择）
- Visual Studio 2022 C++ Build Tools（MSVC x64）
- CMake ≥ 3、protoc ≥ 3

```powershell
rustc --version                  # rustc 1.99.1
cargo --version                  # cargo 1.99.1
cmake --version
protoc --version
rustup target list --installed   # 包含 x86_64-pc-windows-msvc
```

## 依赖资源

```powershell
pwsh -File scripts/fetch-gigaedge.ps1        # GigaEdge 分发包 + quality48 模型（SHA256 校验）
pwsh -File scripts/fetch-livekit-server.ps1  # livekit-server 1.14.1 → tools/
```

## 本地开发栈

```powershell
.\tools\livekit-server.exe --dev --udp-port "50000-60000"   # 7880 / 7881 / UDP 50000-60000
.\target\debug\nbspeak-server.exe                            # 127.0.0.1:8787
cargo run -p nbspeak-client                                  # 客户端窗口
cargo run -p nbspeak-client -- --selfcheck                   # 无窗口依赖自检
```

## nbspeak-server

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `LIVEKIT_URL` | `ws://127.0.0.1:7880` | 仅 `ws://`/`wss://` 且带主机名 |
| `LIVEKIT_API_KEY` | `devkey` | |
| `LIVEKIT_API_SECRET` | `secret` | 只存在于服务端 |
| `BIND_ADDR` | `127.0.0.1:8787` | 合法 `SocketAddr` |

启动：`cargo run -p nbspeak-server`。非法配置或端口被占用以非零状态退出。

```powershell
# 200 → {"token":"<JWT>","url":"ws://127.0.0.1:7880"}
curl.exe -X POST "http://127.0.0.1:8787/token" -H "Content-Type: application/json" --data-binary '{"room":"开黑一队","nickname":"小明"}'

# 400 → {"error":"room 不能为空"}
curl.exe -X POST "http://127.0.0.1:8787/token" -H "Content-Type: application/json" --data-binary '{"room":"   ","nickname":"小明"}'
```

校验：`room`/`nickname` 去首尾空白后 1–32 / 1–24 字符（Unicode 标量）；非法 JSON 或缺字段返回 400。令牌 TTL 12 小时，限定房间，允许发布/订阅音频，禁止发布数据。

