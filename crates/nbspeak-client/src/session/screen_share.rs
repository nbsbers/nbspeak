//! 同频道屏幕共享信令协议与纯状态归约。
//!
//! 信令全部走当前 LiveKit 房间的可靠数据主题 [`SCREEN_SHARE_TOPIC`]，
//! 消息带协议版本号并在解码时按房间事件发送者 identity 校验身份，
//! 防止伪造其他共享者/观看者的消息。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const SCREEN_SHARE_TOPIC: &str = "nbspeak.screen";
pub const SCREEN_SHARE_PROTOCOL_VERSION: u8 = 1;
/// 单条信令包最大字节数（SDP 约数 KB，留足余量）。
pub const MAX_SIGNAL_BYTES: usize = 256 * 1024;

/// 一路活跃共享的描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareInfo {
    pub stream_id: String,
    pub publisher_id: String,
    pub publisher_name: String,
    pub source_title: String,
    pub has_audio: bool,
    pub started_at_ms: u64,
}

impl ShareInfo {
    pub fn validate(&self) -> bool {
        !self.stream_id.trim().is_empty()
            && !self.publisher_id.trim().is_empty()
            && self.stream_id.len() <= 128
            && self.publisher_id.len() <= 128
            && self.source_title.len() <= 256
    }
}

/// 屏幕共享信令消息体（信封见 [`ScreenPacket`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScreenMessage {
    /// 加入/重连后广播：请求当前共享列表。
    StreamListReq,
    /// 共享者定向回复请求者的共享描述。
    StreamInfo { to: String, stream: ShareInfo },
    /// 广播：开始共享。
    StreamStarted { stream: ShareInfo },
    /// 广播：停止共享。
    StreamStopped {
        publisher_id: String,
        stream_id: String,
    },
    /// 观看者 → 共享者：请求建立 P2P 观看会话。
    WatchRequest {
        viewer_id: String,
        publisher_id: String,
        stream_id: String,
    },
    /// 共享者 → 观看者：WebRTC offer。
    SignalOffer {
        publisher_id: String,
        viewer_id: String,
        stream_id: String,
        sdp: String,
    },
    /// 观看者 → 共享者：WebRTC answer。
    SignalAnswer {
        publisher_id: String,
        viewer_id: String,
        stream_id: String,
        sdp: String,
    },
    /// 双向 trickle ICE 候选。
    IceCandidate {
        publisher_id: String,
        viewer_id: String,
        stream_id: String,
        from_publisher: bool,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<i32>,
    },
    /// 观看者 → 共享者：停止观看。
    WatchStop {
        viewer_id: String,
        publisher_id: String,
        stream_id: String,
    },
    /// 共享者 → 观看者：共享结束。
    StreamEnded {
        publisher_id: String,
        stream_id: String,
    },
}

/// 带协议版本的信令信封。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenPacket {
    pub version: u8,
    #[serde(flatten)]
    pub message: ScreenMessage,
}

impl ScreenPacket {
    pub fn new(message: ScreenMessage) -> Self {
        Self {
            version: SCREEN_SHARE_PROTOCOL_VERSION,
            message,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec(self).map_err(|e| format!("屏幕共享信令编码失败：{e}"))?;
        if bytes.len() > MAX_SIGNAL_BYTES {
            return Err("屏幕共享信令超过大小上限".to_string());
        }
        Ok(bytes)
    }

    /// 解码并按发送者 identity 校验消息；失败时返回可读原因。
    pub fn decode(data: &[u8], sender_identity: &str) -> Result<Self, SignalError> {
        if data.len() > MAX_SIGNAL_BYTES {
            return Err(SignalError::Malformed("信令包过大"));
        }
        let packet: ScreenPacket = serde_json::from_slice(data)
            .map_err(|_| SignalError::Malformed("信令不是合法 JSON"))?;
        if packet.version != SCREEN_SHARE_PROTOCOL_VERSION {
            return Err(SignalError::UnsupportedVersion(packet.version));
        }
        packet.validate(sender_identity)?;
        Ok(packet)
    }

    pub fn validate(&self, sender_identity: &str) -> Result<(), SignalError> {
        if sender_identity.trim().is_empty() {
            return Err(SignalError::Malformed("缺少发送者身份"));
        }
        let sender = sender_identity;
        match &self.message {
            ScreenMessage::StreamListReq => {}
            ScreenMessage::StreamInfo { to, stream } => {
                if !stream.validate() || to.trim().is_empty() {
                    return Err(SignalError::Malformed("共享描述无效"));
                }
                if stream.publisher_id != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
            ScreenMessage::StreamStarted { stream } => {
                if !stream.validate() {
                    return Err(SignalError::Malformed("共享描述无效"));
                }
                if stream.publisher_id != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
            ScreenMessage::StreamStopped {
                publisher_id,
                stream_id,
            }
            | ScreenMessage::StreamEnded {
                publisher_id,
                stream_id,
            } => {
                if publisher_id.trim().is_empty() || stream_id.trim().is_empty() {
                    return Err(SignalError::Malformed("缺少共享标识"));
                }
                if publisher_id != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
            ScreenMessage::WatchRequest {
                viewer_id,
                publisher_id,
                stream_id,
            } => {
                if viewer_id.trim().is_empty()
                    || publisher_id.trim().is_empty()
                    || stream_id.trim().is_empty()
                {
                    return Err(SignalError::Malformed("观看请求缺少标识"));
                }
                if viewer_id != sender {
                    return Err(SignalError::ForgedSender);
                }
                if publisher_id == sender {
                    return Err(SignalError::Malformed("不能观看自己的共享"));
                }
            }
            ScreenMessage::SignalOffer {
                publisher_id,
                viewer_id,
                stream_id,
                sdp,
            } => {
                if publisher_id.trim().is_empty()
                    || viewer_id.trim().is_empty()
                    || stream_id.trim().is_empty()
                    || sdp.trim().is_empty()
                {
                    return Err(SignalError::Malformed("offer 缺少字段"));
                }
                if publisher_id != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
            ScreenMessage::SignalAnswer {
                publisher_id,
                viewer_id,
                stream_id,
                sdp,
            } => {
                if publisher_id.trim().is_empty()
                    || viewer_id.trim().is_empty()
                    || stream_id.trim().is_empty()
                    || sdp.trim().is_empty()
                {
                    return Err(SignalError::Malformed("answer 缺少字段"));
                }
                if viewer_id != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
            ScreenMessage::IceCandidate {
                publisher_id,
                viewer_id,
                stream_id,
                from_publisher,
                candidate,
                ..
            } => {
                if publisher_id.trim().is_empty()
                    || viewer_id.trim().is_empty()
                    || stream_id.trim().is_empty()
                    || candidate.trim().is_empty()
                {
                    return Err(SignalError::Malformed("ICE 候选缺少字段"));
                }
                let expected = if *from_publisher {
                    publisher_id
                } else {
                    viewer_id
                };
                if expected != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
            ScreenMessage::WatchStop {
                viewer_id,
                publisher_id,
                stream_id,
            } => {
                if viewer_id.trim().is_empty()
                    || publisher_id.trim().is_empty()
                    || stream_id.trim().is_empty()
                {
                    return Err(SignalError::Malformed("停止观看缺少标识"));
                }
                if viewer_id != sender {
                    return Err(SignalError::ForgedSender);
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalError {
    Malformed(&'static str),
    UnsupportedVersion(u8),
    ForgedSender,
}

/// 本机正在进行的共享状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalShareState {
    pub stream_id: String,
    pub source_title: String,
    pub has_audio: bool,
    pub system_audio_available: bool,
    pub started_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchPhase {
    Connecting,
    Connected,
    Failed(String),
}

impl WatchPhase {
    pub fn is_active(&self) -> bool {
        matches!(self, WatchPhase::Connecting | WatchPhase::Connected)
    }
}

/// 本机当前观看的一路共享。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchState {
    pub stream_id: String,
    pub publisher_id: String,
    pub publisher_name: String,
    pub phase: WatchPhase,
    pub system_audio_available: bool,
}

/// 推送给 UI 的屏幕共享状态快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenShareSnapshot {
    /// 当前频道全部活跃共享（按发布者显示名/identity/stream_id 排序）。
    pub shares: Vec<ShareInfo>,
    /// 本机正在进行的共享（若有）。
    pub local_share: Option<LocalShareState>,
    /// 本机当前观看状态（若有）。
    pub watch: Option<WatchState>,
}

/// 屏幕共享状态归约器：只处理同频道成员与已校验消息。
#[derive(Debug, Default)]
pub struct ScreenShareState {
    shares: BTreeMap<String, ShareInfo>,
    local_share: Option<LocalShareState>,
    watch: Option<WatchState>,
    notice: Option<String>,
}

impl ScreenShareState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> ScreenShareSnapshot {
        let mut shares: Vec<ShareInfo> = self.shares.values().cloned().collect();
        shares.sort_by(|a, b| {
            a.publisher_name
                .cmp(&b.publisher_name)
                .then_with(|| a.publisher_id.cmp(&b.publisher_id))
                .then_with(|| a.stream_id.cmp(&b.stream_id))
        });
        ScreenShareSnapshot {
            shares,
            local_share: self.local_share.clone(),
            watch: self.watch.clone(),
        }
    }

    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    pub fn shares(&self) -> &BTreeMap<String, ShareInfo> {
        &self.shares
    }

    pub fn share(&self, stream_id: &str) -> Option<&ShareInfo> {
        self.shares.get(stream_id)
    }

    pub fn local_share(&self) -> Option<&LocalShareState> {
        self.local_share.as_ref()
    }

    pub fn watch(&self) -> Option<&WatchState> {
        self.watch.as_ref()
    }

    pub fn set_local_share(
        &mut self,
        stream_id: impl Into<String>,
        source_title: impl Into<String>,
        has_audio: bool,
        system_audio_available: bool,
        started_at_ms: u64,
    ) {
        let stream_id = stream_id.into();
        let source_title = source_title.into();
        self.local_share = Some(LocalShareState {
            stream_id,
            source_title,
            has_audio,
            system_audio_available,
            started_at_ms,
        });
    }

    pub fn local_share_info(&self, local_identity: &str, local_name: &str) -> Option<ShareInfo> {
        let local = self.local_share.as_ref()?;
        Some(ShareInfo {
            stream_id: local.stream_id.clone(),
            publisher_id: local_identity.to_string(),
            publisher_name: local_name.to_string(),
            source_title: local.source_title.clone(),
            has_audio: local.has_audio,
            started_at_ms: local.started_at_ms,
        })
    }

    pub fn clear_local_share(&mut self) {
        self.local_share = None;
    }

    pub fn on_stream_info(&mut self, to: &str, stream: ShareInfo, local_identity: &str) -> bool {
        if to != local_identity || stream.publisher_id == local_identity {
            return false;
        }
        if !stream.validate() {
            return false;
        }
        self.upsert_share(stream)
    }

    pub fn on_stream_started(&mut self, stream: ShareInfo, local_identity: &str) -> bool {
        if stream.publisher_id == local_identity || !stream.validate() {
            return false;
        }
        self.upsert_share(stream)
    }

    fn upsert_share(&mut self, stream: ShareInfo) -> bool {
        // 同一发布者重启共享时替换旧 stream_id。
        let old_ids: Vec<String> = self
            .shares
            .values()
            .filter(|s| s.publisher_id == stream.publisher_id && s.stream_id != stream.stream_id)
            .map(|s| s.stream_id.clone())
            .collect();
        let mut changed = false;
        for id in old_ids {
            self.shares.remove(&id);
            changed = true;
            if self.watch.as_ref().is_some_and(|w| w.stream_id == id) {
                self.watch = None;
                self.notice = Some("共享已结束".to_string());
            }
        }
        let same = self.shares.get(&stream.stream_id) == Some(&stream);
        if !same {
            self.shares.insert(stream.stream_id.clone(), stream);
            changed = true;
        }
        changed
    }

    pub fn on_stream_stopped(&mut self, publisher_id: &str, stream_id: &str) -> bool {
        let mut changed = false;
        if self.shares.remove(stream_id).is_some() {
            changed = true;
        }
        // 发布者停止时也可能只带当前 stream；一并清理同发布者残留。
        let leftover: Vec<String> = self
            .shares
            .values()
            .filter(|s| s.publisher_id == publisher_id)
            .map(|s| s.stream_id.clone())
            .collect();
        for id in leftover {
            self.shares.remove(&id);
            changed = true;
        }
        if self
            .watch
            .as_ref()
            .is_some_and(|w| w.stream_id == stream_id || w.publisher_id == publisher_id)
        {
            self.watch = None;
            self.notice = Some("共享已结束".to_string());
            changed = true;
        }
        changed
    }

    /// 观看者停止观看或共享结束时的本地清理。
    pub fn stop_watching(&mut self) -> Option<WatchState> {
        self.watch.take()
    }

    /// 开始/切换观看目标：若已有观看则先返回旧状态供调用方清理 P2P。
    pub fn begin_watch(&mut self, info: &ShareInfo) -> Option<WatchState> {
        let previous = self.watch.take();
        self.watch = Some(WatchState {
            stream_id: info.stream_id.clone(),
            publisher_id: info.publisher_id.clone(),
            publisher_name: info.publisher_name.clone(),
            phase: WatchPhase::Connecting,
            system_audio_available: info.has_audio,
        });
        previous
    }

    pub fn retry_watch(&mut self, stream_id: &str) -> bool {
        if let Some(watch) = &mut self.watch {
            if watch.stream_id == stream_id {
                watch.phase = WatchPhase::Connecting;
                return true;
            }
        }
        false
    }

    pub fn watch_connected(&mut self, stream_id: &str) -> bool {
        if let Some(watch) = &mut self.watch {
            if watch.stream_id == stream_id {
                watch.phase = WatchPhase::Connected;
                return true;
            }
        }
        false
    }

    pub fn watch_failed(&mut self, stream_id: &str, message: impl Into<String>) -> bool {
        if let Some(watch) = &mut self.watch {
            if watch.stream_id == stream_id {
                watch.phase = WatchPhase::Failed(message.into());
                return true;
            }
        }
        false
    }

    pub fn set_watch_system_audio(&mut self, stream_id: &str, available: bool) -> bool {
        if let Some(watch) = &mut self.watch {
            if watch.stream_id == stream_id {
                watch.system_audio_available = available;
                return true;
            }
        }
        false
    }

    /// 成员离开：移除其共享；若本机正在观看则结束并给通知。
    pub fn participant_left(&mut self, identity: &str) -> bool {
        let ids: Vec<String> = self
            .shares
            .values()
            .filter(|s| s.publisher_id == identity)
            .map(|s| s.stream_id.clone())
            .collect();
        let mut changed = false;
        for id in ids {
            self.shares.remove(&id);
            changed = true;
        }
        if self
            .watch
            .as_ref()
            .is_some_and(|w| w.publisher_id == identity)
        {
            self.watch = None;
            self.notice = Some("共享已结束".to_string());
            changed = true;
        }
        changed
    }

    /// 重连后清空远端共享，等待重新请求列表。
    pub fn clear_remote(&mut self) {
        self.shares.clear();
        if self.watch.is_some() {
            self.watch = None;
            self.notice = Some("共享已结束".to_string());
        }
    }

    /// 离开频道/会话结束：清空全部状态与通知。
    pub fn reset(&mut self) {
        self.shares.clear();
        self.local_share = None;
        self.watch = None;
        self.notice = None;
    }
}

/// 把协议消息归约进状态机；本地共享/观看相关消息由调用方先行处理。
pub fn apply_screen_message(
    state: &mut ScreenShareState,
    message: &ScreenMessage,
    sender_identity: &str,
    local_identity: &str,
) -> bool {
    match message {
        ScreenMessage::StreamInfo { to, stream } => {
            state.on_stream_info(to, stream.clone(), local_identity)
        }
        ScreenMessage::StreamStarted { stream } => {
            state.on_stream_started(stream.clone(), local_identity)
        }
        ScreenMessage::StreamStopped {
            publisher_id,
            stream_id,
        }
        | ScreenMessage::StreamEnded {
            publisher_id,
            stream_id,
        } => state.on_stream_stopped(publisher_id, stream_id),
        // 观看请求/offer/answer/ICE 不影响列表状态，由会话线程处理 P2P。
        ScreenMessage::StreamListReq
        | ScreenMessage::WatchRequest { .. }
        | ScreenMessage::SignalOffer { .. }
        | ScreenMessage::SignalAnswer { .. }
        | ScreenMessage::IceCandidate { .. }
        | ScreenMessage::WatchStop { .. } => {
            let _ = sender_identity;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(stream_id: &str, publisher_id: &str, name: &str) -> ShareInfo {
        ShareInfo {
            stream_id: stream_id.to_string(),
            publisher_id: publisher_id.to_string(),
            publisher_name: name.to_string(),
            source_title: "屏幕 1".to_string(),
            has_audio: true,
            started_at_ms: 1,
        }
    }

    fn roundtrip(message: ScreenMessage, sender: &str) -> Result<ScreenPacket, SignalError> {
        let bytes = ScreenPacket::new(message).encode().unwrap();
        ScreenPacket::decode(&bytes, sender)
    }

    #[test]
    fn protocol_roundtrips_and_checks_version_and_sender() {
        let packet = roundtrip(
            ScreenMessage::StreamStarted {
                stream: info("s1", "u1", "小明"),
            },
            "u1",
        )
        .unwrap();
        assert_eq!(packet.version, SCREEN_SHARE_PROTOCOL_VERSION);

        // 伪造发布者身份被拒绝
        assert_eq!(
            roundtrip(
                ScreenMessage::StreamStarted {
                    stream: info("s1", "u2", "小明"),
                },
                "u1"
            ),
            Err(SignalError::ForgedSender)
        );
        // 伪造观看者/offer 身份被拒绝
        assert_eq!(
            roundtrip(
                ScreenMessage::SignalAnswer {
                    publisher_id: "u1".into(),
                    viewer_id: "u2".into(),
                    stream_id: "s1".into(),
                    sdp: "v=0".into(),
                },
                "u3"
            ),
            Err(SignalError::ForgedSender)
        );
        assert_eq!(
            roundtrip(
                ScreenMessage::SignalOffer {
                    publisher_id: "u1".into(),
                    viewer_id: "u2".into(),
                    stream_id: "s1".into(),
                    sdp: "v=0".into(),
                },
                "u2"
            ),
            Err(SignalError::ForgedSender)
        );
        // ICE 方向身份校验
        assert!(roundtrip(
            ScreenMessage::IceCandidate {
                publisher_id: "u1".into(),
                viewer_id: "u2".into(),
                stream_id: "s1".into(),
                from_publisher: true,
                candidate: "candidate:1".into(),
                sdp_mid: Some("0".into()),
                sdp_mline_index: Some(0),
            },
            "u1"
        )
        .is_ok());
        assert_eq!(
            roundtrip(
                ScreenMessage::IceCandidate {
                    publisher_id: "u1".into(),
                    viewer_id: "u2".into(),
                    stream_id: "s1".into(),
                    from_publisher: false,
                    candidate: "candidate:1".into(),
                    sdp_mid: None,
                    sdp_mline_index: None,
                },
                "u1"
            ),
            Err(SignalError::ForgedSender)
        );
    }

    #[test]
    fn malformed_and_version_mismatch_are_rejected() {
        assert!(matches!(
            ScreenPacket::decode(b"{not json", "u1"),
            Err(SignalError::Malformed(_))
        ));
        let mut packet = ScreenPacket::new(ScreenMessage::StreamListReq);
        packet.version = 99;
        let bytes = serde_json::to_vec(&packet).unwrap();
        assert_eq!(
            ScreenPacket::decode(&bytes, "u1"),
            Err(SignalError::UnsupportedVersion(99))
        );
        // 缺字段
        assert!(ScreenPacket::decode(br#"{"version":1,"type":"signal_offer"}"#, "u1").is_err());
    }

    #[test]
    fn join_discovery_and_start_stop_and_leave_update_list() {
        let mut state = ScreenShareState::new();
        // 加入后 stream_info 定向回复
        assert!(state.on_stream_info("me", info("s1", "u1", "小明"), "me"));
        assert!(!state.on_stream_info("someone-else", info("s2", "u2", "阿强"), "me"));
        assert_eq!(state.snapshot().shares.len(), 1);
        // 实时开始/停止
        assert!(state.on_stream_started(info("s2", "u2", "阿强"), "me"));
        let snap = state.snapshot();
        assert_eq!(snap.shares.len(), 2);
        assert_eq!(snap.shares[0].publisher_name, "小明");
        assert!(state.on_stream_stopped("u2", "s2"));
        assert_eq!(state.snapshot().shares.len(), 1);
        // 成员离开移除其共享
        assert!(state.participant_left("u1"));
        assert!(state.snapshot().shares.is_empty());
        // 本机自己的共享不进入远端列表
        assert!(!state.on_stream_started(info("s3", "me", "我"), "me"));
    }

    #[test]
    fn multiple_shares_and_single_watch_switch_cleans_previous() {
        let mut state = ScreenShareState::new();
        let a = info("s1", "u1", "小明");
        let b = info("s2", "u2", "阿强");
        state.on_stream_started(a.clone(), "me");
        state.on_stream_started(b.clone(), "me");
        assert_eq!(state.snapshot().shares.len(), 2);

        assert!(state.begin_watch(&a).is_none());
        assert_eq!(state.watch().unwrap().phase, WatchPhase::Connecting);
        assert!(state.watch_connected("s1"));
        assert_eq!(state.watch().unwrap().phase, WatchPhase::Connected);

        // 切换观看目标：返回旧会话供清理，并只保留新观看
        let previous = state.begin_watch(&b).expect("应返回旧观看");
        assert_eq!(previous.stream_id, "s1");
        assert_eq!(state.watch().unwrap().stream_id, "s2");
        assert_eq!(state.watch().unwrap().phase, WatchPhase::Connecting);
        assert_eq!(state.snapshot().shares.len(), 2, "切换不影响共享列表");
    }

    #[test]
    fn stop_watch_does_not_remove_share_and_ended_sets_notice() {
        let mut state = ScreenShareState::new();
        let a = info("s1", "u1", "小明");
        state.on_stream_started(a.clone(), "me");
        state.begin_watch(&a);
        state.watch_connected("s1");
        assert!(state.stop_watching().is_some());
        assert!(state.watch().is_none());
        assert_eq!(state.snapshot().shares.len(), 1, "停止观看不影响共享者");

        // 共享者停止：移除共享、结束观看并产生通知
        state.begin_watch(&a);
        assert!(state.on_stream_stopped("u1", "s1"));
        assert!(state.watch().is_none());
        assert_eq!(state.take_notice().as_deref(), Some("共享已结束"));
    }

    #[test]
    fn failure_and_retry_transitions() {
        let mut state = ScreenShareState::new();
        let a = info("s1", "u1", "小明");
        state.on_stream_started(a.clone(), "me");
        state.begin_watch(&a);
        assert!(state.watch_failed("s1", "连接失败"));
        assert_eq!(
            state.watch().unwrap().phase,
            WatchPhase::Failed("连接失败".into())
        );
        assert_eq!(state.snapshot().shares.len(), 1, "失败后仍可重试");
        assert!(state.retry_watch("s1"));
        assert_eq!(state.watch().unwrap().phase, WatchPhase::Connecting);
        assert!(state.watch_connected("s1"));
    }

    #[test]
    fn participant_left_ends_watching_and_notifies() {
        let mut state = ScreenShareState::new();
        let a = info("s1", "u1", "小明");
        state.on_stream_started(a.clone(), "me");
        state.begin_watch(&a);
        assert!(state.participant_left("u1"));
        assert!(state.watch().is_none());
        assert!(state.shares.is_empty());
        assert_eq!(state.take_notice().as_deref(), Some("共享已结束"));
    }

    #[test]
    fn apply_message_rejects_local_identity_as_remote() {
        let mut state = ScreenShareState::new();
        let message = ScreenMessage::StreamStarted {
            stream: info("s1", "me", "我"),
        };
        assert!(!apply_screen_message(&mut state, &message, "me", "me"));
        assert!(state.shares.is_empty());
    }
}
