# Proposal

## Why

当前客户端只支持同频道语音，游戏开黑时无法直接看到队友的屏幕或听到队友电脑里的游戏/系统声音。参考 TeamSpeak 6 的 P2P 屏幕共享，可以让同频道成员在不大幅增加服务器带宽的前提下共享屏幕并同步共享系统声音，同时保留现有 LiveKit 语音链路播放说话声音。

## What Changes

- 新增同频道 P2P 屏幕共享：共享者采集显示器或窗口画面与系统声音，通过 WebRTC 直连发送给同频道观看者；麦克风说话声音继续走现有 LiveKit 语音链路，不重复编码进 P2P 流。
- 共享发现、开始/停止通知、观看连接建立与 SDP/ICE 交换通过同频道 LiveKit 可靠数据消息完成；加入同一语音频道后自动看到当前共享列表，同频道成员自动允许观看。
- 同一频道允许多人同时开启共享，观看者一次只能选择观看一个共享；停止观看、共享者停止、频道成员离开或断线时自动清理 P2P 连接。
- 系统声音通过 Windows 进程级 loopback 采集并排除 nbspeak 自身进程树，避免把语音房间内其他成员的声音再次采进共享流；Win10 2004+ 支持，不满足时降级为不共享系统声音。
- 观看端将共享系统声音混入现有输出设备，与 LiveKit 语音一起播放；为每个共享者提供独立的系统声音音量（0%–200%，默认 100%，本地持久化），与主音量和成员语音音量分开调节。
- 客户端观看时把主窗口向右扩展为 Twitch 直播页式布局：左侧视频主区域（支持全屏），右侧保留频道/成员侧栏；停止观看后恢复默认窗口尺寸。
- 底部控制栏新增共享入口与紧凑的共享源选择器（显示器/窗口列表、缩略图、系统声音开关）；共享进行中显示简洁状态与停止入口。
- 服务端在 `/token` 响应中下发 STUN 地址列表，并允许 LiveKit 数据消息发布以承载屏幕共享信令；仅使用 STUN，不部署 TURN，打洞失败时客户端显示连接失败状态。

## Capabilities

### New Capabilities

- `voice/p2p-screen-share`: 同频道 P2P 屏幕共享的发现、信令、WebRTC 连接生命周期、画面与系统声音采集/发送、观看端接收、STUN 与失败清理。
- `client/screen-share-ui`: 屏幕共享相关界面契约，包括共享入口与来源选择器、共享列表、Twitch 式主窗口扩展布局、全屏、状态展示与共享音量控件。

### Modified Capabilities

- `voice/token-issuance`: `/token` 响应增加 STUN ICE 服务器列表；LiveKit 令牌允许发布数据用于同频道屏幕共享信令；服务端增加 STUN 地址配置与校验。
- `voice/playback-mixing`: 增加共享系统声音的播放混音与按共享者独立音量控制，明确与主音量、成员语音音量的叠加关系及清理规则。

## Impact

- 客户端：新增屏幕共享媒体与信令模块（复用 `livekit::webrtc` / `libwebrtc`）、屏幕与系统声音采集模块、共享会话状态；修改 `session/runner.rs`、`session/snapshot.rs`、`session/playback_link.rs`、`audio/playback.rs`、`audio_prefs.rs`、`ui/main.rs`、`ui/state.rs`、`ui/icons.rs`。
- 服务端：`crates/nbspeak-server/src/token.rs` 增加 `ice_servers` 响应与数据发布授权；`config.rs` 增加 STUN 地址列表配置；相关测试与 README 环境变量说明更新。
- 部署：阿里云主机开放 UDP 3478 用于 STUN，并在服务端环境配置 `STUN_URLS`；不部署 TURN。
- 依赖：继续使用现有 `livekit`（含 `libwebrtc`）与 Rune 媒体能力，不为 WebRTC/编解码新增原生依赖；系统声音采集使用 Windows WASAPI loopback API。
