# Design

## Context

本设计基于现有 `nbspeak` 架构与已确定的屏幕共享范围（见 `proposal.md` 与各 capability delta spec）：

- 客户端为 Windows x64 Rune 桌面应用，语音会话线程使用 LiveKit 0.15 连接 `channel_id` 对应的房间，播放端由 cpal 输出设备与自定义 `Mixer`/`PlaybackLink` 混音，`audio_prefs.json` 保存音频偏好与按 `user_id` 的成员音量。
- LiveKit crate 通过 `livekit::webrtc` 完整重导出 `libwebrtc`（PeerConnection、ICE/STUN/TURN、DTLS/SRTP、`NativeVideoSource`/`NativeAudioSource`、`NativeVideoStream`、视频编解码与 Opus、`PreEncoded` 直通等）。现有二进制已链接该原生库，无需再引入第二套 WebRTC/编解码原生栈。
- Rune 默认构建已包含 `rune-media-av`：可用 `ScreenSource::list`/`thumbnail` 做显示器与窗口枚举与缩略图，主窗口支持 `Tx::resize_window`/`set_resize_anchor`/`set_full_screen` 运行时调整窗口与全屏。
- 服务端为单进程 axum + SQLite，`/token` 目前签发 12 小时 LiveKit JWT，`can_publish_data` 为禁止；部署为 `Network=host` 容器。
- 约束：仅同频道可见与观看；同频道成员自动允许；允许多人同时共享、观看者一次只看一路；系统声音采集必须排除 nbspeak 自身进程树；麦克风说话声音继续走 LiveKit；仅使用 STUN，不部署 TURN；UI 保持简洁无说明性文案。

## Goals / Non-Goals

**Goals:**

- 以 TeamSpeak 6 风格实现同频道 P2P 屏幕共享：共享者按观看者建立独立 WebRTC 连接，直连发送屏幕画面与系统声音，服务器不转发媒体。
- 复用现有 LiveKit 房间作为同频道信令通道（可靠数据消息），不新增 HTTP 长轮询/WebSocket 服务。
- 复用 `livekit::webrtc` 的 `libwebrtc` 完成编解码与 P2P 传输，复用现有 cpal `Mixer` 播放共享系统声音。
- 观看端主窗口扩展为左侧视频、右侧频道/成员栏的直播页式布局，支持全屏与独立共享音量。
- 服务端通过 `/token` 下发 STUN 列表并内置轻量 STUN 监听，客户端只使用 STUN。

**Non-Goals:**

- 不实现 TURN 中转、SFU 转发或 LiveKit 视频轨共享。
- 不支持跨频道、未加入频道观看、观看审批/拒绝、共享密码或观看者上限。
- 不支持摄像头共享、区域裁剪、多来源同时采集或单应用音频选择（首版系统声音为整机排除 nbspeak）。
- 不在首版实现跨观看者单次编码（`PreEncoded`/外部编码器直通）；每个 PeerConnection 由 libwebrtc 独立编码，共享同一采集源。
- 不做录制、远程控制、macOS/Linux 支持；不兼容旧版客户端。

## Decisions

### 1. 同频道信令：LiveKit 可靠数据消息

- **决策**：屏幕共享的发现与 SDP/ICE 交换全部通过当前 LiveKit 房间的可靠数据包完成，`/token` 将 `can_publish_data` 改为允许。使用固定主题（如 `nbspeak.screen`）与 JSON 消息，带协议版本号。
- **消息类型**：
  - 广播：`stream_list_req`（加入/重连后请求当前共享列表）、`stream_started`、`stream_stopped`。
  - 定向：`stream_info`（对请求者的共享描述）、`watch_request`（观看者→共享者）、`signal_offer`、`signal_answer`、`ice_candidate`、`watch_stop`、`stream_ended`。
  - 共享描述包含 `stream_id`（每次共享生成的 UUID）、`publisher_id`、`source_title`、`has_audio`、`started_at`；消息处理时必须以 LiveKit 事件提供的发送者 identity 校验 `publisher_id`/`viewer`，忽略格式错误、过期与伪造身份的消息。
- **生命周期**：
  - 加入频道或 `Reconnected` 后广播 `stream_list_req`，活跃共享者定向回复 `stream_info`；开始/停止共享广播 `stream_started`/`stream_stopped`。
  - `ParticipantDisconnected` 时移除该成员的全部共享并关闭对应 P2P 连接；本地停止共享时先向所有观看者发送 `stream_ended` 再关闭连接。
  - 每次观看请求生成一条独立 `stream_id` + 观看者 identity 的 P2P 会话；重复请求按幂等重置处理。
- **理由**：同频道成员已在同一 LiveKit 房间，数据消息可靠、低延迟、天然按 identity 定向，无需新建长轮询/WebSocket 与数据库表；房间断线/重连生命周期与语音一致。
- **备选**：nbspeak-server 新增 HTTP 轮询/WS 信令（需要额外实时基础设施、身份转发与超时清理，且在同频道范围下没有收益）。

### 2. P2P 媒体栈：复用 `livekit::webrtc` 的 `libwebrtc`

- **决策**：客户端使用 `livekit::webrtc::PeerConnectionFactory` 创建独立的共享用 PeerConnection，不引入 `webrtc-rs`、`libdatachannel` 或 OpenH264 新依赖。整个客户端进程共享一个屏幕共享用 factory（或复用无冲突的默认 factory），每个观看者一条 `PeerConnection`。
- **共享者侧**：
  - 采集线程向 `NativeVideoSource::new(resolution, is_screencast = true)` 送 I420 帧；系统声音线程向 `NativeAudioSource` 送 48 kHz 立体声帧。
  - 每个观看者请求到达时创建 `PeerConnection`（`RtcConfiguration` 带 `/token` 下发的 STUN 列表），添加发送方向视频轨与音频轨（`add_transceiver`/`add_track`，方向 `SendOnly`），通过 `create_offer` 生成 offer；音频轨由 libwebrtc 协商 Opus，视频优先 H.264，回退 VP9/VP8（按本机编码能力与对端 SDP 协商），不启用不支持的编解码。
  - 通过 `RtpEncodingParameters`/`set_bitrate` 限制默认 1080p/30fps、视频上限约 6 Mbps、音频约 128 kbps；带宽估计自动降码率/帧率并在恢复后回升。
  - ICE 候选通过 `on_ice_candidate` 实时 trickle 给观看者；`on_connection_state_change` Failed/Closed 或连接超时（约 15 秒）时关闭并清理该观看者会话。
- **观看者侧**：
  - 创建仅接收的 `PeerConnection`，设置远端 offer 后 `create_answer`，不添加本地音视频轨；通过 `on_track` 取得远端视频/音频轨，分别交给视频解码流与音频播放适配器。
  - `NativeVideoStream` 以队列上限 1 帧接收解码后的帧（I420/NV12），UI 侧有界邮箱只保留最新帧，慢帧直接丢弃，避免延迟累积。
- **音频进出既有混音链**：
  - 观看端将 P2P 系统声音 PCM（48 kHz 立体声，统一重采样/声道映射）注入现有 `Mixer<String>`，使用与远端语音相同的有界缓冲与 200ms 丢弃策略；输出仍由 cpal 默认/所选输出设备播放。
  - 共享系统声音使用独立音源键（如 `share:{publisher_user_id}`），最终增益 = 主音量 × 按共享者保存的共享音量；不经过成员语音音量，也绕过提示音效专用通道。
  - 本机麦克风继续只走 LiveKit `MicSession`，不混入 P2P 音频轨，避免观看者重复听到说话声音。
- **理由**：`libwebrtc` 已随现有依赖打包，提供成熟 ICE/DTLS/SRTP、拥塞控制、视频与 Opus 编解码；省去维护第二套 WebRTC 原生栈与外部编码器依赖。
- **备选**：`webrtc-rs` + `openh264`/Media Foundation 自建编码（额外原生依赖、打包体积与维护成本高）；LiveKit SFU 视频轨（不是 P2P，占用服务器带宽）。

### 3. 屏幕画面采集

- **决策**：来源枚举与缩略图复用 `rune::media::ScreenSource::list` / `thumbnail`（已有 Windows 显示器/窗口枚举与缩略图实现），共享源选择器直接展示其返回的显示器与窗口列表。
- **实际采集**使用专门的 Windows Graphics Capture 采集模块（通过 `windows-capture` 这类 Rust 封装或等价 WGC 绑定；不新增 WebRTC/编解码原生库），运行在独立采集线程：
  - 按 Rune 来源信息对应的显示器/窗口句柄打开 WGC 会话，目标帧率 30fps，默认采集鼠标指针，排除本应用自身窗口。
  - 采集线程只保留最新帧（有界队列/丢弃旧帧），将 BGRA 转为偶数宽高的 I420（可按 1080p 上限等比缩放），带单调时间戳调用 `NativeVideoSource::capture_frame`。
  - 采集尺寸变化（窗口缩放/显示器分辨率变化）时重建帧缓冲与 `NativeVideoSource` 尺寸，必要时重建编码。
- **理由**：WGC 是现代 Windows 屏幕采集标准接口；Rune 媒体接口已解决跨平台枚举与缩略图；把采集与编码解耦并丢旧帧可避免编码慢时延迟堆积。

### 4. 系统声音采集

- **决策**：使用 Windows WASAPI 进程级 loopback（`ActivateAudioInterfaceAsync` + `AUDIOCLIENT_ACTIVATION_PARAMS`，模式排除目标进程树，目标为 nbspeak 当前进程 PID），采集 48 kHz 立体声 PCM，经重采样/声道映射后送入 `NativeAudioSource`。
- **行为**：
  - 系统声音默认开启；来源选择器中提供开关。采集排除 nbspeak 自身进程树，因此不会把 LiveKit 语音播放、提示音效录制回共享流。
  - 仅支持 Windows 10 2004+ 的排除模式；激活失败或系统不支持时**不降级为整机 loopback**（避免回声），而是仅共享画面并在 UI 显示简短的系统声音不可用状态。
  - 无音频输出时持续向编码源补静音帧，保持时间轴与 Opus 流稳定。
- **理由**：既满足“听到共享者系统声音”，又避免语音房间内其他成员声音被回采形成回声/重复；符合 TeamSpeak 6 应用音频共享的思路且无需做单应用选择。

### 5. 服务端与 STUN（仅 STUN）

- **决策**：
  - `Config` 增加 `STUN_URLS`（逗号分隔，默认空）与 `STUN_BIND_ADDR`（可选 UDP 监听地址，默认不启用本地 STUN 监听）；启动时校验 URL 格式（`stun:` + 主机 + 端口）与绑定地址，非法则非零退出。
  - 服务端内置轻量 STUN Binding 响应（RFC 5389 最小实现，返回 XOR-MAPPED-ADDRESS），在配置 `STUN_BIND_ADDR` 时随主服务启动；生产在 `/etc/nbspeak/server.env` 配置 `STUN_BIND_ADDR=0.0.0.0:3478` 与 `STUN_URLS=stun:8.148.158.6:3478`，并在阿里云安全组开放 UDP 3478。
  - `/token` 响应增加 `ice_servers: [{ "urls": ["stun:..."] }]`，与 `STUN_URLS` 一致；JWT `can_publish_data` 改为允许。客户端 `token_client` 解析 `ice_servers`（旧响应缺省按空列表处理），传入屏幕共享 PeerConnection 的 `RtcConfiguration.ice_servers`。
  - 不配置 TURN 服务器，客户端也不会收到任何 TURN 凭据；ICE 失败由观看端超时提示并可重试。
- **理由**：`livekit-server` 的嵌入式 TURN 需要证书/域名且会暴露中继能力；在现有 `nbspeak-server` 内提供最小 STUN 响应即可自包含地满足 STUN-only 需求。
- **备选**：外部 coturn/公共 STUN（多一个部署组件或依赖公网可用性）；启用 LiveKit TURN（超出仅 STUN 范围）。

### 6. 客户端会话与状态管理

- **决策**：屏幕共享信令与 P2P 会话由现有会话线程统一管理（它与 LiveKit `Room` 在同一 Tokio runtime 中，可直接收发数据包并响应房间事件）；屏幕采集、系统声音采集和编码/解码在独立线程或有界任务中运行，通过有界通道/最新帧邮箱与会话线程交互。
- **命令与事件**：
  - 新增会话命令：开始共享（来源、系统声音开关）、停止共享、观看共享（发布者、流 ID）、停止观看、重试观看、设置共享音量。
  - 新增屏幕共享状态事件/快照：共享列表、本机共享状态、观看状态（连接中/已连接/失败/已结束）、当前观看流信息与错误；UI 通过 `SessionEvent` 或独立桥接更新 `UiState`。
  - 观看画面的最新帧保存在共享邮箱（带帧序号），UI 桥接在观看期间以不超过 30fps 的节奏请求重绘并更新 `NativeSurface`，不逐帧阻塞会话线程。
- **持久化**：`audio_prefs.json` 增加 `share_volumes: BTreeMap<String, u8>`（`serde(default)` 兼容旧文件），保存按共享者 `user_id` 的共享音量（0–200，步长 10，默认 100）；与成员音量一样在启动加载、调整即写回。
- **理由**：复用现有会话线程与事件桥接模型，避免跨线程共享 LiveKit Room；独立采集/编码线程保证 UI 在慢操作与高码率编码时仍可响应。

### 7. UI：主窗口向右扩展的直播页布局

- **决策**：
  - 默认窗口仍为 420×640。`watching` 为 `Some` 时切换为扩展视图：最左域栏 64px，其右为视频主区域（占主要宽度，`El::native_surface` 按 `SurfaceFit::Fit` 等比显示），最右为频道/成员侧栏（约 260–280px，保留共享列表、频道与成员交互），底部控制栏保留。
  - 进入观看时通过 `Tx::resize_window`/`resize_window_instant` 将窗口向右扩展（锚定左上/左侧，例如约 1180×700），退出观看（停止、共享结束、失败退出）时恢复 420×640 与默认布局；通过 `Tx::set_full_screen`/`toggle_full_screen` 支持视频区域全屏与退出。
  - 共享列表只在已加入频道显示：频道卡片内在成员列表上方展示共享条目（屏幕图标 + 共享者昵称，选中高亮），点击条目观看，再次点击/停止控件停止观看；未加入频道保持只显示轮询昵称，不显示共享。
  - 底部控制栏新增 Lucide 屏幕共享图标按钮：未加入禁用；点击打开紧凑来源选择弹层（来源列表 + 缩略图、系统声音开关默认开、确认/取消）；共享中显示活动状态与停止入口。
  - 视频区域控件仅包含图标与简短状态：共享者昵称、连接中/连接失败/共享已结束/系统声音不可用、重试按钮、全屏、停止观看、喇叭图标 + 共享音量滑块（0%–200%，0% 显示静音图标）；不显示说明段落。新增图标全部采用 Lucide v1.96.0 路径。
  - 共享界面不打断现有语音/频道操作；离开频道、关闭应用时先清理共享/观看再走原有会话关闭流程。
- **理由**：与已确认的“主窗口扩展、Twitch 直播页式、左侧视频、可全屏”一致；单窗口扩展避免多窗口状态同步与焦点问题。

## Risks / Trade-offs

- **[P2P 上传带宽随观看者线性增长]** → 默认限制 1080p/30fps、视频上限约 6 Mbps，由 libwebrtc 拥塞控制自适应降码率/帧率；后续可加预编码单次分发或 SFU。
- **[每个 PeerConnection 独立编码导致多观看者 CPU 升高]** → 依赖 libwebrtc 自动选择硬件/软件编码，默认分辨率与帧率上限；首版不追求单次编码，后续可切换到 `PreEncoded` 直通或单编码分发。
- **[仅 STUN 在对称 NAT/企业防火墙下会失败]** → 规范要求显示简短连接失败状态并可重试，语音房间不受影响；协议结构保持 ICE server 列表可扩展，后续可加 TURN 而不改客户端架构。
- **[P2P 暴露双方 IP]** → 属于 TeamSpeak 风格 P2P 的固有属性；仅同频道成员可建立连接，不做跨频道暴露。
- **[WASAPI 进程排除仅在 Win10 2004+ 可用]** → 旧系统不降级为整机 loopback（避免回声），自动仅共享画面并显示简短音频不可用状态。
- **[libwebrtc factory 与 LiveKit 会话 runtime 共存风险]** → 在实现早期加入最小启动/双客户端 smoke 验证（同进程创建独立 PeerConnectionFactory 与 Room），确保使用同一原生库但互不干扰。
- **[1080p30 解码帧转 RGBA 上传 UI 的 CPU/内存开销]** → 有界邮箱只保留最新帧、丢弃旧帧、合并重绘；后续可将渲染优化为 GPU 共享纹理零拷贝。
- **[信令消息依赖房间数据通道]** → 数据通道为可靠有序消息并受 LiveKit 房间成员权限约束；按发送者 identity 校验并忽略异常消息，加入/重连后主动重新拉取共享列表；停止共享与离开频道时显式清理全部会话。

## Migration Plan

1. 服务端先升级：发布包含 `/token` 新字段（`ice_servers`、允许数据发布）、`STUN_URLS`/`STUN_BIND_ADDR` 配置与内置 STUN 监听的版本；在 `/etc/nbspeak/server.env` 配置 STUN 监听地址与公网 STUN URL，并在阿里云安全组放行 UDP 3478。
2. 客户端随后发版：`token_client` 兼容缺少 `ice_servers` 的旧响应（按空列表处理），旧客户端忽略新增响应字段；`audio_prefs.json` 新增字段使用默认值，无需数据迁移。
3. 回滚：停用/回滚客户端即可关闭屏幕共享入口与相关媒体会话；服务端保留数据发布授权与 STUN 配置对语音无影响，可单独回滚服务端版本或移除 STUN 配置。
