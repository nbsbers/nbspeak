# nbspeak

Windows 游戏连麦工具：加入语音房间、降噪后按声音门限发送麦克风、听到队友、静音与离开。
由 `nbspeak-client`（Rune 界面 + LiveKit + cpal + GigaEdge 降噪）与 `nbspeak-server`（令牌签发）组成。

## 前置条件（开发环境）

构建本仓库需要以下工具，全部为 Windows x64 环境：

| 工具 | 版本要求 | 说明 |
| --- | --- | --- |
| Rust | `1.99.1`（`x86_64-pc-windows-msvc`） | 通过 [rustup](https://rustup.rs) 安装并锁定，仓库内 `rust-toolchain.toml` 会自动选用该版本 |
| Visual Studio C++ Build Tools | VS 2022，含 "Desktop development with C++"（MSVC x64/x86 生成工具） | Rust MSVC 工具链与 C 垫片编译所需 |
| CMake | 3.x 及以上 | 原生依赖构建所需 |
| protoc | 3.x 及以上 | protobuf 代码生成所需 |
| livekit-server | `1.14.1`（开发验证用） | 本地媒体服务，MVP 以 `--dev` 模式运行（见下文"本地开发栈"） |

### 环境检查命令

逐条运行以下命令，输出与期望一致即环境就绪：

```powershell
# 必须显示 rustc 1.99.1
rustc --version
# 期望：rustc 1.99.1 (… )

cargo --version
# 期望：cargo 1.99.1 (… )

cmake --version
# 期望：cmake version 3.x 及以上

protoc --version
# 期望：libprotoc 3.x 及以上

# 已安装目标列表必须包含 x86_64-pc-windows-msvc
rustup target list --installed
# 期望包含：x86_64-pc-windows-msvc
```

若 `rustc --version` 不是 `1.99.1`，执行：

```powershell
rustup toolchain install 1.99.1-x86_64-pc-windows-msvc
rustup default 1.99.1-x86_64-pc-windows-msvc
```

## 工程结构

```text
crates/
  nbspeak-client/   # Windows 桌面客户端（Rune UI、LiveKit 会话、cpal 音频、GigaEdge 降噪）
  nbspeak-server/   # POST /token 令牌签发服务（axum）
openspec/           # OpenSpec 变更与规格文档
```

## 本地开发栈

### 本地开发栈启动顺序

三个终端按以下顺序启动（全新终端逐条执行，无报错即栈就绪）：

```powershell
# 终端 1：本地媒体服务（HTTP/WebSocket 7880，TCP fallback 7881，UDP 50000-60000）
.\tools\livekit-server.exe --dev --udp-port "50000-60000"
# 期望日志：dev 模式提示，监听 7880/7881

# 终端 2：令牌签发服务（监听 127.0.0.1:8787）
.\target\debug\nbspeak-server.exe
# 期望输出：nbspeak-server 监听 127.0.0.1:8787（LiveKit: ws://127.0.0.1:7880）

# 终端 3：客户端（打开加入页窗口）
cargo run -p nbspeak-client
```

客户端界面入口与上述服务一致：加入页的 token 服务地址默认 `http://127.0.0.1:8787`，无需改动即可连通本栈。

辅助命令（不开窗口，验证原生依赖链接）：

```powershell
cargo run -p nbspeak-client -- --selfcheck
```

（占位：UI 会话流程的双客户端验收步骤将在任务 7.1 完成后补全。）

### `nbspeak-server`（令牌签发服务）

#### 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `LIVEKIT_URL` | `ws://127.0.0.1:7880` | 返回给客户端的 LiveKit WebSocket 地址；只接受带主机名的 `ws://` / `wss://` |
| `LIVEKIT_API_KEY` | `devkey` | 签发 JWT 用的 API key（与 `livekit-server --dev` 的默认 key 一致） |
| `LIVEKIT_API_SECRET` | `secret` | 签发 JWT 用的 API secret；**只存在于服务端**，绝不写入响应、错误或日志 |
| `BIND_ADDR` | `127.0.0.1:8787` | HTTP 监听地址；必须是合法 `SocketAddr`（如 `0.0.0.0:8787`） |

未设置的环境变量使用开发默认值；`LIVEKIT_URL` 或 `BIND_ADDR` 非法、端口被占用时，服务端输出明确错误并以非零状态退出。

#### 启动命令

```powershell
cargo run -p nbspeak-server
# 或先构建再直接运行二进制
cargo build -p nbspeak-server
.\target\debug\nbspeak-server.exe
```

#### `curl` 示例

成功（HTTP 200，返回 LiveKit 地址与三段式 JWT）：

```powershell
curl.exe -X POST "http://127.0.0.1:8787/token" `
  -H "Content-Type: application/json" `
  --data-binary '{"room":"开黑一队","nickname":"小明"}'
```

```json
{"token":"eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9....","url":"ws://127.0.0.1:7880"}
```

失败（HTTP 400，返回可读错误，不返回令牌）：

```powershell
curl.exe -X POST "http://127.0.0.1:8787/token" `
  -H "Content-Type: application/json" `
  --data-binary '{"room":"   ","nickname":"小明"}'
```

```json
{"error":"room 不能为空"}
```

校验规则：`room` 与 `nickname` 去除首尾空白后必须为 1–32 / 1–24 个字符（按 Unicode 标量值计数）；非法 JSON 或缺少字段同样返回 400。

#### 安全说明

- **无鉴权**：`POST /token` 没有任何鉴权，任何能访问该端口的人都能获得加入令牌。**仅限可信局域网使用**。
- **默认只监听回环地址**（`127.0.0.1:8787`）；如需局域网访问，必须显式设置 `BIND_ADDR=0.0.0.0:8787`，并同时把 `LIVEKIT_URL` 配置为客户端可达的地址（如 `ws://192.168.1.20:7880`）。
- `LIVEKIT_API_SECRET` 只存在于服务端进程；响应体、错误信息与日志均不包含它。
- TLS 终止、限流、账号体系均不在 MVP 范围内。

## 安全说明

- `POST /token` 无鉴权，任何能访问该端口的人都能获得加入令牌，**仅限可信局域网 / 内网使用**。
- 服务端默认只监听回环地址 `127.0.0.1:8787`；对外提供需显式设置 `BIND_ADDR`。
- `LIVEKIT_API_SECRET` 只存在于服务端进程，不进入客户端、响应、错误或日志。
- `livekit-server --dev` 使用固定开发密钥，不适合公网部署。

## 发布与部署

仅使用 `main` 分支；通过手动 bump 版本号发版，推送 `vX.Y.Z` tag 触发 `.github/workflows/release.yml`。

### 首次推送到 GitHub

```powershell
# 仓库已完成 git init -b main 与初始化提交；关联远端后推送即可
git remote add origin git@github.com:<你的账号>/nbspeak.git
git push -u origin main
```

第三方二进制不入库：本地开发、CI 与发布构建都先运行 `scripts/fetch-gigaedge.ps1`（校验 SHA256）与 `scripts/fetch-livekit-server.ps1`。

### 持续集成（`.github/workflows/ci.yml`）

`main` 分支 push / PR 触发：
- **服务端（Linux）**：`cargo test -p nbspeak-server` + release 构建；
- **客户端（Windows）**：下载 GigaEdge 资源与 livekit-server → `cargo build --workspace` → `cargo test --workspace`（含本机会话/播放集成测试）→ 无头截图冒烟。

### 发布流程（手动 bump 版本）

1. 更新版本号（改 `Cargo.toml` 的 `[workspace.package] version` 并刷新 `Cargo.lock`）：
   ```powershell
   pwsh -File scripts/bump-version.ps1 -Version 0.2.0
   ```
2. 提交、打 tag 并推送：
   ```powershell
   git add Cargo.toml Cargo.lock
   git commit -m "chore(release): v0.2.0"
   git tag v0.2.0
   git push origin main --tags
   ```
3. `release.yml` 自动执行：
   - 校验 tag 与 `Cargo.toml` 版本一致（不一致直接失败）；
   - 构建并打包客户端 `nbspeak-client-v0.2.0-windows-x64.zip`（`nbspeak-client.exe` + `gigaedge_shim.dll` + GigaEdge 运行时 DLL + `models/quality48/onnx/*` + 许可证 + README）；
   - 构建并打包服务端 `nbspeak-server-v0.2.0-linux-x86_64.tar.gz`（二进制 + systemd unit）；
   - 创建 GitHub Release 并上传附件。

### 服务端部署（GitHub Actions → 自建服务器）

`deploy-server` 任务默认**跳过**。在 GitHub 仓库配置以下内容后，每次发布自动部署：

| 类型 | 名称 | 说明 |
| --- | --- | --- |
| Variable | `DEPLOY_ENABLED=true` | 启用 release 工作流中的 `deploy-server` 任务 |
| Secret | `SSH_HOST` | 服务器地址 |
| Secret | `SSH_USER` | 部署用户（可用密钥 SSH 登录） |
| Secret | `SSH_PRIVATE_KEY` | 该用户的 SSH 私钥（公钥写入服务器 `~/.ssh/authorized_keys`） |
| Secret | `SSH_PORT` | 可选，默认 `22` |

服务器一次性准备（Ubuntu/Debian，示例）：

```bash
# 1. 运行用户与目录
sudo useradd --system --no-create-home --shell /usr/sbin/nologin nbspeak
sudo mkdir -p /opt/nbspeak /etc/nbspeak

# 2. 服务端环境变量
cat <<'EOF' | sudo tee /etc/nbspeak/server.env
LIVEKIT_URL=wss://你的LiveKit地址
LIVEKIT_API_KEY=你的key
LIVEKIT_API_SECRET=你的secret
BIND_ADDR=0.0.0.0:8787
EOF
sudo chmod 600 /etc/nbspeak/server.env

# 3. 安装部署脚本并放行 sudo（只放行这一条命令）
sudo install -m 755 deploy/nbspeak-deploy.sh /usr/local/bin/nbspeak-deploy
echo '<SSH_USER> ALL=(root) NOPASSWD: /usr/local/bin/nbspeak-deploy' | sudo tee /etc/sudoers.d/nbspeak-deploy
```

之后每次推送 `v*` tag 发版，工作流会把部署包通过 SSH 上传到 `/tmp/nbspeak-server.tar.gz`，调用 `sudo -n /usr/local/bin/nbspeak-deploy` 解包到 `/opt/nbspeak`、安装 `deploy/nbspeak-server.service` 并重启 systemd 服务 `nbspeak-server`（`EnvironmentFile=/etc/nbspeak/server.env`）。
