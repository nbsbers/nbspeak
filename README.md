# nbspeak

Windows 游戏连麦工具：`nbspeak-client`（Rune + LiveKit + cpal + GigaEdge 降噪）与 `nbspeak-server`（设备身份、域/频道与令牌签发）。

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
pwsh -File scripts/fetch-gigaedge.ps1        # GigaEdge ONNX 分发包 + quality48 模型（SHA256 校验）
pwsh -File scripts/fetch-livekit-server.ps1  # livekit-server 1.14.1 → tools/
```

## 本地开发栈

```powershell
.\tools\livekit-server.exe --dev --udp-port "50000-60000"   # 7880 / 7881 / UDP 50000-60000
.\target\debug\nbspeak-server.exe                            # 127.0.0.1:8787，默认 DATA_DIR=data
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
| `DATA_DIR` | `data` | SQLite 数据目录（`nbspeak.db`，自动迁移） |
| `UPDATE_DIR` | `/var/lib/nbspeak/releases` | 客户端更新清单与产物目录 |
| `STUN_URLS` | 空 | 逗号分隔的 `stun:主机:端口` 列表，每项必须为合法 `stun:` URL 且含主机与端口；非法时启动失败 |
| `STUN_BIND_ADDR` | 未设置（不监听） | 可选 UDP `SocketAddr`，设置后在该地址提供 RFC 5389 STUN Binding 服务 |

启动：`cargo run -p nbspeak-server`。非法配置、数据库无法打开、HTTP 或 STUN UDP 地址绑定失败以非零状态退出。

```powershell
# 注册设备身份 → 200 {"user_id":"...","nickname":"小明","token":"..."}
curl.exe -X POST "http://127.0.0.1:8787/identity/register" -H "Content-Type: application/json" --data-binary '{"nickname":" 小明 "}'

# 查询 / 修改昵称 / 撤销凭证（Bearer）
curl.exe "http://127.0.0.1:8787/identity/me" -H "Authorization: Bearer <token>"
curl.exe -X PATCH "http://127.0.0.1:8787/identity/me" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"nickname":"新昵称"}'
curl.exe -X DELETE "http://127.0.0.1:8787/identity/me" -H "Authorization: Bearer <token>"

# 创建域 / 列出已加入域 / 邀请码加入 / 域详情
curl.exe -X POST "http://127.0.0.1:8787/domains" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"name":"开黑基地"}'
curl.exe "http://127.0.0.1:8787/domains" -H "Authorization: Bearer <token>"
curl.exe -X POST "http://127.0.0.1:8787/domains/join" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"invite_code":"<invite_code>"}'
curl.exe "http://127.0.0.1:8787/domains/<domain_id>" -H "Authorization: Bearer <token>"

# 域管理 / 频道管理（仅域主）
curl.exe -X PATCH "http://127.0.0.1:8787/domains/<domain_id>" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"name":"新域名"}'
curl.exe -X POST "http://127.0.0.1:8787/domains/<domain_id>/invite/rotate" -H "Authorization: Bearer <token>"
curl.exe -X DELETE "http://127.0.0.1:8787/domains/<domain_id>" -H "Authorization: Bearer <token>"
curl.exe -X POST "http://127.0.0.1:8787/domains/<domain_id>/leave" -H "Authorization: Bearer <token>"
curl.exe -X POST "http://127.0.0.1:8787/domains/<domain_id>/channels" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"name":"大厅"}'
curl.exe -X PATCH "http://127.0.0.1:8787/channels/<channel_id>" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"name":"主队"}'
curl.exe -X DELETE "http://127.0.0.1:8787/channels/<channel_id>" -H "Authorization: Bearer <token>"

# 200 → {"url":"ws://127.0.0.1:7880","token":"<JWT>","ice_servers":[{"urls":["stun:stun.example.com:3478"]}]}（未配置 STUN_URLS 时 ice_servers 为 []）
curl.exe -X POST "http://127.0.0.1:8787/token" -H "Authorization: Bearer <token>" -H "Content-Type: application/json" --data-binary '{"channel_id":"<channel_id>"}'

# 401（旧版匿名请求）→ {"error":"..."}
curl.exe -X POST "http://127.0.0.1:8787/token" -H "Content-Type: application/json" --data-binary '{"room":"开黑一队","nickname":"小明"}'
```

校验：昵称去首尾空白后 1–24 字符，域名/频道名 1–32 字符（Unicode 标量）；非法 JSON 或缺字段返回 400。令牌 TTL 12 小时，限定 `channel_id` 房间，稳定 `identity = user_id`，显示名来自用户资料，允许发布/订阅音频、允许发布数据（用于同频道屏幕共享信令）。注册、加入域与令牌接口按 IP 限流。

生产部署：`DATA_DIR=/var/lib/nbspeak/data` 写入 `/etc/nbspeak/server.env`；quadlet 挂载 `/var/lib/nbspeak/data` 可写卷（`deploy/nbspeak-server.container`），首次部署需在主机创建该目录、更新 `/etc/containers/systemd/nbspeak-server.container` 并执行 `systemctl daemon-reload`。对外提供 STUN 时配置 `STUN_URLS`（如 `stun:<服务器公网 IP>:3478`）与 `STUN_BIND_ADDR=0.0.0.0:3478`，并在阿里云安全组放行入方向 UDP 3478（同时确认主机防火墙放行）；`STUN_BIND_ADDR` 未设置时不监听 UDP。
