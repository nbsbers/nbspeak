# Design

## Context

本设计服务于 `proposal.md` 描述的 Windows 游戏连麦 MVP。项目当前为空仓库，只有 OpenSpec 配置与 skill，没有可复用代码，也没有历史数据或兼容包袱。行为契约以 `specs/voice/*/spec.md` 为准，本文只解释如何实现以及为什么这样实现。

已确认的技术约束：

- 目标平台为 Windows 10/11 x64，客户端与服务端都用 Rust。
- 客户端 UI 使用 Rune 官方仓库 `anomalyco/rune`。它是预发布项目，当前对应 revision `fbd2fa8c73c98b1a9f09ede28b907eb611edebab`，仓库工具链为 Rust `1.99.1`；`rune` 与 `rune-kit` 必须使用同一 git URL 与 revision。
- 音频传输使用 LiveKit 官方 Rust SDK `livekit 0.15.0`；服务端令牌签发使用 `livekit-api 0.12.3`；媒体服务使用官方 `livekit-server 1.14.1`，MVP 以 `--dev` 模式运行。
- 采集与播放使用 `cpal` 的 Windows 默认后端（WASAPI 共享模式），只使用系统默认输入、输出设备。
- 降噪使用 GigaEdge Enhance `1.0.0` 的 Windows x64 ONNX 分发包与 `quality48` 模型（48 kHz 单声道）。
- 当前开发机尚未安装 `rustc`、`cargo`、`cmake`、`protoc`。实现前必须补齐 Rust `1.99.1` MSVC 工具链、Visual Studio C++ Build Tools 与 `protoc`。
- LiveKit 官方 Rust SDK 的 Windows 构建需要 `.cargo/config.toml` 中的 `target-feature=+crt-static`，并通过 `build.rs` 与原生库链接。

核心设计压力有三个：Rune 预发布 API 不稳定、LiveKit 与 GigaEdge 都是原生依赖、实时音频回调不能被 UI、网络或模型计算阻塞。设计因此把 UI、会话、采集处理和播放回调分到职责明确的执行单元，并让每个外部依赖只出现在一个适配模块里。

## Goals / Non-Goals

**Goals:**

- 用单个 `nbspeak-client.exe` 承载界面、LiveKit 会话、GigaEdge 适配和 `cpal` 音频，减少额外进程与 IPC。
- UI 线程只读写普通内存状态；网络、令牌请求、房间连接、模型加载和资源释放都不在 UI 线程执行。
- 音频采集回调只做格式归一化和入队；模型运算在专用线程；播放回调只做有界混音、重采样与写设备。
- 每个会话独立创建并销毁房间、音频流、混音器和降噪上下文；离开或关闭窗口后不残留设备占用或后台任务。
- 所有规格中的数值边界集中在一处定义，便于单元测试和后续调整。

**Non-Goals:**

- 不设计账号、权限系统、TLS 终止、TURN、TLS 证书管理或公网部署；MVP 面向本机与可信局域网。
- 不做设备选择、热插拔自动切换、独占模式、回声消除、自动增益、噪声抑制以外的音效、变声或游戏内覆盖层。
- 不持久化门限、服务器地址或昵称；不实现多房间并发会话。
- 不为 GigaEdge、Rune 或 LiveKit 编写通用抽象层；适配只覆盖 MVP 实际用到的调用。
- 不追求专业级音频指标或极限延迟；优先保证链路连通、行为确定、代码量小。

## Decisions

### 1. 工程布局：两个 crate，一个原生适配层

```text
Cargo.toml                         # workspace
rust-toolchain.toml                # 1.99.1
.cargo/config.toml                 # Windows MSVC crt-static
crates/
  nbspeak-server/                  # axum token 服务，纯 Rust
  nbspeak-client/
    build.rs                       # 编译 C 垫片，复制/链接 GigaEdge 运行资源
    src/
      main.rs                      # Rune 入口、AppSpec、关闭钩子
      ui/                          # Rune 视图与 UiState
      session/                     # Tokio 会话、令牌请求、LiveKit 房间、事件循环
      audio/
        capture.rs                 # cpal 采集回调 -> 有界通道
        mic.rs                     # 重采样、GigaEdge、拼帧、门限、20ms 节拍
        playback.rs                # 混音器、重采样、cpal 输出回调
        resample.rs                # 流式线性插值重采样
      gigaedge/                    # Rust 安全包装与降级状态
      native/gigaedge_shim.c       # C ABI 垫片，隔离 GigaEdge 内存管理
    resources/gigaedge/            # 固定版本的头文件、库、模型文件（任务 1 确认实际布局）
scripts/
  dev.ps1                          # 启动 livekit-server --dev 与 nbspeak-server（可选辅助）
README.md                          # 环境准备、启动与双客户端验证步骤
```

- 选择 workspace 而不是单 crate，是因为服务端只依赖 `axum`、`tokio`、`livekit-api`，不应把 Rune 与 libwebrtc 的构建成本带进服务端。
- 客户端内部按 `ui`、`session`、`audio`、`gigaedge` 分模块，不引入 trait 抽象或插件系统；模块边界就是所有权边界。
- `scripts/dev.ps1` 只是便捷启动器，不是运行前提；每个组件都必须能单独启动并给出明确错误。

### 2. UI 与会话隔离：句柄 + 命令通道 + 快照事件

- Rune 主线程持有 `UiState`：当前页面（加入页/房间页）、表单字段与字段错误、最近一次 `RoomSnapshot`、本机门限、提示与警告、是否正在加入/离开/关闭。
- 加入表单校验通过后，UI 创建一个 `SessionHandle`，并启动名为 `nbspeak session` 的普通线程。该线程内创建 Tokio current-thread runtime，`block_on` 运行会话主循环。会话结束、离开或最终断开时 runtime 与线程一起退出。
- `SessionHandle` 只包含：
  - 发往会话线程的命令通道（`Leave`、`SetMuted(bool)`）；
  - 供采集线程读取的原子量：`muted`、`threshold_db`、`meter_db`（以 `f32` 位模式存储）；
  - 会话线程的 `JoinHandle`，用于退出时等待。
- 会话线程通过 `AppHandle::update` 向 UI 推送三种事件：`Entered(RoomSnapshot, Vec<Notice>)`、`Snapshot(RoomSnapshot)`、`Ended(EndReason)`。UI 只替换快照和提示，不持有 `Room`、音频流或模型指针。
- 门限滑块直接写 `threshold_db` 原子量，下一帧即生效，不经过网络或会话循环；`SetMuted` 同时由 UI 立即写 `muted` 原子量（保证采集线程马上停发），再通知会话循环调用 LiveKit 的静音接口，使远端看到静音标记。
- 电平表不逐帧 `update`：采集线程把每帧 dBFS 写入原子量，会话循环以最多 20Hz 的节拍把最新值合并进 `Snapshot` 推送 UI。成员与说话人事件直接触发快照推送；对高频变化可合并，但最终快照必须与最新房间状态一致。

选择快照而不是细粒度增量事件，是因为成员增删、静音、说话人变化来源很多，重建快照的逻辑只有一处，UI 不需要处理乱序或中间状态。房间很小（游戏连麦），重建与完整替换的成本可以忽略。

### 3. 加入与房间生命周期

- 会话启动顺序：
  1. 用 `reqwest` 向 `<token_base>/token` 发送 `POST {room, nickname}`，连接与总请求超时均为 5 秒；非 2xx、网络错误、缺少字段或字段为空都转为可读失败原因。
  2. 以返回的 `url` 与 `token` 调用 `Room::connect(&url, &token, RoomOptions::default()).await`，取得 `(room, room_events)`。
  3. 初始化默认输出设备与混音器；初始化默认输入设备、GigaEdge 上下文、发布本地音频轨道与采集线程。任一音频步骤失败只记录对应警告并继续：无麦克风仍可收听，无扬声器仍可发送，降噪失败走直通。
  4. 将成员快照推给 UI 并进入房间页。
  
  第 1、2 步任一失败时，释放已创建的资源，停留在加入页并显示错误，UI 的加入按钮恢复可用。
- 如果第 3 步初始化麦克风耗时较长，界面停留在“加入中”并保持响应；连接已经建立但 UI 尚未进入房间页时，如果连接断开，同样按加入失败处理并释放资源。
- 会话循环用 `tokio::select!` 同时处理：房间事件、`SessionHandle` 命令、采集线程的致命错误、令牌任务结束与关闭信号。房间事件包括：
  - `ParticipantConnected` / `ParticipantDisconnected` / `ParticipantNameChanged`；
  - `TrackSubscribed` / `TrackUnsubscribed` / `TrackSubscriptionFailed`；
  - `TrackMuted` / `TrackUnmuted`；
  - `ActiveSpeakersChanged`；
  - `Reconnecting` / `Reconnected` / `Disconnected { reason }`；
  - `ConnectionStateChanged` 作为状态快照的补充。
- 每次相关事件后重建 `RoomSnapshot`：成员列表包含本机与远端成员，每项有 `identity`、显示名、`is_local`、`muted`、`speaking`。本机项来自本地参与者及其麦克风发布状态；远端项来自 `room.remote_participants()` 及其麦克风发布状态；`speaking` 取最近一次 `ActiveSpeakersChanged` 的 identity 集合与当前成员的交集。成员加入/离开/改名/静音/说话变化因此都在同一条路径上反映。
- 重连：收到 `Reconnecting` 时把 `connection` 置为“重连中”，保留当前界面与成员列表并推送快照；收到 `Reconnected` 后重新读取房间状态并进入正常状态；收到 `Disconnected` 时会话循环结束，尽力停止音频与释放资源，向 UI 发送 `Ended(reason)`，UI 回到加入页并显示原因。重连期间远端轨道变化仍按事件增删混音源，避免重连后重复播放或无声。
- 远端订阅依赖 SDK 默认自动订阅；对加入时已存在的已发布轨道，主动检查 `room.remote_participants()` 中已订阅的音频发布并补建混音源，保证 `ParticipantConnected` 之后才订阅的场景不遗漏。去重键使用轨道 SID。
- 本机静音：`SetMuted(true)` 先把 `muted` 原子量设为真并置采集线程的门限/保持状态为关闭，再调用本地音频轨道的 `mute()`；`SetMuted(false)` 调用 `unmute()`，然后清除 `muted` 原子量，让下一帧重新按门限判定。离开时属性顺序相反：先置 `muted=true`，再停止采集线程与播放，最后断开房间，防止拆卸过程中继续发送残留帧。
- 关闭窗口：Rune 的 `on_close_request` 在存在活动会话时返回 `CloseResponse::Defer`，向会话发送关闭信号并等待 `Ended`（最长 2 秒，超时后直接结束进程），清理完成后再调用句柄关闭。无活动会话时直接允许关闭。这样“关闭应用释放资源”不依赖进程退出时操作系统回收。

### 4. 令牌服务：薄处理器 + 可测试的纯函数

- `nbspeak-server` 用 `axum` 提供唯一路由 `POST /token`，状态只保存已解析的配置：`LIVEKIT_URL`、`LIVEKIT_API_KEY`、`LIVEKIT_API_SECRET`、`BIND_ADDR`。
- 启动时：
  - 用 `url::Url` 解析 `LIVEKIT_URL`，只接受 `ws` 与 `wss` 且必须有主机名；否则向 stderr 输出明确错误并以非零状态退出。
  - 用 `SocketAddr` 解析 `BIND_ADDR`，并用 `tokio::net::TcpListener::bind` 绑定；解析或绑定失败同样非零退出。
  - 只打印监听地址与 `LIVEKIT_URL`，从不打印 `LIVEKIT_API_SECRET`；应用本身不启用会记录请求体的日志层。
- 请求处理拆成纯函数 `validate_join(req) -> Result<JoinInput, &'static str>` 与 `issue_token(cfg, input) -> Result<TokenResponse, ...>`：
  - 反序列化失败统一返回 HTTP 400 与 `{"error": "..."}`，不回显原始请求体或内部错误。
  - 去掉 `room`、`nickname` 首尾空白后按 Unicode 标量值计数：空或长度超过 32 / 24 分别返回具体字段的 400 错误。
  - 身份标识使用 `uuid` v4；每次请求独立生成，确保同昵称重复加入不会互踢。
  - `AccessToken::with_api_key(key, secret).with_identity(&id).with_name(&nickname).with_ttl(Duration::from_secs(12 * 3600)).with_grants(VideoGrants { room, room_join: true, can_publish: Some(true), can_subscribe: Some(true), can_publish_data: Some(false), ..Default::default() }).to_jwt()`。
  - 成功返回 HTTP 200 与 `{"url": LIVEKIT_URL, "token": jwt}`。
- 不实现 CORS、账号、限流或持久化。默认只监听 `127.0.0.1:8787`；局域网部署由使用者显式设置 `BIND_ADDR=0.0.0.0:8787`，同时把 `LIVEKIT_URL` 配成客户端可达的 `ws://<局域网地址>:7880`。README 明确说明：`POST /token` 没有鉴权，任何能访问该端口的人都能获得加入令牌，只应在可信局域网使用。

### 5. 麦克风链路：采集回调只入队，处理与节拍都在专用线程

```text
cpal 输入回调（设备采样率）
  → 下混为单声道 f32 → try_send 到有界通道（满则丢弃该块并计数）
  → 采集处理线程：流式重采样到 48 kHz → 20ms 输入块
  → GigaEdge quality48（同线程创建、处理、销毁）
  → 输出 FIFO → 每 20ms 生成 960 采样单声道帧
  → 门限与 300ms 保持 → i16 AudioFrame → 有界 async 队列
  → LiveKit NativeAudioSource::capture_frame
```

- 采集回调：
  - 使用默认输入设备与默认输入配置打开共享模式流，回调中不分配大缓冲、不加锁、不等待 Tokio，也不调用模型。
  - 将设备格式归一化为单声道 `f32`（多声道按算术平均下混），通过 `std::sync::mpsc::SyncSender<Vec<f32>>` 的 `try_send` 发送，容量 8 块；通道满时丢弃该块并累加丢弃计数。处理线程持有接收端，因此回调永不阻塞音频驱动线程。
  - 采集流在会话线程中创建并保存；`Stream` 必须留在存活作用域，不能在函数返回时被 Drop。
- 采集处理线程：
  - 每个会话一个，拥有自己的流式线性插值重采样器（`audio/resample.rs`）和 GigaEdge 上下文。GigaEdge 的模型加载、处理、销毁都发生在这一线程，满足可能的线程亲和要求。
  - 以 `Instant` 截止时间维持 20ms 节拍：每拍从重采样后的 48 kHz 输入缓存取 960 个采样；不足则补零（采集断流），超出 200ms 的积压则丢弃最旧数据。输入固定后调用 `ProcessChunkFp`（`in_sr = out_sr = 48000`），把返回的可变长度输出追加到输出 FIFO。
  - 从输出 FIFO 取 960 个采样组成当前帧，不足补零，超出部分留到下一拍；输出 FIFO 超过 80ms 时丢弃最旧数据以限制模型导致的延迟增长。通过给每拍固定输出一帧，满足“启动阶段发静音帧、跨帧输出重组、绝不发半帧”的规格；GigaEdge 的算法延迟表现为开头若干静音帧，而不是时间线空档。
  - 降噪上下文初始化失败或任一帧处理失败时切换到直通模式：丢弃 GigaEdge 输出 FIFO，后续每拍直接使用当前 960 个重采样输入采样，重置门限状态并通过一次性事件让 UI 显示“降噪不可用”。初始化失败时仍启动采集线程，只是跳过 GigaEdge。
- 门限状态机（每拍对最终 48 kHz 单声道帧计算 RMS dBFS，零帧按 -120 dBFS 处理）：
  - `level >= threshold`：放行当前帧，`hold_frames = 15`。
  - `level < threshold` 且 `hold_frames > 0`：放行当前帧，`hold_frames -= 1`；这使最后一个达标帧后的 300ms 内（第 1 至第 15 个后续帧）仍保持放行，第一个超过 300ms 的帧变为静音。
  - 否则：发送 960 个零采样，不发送衰减后的背景音。
  - 放行帧与降噪后帧逐采样一致，不做增益或衰减。门限比较使用 `f32` 电平与原子量中的整数 dB 值转换后的 `f32`，边界相等时按达标处理。
- 降噪不可用时的直通路径复用同一个门限状态机与同一个 20ms 节拍，确保降级不改变帧时序与门限语义；降噪中途失败的那一拍立即改用当前输入帧并重置保持计数，避免残留降噪延迟。
- 静音与取消静音：
  - `muted` 为真时，处理线程仍继续采集、重采样与降噪以保持实时状态，但每拍产出的帧直接丢弃、不送入发送队列，门限状态重置为关闭；`muted` 清除后的下一拍按当时帧正常判定。这样不会在取消静音时把静音期间积压的旧语音突然发出，也不需要销毁重建 GigaEdge。
  - LiveKit 侧调用 `LocalAudioTrack::mute()` / `unmute()` 同步远端可见的静音标记；停发帧保证静音期间连静音帧也不进入 `NativeAudioSource`。
- 发布：
  - `NativeAudioSource::new(AudioSourceOptions { echo_cancellation: false, noise_suppression: false, auto_gain_control: false }, 48000, 1, 200)`；创建名为 `microphone` 的轨道并以 `TrackSource::Microphone` 发布。关闭 SDK 自带处理，避免与 GigaEdge 叠加。
  - 处理线程通过容量 10 帧（200ms）的 Tokio 有界通道把帧交给发送任务；通道满时用 `try_send` 丢弃当前帧并计数，绝不阻塞处理线程。发送任务逐帧 `capture_frame(&frame).await`，失败时把麦克风标记为不可用并通知 UI。
  - 每帧为 `AudioFrame { data: Vec<i16>（960 个采样）, sample_rate: 48000, num_channels: 1, samples_per_channel: 960 }`；转换用 `clamp(-1.0, 1.0) * 32767.0` 四舍五入。
- 资源释放：先停 cpal 采集流，再设置停止标志并唤醒处理线程（用带超时的通道接收，保证 20ms 内可退出），等待线程结束（其中销毁 GigaEdge 上下文），最后丢弃发送队列与 LiveKit 音源。重新加入时全部重新创建。

选择自己实现最小流式线性插值重采样，而不是引入 `rubato` 等重采样库，是因为麦克风与输出都已经或即将由 GigaEdge 处理，剩下的只是 44.1/48 kHz 之间的语音转换；几十行带相位状态的插值即可满足规格与测试，减少依赖和构建时间。如果后续实测高频音质不可接受，只需替换 `audio/resample.rs`，不影响其他模块。

### 6. 播放混音：每个远端轨道一个有界缓冲，单回调混合

- 每条远端音频轨道在 `TrackSubscribed` 时用 `NativeAudioStream::new(audio_track.rtc_track(), 48000, 1)` 创建单声道 48 kHz 流，启动 Tokio 任务循环读取帧；收到 `TrackUnsubscribed` 或发送端离开时中止任务并从混音器删除该 SID。每个流只做 i16 → f32 归一化，然后把采样推入自己的缓冲。
- 混音器由 `Arc<Mutex<MixerState>>` 表示，状态包含 `BTreeMap<TrackSid, SourceBuffer>`，每个 `SourceBuffer` 是容量 9600 采样（200ms）的 `VecDeque<f32>`：
  - 写入：追加采样；若长度超过 9600，从队首移除多余采样，保持最多 200ms，且只影响该路。
  - 读取混合：每产生一个 48 kHz 混音采样，对所有源各弹出 1 个采样（空则贡献 0）并求和，结果 `clamp(-1.0, 1.0)` 后交给重采样。空的源不会重复上一段音频，恢复后从新数据继续，其他源不受影响。
- 输出在会话准备阶段打开默认输出设备的默认配置（采样率与声道数保持设备默认），使用 `build_output_stream` 的回调完成混音与输出：
  - 内部混合时钟固定 48 kHz 单声道。回调需要的设备采样数通过按 `48000 / 输出采样率` 步进的流式线性插值从混音结果取得，插值状态跨回调保留；每个输出采样复制到所有声道。
  - 回调只做“加锁 → 从各源取采样 → 重采样 → 写输出缓冲”，不做分配、日志或 awaits；音频设备错误回调通过通道通知会话循环，UI 显示输出设备不可用并继续保留房间与麦克风。
- 输出设备初始化成功即调用 `stream.play()`；离开或最终断开时先暂停并 Drop 输出流，清空混音器和所有源，再中止接收任务。由于回调持有混音器 `Arc`，必须在 Drop 输出流后再清空状态，避免设备线程访问已释放资源。
- 单声道混音把所有人都放在声场中央，符合“听清队友”的目标；没有实现每说话人声像或独立音量。

### 7. GigaEdge 适配：C 垫片隔离内存与 CRT

- Rust 不直接声明 `free` 或依赖 GigaEdge 返回指针的生命周期。`native/gigaedge_shim.c` 提供三个 C 函数：
  - 创建：接收 `config.yaml` 路径与采样率，内部完成 denoiser 初始化与上下文创建，返回不透明句柄和错误码。
  - 处理：接收输入 `float` 数组与长度、输出缓冲区与容量，内部调用 `ProcessChunkFp`，在垫片内立即释放 GigaEdge 返回的内存并把结果拷贝到调用方缓冲区，返回实际输出采样数（0 是合法的“仍在累积”）。
  - 销毁：先销毁上下文再释放 denoiser，最后清空句柄。
- 垫片保证“输入由 Rust 拥有、输出由 Rust 拥有、SDK 分配的内存只在垫片内释放”。GigaEdge 包的库文件形态（静态库或 DLL 导入库）与所需 CRT 在任务 1 下载并检查分发包后确定：垫片的 CRT 选项必须与 GigaEdge 库一致；若它使用动态 CRT，垫片用 `/MD`，Rust 侧仍按 LiveKit 要求静态链接 CRT，两侧只通过上述值拷贝接口交互。
- 初始化时先读 `quality48/onnx/config.yaml`（`engine_num_threads: 1`、`gpu: false`），模型与配置以分发包原样使用；配置路径从可执行文件所在目录的 `models/quality48/onnx/config.yaml` 解析，不依赖当前工作目录。`build.rs` 把模型目录与运行时 DLL 复制到 `target/<profile>/` 对应的可执行文件旁；`cargo bundle` 产物需要同样携带这些文件（在打包任务中验证）。
- 所有 GigaEdge 调用只发生在采集处理线程；Rust 侧包装把错误转成枚举，不把原始指针暴露给 `session` 或 `ui`。

### 8. 版本固定与验证策略

- `Cargo.toml` 固定 `livekit = "=0.15.0"`、`livekit-api = "=0.12.3"`；Rune 依赖固定为 `git = "https://github.com/anomalyco/rune", rev = "fbd2fa8c73c98b1a9f09ede28b907eb611edebab"`，`rune` 与 `rune-kit` 必须同源同 revision。`rust-toolchain.toml` 固定 `1.99.1` 与 `x86_64-pc-windows-msvc` 目标。
- 第一个实现任务先做构建冒烟：一个最小 Rune 窗口 + LiveKit 依赖 + C 垫片 + cpal 全部链接进同一个客户端二进制并启动，再写功能代码。如果出现原生符号冲突或工具链不兼容，先在这一步解决，不把问题带入业务代码。
- 验证分层：
  - 纯逻辑单元测试：令牌校验与 JWT 声明（含 `can_publish_data == false`、12 小时 TTL、每次 identity 不同）、门限与 15 帧保持、静音优先、重采样后的帧长、跨帧重组与慢启动补零、混音上下溢与削波、每源 200ms 上限。
  - 服务端测试：启动绑定随机端口，覆盖 200、400、非法 JSON、零环境变量默认值、非法 `LIVEKIT_URL`、响应与日志不含 secret。
  - UI 验证：按 Rune 官方 skill 使用 `--snap`、`--tree`、`--script` 对加入页、房间页、错误态、静音态、门限态做无头渲染与交互检查；`cargo test` 覆盖 Rune 状态测试。
  - 端到端人工验证：本机启动 `livekit-server --dev` 与 `nbspeak-server`，两个客户端用不同昵称加入同一房间，分别验证门限放行/保持/静音、远端说话高亮、成员加入离开、输出设备缺失时的降级、离开后重新加入；再用第二台机器验证局域网可达。真实麦克风与扬声器的听感无法由无头测试完全覆盖，作为验收步骤保留。
  - 关闭流程验证：在远端有声音、本机有采集时关闭窗口，确认进程在 2 秒内退出、设备被释放、服务端看到成员离开。

## Risks / Trade-offs

- [Rune 处于预发布阶段，API 可能已与文档不一致] → 固定本次验证过的 revision；以 `crates/rune` 源码与 `examples` 为准，UI 代码限制在 `ui/` 模块，使用无头快照与交互脚本回归。
- [LiveKit 的 libwebrtc 原生库、GigaEdge 库与 `+crt-static` 可能产生链接或 CRT 冲突] → 任务 1 先做最小二进制链接冒烟；GigaEdge 通过独立 C 垫片和值拷贝边界隔离 CRT；若 ONNX 运行时 DLL 需要额外依赖，与模型一起随包复制并在 README 列出。
- [GigaEdge 分发包实际目录、库形态与运行时 DLL 清单尚未在本机解压确认] → 首个任务下载后以实际内容为准更新 `resources/gigaedge` 布局、`build.rs` 链接参数与打包清单；若官方包不可得，功能仍可按降级路径交付，但需先向用户说明。
- [当前机器缺少 Rust、MSVC 与 protoc，无法立即构建] → 在任务 0 安装并锁版本，用 `rustc --version`、`cargo --version`、`cmake --version`、`protoc --version` 与最小构建确认环境；README 记录完整前置条件。
- [模型加载耗时或处理耗时导致启动静音、CPU 占用或掉帧] → 模型只在采集线程加载一次；每拍固定输出一帧并用有界 FIFO 限制积压；通道满丢弃并计数；把 `quality48` 换 `fast8` 作为后续优化选项，不进入 MVP 编码。
- [没有回声消除，外放时会产生回声] → MVP 明确要求使用耳机，加入页/README 给出提示；不引入 LiveKit 自带 AEC 或 GigaEdge AEC，避免与未确认的 SDK 行为叠加。
- [混音器共享锁在播放回调与网络任务之间竞争] → 临界区仅做固定数量源的拷贝与弹出，不分配；临界区外做设备写入。源数量为游戏房间规模（个位数），实测若有争用再改为每源独立无锁队列。
- [令牌服务无鉴权，且 `livekit-server --dev` 不适合公网] → 默认只监听回环地址，README 明确仅限可信局域网；TLS、鉴权、限流和 TURN 全部列为 MVP 之后的部署工作。
- [门限基于 GigaEdge 输出后的 RMS，模型延迟会让门限反应滞后于物理声音] → 这是保证不发送未降噪背景音的必要代价；20ms 帧 + 保持 300ms 的延迟仍远低于游戏语音可感知上限，必要时后续把门限计算前移并单独补偿。
- [线性插值重采样音质低于专业库] → 语音频段与 44.1/48 kHz 转换下差异有限，且实现简单可测；接口集中在 `resample.rs`，后续可无痛替换。
- [关闭窗口等待会话清理可能卡住] → 关闭等待最多 2 秒，超时直接结束进程；正常路径通过 `Ended` 事件确认后再关闭。

## Migration Plan

项目为全新工程，没有数据或既有接口需要迁移。实现按任务顺序分阶段落地：环境与构建冒烟 → 服务端令牌接口 → 音频与降噪纯逻辑 → 客户端 UI 与会话 → 播放混音 → 端到端验证与文档。若某阶段验证失败需要回滚，直接移除本 change 新增的 `crates/`、`scripts/`、`resources/` 与根配置文件即可；不会影响任何已有数据或部署。README 随功能同步更新，不维护多个版本。

## Open Questions

无。GigaEdge 分发包内部布局、DLL 清单和 CRT 方式属于任务 1 的执行确认项：它们不影响本设计选择的模块边界、线程模型或规格，只影响 `build.rs` 的具体参数与 `resources/gigaedge` 的文件清单。
