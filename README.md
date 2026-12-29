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

## 构建与打包

token 服务地址由客户端内置（加入页不输入）：本地开发默认 `http://127.0.0.1:8787`，可用运行时环境变量 `NBSPEAK_TOKEN_URL` 覆盖；发布构建通过同名环境变量注入线上地址，CI 发布工作流从仓库 Variable `NBSPEAK_TOKEN_URL` 读取。

```powershell
# 发布构建（生成可执行文件、垫片与模型到 target/release/）
cargo build --release -p nbspeak-client

# 打包 Windows 发布包 → target/bundle/nbspeak-client-windows-x86_64{,.zip}
rune bundle -p nbspeak-client --name nbspeak --id com.nbspeak.client --format win-dir,win-zip `
  --resource "crates/nbspeak-client/resources/gigaedge/bin/giga-edge-enhance.dll:giga-edge-enhance.dll" `
  --resource "crates/nbspeak-client/resources/gigaedge/bin/onnxruntime.dll:onnxruntime.dll" `
  --resource "crates/nbspeak-client/resources/gigaedge/bin/onnxruntime_providers_shared.dll:onnxruntime_providers_shared.dll" `
  --resource "crates/nbspeak-client/resources/gigaedge/bin/fmt.dll:fmt.dll" `
  --resource "target/release/gigaedge_shim.dll:gigaedge_shim.dll" `
  --resource "crates/nbspeak-client/resources/gigaedge/models:models" `
  --resource "crates/nbspeak-client/resources/gigaedge/LICENSE.txt:LICENSE.txt"
```

解压发布包后直接运行 `nbspeak-client.exe`（DLL 与 `models/` 需与 exe 同目录）。

## 已知限制

- 无回声消除：外放会产生回声，请使用耳机。
- 无账号与好友系统。
- 仅限可信局域网 / 内网：`POST /token` 无鉴权，`livekit-server --dev` 使用固定开发密钥。
- 不做视频、文字聊天、屏幕共享、录音、按键说话、设备选择器、独占模式、公网 TLS/TURN 部署与令牌刷新。

## 音频与降级

- 使用系统默认输入/输出设备（WASAPI 共享模式）；无回声消除，请使用耳机。
- 降噪资源位于 `crates/nbspeak-client/resources/gigaedge/`（布局与校验见该目录 README）。
- 降噪不可用（模型缺失、初始化失败或处理出错）时自动降级为原始麦克风直通，并在房间页提示“降噪不可用”。
- 麦克风或输出设备不可用时显示可读警告，仍可留在房间收听或发送。

## 端到端验收（本机双客户端）

1. 按「本地开发栈」启动 livekit-server 与 nbspeak-server。
2. 启动两个客户端（`cargo run -p nbspeak-client` 或发布包 exe 两份），用不同昵称加入同一房间。
3. 检查项：
   - [ ] 双方成员列表互见，本机带“我”标识
   - [ ] 说话时双方列表出现说话高亮，停止后取消
   - [ ] 高于门限的语音互相可听，低于门限听不到
   - [ ] 持续说话 300ms 保持期内不截断词尾
   - [ ] 点击静音后队友看到静音标记且完全听不到，取消静音恢复
   - [ ] 成员加入 / 离开实时反映
   - [ ] 离开后可重新加入并恢复发送
4. 自动验证：`cargo test --workspace`（含双会话、轨道订阅、播放混音、重连集成测试）。

## 局域网与降级验收

- 第二台机器：以 `NBSPEAK_TOKEN_URL=http://<主机局域网IP>:8787` 启动客户端（或使用注入该地址的构建）；主机 `nbspeak-server` 设 `BIND_ADDR=0.0.0.0:8787`、`LIVEKIT_URL=ws://<局域网IP>:7880`，防火墙放行 `7880/7881/8787/tcp` 与 `50000-60000/udp`。
- 降级路径：
  - 改名 `models/quality48/onnx` 目录 → 房间页显示“降噪不可用”，仍可通话；
  - 禁用默认输出设备 → 显示“输出设备不可用”，仍可发送；
  - 占用 `8787` 端口 → 停留加入页并显示可读错误，可重试。
- 排查：
  - `curl http://<IP>:8787/token` 无响应 → 检查 `BIND_ADDR` 与防火墙；
  - 拿到令牌但连不上媒体服务 → 检查 `LIVEKIT_URL` 是否为客户端可达地址、`7880/7881/50000-60000` 是否放行；
  - 客户端提示无法连接 token 服务 → 检查服务是否启动及地址端口。

## 安全

- `POST /token` 无鉴权，仅限可信局域网 / 内网。
- 默认只监听 `127.0.0.1:8787`，对外需显式设置 `BIND_ADDR`。
- `LIVEKIT_API_SECRET` 不进入客户端、响应、错误或日志。
- `livekit-server --dev` 使用固定开发密钥，不适合公网部署。
