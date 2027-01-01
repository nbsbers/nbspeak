# Tasks

## 1. 服务端 STUN 与令牌

- [x] 1.1 在 `nbspeak-server` 的 `config.rs` 增加 `STUN_URLS`（逗号分隔，默认空）与 `STUN_BIND_ADDR`（可选 UDP 地址）解析和合法性校验；补充空配置、合法多地址、非法协议/缺端口/端口占用测试，并运行 `cargo test -p nbspeak-server config`
- [x] 1.2 在 `token.rs` 的 `TokenResponse` 增加 `ice_servers: [{urls: [...]}]` 并填充配置的 STUN 地址，将 JWT 的 `can_publish_data` 改为 `Some(true)`；更新令牌测试断言 STUN 列表、数据发布权限与房间/身份约束，运行 `cargo test -p nbspeak-server`
- [x] 1.3 在 `http.rs` 的 `/token` 响应返回 `ice_servers`；更新 HTTP 令牌集成测试覆盖新字段与旧匿名请求 401，运行 `cargo test -p nbspeak-server http::tests`
- [x] 1.4 新增最小 STUN Binding 响应模块（解析 RFC 5389 Binding 请求并返回 XOR-MAPPED-ADDRESS），在配置 `STUN_BIND_ADDR` 时随服务启动监听并在绑定失败时失败退出；添加 UDP 请求响应集成测试，运行 `cargo test -p nbspeak-server`
- [x] 1.5 更新根 `README.md` 服务端环境变量表与部署说明，补充 `STUN_URLS`、`STUN_BIND_ADDR` 及阿里云开放 UDP 3478 说明；核对文档中的默认值、必填项与 `config.rs` 一致

## 2. 客户端令牌、信令与共享状态

- [x] 2.1 修改 `session/token_client.rs` 解析可选 `ice_servers`（旧响应缺省为空列表），补充有/无字段与畸形字段测试，运行 `cargo test -p nbspeak-client token_client`
- [x] 2.2 新增屏幕共享信令协议模块：固定主题与版本、消息类型（列表请求/共享描述/开始停止/观看请求/offer/answer/ICE/停止/结束）序列化与校验、按房间事件发送者 identity 过滤伪造或畸形消息；添加协议单元测试，运行 `cargo test -p nbspeak-client screen_share`
- [x] 2.3 扩展 `session/runner.rs` 处理 `RoomEvent::DataReceived` 中屏幕共享主题消息，加入频道/重连后广播共享列表请求，成员断开时清理其共享与观看会话；添加状态归并测试覆盖加入发现、开始/停止、成员离开与多共享列表，运行 `cargo test -p nbspeak-client`
- [x] 2.4 新增共享/观看状态归约模块：同频道共享列表、本机共享、观看状态（连接中/已连接/失败/已结束）、多人共享下同时只保留一路观看、切换目标先清理旧会话；添加纯状态单元测试覆盖这些场景，运行 `cargo test -p nbspeak-client`
- [x] 2.5 在 `SessionOptions`/`SessionCommand`/`SessionEvent` 中接入 `ice_servers`、开始/停止共享、观看/停止观看/重试与共享音量命令及对应事件；补充会话命令转发测试，运行 `cargo test -p nbspeak-client session`

## 3. P2P WebRTC 媒体会话

- [x] 3.1 基于 `livekit::webrtc` 新增 P2P 模块：创建共享用 `PeerConnectionFactory`、按 STUN 列表构造 `RtcConfiguration`、PeerConnection offer/answer/ICE trickle 回调与状态超时；添加本机双 PeerConnection 回环连接测试，验证 ICE 连接建立与信令交换，运行 `cargo test -p nbspeak-client p2p`
- [x] 3.2 实现共享者会话：每个观看者一条 PeerConnection，添加 `SendOnly` 视频轨（`NativeVideoSource`，`is_screencast=true`）与系统声音轨（`NativeAudioSource`），设置默认 1080p/30fps、码率上限与编解码优先级，处理观看者断开/超时清理；用本机双端测试验证视频和音频轨均可接收，运行 `cargo test -p nbspeak-client`
- [x] 3.3 实现观看者会话：仅接收 PeerConnection、`on_track` 接收视频/音频流、`NativeVideoStream` 最新帧邮箱、连接状态与失败重试、停止观看清理；添加状态机与帧邮箱丢旧帧测试，验证超时进入失败并可重试，运行 `cargo test -p nbspeak-client`
- [x] 3.4 实现视频帧格式适配：I420 缓冲写入/时间戳、解码帧到 RGBA 转换与尺寸裁剪；添加纯函数单元测试验证像素格式、时间戳与偶数尺寸处理，运行 `cargo test -p nbspeak-client`

## 4. 屏幕与系统声音采集

- [x] 4.1 用 Rune `ScreenSource::list`/`thumbnail` 封装来源枚举与缩略图加载到选择器状态，处理空列表、加载中与失败状态；添加适配器测试（注入来源列表）验证显示器/窗口条目与缩略图映射，运行 `cargo test -p nbspeak-client`
- [x] 4.2 实现 Windows Graphics Capture 屏幕采集模块：按所选显示器/窗口采集 30fps、默认显示指针、排除自身窗口、BGRA→I420、等比缩放到 1080p 上限、偶数尺寸、丢旧帧有界队列及采集失败/尺寸变化处理；添加转换/缩放/队列单元测试并在 Windows 上人工验证窗口与显示器采集画面，运行 `cargo test -p nbspeak-client`
- [x] 4.3 实现 Windows WASAPI 进程级 loopback 系统声音采集模块：排除 nbspeak 当前进程树、48 kHz 立体声、静音补帧、Win10 2004+ 不可用时返回不可用状态且不降级整机 loopback；添加配置映射/重采样单元测试并在支持的 Windows 上人工验证排除本应用语音，运行 `cargo test -p nbspeak-client`
- [x] 4.4 将屏幕/系统声音采集线程接入共享者 P2P 源，确保停止共享与离开频道时线程退出并释放采集资源；添加停止连接线程的测试并运行 `cargo test -p nbspeak-client`，人工验证开始/停止共享无残留进程资源

## 5. 共享系统声音播放与独立音量

- [x] 5.1 在 `audio_prefs.rs` 增加 `share_volumes: BTreeMap<String, u8>`（`serde(default)` 兼容旧文件），实现 0%–200% 步长 10% 的读取/写入与按共享者持久化；添加旧配置兼容与持久化测试，运行 `cargo test -p nbspeak-client audio_prefs`
- [x] 5.2 扩展 `Mixer`/`PlaybackLink` 支持共享系统声音源：使用 `share:{user_id}` 独立音源键，增益为主音量×共享音量，0% 静音，200% 削波，有界缓冲 200ms 丢旧，切换/停止/离开时移除缓冲，且不影响成员语音与提示音效；添加混音增益、削波、清理与隔离测试，运行 `cargo test -p nbspeak-client playback`
- [x] 5.3 将观看端 P2P 音频帧适配为 48 kHz 立体声 PCM 并注入现有混音链，验证成员语音与共享系统声音可同时播放、共享音量独立生效；添加 PCM 注入/声道映射/重采样测试并运行 `cargo test -p nbspeak-client`

## 6. 客户端 UI 与会话集成

- [x] 6.1 在 `UiState` 与新会话桥接中接入共享列表、本机共享状态、来源选择器、观看状态、共享音量与错误/重试动作；添加 UI 状态转换测试覆盖开始/停止共享、选择/切换/停止观看与失败重试，运行 `cargo test -p nbspeak-client ui::state`
- [x] 6.2 实现主窗口扩展布局：观看时向右扩展为左侧视频主区域、右侧频道/成员侧栏、底部控制栏，停止观看/共享结束/失败恢复 420×640；添加 headless 场景与布局测试验证窗口尺寸切换、侧栏可操作与视频等比适配，运行 `cargo test -p nbspeak-client ui::main`
- [x] 6.3 实现视频区域原生视频显示与状态覆盖层（连接中、连接失败+重试、共享已结束、系统声音不可用），观看帧邮箱以不超过 30fps 合并重绘并更新 `NativeSurface`；添加邮箱合并/帧更新测试与 headless 状态渲染测试，运行 `cargo test -p nbspeak-client`
- [x] 6.4 实现底部屏幕共享按钮与紧凑来源选择器弹层：未加入禁用、来源列表+缩略图、系统声音开关默认开启、确认/取消、加载与错误状态、共享中状态与停止入口；图标使用 Lucide 路径；添加 headless 交互测试验证禁用/选择/确认/取消/停止，运行 `cargo test -p nbspeak-client ui`
- [x] 6.5 实现频道内共享列表与观看选择：仅在已加入频道显示所有共享条目（图标+昵称），点击观看、再次点击或停止控件停止、切换选中高亮，未加入频道不显示共享；添加 headless 测试覆盖多共享、切换观看与未加入频道无共享，运行 `cargo test -p nbspeak-client ui::main`
- [x] 6.6 在视频区域实现全屏切换与共享音量控件（喇叭图标+滑块 0%–200% 步长 10%、0% 静音图标、按共享者持久化、无障碍标签），添加键盘/滑块边界/持久化/全屏切换 headless 测试，运行 `cargo test -p nbspeak-client ui`
- [x] 6.7 将会话层共享/观看事件与关闭流程集成：离开频道、共享者停止、观看失败与关闭应用时清理 P2P 连接、采集线程、系统声音播放与 UI 状态；添加关闭与离开清理测试，运行 `cargo test -p nbspeak-client`

## 7. 集成验证

- [x] 7.1 运行服务端与客户端完整测试：`cargo test -p nbspeak-server` 与 `$env:NBSPEAK_SKIP_HEAVY_TESTS='1'; cargo test -p nbspeak-client`，确认全部通过且无新增告警
- [x] 7.2 在本机启动 LiveKit 与服务端，用两个客户端加入同一频道人工验证：共享显示器/窗口后另一客户端自动看到条目、观看弹出扩展布局并可全屏、画面与系统声音正常且语音成员声音不回声、两个共享者同时在线时只观看一个并能切换、停止共享/离开/关闭应用均释放连接
- [x] 7.3 验证 STUN 与失败路径：配置 `STUN_BIND_ADDR` 与 `STUN_URLS` 后两台不同网络客户端通过 STUN 建立 P2P；模拟无法打洞时观看端显示连接失败并可重试且语音不断开，核对服务端响应与日志无 secret 泄露
