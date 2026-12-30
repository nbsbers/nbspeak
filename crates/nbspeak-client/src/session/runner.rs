//! 会话线程运行器：`SessionHandle`、命令通道、事件通道与
//! Tokio 会话主循环。
//!
//! 会话线程内创建 Tokio current-thread runtime，依次获取令牌、连接 LiveKit 房间，
//! 用 [`crate::session::snapshot`] 的纯函数把房间事件归并成 [`RoomSnapshot`]，
//! 通过独立的 `std::sync::mpsc` 事件通道推给 UI（[`SessionEvent`]）。
//! runner 本身不依赖 Rune 的 `AppHandle`；UI 层后续再把事件桥接过去。
//!
//! 结束路径：令牌失败 / 连接失败 / 用户离开 / 连接最终断开都会发送带原因的
//! [`SessionEvent::Ended`] 并让会话线程正常返回；线程退出前 runtime 被销毁，
//! 所有残留 Tokio 任务随之取消。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use livekit::prelude::{
    ConnectionQuality as LkConnectionQuality, Participant, RemoteParticipant, RemoteTrack, Room,
    RoomEvent as LiveRoomEvent, RoomOptions, TrackSource,
};
use livekit::DisconnectReason;
use tokio::sync::mpsc as tokio_mpsc;

use crate::audio::chain::{ChainNode, default_chain};
use crate::audio::playback::{MIX_BUFFER_SAMPLES, Mixer, OutputPlayer};
use crate::audio::sfx::SoundEffect;
use crate::session::mic_link::{MicProcessingOptions, MicSession};
use crate::session::notices::WARN_OUTPUT_UNAVAILABLE;
use crate::session::playback_link::PlaybackLink;
use crate::session::snapshot::{
    ConnectionQuality, ConnectionState, DEFAULT_METER_DB, RemoteMemberState, RoomEvent,
    RoomSnapshot, RoomState, apply_event, empty_state, snapshot as build_snapshot,
};
use crate::session::token_client;

/// 默认声音门限（dBFS）。
pub const DEFAULT_THRESHOLD_DB: i32 = -45;
/// 电平表初始值（dBFS，表示静音/无输入）。
pub const INITIAL_METER_DB: f32 = DEFAULT_METER_DB;
/// 会话线程名。
pub const SESSION_THREAD_NAME: &str = "nbspeak session";

/// 电平表合并推送节拍（最多 20Hz）。
const METER_INTERVAL: Duration = Duration::from_millis(50);
/// 离开/断开时等待房间清理的上限，保证会话线程能及时退出。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// 电平合法范围（dBFS）。
const METER_MIN_DB: f32 = -120.0;
const METER_MAX_DB: f32 = 0.0;

/// 发往会话线程的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    /// 离开房间：断开连接、清理资源并发送 `Ended(Left)`。
    Leave,
    /// 设置本机静音状态（写 `muted` 原子量并更新快照）。
    SetMuted(bool),
    /// 整体输出音量（0..=100）。
    SetMasterVolume(u8),
    /// 成员单独音量（0..=200）。
    SetMemberVolume { user_id: String, volume: u8 },
    /// 修改当前 LiveKit 显示名。
    SetLocalName(String),
}

/// 启动会话的初始参数。
#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub token_base: String,
    pub channel_id: String,
    pub token: String,
    pub threshold_db: i32,
    pub master_volume: u8,
    pub member_volumes: BTreeMap<String, u8>,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    /// 麦克风处理链顺序与启用状态。
    pub mic_chain: Vec<ChainNode>,
}

impl SessionOptions {
    pub fn new(
        token_base: impl Into<String>,
        channel_id: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        SessionOptions {
            token_base: token_base.into(),
            channel_id: channel_id.into(),
            token: token.into(),
            threshold_db: DEFAULT_THRESHOLD_DB,
            master_volume: 100,
            member_volumes: BTreeMap::new(),
            input_device: None,
            output_device: None,
            mic_chain: default_chain(),
        }
    }
}

/// 会话线程推送给 UI 的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// 成功进入房间后的首个完整快照。
    Entered(RoomSnapshot),
    /// 后续房间状态变化（成员、静音、说话人、重连、电平）的快照。
    Snapshot(RoomSnapshot),
    /// 房间页警告（降噪/麦克风/输出设备不可用、订阅失败等）。
    Warning(String),
    /// 会话结束；会话线程随后退出。
    Ended(EndReason),
}

/// 会话结束原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndReason {
    /// 用户主动离开（或命令通道关闭）。
    Left,
    /// 获取令牌失败（可读原因，不含令牌内容）。
    TokenFailed(String),
    /// 令牌请求返回 401：本机身份失效。
    Unauthorized,
    /// 连接房间失败（可读原因）。
    ConnectFailed(String),
    /// 连接中断且无法恢复 / 被服务器断开（可读原因）。
    Disconnected(String),
}

/// 会话句柄：UI 通过它发送命令、读取原子量并消费会话事件。
pub struct SessionHandle {
    /// 发往会话线程的命令通道（`Leave`、`SetMuted(bool)`）。
    pub commands: tokio_mpsc::UnboundedSender<SessionCommand>,
    /// 采集线程读取：是否静音。
    pub muted: Arc<AtomicBool>,
    /// 界面滑块写入、采集线程读取：门限（dBFS，默认 -40）。
    pub threshold_db: Arc<AtomicI32>,
    /// 采集线程写入、会话循环以不超过 20Hz 合并读取：当前电平（f32 位模式）。
    pub meter_db: Arc<AtomicU32>,
    /// 会话事件接收端（可经 [`SessionHandle::take_events`] 交给 UI 桥接线程消费）。
    events: Option<std_mpsc::Receiver<SessionEvent>>,
    /// 播放链路混音器（供观察缓冲状态）。
    mixer: Arc<Mutex<Mixer<String>>>,
    /// 会话线程句柄（退出时等待它结束）。
    thread: Option<JoinHandle<()>>,
}

impl SessionHandle {
    /// 启动名为 `nbspeak session` 的会话线程并返回句柄。
    pub fn spawn(options: SessionOptions) -> Self {
        Self::try_spawn(options).expect("创建会话线程失败")
    }

    /// 启动会话线程；线程创建失败时返回错误而不是 panic。
    pub fn try_spawn(options: SessionOptions) -> std::io::Result<Self> {
        let (command_tx, command_rx) = tokio_mpsc::unbounded_channel();
        let (event_tx, event_rx) = std_mpsc::channel();
        let muted = Arc::new(AtomicBool::new(false));
        let threshold_db = Arc::new(AtomicI32::new(options.threshold_db.clamp(-60, -20)));
        let meter_db = Arc::new(AtomicU32::new(INITIAL_METER_DB.to_bits()));
        let mixer = Arc::new(Mutex::new(Mixer::<String>::new(MIX_BUFFER_SAMPLES)));

        let params = SessionParams {
            token_base: options.token_base,
            channel_id: options.channel_id,
            token: options.token,
            initial_master_volume: options.master_volume,
            initial_member_volumes: options.member_volumes,
            input_device: options.input_device,
            output_device: options.output_device,
            mic_chain: options.mic_chain,
            commands: command_rx,
            events: event_tx,
            muted: Arc::clone(&muted),
            threshold_db: Arc::clone(&threshold_db),
            meter_db: Arc::clone(&meter_db),
            mixer: Arc::clone(&mixer),
        };
        let thread = thread::Builder::new()
            .name(SESSION_THREAD_NAME.to_string())
            .spawn(move || run_session_thread(params))?;

        Ok(Self {
            commands: command_tx,
            muted,
            threshold_db,
            meter_db,
            events: Some(event_rx),
            mixer,
            thread: Some(thread),
        })
    }

    /// 发送一条命令；会话已结束时返回 false。
    pub fn send_command(&self, command: SessionCommand) -> bool {
        self.commands.send(command).is_ok()
    }

    /// 请求离开房间：断开连接、清理资源并收到 `Ended(Left)`。
    pub fn leave(&self) -> bool {
        self.send_command(SessionCommand::Leave)
    }

    /// 立即写 `muted` 原子量（采集线程马上停发），再通知会话线程更新快照。
    pub fn set_muted(&self, muted: bool) -> bool {
        self.muted.store(muted, Ordering::SeqCst);
        self.send_command(SessionCommand::SetMuted(muted))
    }

    /// 当前是否静音。
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// 当前门限（dBFS）。
    pub fn threshold_db(&self) -> i32 {
        self.threshold_db.load(Ordering::Relaxed)
    }

    /// 写入门限（dBFS），下一帧采集处理即生效。
    pub fn set_threshold_db(&self, db: i32) {
        self.threshold_db.store(db, Ordering::Relaxed);
    }

    /// 设置整体输出音量（0..=100）。
    pub fn set_master_volume(&self, volume: u8) -> bool {
        self.send_command(SessionCommand::SetMasterVolume(volume))
    }

    /// 设置成员单独音量（0..=200）。
    pub fn set_member_volume(&self, user_id: impl Into<String>, volume: u8) -> bool {
        self.send_command(SessionCommand::SetMemberVolume {
            user_id: user_id.into(),
            volume,
        })
    }

    /// 修改当前房间内本机显示名。
    pub fn set_local_name(&self, name: impl Into<String>) -> bool {
        self.send_command(SessionCommand::SetLocalName(name.into()))
    }

    /// 当前电平（dBFS）。
    pub fn meter_db(&self) -> f32 {
        f32::from_bits(self.meter_db.load(Ordering::Relaxed))
    }

    /// 写入当前电平（dBFS，以 f32 位模式存储）。
    pub fn store_meter_db(&self, db: f32) {
        self.meter_db.store(db.to_bits(), Ordering::Relaxed);
    }

    /// 非阻塞读取一条会话事件。
    pub fn try_recv_event(&self) -> Result<SessionEvent, std_mpsc::TryRecvError> {
        match &self.events {
            Some(events) => events.try_recv(),
            None => Err(std_mpsc::TryRecvError::Disconnected),
        }
    }

    /// 带超时读取一条会话事件。
    pub fn recv_event_timeout(
        &self,
        timeout: Duration,
    ) -> Result<SessionEvent, std_mpsc::RecvTimeoutError> {
        match &self.events {
            Some(events) => events.recv_timeout(timeout),
            None => Err(std_mpsc::RecvTimeoutError::Disconnected),
        }
    }

    /// 取出事件接收端（UI 桥接线程消费；取出后 `recv_event_timeout` 等返回 Disconnected）。
    pub fn take_events(&mut self) -> Option<std_mpsc::Receiver<SessionEvent>> {
        self.events.take()
    }

    /// 混音器当前源数量。
    pub fn playback_source_count(&self) -> usize {
        self.mixer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .source_count()
    }

    /// 混音器全部源的缓冲采样总数。
    pub fn playback_total_buffered(&self) -> usize {
        self.mixer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .total_buffered()
    }

    /// 会话线程是否已经结束。
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|thread| thread.is_finished())
    }

    /// 在超时内等待会话线程退出；返回是否已退出（不消费 JoinHandle）。
    pub fn wait_joined(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_finished() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            thread::sleep((deadline - now).min(Duration::from_millis(5)));
        }
    }

    /// 阻塞等待会话线程结束并回收资源；可重复调用。
    pub fn join(&mut self) -> thread::Result<()> {
        match self.thread.take() {
            Some(handle) => handle.join(),
            None => Ok(()),
        }
    }
}

/// 会话线程参数。
struct SessionParams {
    token_base: String,
    channel_id: String,
    token: String,
    initial_master_volume: u8,
    initial_member_volumes: BTreeMap<String, u8>,
    input_device: Option<String>,
    output_device: Option<String>,
    mic_chain: Vec<ChainNode>,
    commands: tokio_mpsc::UnboundedReceiver<SessionCommand>,
    events: std_mpsc::Sender<SessionEvent>,
    muted: Arc<AtomicBool>,
    threshold_db: Arc<AtomicI32>,
    meter_db: Arc<AtomicU32>,
    mixer: Arc<Mutex<Mixer<String>>>,
}

/// 会话线程入口：创建 current-thread Tokio runtime 并阻塞运行会话主循环。
fn run_session_thread(params: SessionParams) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            let _ = params.events.send(SessionEvent::Ended(EndReason::Disconnected(
                format!("无法初始化会话运行时：{err}"),
            )));
            return;
        }
    };
    runtime.block_on(run_session(params));
    // runtime 在此 Drop：所有残留 Tokio 任务（含 SDK 内部任务）随运行时销毁而取消，
    // 会话线程随后正常返回。
}

/// 等待房间清理完成；超时则放弃等待，运行时销毁会取消残留任务。
async fn close_room(room: &Room) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, room.close()).await;
}

/// 会话主循环：获取令牌 → 连接房间 → 事件/命令/电平/关闭循环。
async fn run_session(params: SessionParams) {
    let SessionParams {
        token_base,
        channel_id,
        token,
        initial_master_volume,
        initial_member_volumes,
        input_device,
        output_device,
        mic_chain,
        mut commands,
        events,
        muted,
        threshold_db,
        meter_db,
        mixer,
    } = params;

    // 连接前也要处理音量/改名命令，避免 UI 操作丢失。
    #[derive(Default)]
    struct Pending {
        master_volume: u8,
        member_volumes: BTreeMap<String, u8>,
        local_name: Option<String>,
    }
    let mut pending = Pending {
        master_volume: initial_master_volume.min(100),
        member_volumes: initial_member_volumes
            .into_iter()
            .map(|(k, v)| (k, v.min(200)))
            .collect(),
        local_name: None,
    };

    macro_rules! handle_pre_connect {
        ($command:expr) => {
            match $command {
                Some(SessionCommand::SetMuted(value)) => {
                    muted.store(value, Ordering::SeqCst);
                }
                Some(SessionCommand::SetMasterVolume(volume)) => {
                    pending.master_volume = volume.min(100);
                    mixer
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .set_master_gain(pending.master_volume as f32 / 100.0);
                }
                Some(SessionCommand::SetMemberVolume { user_id, volume }) => {
                    pending.member_volumes.insert(user_id, volume.min(200));
                }
                Some(SessionCommand::SetLocalName(name)) => {
                    pending.local_name = Some(name);
                }
                Some(SessionCommand::Leave) | None => {
                    let _ = events.send(SessionEvent::Ended(EndReason::Left));
                    return;
                }
            }
        };
    }

    // 1. 获取令牌（等待期间同样响应离开/关闭与命令）。
    let token_result = {
        let future = token_client::fetch_token(&token_base, &channel_id, &token);
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => break result,
                command = commands.recv() => handle_pre_connect!(command),
            }
        }
    };
    let connect_info = match token_result {
        Ok(info) => info,
        Err(token_client::TokenClientError::Unauthorized) => {
            let _ = events.send(SessionEvent::Ended(EndReason::Unauthorized));
            return;
        }
        Err(err) => {
            let _ = events.send(SessionEvent::Ended(EndReason::TokenFailed(
                err.message().to_string(),
            )));
            return;
        }
    };

    // 2. 连接房间（等待期间同样响应离开/关闭与命令）。
    let connect_result = {
        let future = Room::connect(
            &connect_info.url,
            &connect_info.token,
            RoomOptions::default(),
        );
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => break result,
                command = commands.recv() => handle_pre_connect!(command),
            }
        }
    };
    let (room, mut room_events) = match connect_result {
        Ok(connected) => connected,
        Err(err) => {
            let _ = events.send(SessionEvent::Ended(EndReason::ConnectFailed(format!(
                "连接房间失败：{err}"
            ))));
            return;
        }
    };

    // 3. 音频链路：输出设备/麦克风失败只记警告，不阻断加入。
    let mut playback = match OutputPlayer::open(
        Arc::clone(&mixer),
        output_device.as_deref(),
    ) {
        Ok(player) => PlaybackLink::new(Arc::clone(&mixer), Some(player)),
        Err(err) => {
            let _ = events.send(SessionEvent::Warning(format!(
                "{WARN_OUTPUT_UNAVAILABLE}（{err}）"
            )));
            PlaybackLink::new(Arc::clone(&mixer), None)
        }
    };
    playback.set_master_volume(pending.master_volume);
    for (user_id, volume) in &pending.member_volumes {
        playback.set_member_volume(user_id, *volume);
    }
    playback.reconcile_from_room(&room);
    playback.play_sfx(SoundEffect::Join);
    let mic_processing = MicProcessingOptions { chain: mic_chain };
    let mut mic_session = match MicSession::start(
        &room,
        Arc::clone(&muted),
        threshold_db,
        Arc::clone(&meter_db),
        input_device.as_deref(),
        mic_processing,
        events.clone(),
    )
    .await
    {
        Ok(session) => Some(session),
        Err(warning) => {
            let _ = events.send(SessionEvent::Warning(warning));
            None
        }
    };

    // 4. 建立初始状态：本机 + 连接时已在房间内的远端成员 + 本机静音/电平/连接质量。
    let local = room.local_participant();
    let local_identity = local.identity().as_str().to_string();
    let mut local_name = local.name();
    if let Some(name) = pending.local_name.clone() {
        let _ = local.set_name(name.clone()).await;
        local_name = name;
    }
    let remote = collect_remote_roster(&room);
    let local_muted = muted.load(Ordering::SeqCst);
    let initial_meter = sanitize_meter_db(f32::from_bits(meter_db.load(Ordering::Relaxed)));
    let initial_quality = map_connection_quality(local.connection_quality());
    let mut state = SessionState::new(
        room.name(),
        local_identity.clone(),
        local_name,
        remote,
        local_muted,
        initial_meter,
        initial_quality,
    );

    if events
        .send(SessionEvent::Entered(state.snapshot()))
        .is_err()
    {
        release_audio(&mut mic_session, &mut playback);
        close_room(&room).await;
        return;
    }

    // 5. 会话循环：房间事件、命令、电平合并节拍三方并发等待。
    let mut meter_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + METER_INTERVAL,
        METER_INTERVAL,
    );
    meter_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut end_reason: Option<EndReason> = None;
    loop {
        tokio::select! {
            event = room_events.recv() => {
                let Some(event) = event else {
                    end_reason = Some(EndReason::Disconnected(
                        "连接已断开：房间事件流已结束".to_string(),
                    ));
                    break;
                };
                match handle_live_event(event, &room, &local_identity, &mut state, &muted, &mut playback) {
                    LiveAction::None => {}
                    LiveAction::Snapshot(snapshot) => {
                        if events.send(SessionEvent::Snapshot(snapshot)).is_err() {
                            break;
                        }
                    }
                    LiveAction::Warning(text) => {
                        let _ = events.send(SessionEvent::Warning(text));
                    }
                    LiveAction::Ended { reason } => {
                        end_reason = Some(reason);
                        break;
                    }
                }
            }
            command = commands.recv() => match command {
                Some(SessionCommand::SetMuted(value)) => {
                    let was_muted = state.local_muted();
                    if let Some(mic) = &mic_session {
                        mic.set_muted(value);
                    } else {
                        muted.store(value, Ordering::SeqCst);
                    }
                    if was_muted != value {
                        playback.play_sfx(if value {
                            SoundEffect::Mute
                        } else {
                            SoundEffect::Unmute
                        });
                    }
                    let snapshot = state.apply(SessionInput::SetMuted(value));
                    if events.send(SessionEvent::Snapshot(snapshot)).is_err() {
                        break;
                    }
                }
                Some(SessionCommand::SetMasterVolume(volume)) => {
                    let volume = volume.min(100);
                    pending.master_volume = volume;
                    playback.set_master_volume(volume);
                }
                Some(SessionCommand::SetMemberVolume { user_id, volume }) => {
                    let volume = volume.min(200);
                    pending.member_volumes.insert(user_id.clone(), volume);
                    playback.set_member_volume(&user_id, volume);
                }
                Some(SessionCommand::SetLocalName(name)) => {
                    pending.local_name = Some(name.clone());
                    let _ = local.set_name(name.clone()).await;
                    let snapshot = state.apply(SessionInput::LocalNameChanged { name });
                    if events.send(SessionEvent::Snapshot(snapshot)).is_err() {
                        break;
                    }
                }
                Some(SessionCommand::Leave) => {
                    // 先播放退出音效并等待输出完成，再关闭音频设备与会话。
                    let wait = SoundEffect::Leave.duration() + Duration::from_millis(30);
                    playback.play_sfx(SoundEffect::Leave);
                    if playback.has_output() {
                        tokio::time::sleep(wait).await;
                    }
                    end_reason = Some(EndReason::Left);
                    break;
                }
                None => {
                    end_reason = Some(EndReason::Left);
                    break;
                }
            },
            _ = meter_tick.tick() => {
                playback.poll_errors(&events);
                let latest = sanitize_meter_db(f32::from_bits(meter_db.load(Ordering::Relaxed)));
                if let Some(snapshot) = state.set_meter_db(latest) {
                    if events.send(SessionEvent::Snapshot(snapshot)).is_err() {
                        break;
                    }
                }
            }
        }
    }
    // 释放顺序：停采集 → 停线程（销毁上下文）→ 停止播放并清空混音器 → 断开房间。
    release_audio(&mut mic_session, &mut playback);
    close_room(&room).await;
    if let Some(reason) = end_reason {
        let _ = events.send(SessionEvent::Ended(reason));
    }
    // 离开作用域时 runtime 在 run_session_thread 中销毁，不残留 Tokio 任务。
}

/// 停止麦克风链路与播放链路。
fn release_audio(mic_session: &mut Option<MicSession>, playback: &mut PlaybackLink) {
    if let Some(mut mic) = mic_session.take() {
        mic.stop();
    }
    playback.shutdown();
}

/// 处理一条 LiveKit 房间事件的结果。
enum LiveAction {
    /// 事件与快照无关，忽略。
    None,
    /// 推送新快照。
    Snapshot(RoomSnapshot),
    /// 推送一条房间页警告。
    Warning(String),
    /// 结束会话；发送 Ended 前先完成资源释放。
    Ended { reason: EndReason },
}

/// 把 LiveKit 房间事件映射为会话状态机输入并返回对应动作。
fn map_connection_quality(quality: LkConnectionQuality) -> ConnectionQuality {
    match quality {
        LkConnectionQuality::Excellent => ConnectionQuality::Excellent,
        LkConnectionQuality::Good => ConnectionQuality::Good,
        LkConnectionQuality::Poor => ConnectionQuality::Poor,
        LkConnectionQuality::Lost => ConnectionQuality::Lost,
    }
}

fn handle_live_event(
    event: LiveRoomEvent,
    room: &Room,
    local_identity: &str,
    state: &mut SessionState,
    muted: &AtomicBool,
    playback: &mut PlaybackLink,
) -> LiveAction {
    match event {
        LiveRoomEvent::ParticipantConnected(participant) => {
            let identity = participant.identity().as_str().to_string();
            let name = participant.name();
            let remote_muted = remote_mic_muted(&participant);
            playback.play_sfx(SoundEffect::Join);
            LiveAction::Snapshot(state.apply(SessionInput::ParticipantConnected {
                identity,
                name,
                muted: remote_muted,
            }))
        }
        LiveRoomEvent::ParticipantDisconnected(participant) => {
            let identity = participant.identity().as_str().to_string();
            playback.play_sfx(SoundEffect::Leave);
            playback.on_participant_left(&identity);
            LiveAction::Snapshot(state.apply(SessionInput::ParticipantDisconnected { identity }))
        }
        LiveRoomEvent::ParticipantNameChanged { participant, name, .. } => {
            let identity = participant.identity().as_str().to_string();
            LiveAction::Snapshot(
                state.apply(SessionInput::ParticipantNameChanged { identity, name }),
            )
        }
        LiveRoomEvent::TrackMuted {
            participant,
            publication,
        } => {
            if publication.source() != TrackSource::Microphone {
                return LiveAction::None;
            }
            let identity = participant.identity().as_str().to_string();
            if matches!(&participant, Participant::Local(_)) {
                muted.store(true, Ordering::SeqCst);
            } else {
                playback.play_sfx(SoundEffect::Mute);
            }
            LiveAction::Snapshot(state.apply(SessionInput::TrackMuted { identity }))
        }
        LiveRoomEvent::TrackUnmuted {
            participant,
            publication,
        } => {
            if publication.source() != TrackSource::Microphone {
                return LiveAction::None;
            }
            let identity = participant.identity().as_str().to_string();
            if matches!(&participant, Participant::Local(_)) {
                muted.store(false, Ordering::SeqCst);
            } else {
                playback.play_sfx(SoundEffect::Unmute);
            }
            LiveAction::Snapshot(state.apply(SessionInput::TrackUnmuted { identity }))
        }
        LiveRoomEvent::ActiveSpeakersChanged { speakers } => {
            let identities: BTreeSet<String> = speakers
                .iter()
                .map(|participant| participant.identity().as_str().to_string())
                .collect();
            LiveAction::Snapshot(
                state.apply(SessionInput::ActiveSpeakersChanged { identities }),
            )
        }
        LiveRoomEvent::ConnectionQualityChanged {
            participant,
            quality,
        } => {
            if participant.identity().as_str() == local_identity {
                LiveAction::Snapshot(state.apply(SessionInput::ConnectionQualityChanged(
                    map_connection_quality(quality),
                )))
            } else {
                LiveAction::None
            }
        }
        LiveRoomEvent::Reconnecting => {
            LiveAction::Snapshot(state.apply(SessionInput::Reconnecting))
        }
        LiveRoomEvent::Reconnected => {
            // 重连成功：从房间重新读取远端名单（含静音状态），并对账播放源。
            let remote = collect_remote_roster(room);
            playback.reconcile_from_room(room);
            LiveAction::Snapshot(state.apply(SessionInput::Reconnected { remote }))
        }
        LiveRoomEvent::TrackSubscribed {
            track,
            publication,
            participant,
        } => {
            if let RemoteTrack::Audio(audio) = track {
                playback.subscribe_audio_track(
                    publication.sid().to_string(),
                    participant.identity().as_str().to_string(),
                    audio.rtc_track(),
                );
            }
            LiveAction::None
        }
        LiveRoomEvent::TrackUnsubscribed {
            publication,
            participant: _,
            track: _,
        } => {
            playback.unsubscribe(&publication.sid().to_string());
            LiveAction::None
        }
        LiveRoomEvent::TrackSubscriptionFailed {
            participant,
            error,
            track_sid,
        } => LiveAction::Warning(subscription_failure_warning(
            participant.identity().as_str(),
            &track_sid.to_string(),
            &format!("{error:?}"),
        )),
        LiveRoomEvent::ConnectionStateChanged(connection) => {
            // 仅作为重连状态的补充信号；最终断开必须等带 reason 的 Disconnected。
            if matches!(connection, livekit::ConnectionState::Reconnecting)
                && state.connection() != &ConnectionState::Reconnecting
            {
                LiveAction::Snapshot(state.apply(SessionInput::Reconnecting))
            } else {
                LiveAction::None
            }
        }
        LiveRoomEvent::Disconnected { reason } => LiveAction::Ended {
            reason: EndReason::Disconnected(format!(
                "连接已断开：{}",
                disconnect_reason_text(reason)
            )),
        },
        _ => LiveAction::None,
    }
}

/// 远端轨道订阅失败时的可读警告文本（只记警告，不结束会话）。
fn subscription_failure_warning(identity: &str, track_sid: &str, error: &str) -> String {
    format!("音频订阅失败：成员 {identity} 的轨道 {track_sid}（{error}）")
}

/// 读取远端成员的麦克风静音状态：存在麦克风发布且全部处于静音时视为静音。
fn remote_mic_muted(participant: &RemoteParticipant) -> bool {
    let muted_flags: Vec<bool> = participant
        .track_publications()
        .into_values()
        .filter(|publication| publication.source() == TrackSource::Microphone)
        .map(|publication| publication.is_muted())
        .collect();
    !muted_flags.is_empty() && muted_flags.iter().all(|muted| *muted)
}

/// 从房间当前状态读取全部远端成员（含静音状态），按 identity 排序。
fn collect_remote_roster(room: &Room) -> Vec<RemoteMemberState> {
    let mut roster: Vec<RemoteMemberState> = room
        .remote_participants()
        .into_values()
        .map(|participant| RemoteMemberState {
            identity: participant.identity().as_str().to_string(),
            name: participant.name(),
            muted: remote_mic_muted(&participant),
        })
        .collect();
    roster.sort_by(|left, right| left.identity.cmp(&right.identity));
    roster
}

/// 规整电平到有限且合法的 dBFS 范围。
fn sanitize_meter_db(raw: f32) -> f32 {
    if raw.is_finite() {
        raw.clamp(METER_MIN_DB, METER_MAX_DB)
    } else {
        METER_MIN_DB
    }
}

/// 把 LiveKit 断开原因映射为可读中文。
fn disconnect_reason_text(reason: DisconnectReason) -> &'static str {
    match reason {
        DisconnectReason::UnknownReason => "未知原因",
        DisconnectReason::ClientInitiated => "本机主动断开",
        DisconnectReason::DuplicateIdentity => "相同身份在其他客户端加入",
        DisconnectReason::ServerShutdown => "媒体服务器正在关闭",
        DisconnectReason::ParticipantRemoved => "已被移出房间",
        DisconnectReason::RoomDeleted => "房间已被删除",
        DisconnectReason::StateMismatch => "会话状态不匹配，重连失败",
        DisconnectReason::JoinFailure => "加入房间失败",
        DisconnectReason::Migration => "连接已迁移",
        DisconnectReason::SignalClose => "信令连接意外关闭",
        DisconnectReason::RoomClosed => "房间已关闭",
        DisconnectReason::UserUnavailable => "对方暂时无法接听",
        DisconnectReason::UserRejected => "对方拒绝了通话",
        DisconnectReason::SipTrunkFailure => "SIP 中继失败",
        DisconnectReason::ConnectionTimeout => "连接超时",
        DisconnectReason::MediaFailure => "媒体传输失败",
        DisconnectReason::AgentError => "代理端出错",
    }
}

/// 会话状态机的输入事件（与 LiveKit SDK 解耦，便于单测重连等状态序列）。
#[derive(Debug, Clone)]
enum SessionInput {
    ParticipantConnected {
        identity: String,
        name: String,
        muted: bool,
    },
    ParticipantDisconnected {
        identity: String,
    },
    ParticipantNameChanged {
        identity: String,
        name: String,
    },
    TrackMuted {
        identity: String,
    },
    TrackUnmuted {
        identity: String,
    },
    ActiveSpeakersChanged {
        identities: BTreeSet<String>,
    },
    Reconnecting,
    Reconnected {
        remote: Vec<RemoteMemberState>,
    },
    SetMuted(bool),
    LocalNameChanged {
        name: String,
    },
    ConnectionQualityChanged(ConnectionQuality),
}

/// 会话状态机：持有权威房间状态与本机 identity，把输入归并为最新快照。
struct SessionState {
    room: RoomState,
    local_identity: String,
}

impl SessionState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        room_name: impl Into<String>,
        local_identity: String,
        local_name: String,
        remote: Vec<RemoteMemberState>,
        local_muted: bool,
        meter_db: f32,
        connection_quality: ConnectionQuality,
    ) -> Self {
        let mut room = empty_state(room_name);
        room = apply_event(
            &room,
            &RoomEvent::LocalEntered {
                identity: local_identity.clone(),
                name: local_name,
            },
        );
        if !remote.is_empty() {
            // 连接时房间已存在的远端成员：走 Reconnected 的整体替换路径。
            room = apply_event(&room, &RoomEvent::Reconnected { remote });
        }
        if local_muted {
            room = apply_event(
                &room,
                &RoomEvent::TrackMuted {
                    identity: local_identity.clone(),
                },
            );
        }
        room = room.with_meter_db(meter_db);
        room = room.with_connection_quality(connection_quality);
        Self {
            room,
            local_identity,
        }
    }

    /// 应用一条输入并返回重建后的快照。
    fn apply(&mut self, input: SessionInput) -> RoomSnapshot {
        match input {
            SessionInput::ParticipantConnected {
                identity,
                name,
                muted,
            } => {
                self.room = apply_event(
                    &self.room,
                    &RoomEvent::ParticipantConnected {
                        identity: identity.clone(),
                        name,
                    },
                );
                if muted {
                    self.room = apply_event(&self.room, &RoomEvent::TrackMuted { identity });
                }
            }
            SessionInput::ParticipantDisconnected { identity } => {
                // 重连中保留成员列表：SDK 全量重连开始时会先移除全部远端成员，
                // 这里忽略这些中间移除事件，等 Reconnected 用最新名单整体替换。
                if self.room.connection() != &ConnectionState::Reconnecting {
                    self.room = apply_event(
                        &self.room,
                        &RoomEvent::ParticipantDisconnected { identity },
                    );
                }
            }
            SessionInput::ParticipantNameChanged { identity, name } => {
                self.room = apply_event(
                    &self.room,
                    &RoomEvent::ParticipantNameChanged { identity, name },
                );
            }
            SessionInput::TrackMuted { identity } => {
                self.room = apply_event(&self.room, &RoomEvent::TrackMuted { identity });
            }
            SessionInput::TrackUnmuted { identity } => {
                self.room = apply_event(&self.room, &RoomEvent::TrackUnmuted { identity });
            }
            SessionInput::ActiveSpeakersChanged { identities } => {
                self.room = apply_event(
                    &self.room,
                    &RoomEvent::ActiveSpeakersChanged { identities },
                );
            }
            SessionInput::Reconnecting => {
                self.room = apply_event(&self.room, &RoomEvent::Reconnecting);
            }
            SessionInput::Reconnected { remote } => {
                self.room = apply_event(&self.room, &RoomEvent::Reconnected { remote });
            }
            SessionInput::SetMuted(value) => {
                let identity = self.local_identity.clone();
                let event = if value {
                    RoomEvent::TrackMuted { identity }
                } else {
                    RoomEvent::TrackUnmuted { identity }
                };
                self.room = apply_event(&self.room, &event);
            }
            SessionInput::LocalNameChanged { name } => {
                let identity = self.local_identity.clone();
                self.room = apply_event(
                    &self.room,
                    &RoomEvent::ParticipantNameChanged { identity, name },
                );
            }
            SessionInput::ConnectionQualityChanged(quality) => {
                self.room = apply_event(&self.room, &RoomEvent::ConnectionQualityChanged { quality });
            }
        }
        self.snapshot()
    }

    fn snapshot(&self) -> RoomSnapshot {
        build_snapshot(&self.room)
    }

    fn connection(&self) -> &ConnectionState {
        self.room.connection()
    }

    fn local_muted(&self) -> bool {
        self.snapshot()
            .members
            .iter()
            .find(|member| member.is_local)
            .is_some_and(|member| member.muted)
    }

    /// 合并最新电平；发生变化时返回新快照，未变化返回 None（避免高频冗余推送）。
    fn set_meter_db(&mut self, meter_db: f32) -> Option<RoomSnapshot> {
        if self.room.meter_db().to_bits() == meter_db.to_bits() {
            return None;
        }
        self.room = self.room.clone().with_meter_db(meter_db);
        Some(self.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};

    // ---------- 测试辅助 ----------

    /// 读取事件直到收到 `Ended`；期间收到的快照事件被忽略。
    fn wait_ended(handle: &SessionHandle, timeout: Duration) -> EndReason {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .expect("等待 Ended 事件超时");
            match handle.recv_event_timeout(remaining) {
                Ok(SessionEvent::Ended(reason)) => return reason,
                Ok(_) => {}
                Err(err) => panic!("等待 Ended 事件失败：{err:?}"),
            }
        }
    }

    /// 读取事件直到某条快照满足条件。
    fn wait_snapshot(
        handle: &SessionHandle,
        timeout: Duration,
        mut predicate: impl FnMut(&RoomSnapshot) -> bool,
    ) -> Result<RoomSnapshot, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err("等待快照超时".to_string());
            };
            match handle.recv_event_timeout(remaining) {
                Ok(SessionEvent::Entered(snapshot)) | Ok(SessionEvent::Snapshot(snapshot)) => {
                    if predicate(&snapshot) {
                        return Ok(snapshot);
                    }
                }
                Ok(SessionEvent::Ended(reason)) => {
                    return Err(format!("会话在等待快照时结束：{reason:?}"));
                }
                Ok(SessionEvent::Warning(_)) => {}
                Err(err) => return Err(format!("等待快照失败：{err:?}")),
            }
        }
    }

    /// 极简假令牌服务：处理一次请求后返回固定 JSON。
    fn spawn_fake_token_server(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定假令牌服务");
        let addr = listener.local_addr().expect("获取假令牌服务地址");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                break;
            }
        });
        format!("http://{addr}")
    }

    /// 极简慢令牌服务：接受连接后延迟响应（用于验证等待令牌期间可离开）。
    fn spawn_slow_token_server(delay: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定慢令牌服务");
        let addr = listener.local_addr().expect("获取慢令牌服务地址");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                thread::sleep(delay);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                );
                let _ = stream.flush();
                break;
            }
        });
        format!("http://{addr}")
    }

    fn opts(token_base: impl Into<String>, channel_id: impl Into<String>) -> SessionOptions {
        SessionOptions::new(token_base, channel_id, "test-token")
    }

    // ---------- 失败路径 ----------

    #[test]
    fn token_failure_reports_reason_and_exits() {
        let mut handle = SessionHandle::spawn(opts("http://127.0.0.1:1", "测试房间"));
        let reason = wait_ended(&handle, Duration::from_secs(15));
        match reason {
            EndReason::TokenFailed(message) => {
                assert!(!message.is_empty(), "令牌失败原因必须可读");
            }
            other => panic!("应收到 Ended(TokenFailed)，实际：{other:?}"),
        }
        assert!(
            handle.wait_joined(Duration::from_secs(5)),
            "令牌失败后会话线程应及时退出"
        );
        handle.join().expect("会话线程应正常返回");
    }

    #[test]
    fn connect_failure_reports_reason_and_exits() {
        let token_base = spawn_fake_token_server(r#"{"url":"ws://127.0.0.1:1","token":"fake"}"#);
        let mut handle = SessionHandle::spawn(opts(&token_base, "测试房间"));
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut unexpected_room_event = None;
        let reason = loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .expect("等待连接失败 Ended 事件超时");
            match handle.recv_event_timeout(remaining) {
                Ok(SessionEvent::Ended(reason)) => break reason,
                Ok(other) => unexpected_room_event = Some(other),
                Err(err) => panic!("等待 Ended 事件失败：{err:?}"),
            }
        };
        assert!(
            unexpected_room_event.is_none(),
            "连接失败不应推送房间快照：{unexpected_room_event:?}"
        );
        match reason {
            EndReason::ConnectFailed(message) => {
                assert!(!message.is_empty(), "连接失败原因必须可读");
            }
            other => panic!("应收到 Ended(ConnectFailed)，实际：{other:?}"),
        }
        assert!(
            handle.wait_joined(Duration::from_secs(5)),
            "连接失败后会话线程应及时退出"
        );
        handle.join().expect("会话线程应正常返回");
    }

    #[test]
    fn leave_during_token_fetch_exits_promptly() {
        let token_base = spawn_slow_token_server(Duration::from_secs(5));
        let mut handle = SessionHandle::spawn(opts(&token_base, "测试房间"));
        // 给会话线程一点时间进入等待令牌状态。
        thread::sleep(Duration::from_millis(100));
        assert!(handle.leave(), "会话应仍在运行并可接收 Leave");
        let reason = wait_ended(&handle, Duration::from_secs(2));
        assert_eq!(reason, EndReason::Left);
        assert!(
            handle.wait_joined(Duration::from_secs(2)),
            "Leave 后会话线程应迅速退出"
        );
        handle.join().expect("会话线程应正常返回");
    }

    #[test]
    fn connection_quality_maps_all_livekit_levels() {
        assert_eq!(map_connection_quality(LkConnectionQuality::Excellent), ConnectionQuality::Excellent);
        assert_eq!(map_connection_quality(LkConnectionQuality::Good), ConnectionQuality::Good);
        assert_eq!(map_connection_quality(LkConnectionQuality::Poor), ConnectionQuality::Poor);
        assert_eq!(map_connection_quality(LkConnectionQuality::Lost), ConnectionQuality::Lost);
    }

    #[test]
    fn session_state_updates_quality_and_local_name() {
        let mut state = SessionState::new(
            "c1",
            "u1".into(),
            "小明".into(),
            vec![],
            false,
            DEFAULT_METER_DB,
            ConnectionQuality::Unknown,
        );
        let snap = state.apply(SessionInput::ConnectionQualityChanged(ConnectionQuality::Good));
        assert_eq!(snap.connection_quality, ConnectionQuality::Good);
        let snap = state.apply(SessionInput::LocalNameChanged { name: "新名".into() });
        assert_eq!(snap.members[0].name, "新名");
        assert!(snap.members[0].is_local);
    }

    #[test]
    fn commands_before_connect_do_not_hang_and_leave_still_works() {
        let token_base = spawn_slow_token_server(Duration::from_secs(5));
        let mut options = opts(&token_base, "c1");
        options.master_volume = 80;
        options.member_volumes.insert("u2".into(), 40);
        let mut handle = SessionHandle::spawn(options);
        thread::sleep(Duration::from_millis(100));
        assert!(handle.set_master_volume(50));
        assert!(handle.set_member_volume("u2", 120));
        assert!(handle.set_local_name("新名"));
        assert!(handle.leave());
        let reason = wait_ended(&handle, Duration::from_secs(2));
        assert_eq!(reason, EndReason::Left);
        assert!(handle.wait_joined(Duration::from_secs(2)));
        handle.join().expect("会话线程应正常返回");
    }

    #[test]
    fn unauthorized_token_ends_with_unauthorized_reason() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 401 服务");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Some(Ok(mut stream)) = listener.incoming().next() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = r#"{"error":"未认证"}"#;
                let response = format!(
                    "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        let mut handle = SessionHandle::spawn(opts(format!("http://{addr}"), "c1"));
        let reason = wait_ended(&handle, Duration::from_secs(10));
        assert_eq!(reason, EndReason::Unauthorized);
        assert!(handle.wait_joined(Duration::from_secs(5)));
        handle.join().expect("会话线程应正常返回");
    }

    #[test]
    fn handle_atomics_have_defaults_and_can_be_updated() {
        let mut handle = SessionHandle::spawn(opts("http://127.0.0.1:1", "测试房间"));
        assert!(!handle.is_muted());
        assert_eq!(handle.threshold_db(), -45, "门限默认 -45 dBFS");
        assert_eq!(handle.meter_db().to_bits(), (-120.0f32).to_bits());

        handle.set_threshold_db(-30);
        handle.store_meter_db(-25.5);
        handle.set_muted(true);
        assert_eq!(handle.threshold_db(), -30);
        assert_eq!(handle.meter_db().to_bits(), (-25.5f32).to_bits());
        assert!(handle.muted.load(Ordering::SeqCst));
        assert!(handle.is_muted());

        let reason = wait_ended(&handle, Duration::from_secs(15));
        assert!(matches!(reason, EndReason::TokenFailed(_)));
        assert!(handle.wait_joined(Duration::from_secs(5)));
        handle.join().expect("会话线程应正常返回");
    }

    // ---------- 状态机（重连 / 静音 / 电平 / 断开原因） ----------

    #[test]
    fn reconnect_state_machine_keeps_members_then_refreshes_roster() {
        let mut state = SessionState::new(
            "开黑一队",
            "local-1".to_string(),
            "小明".to_string(),
            Vec::new(),
            false,
            DEFAULT_METER_DB,
            ConnectionQuality::Unknown,
        );
        let snap = state.apply(SessionInput::ParticipantConnected {
            identity: "remote-1".into(),
            name: "阿强".into(),
            muted: false,
        });
        assert_eq!(snap.members.len(), 2);
        let snap = state.apply(SessionInput::ActiveSpeakersChanged {
            identities: BTreeSet::from(["remote-1".to_string()]),
        });
        assert!(snap.members[1].speaking, "远端成员说话高亮");

        // 连接中断：保留成员列表与说话高亮，仅标记重连中
        let snap = state.apply(SessionInput::Reconnecting);
        assert_eq!(snap.connection, ConnectionState::Reconnecting);
        assert_eq!(snap.members.len(), 2, "重连中保留成员列表");
        assert_eq!(snap.members[1].name, "阿强");
        assert!(snap.members[1].speaking, "重连中保留说话高亮");

        // 模拟 SDK 全量重连开始：先派发已有远端成员的离开事件
        let snap = state.apply(SessionInput::ParticipantDisconnected {
            identity: "remote-1".into(),
        });
        assert_eq!(snap.connection, ConnectionState::Reconnecting);
        assert_eq!(snap.members.len(), 2, "重连中的中间移除不改变界面成员列表");

        // 重连成功：按最新名单重建（改名 + 静音 + 新增）
        let snap = state.apply(SessionInput::Reconnected {
            remote: vec![
                RemoteMemberState {
                    identity: "remote-1".into(),
                    name: "强哥".into(),
                    muted: true,
                },
                RemoteMemberState {
                    identity: "remote-2".into(),
                    name: "小美".into(),
                    muted: false,
                },
            ],
        });
        assert_eq!(snap.connection, ConnectionState::Connected);
        assert_eq!(snap.members.len(), 3, "本机 + 最新 2 个远端");
        assert_eq!(snap.members[0].name, "小明");
        assert!(snap.members[0].is_local);
        let qiang = snap
            .members
            .iter()
            .find(|member| member.identity == "remote-1")
            .expect("应包含 remote-1");
        assert_eq!(qiang.name, "强哥");
        assert!(qiang.muted, "重连刷新必须携带最新静音状态");
        assert!(snap.members.iter().any(|member| member.name == "小美"));
        assert!(
            !snap.members.iter().any(|member| member.name == "阿强"),
            "旧名单被整体替换"
        );

        // 重连完成后成员离开正常移除
        let snap = state.apply(SessionInput::ParticipantDisconnected {
            identity: "remote-2".into(),
        });
        assert_eq!(snap.members.len(), 2);
        assert!(!snap.members.iter().any(|member| member.name == "小美"));
    }

    #[test]
    fn reconnect_keeps_local_mute_and_meter_merges() {
        let mut state = SessionState::new(
            "开黑一队",
            "local-1".to_string(),
            "小明".to_string(),
            vec![RemoteMemberState {
                identity: "remote-1".into(),
                name: "阿强".into(),
                muted: true,
            }],
            false,
            DEFAULT_METER_DB,
            ConnectionQuality::Unknown,
        );
        let snap = state.snapshot();
        assert_eq!(snap.members.len(), 2);
        assert!(snap.members[1].muted, "初始远端名单携带静音状态");

        // 本机静音 → 快照反映
        let snap = state.apply(SessionInput::SetMuted(true));
        assert!(snap.members[0].is_local);
        assert!(snap.members[0].muted, "本机静音状态写入快照");
        assert_eq!(snap.connection, ConnectionState::Connected);

        // 重连中保留本机静音状态
        let snap = state.apply(SessionInput::Reconnecting);
        assert_eq!(snap.connection, ConnectionState::Reconnecting);
        assert!(snap.members[0].muted);

        let snap = state.apply(SessionInput::Reconnected {
            remote: vec![RemoteMemberState {
                identity: "remote-1".into(),
                name: "阿强".into(),
                muted: false,
            }],
        });
        assert_eq!(snap.connection, ConnectionState::Connected);
        assert!(snap.members[0].muted, "重连后本机静音状态保持");
        assert!(!snap.members[1].muted, "重连后远端静音状态刷新");

        // 取消静音与 SDK 静音事件同步
        let snap = state.apply(SessionInput::SetMuted(false));
        assert!(!snap.members[0].muted);
        let snap = state.apply(SessionInput::TrackMuted {
            identity: "local-1".into(),
        });
        assert!(snap.members[0].muted);
        let snap = state.apply(SessionInput::TrackUnmuted {
            identity: "local-1".into(),
        });
        assert!(!snap.members[0].muted);

        // 电平合并：未变化不推送，变化才产生快照
        assert!(state.set_meter_db(DEFAULT_METER_DB).is_none());
        let snap = state.set_meter_db(-35.0).expect("电平变化应生成快照");
        assert_eq!(snap.meter_db.to_bits(), (-35.0f32).to_bits());
        assert!(state.set_meter_db(-35.0).is_none());
    }

    #[test]
    fn meter_values_are_sanitized_to_valid_dbfs_range() {
        assert_eq!(sanitize_meter_db(-35.5).to_bits(), (-35.5f32).to_bits());
        assert_eq!(sanitize_meter_db(-200.0).to_bits(), (-120.0f32).to_bits());
        assert_eq!(sanitize_meter_db(12.0).to_bits(), 0.0f32.to_bits());
        assert_eq!(
            sanitize_meter_db(f32::NAN).to_bits(),
            (-120.0f32).to_bits()
        );
        assert_eq!(
            sanitize_meter_db(f32::INFINITY).to_bits(),
            (-120.0f32).to_bits()
        );
    }

    #[test]
    fn disconnect_reasons_are_readable_chinese() {
        assert!(disconnect_reason_text(DisconnectReason::RoomClosed).contains("房间"));
        assert!(disconnect_reason_text(DisconnectReason::SignalClose).contains("信令"));
        assert!(disconnect_reason_text(DisconnectReason::ConnectionTimeout).contains("超时"));
        assert!(disconnect_reason_text(DisconnectReason::DuplicateIdentity).contains("身份"));
        for reason in [
            DisconnectReason::UnknownReason,
            DisconnectReason::ClientInitiated,
            DisconnectReason::ServerShutdown,
            DisconnectReason::ParticipantRemoved,
            DisconnectReason::RoomDeleted,
            DisconnectReason::StateMismatch,
            DisconnectReason::JoinFailure,
            DisconnectReason::Migration,
            DisconnectReason::UserUnavailable,
            DisconnectReason::UserRejected,
            DisconnectReason::SipTrunkFailure,
            DisconnectReason::MediaFailure,
            DisconnectReason::AgentError,
        ] {
            let text = disconnect_reason_text(reason);
            assert!(!text.is_empty(), "断开原因 {reason:?} 必须有可读文案");
        }
    }

    // ---------- 本地开发栈集成测试 ----------

    struct ChildGuard {
        child: Child,
        cleanup: Option<PathBuf>,
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            if let Some(dir) = self.cleanup.take() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    // 集成测试共享 7880/8787 端口，必须串行。
    static INTEGRATION_STACK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn integration_stack_guard() -> std::sync::MutexGuard<'static, ()> {
        INTEGRATION_STACK_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("定位 workspace 根目录")
            .to_path_buf()
    }

    fn port_in_use(port: u16) -> bool {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
    }

    fn wait_for_port(port: u16, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn spawn_process(
        exe: &Path,
        args: &[&str],
        remove_server_env: bool,
    ) -> std::io::Result<ChildGuard> {
        spawn_process_inner(exe, args, remove_server_env, None)
    }

    fn spawn_server_process(
        exe: &Path,
        data_dir: PathBuf,
    ) -> std::io::Result<ChildGuard> {
        spawn_process_inner(exe, &[], true, Some(data_dir))
    }

    fn spawn_process_inner(
        exe: &Path,
        args: &[&str],
        remove_server_env: bool,
        data_dir: Option<PathBuf>,
    ) -> std::io::Result<ChildGuard> {
        let mut command = Command::new(exe);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if remove_server_env {
            // 强制使用零配置默认值（LIVEKIT_URL=ws://127.0.0.1:7880、BIND_ADDR=127.0.0.1:8787）。
            command
                .env_remove("LIVEKIT_URL")
                .env_remove("LIVEKIT_API_KEY")
                .env_remove("LIVEKIT_API_SECRET")
                .env_remove("BIND_ADDR");
        }
        if let Some(dir) = &data_dir {
            command.env("DATA_DIR", dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command.spawn().map(|child| ChildGuard {
            child,
            cleanup: data_dir,
        })
    }

    struct TestChannel {
        base: String,
        domain_id: String,
        channel_id: String,
        invite_code: String,
        owner_token: String,
    }

    impl TestChannel {
        fn create(base: &str, owner_nickname: &str) -> TestChannel {
            let api = crate::api::ApiClient::new(base);
            let registered = api.register(owner_nickname).expect("注册所有者");
            let owner = crate::api::ApiClient::with_token(base, registered.token.clone());
            let domain = owner.create_domain("集成域").expect("创建域");
            let channel = owner.create_channel(&domain.domain_id, "大厅").expect("创建频道");
            TestChannel {
                base: base.to_string(),
                domain_id: domain.domain_id,
                channel_id: channel.channel_id,
                invite_code: domain.invite_code,
                owner_token: registered.token,
            }
        }

        fn join(&self, nickname: &str) -> String {
            let api = crate::api::ApiClient::new(&self.base);
            let registered = api.register(nickname).expect("注册成员");
            let member = crate::api::ApiClient::with_token(&self.base, registered.token.clone());
            member
                .join_domain(&self.invite_code)
                .expect("通过邀请码加入域");
            registered.token
        }

        fn options(&self, token: &str) -> SessionOptions {
            SessionOptions::new(self.base.clone(), self.channel_id.clone(), token)
        }
    }

    #[test]
    fn integration_two_sessions_join_see_each_other_and_leave() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过双会话集成测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let _guard = integration_stack_guard();
        let Some((_livekit, _server)) = start_local_stack() else {
            return;
        };
        let token_base = "http://127.0.0.1:8787";
        let channel = TestChannel::create(token_base, "小明");
        let bob_token = channel.join("阿强");
        let room = channel.channel_id.clone();
        let mut alice = SessionHandle::spawn(channel.options(&channel.owner_token));
        let mut bob = SessionHandle::spawn(channel.options(&bob_token));

        // 双方快照都能看到对方
        let alice_snapshot = match wait_snapshot(&alice, Duration::from_secs(30), |snapshot| {
            snapshot
                .members
                .iter()
                .any(|member| member.is_local && member.name == "小明")
                && snapshot
                    .members
                    .iter()
                    .any(|member| !member.is_local && member.name == "阿强")
        }) {
            Ok(snapshot) => snapshot,
            Err(err) => panic!("会话 A 应在超时内看到阿强：{err}"),
        };
        assert_eq!(alice_snapshot.room, room);
        assert_eq!(alice_snapshot.connection, ConnectionState::Connected);
        assert_eq!(
            alice_snapshot
                .members
                .iter()
                .filter(|member| member.is_local)
                .count(),
            1,
            "本机成员只出现一次且带“我”标识"
        );

        let bob_snapshot = match wait_snapshot(&bob, Duration::from_secs(30), |snapshot| {
            snapshot
                .members
                .iter()
                .any(|member| member.is_local && member.name == "阿强")
                && snapshot
                    .members
                    .iter()
                    .any(|member| !member.is_local && member.name == "小明")
        }) {
            Ok(snapshot) => snapshot,
            Err(err) => panic!("会话 B 应在超时内看到小明：{err}"),
        };
        assert_eq!(bob_snapshot.room, room);
        assert_eq!(bob_snapshot.connection, ConnectionState::Connected);
        assert_eq!(
            bob_snapshot
                .members
                .iter()
                .filter(|member| member.is_local)
                .count(),
            1,
            "本机成员只出现一次且带“我”标识"
        );

        // A 离开：A 收到 Ended(Left) 且线程在超时内退出；B 列表中移除小明
        assert!(alice.leave(), "会话 A 应能接收离开命令");
        let alice_reason = wait_ended(&alice, Duration::from_secs(10));
        assert_eq!(alice_reason, EndReason::Left);
        assert!(
            alice.wait_joined(Duration::from_secs(10)),
            "会话 A 线程应在超时内退出"
        );
        alice.join().expect("会话 A 线程应正常返回");

        let bob_after = match wait_snapshot(&bob, Duration::from_secs(10), |snapshot| {
            snapshot
                .members
                .iter()
                .any(|member| member.is_local && member.name == "阿强")
                && !snapshot.members.iter().any(|member| member.name == "小明")
        }) {
            Ok(snapshot) => snapshot,
            Err(err) => panic!("会话 B 应在小明离开后移除该成员：{err}"),
        };
        assert!(!bob_after.members.iter().any(|member| member.name == "小明"));
        assert!(
            bob_after
                .members
                .iter()
                .any(|member| member.is_local && member.name == "阿强")
        );

        // B 离开：收到 Ended(Left) 且线程在超时内退出
        assert!(bob.leave(), "会话 B 应能接收离开命令");
        let bob_reason = wait_ended(&bob, Duration::from_secs(10));
        assert_eq!(bob_reason, EndReason::Left);
        assert!(
            bob.wait_joined(Duration::from_secs(10)),
            "会话 B 线程应在超时内退出"
        );
        bob.join().expect("会话 B 线程应正常返回");
    }

    /// 启动本地 livekit-server 与 nbspeak-server；缺二进制或端口被占用时返回 None（跳过）。
    fn start_local_stack() -> Option<(ChildGuard, ChildGuard)> {
        let root = workspace_root();
        let livekit_exe = root.join("tools").join("livekit-server.exe");
        let server_exe = root.join("target").join("debug").join("nbspeak-server.exe");
        if !livekit_exe.is_file() {
            println!("跳过集成测试：未找到 {}", livekit_exe.display());
            return None;
        }
        if !server_exe.is_file() {
            println!("跳过集成测试：未找到 {}", server_exe.display());
            return None;
        }
        for port in [7880u16, 8787u16] {
            if port_in_use(port) {
                println!("跳过集成测试：端口 {port} 已被占用");
                return None;
            }
        }
        let livekit = match spawn_process(&livekit_exe, &["--dev", "--udp-port", "50000-60000"], false) {
            Ok(guard) => guard,
            Err(err) => {
                println!("跳过集成测试：启动 livekit-server 失败：{err}");
                return None;
            }
        };
        if !wait_for_port(7880, Duration::from_secs(15)) {
            println!("跳过集成测试：livekit-server 未在超时内监听 7880");
            return None;
        }
        let data_dir = std::env::temp_dir().join(format!(
            "nbspeak-integration-data-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let server = match spawn_server_process(&server_exe, data_dir) {
            Ok(guard) => guard,
            Err(err) => {
                println!("跳过集成测试：启动 nbspeak-server 失败：{err}");
                return None;
            }
        };
        if !wait_for_port(8787, Duration::from_secs(10)) {
            println!("跳过集成测试：nbspeak-server 未在超时内监听 8787");
            return None;
        }
        Some((livekit, server))
    }

    #[test]
    fn integration_participant_rename_syncs_to_remote_snapshot() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过改名集成测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let _guard = integration_stack_guard();
        let Some((_livekit, _server)) = start_local_stack() else {
            return;
        };
        let token_base = "http://127.0.0.1:8787";
        let channel = TestChannel::create(token_base, "观察者");
        let mut observer = SessionHandle::spawn(channel.options(&channel.owner_token));
        wait_snapshot(&observer, Duration::from_secs(30), |snapshot| {
            snapshot.members.iter().any(|m| m.is_local && m.name == "观察者")
        })
        .expect("观察者应进入房间");

        let xiaogang_token = channel.join("小刚");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("创建 tokio runtime");
        let room_handle = rt.block_on(async {
            let info = token_client::fetch_token(token_base, &channel.channel_id, &xiaogang_token)
                .await
                .expect("获取令牌");
            let (room_handle, _events) =
                livekit::Room::connect(&info.url, &info.token, livekit::RoomOptions::default())
                    .await
                    .expect("直连房间");
            room_handle
        });

        wait_snapshot(&observer, Duration::from_secs(30), |snapshot| {
            snapshot.members.iter().any(|m| !m.is_local && m.name == "小刚")
        })
        .expect("观察者应看到小刚");

        // 本机会话的 SetLocalName 同步到快照与其他成员
        assert!(observer.set_local_name("观察者2"));
        wait_snapshot(&observer, Duration::from_secs(10), |snapshot| {
            snapshot.members.iter().any(|m| m.is_local && m.name == "观察者2")
        })
        .expect("本机改名应同步到本机快照");

        rt.block_on(async {
            room_handle
                .local_participant()
                .set_name("刚哥".to_string())
                .await
                .expect("改名为刚哥");
        });
        let renamed = wait_snapshot(&observer, Duration::from_secs(20), |snapshot| {
            snapshot.members.iter().any(|m| !m.is_local && m.name == "刚哥")
                && !snapshot.members.iter().any(|m| m.name == "小刚")
        })
        .expect("改名应同步到观察者快照");
        assert!(renamed.members.iter().any(|m| m.name == "刚哥"));

        rt.block_on(async {
            let _ = room_handle.close().await;
        });
        assert!(observer.leave());
        let _ = wait_ended(&observer, Duration::from_secs(10));
        assert!(observer.wait_joined(Duration::from_secs(10)));
    }

    #[test]
    fn integration_reconnect_recovers_after_server_restart_and_gives_up_when_down() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过重连集成测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let _guard = integration_stack_guard();
        let Some((livekit, _server)) = start_local_stack() else {
            return;
        };
        let token_base = "http://127.0.0.1:8787";
        let channel = TestChannel::create(token_base, "重连者");
        let mut handle = SessionHandle::spawn(channel.options(&channel.owner_token));
        wait_snapshot(&handle, Duration::from_secs(30), |snapshot| {
            snapshot.members.iter().any(|m| m.is_local)
        })
        .expect("会话应进入房间");

        // 场景 1：短暂中断后自动恢复
        let livekit_exe = workspace_root().join("tools").join("livekit-server.exe");
        drop(livekit);
        wait_snapshot(&handle, Duration::from_secs(20), |snapshot| {
            snapshot.connection == ConnectionState::Reconnecting
        })
        .expect("中断后应显示重连中");
        let livekit2 = spawn_process(&livekit_exe, &["--dev", "--udp-port", "50000-60000"], false)
            .expect("重启 livekit-server");
        assert!(
            wait_for_port(7880, Duration::from_secs(15)),
            "livekit-server 应重新监听 7880"
        );
        let recovered = wait_snapshot(&handle, Duration::from_secs(45), |snapshot| {
            snapshot.connection == ConnectionState::Connected
        })
        .expect("恢复后应回到已连接");
        assert!(
            recovered.members.iter().any(|m| m.is_local),
            "恢复后成员列表保留本机"
        );

        // 场景 2：再次中断且不恢复 → 重试耗尽后 Ended(Disconnected)，线程退出
        drop(livekit2);
        let reason = wait_ended(&handle, Duration::from_secs(120));
        match &reason {
            EndReason::Disconnected(message) => assert!(!message.is_empty(), "应带可读原因"),
            other => panic!("应为 Disconnected 结束，实际：{other:?}"),
        }
        assert!(
            handle.wait_joined(Duration::from_secs(10)),
            "失败路径线程应在超时内退出"
        );
        handle.join().ok();
    }

    #[test]
    fn playback_session_subscription_failure_only_warns() {
        let text = subscription_failure_warning("r1", "TS9", "not allowed");
        assert!(text.contains("订阅失败"));
        assert!(text.contains("r1"));
        assert!(text.contains("TS9"));
    }

    #[test]
    fn integration_mic_session_second_session_subscribes_track_and_track_disappears_on_leave() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过麦克风轨道集成测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let _guard = integration_stack_guard();
        let Some((_livekit, _server)) = start_local_stack() else {
            return;
        };
        let token_base = "http://127.0.0.1:8787";
        let channel = TestChannel::create(token_base, "听众");
        let publisher_token = channel.join("主播");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("创建 tokio runtime");
        // 原始观察者先进入房间（自动订阅）
        let (observer_room, mut observer_events) = rt.block_on(async {
            let info = token_client::fetch_token(token_base, &channel.channel_id, &channel.owner_token)
                .await
                .expect("获取令牌");
            livekit::Room::connect(&info.url, &info.token, livekit::RoomOptions::default())
                .await
                .expect("观察者连接")
        });

        let mut session_a = SessionHandle::spawn(channel.options(&publisher_token));
        wait_snapshot(&session_a, Duration::from_secs(30), |snapshot| {
            snapshot.members.iter().any(|m| m.is_local && m.name == "主播")
        })
        .expect("会话 A 应进入房间并发布麦克风轨道");

        let subscribed = rt.block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return None;
                }
                match tokio::time::timeout(left, observer_events.recv()).await {
                    Ok(Some(LiveRoomEvent::TrackSubscribed {
                        track,
                        publication,
                        participant,
                    })) => {
                        if publication.source() == TrackSource::Microphone
                            && matches!(track, RemoteTrack::Audio(_))
                        {
                            return Some(participant.identity().as_str().to_string());
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => return None,
                }
            }
        });
        let publisher_identity = subscribed.expect("第二会话应订阅到会话 A 的麦克风轨道");

        // 离开后轨道消失（退订或成员离开）
        assert!(session_a.leave());
        let _ = wait_ended(&session_a, Duration::from_secs(10));
        assert!(session_a.wait_joined(Duration::from_secs(10)));
        session_a.join().ok();
        let gone = rt.block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return false;
                }
                match tokio::time::timeout(left, observer_events.recv()).await {
                    Ok(Some(LiveRoomEvent::TrackUnsubscribed {
                        publication,
                        participant,
                        ..
                    })) => {
                        if publication.source() == TrackSource::Microphone
                            && participant.identity().as_str() == publisher_identity
                        {
                            return true;
                        }
                    }
                    Ok(Some(LiveRoomEvent::ParticipantDisconnected(participant))) => {
                        if participant.identity().as_str() == publisher_identity {
                            return true;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => return false,
                }
            }
        });
        assert!(gone, "离开后轨道应消失且成员离开");
        rt.block_on(async {
            let _ = observer_room.close().await;
        });
    }

    #[test]
    fn integration_playback_session_receives_publisher_audio_and_clears_on_leave() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过播放集成测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let _guard = integration_stack_guard();
        let Some((_livekit, _server)) = start_local_stack() else {
            return;
        };
        let token_base = "http://127.0.0.1:8787";
        let channel = TestChannel::create(token_base, "合成音频");
        let listener_token = channel.join("听众");
        // 多线程 runtime：发布者房间的后台任务在 block_on 返回后继续运行（贴近真实客户端）
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("创建 tokio runtime");

        // 原始发布者：NativeAudioSource 持续推合成音频帧
        // （必须持有事件接收端，否则事件通道关闭会让房间停止工作）
        let (publisher_room, source, _publisher_events) = rt.block_on(async {
            let info = token_client::fetch_token(token_base, &channel.channel_id, &channel.owner_token)
                .await
                .expect("获取令牌");
            let (room_handle, events) =
                livekit::Room::connect(&info.url, &info.token, livekit::RoomOptions::default())
                    .await
                    .expect("发布者连接");
            let source = livekit::webrtc::audio_source::native::NativeAudioSource::new(
                livekit::webrtc::audio_source::AudioSourceOptions {
                    echo_cancellation: false,
                    noise_suppression: false,
                    auto_gain_control: false,
                },
                48_000,
                1,
                200,
            );
            let track = livekit::prelude::LocalAudioTrack::create_audio_track(
                "synth",
                livekit::webrtc::audio_source::RtcAudioSource::Native(source.clone()),
            );
            room_handle
                .local_participant()
                .publish_track(
                    livekit::prelude::LocalTrack::Audio(track),
                    livekit::prelude::TrackPublishOptions {
                        source: TrackSource::Microphone,
                        ..Default::default()
                    },
                )
                .await
                .expect("发布合成音频轨道");
            (room_handle, source, events)
        });
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop_flag);
        let push_thread = thread::spawn(move || {
            let push_rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("推帧 runtime");
            push_rt.block_on(async move {
                let samples: Vec<i16> = (0..960)
                    .map(|i| {
                        ((i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin()
                            * 12_000.0) as i16
                    })
                    .collect();
                while !stop_for_thread.load(Ordering::SeqCst) {
                    let frame = livekit::webrtc::prelude::AudioFrame {
                        data: std::borrow::Cow::Owned(samples.clone()),
                        sample_rate: 48_000,
                        num_channels: 1,
                        samples_per_channel: 960,
                    };
                    if source.capture_frame(&frame).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
        });

        // 会话 B 加入并自动订阅合成音频
        let mut session_b = SessionHandle::spawn(channel.options(&listener_token));
        wait_snapshot(&session_b, Duration::from_secs(30), |snapshot| {
            snapshot.members.iter().any(|m| m.is_local && m.name == "听众")
        })
        .expect("会话 B 应进入房间");

        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if session_b.playback_source_count() >= 1 && session_b.playback_total_buffered() > 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "会话 B 应在超时内订阅并收到合成音频（源数 {}，缓冲 {}）",
                session_b.playback_source_count(),
                session_b.playback_total_buffered()
            );
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(session_b.playback_source_count(), 1, "按 SID 去重只有一个源");

        // 发布者离开 → B 的源数量归零
        stop_flag.store(true, Ordering::SeqCst);
        rt.block_on(async {
            let _ = publisher_room.close().await;
        });
        let _ = push_thread.join();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if session_b.playback_source_count() == 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "发布者离开后源数量应归零，当前 {}",
                session_b.playback_source_count()
            );
            thread::sleep(Duration::from_millis(50));
        }
        assert!(session_b.leave());
        let _ = wait_ended(&session_b, Duration::from_secs(10));
        assert!(session_b.wait_joined(Duration::from_secs(10)));
        session_b.join().ok();
    }

    #[test]
    fn integration_domain_management_rename_rotate_delete_and_leave() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过域管理集成测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let _guard = integration_stack_guard();
        let Some((_livekit, _server)) = start_local_stack() else {
            return;
        };
        let base = "http://127.0.0.1:8787";
        let channel = TestChannel::create(base, "域主");
        let member_token = channel.join("成员");
        let owner = crate::api::ApiClient::with_token(base, channel.owner_token.clone());
        let member = crate::api::ApiClient::with_token(base, member_token.clone());

        // 域主重命名域
        let renamed = owner
            .rename_domain(&channel.domain_id, "新域名")
            .expect("重命名域");
        assert_eq!(renamed.name, "新域名");
        let detail = member.domain_detail(&channel.domain_id).expect("查看域详情");
        assert_eq!(detail.name, "新域名");

        // 轮换邀请码：旧码失效，新码可加入
        let new_invite = owner.rotate_invite(&channel.domain_id).expect("轮换邀请码");
        assert_ne!(new_invite, channel.invite_code);
        let newbie = crate::api::ApiClient::new(base);
        let newbie_reg = newbie.register("新成员").expect("注册新成员");
        let newbie_api = crate::api::ApiClient::with_token(base, newbie_reg.token.clone());
        assert!(newbie_api.join_domain(&channel.invite_code).is_err(), "旧邀请码必须失效");
        assert!(newbie_api.join_domain(&new_invite).is_ok(), "新邀请码可以加入");

        // 成员进入频道，域主删除频道后在线成员断开
        let mut session = SessionHandle::spawn(channel.options(&member_token));
        wait_snapshot(&session, Duration::from_secs(30), |snapshot| {
            snapshot.members.iter().any(|m| m.is_local && m.name == "成员")
        })
        .expect("成员应进入频道");
        // 域详情经 LiveKit RoomService 返回在线成员昵称
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let detail = owner.domain_detail(&channel.domain_id).expect("域详情");
            let online = detail
                .channels
                .iter()
                .any(|c| c.participants.iter().any(|p| p.name == "成员"));
            if online {
                break;
            }
            assert!(Instant::now() < deadline, "域详情应返回 LiveKit 在线成员");
            thread::sleep(Duration::from_millis(200));
        }
        owner.delete_channel(&channel.channel_id).expect("删除频道");
        let reason = wait_ended(&session, Duration::from_secs(20));
        match reason {
            EndReason::Disconnected(message) => assert!(!message.is_empty()),
            other => panic!("频道删除后在线成员应以断开结束：{other:?}"),
        }
        assert!(session.wait_joined(Duration::from_secs(10)));
        session.join().ok();
        let detail = owner.domain_detail(&channel.domain_id).expect("域详情");
        assert!(detail.channels.is_empty(), "频道列表移除已删除频道");

        // 普通成员退出域后失去访问，其他成员不受影响
        member.leave_domain(&channel.domain_id).expect("退出域");
        assert!(member.list_domains().expect("域列表").is_empty());
        assert!(member.domain_detail(&channel.domain_id).is_err());
        assert_eq!(
            owner.domain_detail(&channel.domain_id).expect("域主仍可访问").domain_id,
            channel.domain_id
        );

        // 域主删除域后不可访问
        owner.delete_domain(&channel.domain_id).expect("删除域");
        assert!(owner.domain_detail(&channel.domain_id).is_err());
        assert!(owner.list_domains().expect("域列表").is_empty());
    }
}
