# Proposal

## Why

Windows 游戏连麦需要一个轻量、低延迟、无需注册账号的桌面语音工具。当前没有可复用代码，先以最小代码量打通“输入房间与昵称、进入语音房间、降噪后按阈值发送、听到队友、静音与离开”的完整闭环，验证技术栈在 Windows 上的可行性与语音体验。

## What Changes

- 新建 Windows x64 桌面客户端 `nbspeak-client`，使用 Rune 构建界面，使用 LiveKit 官方 Rust SDK 传输音频，使用 `cpal` 的 WASAPI 共享模式完成采集和播放，使用 GigaEdge Enhance C API 做客户端降噪。
- 客户端提供加入页与房间页：加入页填写房间名和昵称（token 服务地址由客户端内置，不经界面输入）；房间页显示连接状态、成员列表、说话高亮、本机实时电平与门限滑块、静音键和离开按钮。
- 麦克风链路：默认输入设备采集并下混为单声道 → GigaEdge `quality48` 降噪（加载失败时降级为原始麦克风直通并提示）→ 每 20ms 帧计算电平，达到阈值立即放行，低于阈值保持 300ms 后改为发送静音帧 → 通过 LiveKit 发布。
- 静音键优先于门限：静音时停止发送音频帧并将本地轨道标记为静音；取消静音后恢复门限控制。
- 远端音频链路：订阅房间内其他成员的音频，统一重采样到输出设备格式并累加到有界混音缓冲，由单个默认输出设备播放；轨道退订或成员离开时移除对应音频源。
- 新建服务端 `nbspeak-server`，提供 `POST /token`：校验房间名和昵称，使用服务端持有的 LiveKit API key/secret 签发房间 JWT，并返回 LiveKit 地址与令牌。媒体服务直接使用官方 `livekit-server`，MVP 以 `--dev` 模式运行。
- 补齐 Windows 开发与运行所需的最小工程配置：Cargo workspace、`.cargo/config.toml` 中的 Windows 链接参数、GigaEdge 动态库/模型/头文件与 `free` 兼容垫片、开发启动脚本和运行说明。
- **明确不做**：账号与好友、持久房间、文字聊天、视频、屏幕共享、录音、按键说话、设备选择器、回声消除、独占模式、游戏内覆盖层、移动端、公网 TLS/TURN 部署与令牌刷新。

## Capabilities

### New Capabilities

- `voice/token-issuance`: 服务端校验加入请求并签发限定房间与权限的 LiveKit JWT，保证 API secret 只存在于服务端。
- `voice/room-session`: 客户端完成加入、成员与说话状态同步、连接生命周期管理、界面状态呈现以及静音和离开操作。
- `voice/mic-transmission`: 默认麦克风采集、GigaEdge 降噪与降级、声音门限与保持、静音控制、20ms 帧重组和 LiveKit 音频发布。
- `voice/playback-mixing`: 远端音频订阅与退订、统一输出格式、有界混音缓冲、默认输出设备播放及离开时的资源释放。

### Modified Capabilities

无。项目当前没有已有 capability。

## Impact

- 新增工程：`nbspeak-client`、`nbspeak-server`，以及 GigaEdge 原生适配代码和开发脚本。
- 新增外部依赖：Rune（固定 git revision）与 `rune-kit`、`livekit 0.15.0`、`livekit-api`、`cpal`、`tokio`、`axum`、GigaEdge Enhance `1.0.0`（Windows x64 ONNX，`quality48` 模型）、`livekit-server 1.14.1`。
- 构建环境：Windows 10/11 x64、Rust `1.99.1` MSVC 工具链、Visual Studio C++ Build Tools、`protoc`。
- 运行端口：`livekit-server` 使用 `7880`（HTTP/WebSocket）、`7881`（TCP fallback）和 `50000-60000/UDP`；`nbspeak-server` 默认监听 `127.0.0.1:8787`。
- 数据与安全：MVP 无数据库；唯一持久配置是服务端环境变量中的 LiveKit API key/secret，客户端只持有短期 JWT。
