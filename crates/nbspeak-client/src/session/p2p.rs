//! 同频道 P2P 屏幕共享媒体会话（基于 `livekit::webrtc` 重导出的 libwebrtc）。
//!
//! - 共享者为每个观看者建立独立 PeerConnection，发送屏幕视频与系统声音；
//! - 观看者只接收媒体，把解码画面放入最新帧邮箱，把系统声音 PCM 送到播放混音链；
//! - 信令（offer/answer/ICE）由会话线程通过 LiveKit 数据消息转发，本模块只通过
//!   [`P2PEvent`] 上报需发送的 ICE 候选与连接状态。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::mpsc as tokio_mpsc;

use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::AudioSourceOptions;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::webrtc::native::yuv_helper::i420_to_abgr;
use livekit::webrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use livekit::webrtc::prelude::*;
use livekit::webrtc::video_frame::native::VideoFrameBufferExt;
use livekit::webrtc::video_frame::{BoxVideoFrame, VideoBuffer, VideoRotation};
use livekit::webrtc::video_source::native::NativeVideoSource;
use livekit::webrtc::video_stream::native::{NativeVideoStream, NativeVideoStreamOptions};

use crate::session::token_client::IceServerConfig;

/// 观看连接建立超时。
pub const WATCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 默认共享视频上限码率（6 Mbps）。
pub const SCREEN_VIDEO_MAX_BITRATE: u64 = 6_000_000;
/// 默认共享音频码率（128 kbps）。
pub const SCREEN_AUDIO_MAX_BITRATE: u64 = 128_000;
/// 共享画面目标帧率上限。
pub const SCREEN_FPS: f64 = 30.0;

/// 解码后的一帧屏幕画面（RGBA，供 UI 原生表面显示）。
#[derive(Debug, Clone)]
pub struct ShareFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub timestamp_us: i64,
}

/// 最新帧邮箱：只保留最新一帧，慢帧直接丢弃，避免延迟累积。
#[derive(Debug, Default)]
struct FrameMailboxInner {
    latest: Option<Arc<ShareFrame>>,
    seq: u64,
    stored: u64,
    dropped: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ShareFrameMailbox {
    inner: Arc<Mutex<FrameMailboxInner>>,
}

impl ShareFrameMailbox {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, FrameMailboxInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 写入最新帧；旧的未消费帧被覆盖并计入丢弃数。
    pub fn store(&self, frame: Arc<ShareFrame>) {
        let mut inner = self.lock();
        if inner.latest.is_some() {
            inner.dropped += 1;
        }
        inner.latest = Some(frame);
        inner.stored += 1;
        inner.seq += 1;
    }

    pub fn latest(&self) -> Option<Arc<ShareFrame>> {
        self.lock().latest.clone()
    }

    pub fn seq(&self) -> u64 {
        self.lock().seq
    }

    pub fn dropped(&self) -> u64 {
        self.lock().dropped
    }

    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.latest = None;
        inner.seq = inner.seq.wrapping_add(1);
    }
}

/// 观看端 P2P 会话上报给会话线程的事件。
#[derive(Debug, Clone)]
pub enum P2PEvent {
    PublisherIce {
        viewer_id: String,
        stream_id: String,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<i32>,
    },
    PublisherState {
        viewer_id: String,
        stream_id: String,
        state: PeerConnectionState,
    },
    ViewerIce {
        publisher_id: String,
        stream_id: String,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<i32>,
    },
    ViewerState {
        publisher_id: String,
        stream_id: String,
        state: PeerConnectionState,
    },
    /// 观看端收到的共享系统声音 PCM（交错 i16）。
    ViewerAudio {
        stream_id: String,
        samples: Vec<i16>,
        channels: u8,
        sample_rate: u32,
    },
}

struct PublisherPeer {
    pc: PeerConnection,
}

struct PublisherSession {
    stream_id: String,
    video_source: NativeVideoSource,
    audio_source: Option<NativeAudioSource>,
    video_track: RtcVideoTrack,
    audio_track: Option<RtcAudioTrack>,
    width: u32,
    height: u32,
    peers: HashMap<String, PublisherPeer>,
}

struct ViewerSession {
    stream_id: String,
    publisher_id: String,
    pc: Option<PeerConnection>,
    started: Instant,
    connected: bool,
    track_tasks: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl ViewerSession {
    fn abort_tracks(&self) {
        let mut tasks = self.track_tasks.lock().unwrap_or_else(|p| p.into_inner());
        for task in tasks.drain(..) {
            task.abort();
        }
    }
}

/// 屏幕共享媒体管理器（运行在会话线程内）。
pub struct P2PManager {
    factory: PeerConnectionFactory,
    ice_servers: Vec<IceServerConfig>,
    events: tokio_mpsc::UnboundedSender<P2PEvent>,
    frames: ShareFrameMailbox,
    publisher: Option<PublisherSession>,
    viewer: Option<ViewerSession>,
}

impl P2PManager {
    pub fn new(
        ice_servers: Vec<IceServerConfig>,
        events: tokio_mpsc::UnboundedSender<P2PEvent>,
        frames: ShareFrameMailbox,
    ) -> Self {
        Self {
            factory: PeerConnectionFactory::default(),
            ice_servers,
            events,
            frames,
            publisher: None,
            viewer: None,
        }
    }

    pub fn frames(&self) -> ShareFrameMailbox {
        self.frames.clone()
    }

    fn rtc_config(&self) -> RtcConfiguration {
        let mut config = RtcConfiguration::default();
        config.ice_servers = self
            .ice_servers
            .iter()
            .filter_map(|server| {
                let urls: Vec<String> = server
                    .urls
                    .iter()
                    .filter(|url| {
                        let lower = url.to_ascii_lowercase();
                        lower.starts_with("stun:") || lower.starts_with("stuns:")
                    })
                    .cloned()
                    .collect();
                (!urls.is_empty()).then(|| IceServer {
                    urls,
                    username: String::new(),
                    password: String::new(),
                })
            })
            .collect();
        config.continual_gathering_policy = ContinualGatheringPolicy::GatherOnce;
        config.ice_transport_type = IceTransportsType::All;
        config
    }

    fn video_codec_preferences(&self) -> Vec<RtpCodecCapability> {
        let mut codecs = self
            .factory
            .get_rtp_sender_capabilities(MediaType::Video)
            .codecs;
        let rank = |mime: &str| {
            let lower = mime.to_ascii_lowercase();
            if lower == "video/h264" {
                0
            } else if lower == "video/vp9" {
                1
            } else if lower == "video/vp8" {
                2
            } else if lower == "video/rtx" {
                3
            } else {
                99
            }
        };
        codecs.sort_by_key(|codec| rank(&codec.mime_type));
        codecs.retain(|codec| rank(&codec.mime_type) < 99);
        codecs
    }

    fn audio_codec_preferences(&self) -> Vec<RtpCodecCapability> {
        let mut codecs = self
            .factory
            .get_rtp_sender_capabilities(MediaType::Audio)
            .codecs;
        let rank = |mime: &str| {
            let lower = mime.to_ascii_lowercase();
            if lower == "audio/opus" {
                0
            } else if lower == "audio/red" {
                1
            } else if lower == "audio/rtx" {
                2
            } else {
                99
            }
        };
        codecs.sort_by_key(|codec| rank(&codec.mime_type));
        codecs.retain(|codec| rank(&codec.mime_type) < 99);
        codecs
    }

    // ---------- 共享者侧 ----------

    /// 开始本机共享媒体源；尚未创建任何观看者连接。
    pub fn start_publisher(
        &mut self,
        stream_id: impl Into<String>,
        width: u32,
        height: u32,
        with_audio: bool,
    ) -> Result<(), String> {
        self.stop_publisher();
        let width = even_dimension(width.max(2));
        let height = even_dimension(height.max(2));
        let video_source = NativeVideoSource::new(
            VideoResolution { width, height },
            true,
        );
        let video_track = self.factory.create_video_track("screen-video", video_source.clone());
        let audio_source = with_audio.then(|| {
            NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 2, 100)
        });
        let audio_track = audio_source
            .as_ref()
            .map(|source| self.factory.create_audio_track("screen-audio", source.clone()));
        self.publisher = Some(PublisherSession {
            stream_id: stream_id.into(),
            video_source,
            audio_source,
            video_track,
            audio_track,
            width,
            height,
            peers: HashMap::new(),
        });
        Ok(())
    }

    pub fn is_publishing(&self) -> bool {
        self.publisher.is_some()
    }

    pub fn publisher_stream_id(&self) -> Option<&str> {
        self.publisher.as_ref().map(|p| p.stream_id.as_str())
    }

    pub fn publisher_viewer_count(&self) -> usize {
        self.publisher.as_ref().map_or(0, |p| p.peers.len())
    }

    pub fn viewer_ids(&self) -> Vec<String> {
        self.publisher
            .as_ref()
            .map(|p| p.peers.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 写入一帧 I420（标准连续平面）到共享视频源，并自动缩放到源分辨率。
    pub fn push_video_i420(
        &self,
        width: u32,
        height: u32,
        data: &[u8],
        timestamp_us: i64,
    ) -> bool {
        let Some(publisher) = &self.publisher else {
            return false;
        };
        let Some(buffer) = i420_buffer_from_planes(width, height, data) else {
            return false;
        };
        let buffer = if width != publisher.width || height != publisher.height {
            let mut buffer = buffer;
            buffer.scale(publisher.width as i32, publisher.height as i32)
        } else {
            buffer
        };
        let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer);
        frame.timestamp_us = timestamp_us;
        publisher.video_source.capture_frame(&frame)
    }

    /// 写入 48 kHz 立体声交错 i16 系统声音帧。
    pub async fn push_publisher_audio(&self, samples: &[i16]) -> bool {
        let Some(publisher) = &self.publisher else {
            return false;
        };
        let Some(audio) = &publisher.audio_source else {
            return false;
        };
        if samples.len() < 2 {
            return false;
        }
        let frames = (samples.len() / 2) as u32;
        let frame = AudioFrame {
            data: std::borrow::Cow::Borrowed(&samples[..frames as usize * 2]),
            sample_rate: 48_000,
            num_channels: 2,
            samples_per_channel: frames,
        };
        audio.capture_frame(&frame).await.is_ok()
    }

    /// 共享者接受观看请求：创建独立 PeerConnection 并返回 offer SDP。
    pub async fn handle_watch_request(
        &mut self,
        viewer_id: &str,
        stream_id: &str,
    ) -> Result<String, String> {
        let (video_track, audio_track, publisher_stream_id) = {
            let publisher = self
                .publisher
                .as_ref()
                .ok_or_else(|| "当前没有正在进行的共享".to_string())?;
            if publisher.stream_id != stream_id {
                return Err("共享已结束".to_string());
            }
            (
                publisher.video_track.clone(),
                publisher.audio_track.clone(),
                publisher.stream_id.clone(),
            )
        };
        // 重复请求按幂等重置处理。
        if let Some(publisher) = &mut self.publisher {
            if let Some(old) = publisher.peers.remove(viewer_id) {
                old.pc.close();
            }
        }
        let pc = self
            .factory
            .create_peer_connection(self.rtc_config())
            .map_err(|e| format!("创建 P2P 连接失败：{e}"))?;

        let video_init = RtpTransceiverInit {
            direction: RtpTransceiverDirection::SendOnly,
            stream_ids: vec![publisher_stream_id.clone()],
            send_encodings: vec![RtpEncodingParameters {
                max_bitrate: Some(SCREEN_VIDEO_MAX_BITRATE),
                max_framerate: Some(SCREEN_FPS),
                priority: Priority::High,
                ..Default::default()
            }],
        };
        let video_transceiver = pc
            .add_transceiver(MediaStreamTrack::Video(video_track), video_init)
            .map_err(|e| format!("添加视频轨道失败：{e}"))?;
        if let Err(e) = video_transceiver.set_codec_preferences(self.video_codec_preferences()) {
            return Err(format!("设置视频编解码偏好失败：{e}"));
        }
        if let Some(audio_track) = audio_track {
            let audio_init = RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec![publisher_stream_id.clone()],
                send_encodings: vec![RtpEncodingParameters {
                    max_bitrate: Some(SCREEN_AUDIO_MAX_BITRATE),
                    priority: Priority::Medium,
                    ..Default::default()
                }],
            };
            let audio_transceiver = pc
                .add_transceiver(MediaStreamTrack::Audio(audio_track), audio_init)
                .map_err(|e| format!("添加系统声音轨道失败：{e}"))?;
            if let Err(e) = audio_transceiver.set_codec_preferences(self.audio_codec_preferences()) {
                return Err(format!("设置音频编解码偏好失败：{e}"));
            }
        }
        let _ = pc.set_bitrate(BitrateSettings {
            min_bitrate_bps: Some(150_000),
            start_bitrate_bps: Some(2_500_000),
            max_bitrate_bps: Some(SCREEN_VIDEO_MAX_BITRATE + SCREEN_AUDIO_MAX_BITRATE),
        });

        let events = self.events.clone();
        let viewer_id_ice = viewer_id.to_string();
        let stream_id_ice = publisher_stream_id.clone();
        pc.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = events.send(P2PEvent::PublisherIce {
                viewer_id: viewer_id_ice.clone(),
                stream_id: stream_id_ice.clone(),
                candidate: candidate.candidate(),
                sdp_mid: Some(candidate.sdp_mid()),
                sdp_mline_index: Some(candidate.sdp_mline_index()),
            });
        })));
        let events = self.events.clone();
        let viewer_id_state = viewer_id.to_string();
        let stream_id_state = publisher_stream_id.clone();
        pc.on_connection_state_change(Some(Box::new(move |state| {
            let _ = events.send(P2PEvent::PublisherState {
                viewer_id: viewer_id_state.clone(),
                stream_id: stream_id_state.clone(),
                state,
            });
        })));

        let offer = pc
            .create_offer(OfferOptions::default())
            .await
            .map_err(|e| format!("创建 offer 失败：{e}"))?;
        pc.set_local_description(offer.clone())
            .await
            .map_err(|e| format!("设置本地描述失败：{e}"))?;
        if let Some(publisher) = &mut self.publisher {
            publisher.peers.insert(
                viewer_id.to_string(),
                PublisherPeer { pc },
            );
        }
        Ok(offer.to_string())
    }

    pub async fn handle_answer(&mut self, viewer_id: &str, sdp: &str) -> Result<(), String> {
        let peer = self
            .publisher
            .as_mut()
            .and_then(|publisher| publisher.peers.get(viewer_id))
            .ok_or_else(|| "观看会话不存在".to_string())?;
        let answer = SessionDescription::parse(sdp, SdpType::Answer)
            .map_err(|e| format!("解析 answer 失败：{e}"))?;
        peer.pc
            .set_remote_description(answer)
            .await
            .map_err(|e| format!("设置远端回答失败：{e}"))
    }

    pub async fn handle_viewer_ice(
        &mut self,
        viewer_id: &str,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_mline_index: Option<i32>,
    ) -> Result<(), String> {
        let peer = self
            .publisher
            .as_ref()
            .and_then(|publisher| publisher.peers.get(viewer_id))
            .ok_or_else(|| "观看会话不存在".to_string())?;
        let mid = sdp_mid.unwrap_or("0");
        let index = sdp_mline_index.unwrap_or(0);
        let ice = IceCandidate::parse(mid, index, candidate)
            .map_err(|e| format!("解析 ICE 候选失败：{e}"))?;
        peer.pc
            .add_ice_candidate(ice)
            .await
            .map_err(|e| format!("添加 ICE 候选失败：{e}"))
    }

    pub fn remove_viewer(&mut self, viewer_id: &str) {
        if let Some(publisher) = &mut self.publisher {
            if let Some(peer) = publisher.peers.remove(viewer_id) {
                peer.pc.close();
            }
        }
    }

    pub fn on_participant_left(&mut self, identity: &str) {
        // 若成员正在观看本机共享则关闭对应连接；观看该成员的连接由会话线程结束。
        self.remove_viewer(identity);
    }

    pub fn stop_publisher(&mut self) {
        if let Some(mut publisher) = self.publisher.take() {
            for (_, peer) in publisher.peers.drain() {
                peer.pc.close();
            }
            if let Some(audio) = &publisher.audio_source {
                audio.clear_buffer();
            }
        }
    }

    // ---------- 观看者侧 ----------

    /// 开始观看（等待共享者 offer 到达）。
    pub fn start_watch(
        &mut self,
        stream_id: impl Into<String>,
        publisher_id: impl Into<String>,
    ) {
        self.stop_watch();
        self.frames.clear();
        self.viewer = Some(ViewerSession {
            stream_id: stream_id.into(),
            publisher_id: publisher_id.into(),
            pc: None,
            started: Instant::now(),
            connected: false,
            track_tasks: Arc::new(Mutex::new(Vec::new())),
        });
    }

    pub fn is_watching(&self) -> bool {
        self.viewer.is_some()
    }

    pub fn viewer_connected(&self) -> bool {
        self.viewer.as_ref().is_some_and(|v| v.connected)
    }

    pub fn stop_watch(&mut self) {
        if let Some(viewer) = self.viewer.take() {
            viewer.abort_tracks();
            if let Some(pc) = &viewer.pc {
                pc.close();
            }
        }
        self.frames.clear();
    }

    /// 观看连接超时检查：处于连接中且超过超时时间时关闭连接并返回 true。
    pub fn check_watch_timeout(&mut self) -> bool {
        let timed_out = self
            .viewer
            .as_ref()
            .is_some_and(|viewer| !viewer.connected && viewer.started.elapsed() >= WATCH_CONNECT_TIMEOUT);
        if timed_out {
            self.stop_watch();
        }
        timed_out
    }

    /// 观看者收到共享者 offer：创建仅接收 PeerConnection 并返回 answer SDP。
    pub async fn handle_offer(
        &mut self,
        publisher_id: &str,
        stream_id: &str,
        sdp: &str,
    ) -> Result<String, String> {
        let (expected_publisher, expected_stream, track_tasks) = {
            let viewer = self
                .viewer
                .as_ref()
                .ok_or_else(|| "当前没有观看请求".to_string())?;
            if viewer.publisher_id != publisher_id || viewer.stream_id != stream_id {
                return Err("offer 与当前观看目标不匹配".to_string());
            }
            (
                viewer.publisher_id.clone(),
                viewer.stream_id.clone(),
                Arc::clone(&viewer.track_tasks),
            )
        };
        if let Some(viewer) = &mut self.viewer {
            if let Some(old) = viewer.pc.take() {
                old.close();
            }
        }
        let pc = self
            .factory
            .create_peer_connection(self.rtc_config())
            .map_err(|e| format!("创建 P2P 接收连接失败：{e}"))?;

        let events = self.events.clone();
        let publisher_ice = expected_publisher.clone();
        let stream_ice = expected_stream.clone();
        pc.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = events.send(P2PEvent::ViewerIce {
                publisher_id: publisher_ice.clone(),
                stream_id: stream_ice.clone(),
                candidate: candidate.candidate(),
                sdp_mid: Some(candidate.sdp_mid()),
                sdp_mline_index: Some(candidate.sdp_mline_index()),
            });
        })));
        let events = self.events.clone();
        let publisher_state = expected_publisher.clone();
        let stream_state = expected_stream.clone();
        pc.on_connection_state_change(Some(Box::new(move |state| {
            let _ = events.send(P2PEvent::ViewerState {
                publisher_id: publisher_state.clone(),
                stream_id: stream_state.clone(),
                state,
            });
        })));

        let handle = tokio::runtime::Handle::current();
        let events = self.events.clone();
        let frames = self.frames.clone();
        let publisher_track = expected_publisher.clone();
        let stream_track = expected_stream.clone();
        pc.on_track(Some(Box::new(move |event| match event.track {
            MediaStreamTrack::Video(track) => {
                let handle = handle.clone();
                let frames = frames.clone();
                let stream_id = stream_track.clone();
                let publisher_id = publisher_track.clone();
                let events_video = events.clone();
                let task = handle.spawn(async move {
                    pump_video_track(track, frames, stream_id, publisher_id, events_video).await;
                });
                let mut tasks = track_tasks.lock().unwrap_or_else(|p| p.into_inner());
                tasks.push(task.abort_handle());
            }
            MediaStreamTrack::Audio(track) => {
                let handle = handle.clone();
                let events_audio = events.clone();
                let stream_id = stream_track.clone();
                let publisher_id = publisher_track.clone();
                let task = handle.spawn(async move {
                    pump_audio_track(track, stream_id, publisher_id, events_audio).await;
                });
                let mut tasks = track_tasks.lock().unwrap_or_else(|p| p.into_inner());
                tasks.push(task.abort_handle());
            }
        })));

        let offer = SessionDescription::parse(sdp, SdpType::Offer)
            .map_err(|e| format!("解析 offer 失败：{e}"))?;
        pc.set_remote_description(offer)
            .await
            .map_err(|e| format!("设置远端描述失败：{e}"))?;
        let answer = pc
            .create_answer(AnswerOptions::default())
            .await
            .map_err(|e| format!("创建 answer 失败：{e}"))?;
        pc.set_local_description(answer.clone())
            .await
            .map_err(|e| format!("设置本地回答失败：{e}"))?;
        if let Some(viewer) = &mut self.viewer {
            viewer.pc = Some(pc);
        }
        Ok(answer.to_string())
    }

    pub async fn handle_publisher_ice(
        &mut self,
        stream_id: &str,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_mline_index: Option<i32>,
    ) -> Result<(), String> {
        let pc = {
            let viewer = self
                .viewer
                .as_ref()
                .filter(|v| v.stream_id == stream_id)
                .ok_or_else(|| "观看会话不存在".to_string())?;
            viewer
                .pc
                .as_ref()
                .ok_or_else(|| "观看连接尚未建立".to_string())?
                .clone()
        };
        let mid = sdp_mid.unwrap_or("0");
        let index = sdp_mline_index.unwrap_or(0);
        let ice = IceCandidate::parse(mid, index, candidate)
            .map_err(|e| format!("解析 ICE 候选失败：{e}"))?;
        pc.add_ice_candidate(ice)
            .await
            .map_err(|e| format!("添加 ICE 候选失败：{e}"))
    }

    /// 收到连接状态事件后更新内部连接状态（返回是否为当前观看）。
    pub fn mark_viewer_connected(&mut self, stream_id: &str) -> bool {
        if let Some(viewer) = &mut self.viewer {
            if viewer.stream_id == stream_id {
                viewer.connected = true;
                return true;
            }
        }
        false
    }

    pub fn mark_viewer_failed(&mut self, stream_id: &str) -> bool {
        let matched = self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.stream_id == stream_id);
        if matched {
            self.stop_watch();
        }
        matched
    }

    pub fn viewer_pc_for_test(&self) -> Option<&PeerConnection> {
        self.viewer.as_ref().and_then(|v| v.pc.as_ref())
    }
}

/// 把连续 I420 平面写入 libwebrtc 的 I420Buffer。
/// 输入长度必须至少为 `width*height + 2*chroma_width*chroma_height`。
pub fn i420_buffer_from_planes(width: u32, height: u32, data: &[u8]) -> Option<I420Buffer> {
    if width == 0 || height == 0 {
        return None;
    }
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let y_len = (width * height) as usize;
    let c_len = (cw * ch) as usize;
    if data.len() < y_len + 2 * c_len {
        return None;
    }
    let mut buffer = I420Buffer::new(width, height);
    {
        let (ys, us, vs) = buffer.strides();
        let (y, u, v) = buffer.data_mut();
        copy_plane(&data[..y_len], width as usize, y, ys as usize, height as usize);
        copy_plane(
            &data[y_len..y_len + c_len],
            cw as usize,
            u,
            us as usize,
            ch as usize,
        );
        copy_plane(
            &data[y_len + c_len..y_len + 2 * c_len],
            cw as usize,
            v,
            vs as usize,
            ch as usize,
        );
    }
    Some(buffer)
}

fn copy_plane(src: &[u8], src_stride: usize, dst: &mut [u8], dst_stride: usize, rows: usize) {
    let row_len = src_stride.min(dst_stride);
    for row in 0..rows {
        let s = row * src_stride;
        let d = row * dst_stride;
        if s + row_len > src.len() || d + row_len > dst.len() {
            break;
        }
        dst[d..d + row_len].copy_from_slice(&src[s..s + row_len]);
    }
}

pub fn even_dimension(value: u32) -> u32 {
    let value = value.max(2);
    if value % 2 == 1 { value - 1 } else { value }
}

/// 把 I420Buffer 转为 RGBA（不裁剪，完整画面）。
pub fn i420_buffer_to_rgba(
    buffer: &I420Buffer,
    timestamp_us: i64,
) -> ShareFrame {
    let width = buffer.width();
    let height = buffer.height();
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (y, u, v) = buffer.data();
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    if width > 0 && height > 0 {
        // libwebrtc 的 i420_to_rgba 实际按 [A, B, G, R] 写出，i420_to_abgr 才对应内存 [R, G, B, A]。
        i420_to_abgr(
            y,
            stride_y,
            u,
            stride_u,
            v,
            stride_v,
            &mut rgba,
            width * 4,
            width as i32,
            height as i32,
        );
    }
    ShareFrame {
        width,
        height,
        rgba,
        timestamp_us,
    }
}

/// 把解码帧转为 RGBA；优先 I420，必要时转换为 I420。
pub fn decoded_frame_to_rgba(frame: &BoxVideoFrame) -> Option<ShareFrame> {
    let width = frame.buffer.width();
    let height = frame.buffer.height();
    if width == 0 || height == 0 {
        return None;
    }
    if let Some(i420) = frame.buffer.as_i420() {
        return Some(i420_buffer_to_rgba(i420, frame.timestamp_us));
    }
    if let Some(native) = frame.buffer.as_native() {
        let i420 = native.to_i420();
        return Some(i420_buffer_to_rgba(&i420, frame.timestamp_us));
    }
    if let Some(i420a) = frame.buffer.as_i420a() {
        let i420 = i420a.to_i420();
        return Some(i420_buffer_to_rgba(&i420, frame.timestamp_us));
    }
    if let Some(i422) = frame.buffer.as_i422() {
        let i420 = i422.to_i420();
        return Some(i420_buffer_to_rgba(&i420, frame.timestamp_us));
    }
    if let Some(i444) = frame.buffer.as_i444() {
        let i420 = i444.to_i420();
        return Some(i420_buffer_to_rgba(&i420, frame.timestamp_us));
    }
    if let Some(nv12) = frame.buffer.as_nv12() {
        let i420 = nv12.to_i420();
        return Some(i420_buffer_to_rgba(&i420, frame.timestamp_us));
    }
    None
}

/// 把 RGBA 裁切到指定矩形（用于尺寸裁剪测试/适配）。
pub fn crop_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    crop_width: u32,
    crop_height: u32,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
        return None;
    }
    if x >= width || y >= height || crop_width == 0 || crop_height == 0 {
        return None;
    }
    let cw = crop_width.min(width - x);
    let ch = crop_height.min(height - y);
    let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
    for row in 0..ch as usize {
        let src_start = ((y as usize + row) * width as usize + x as usize) * 4;
        let dst_start = row * cw as usize * 4;
        out[dst_start..dst_start + cw as usize * 4]
            .copy_from_slice(&rgba[src_start..src_start + cw as usize * 4]);
    }
    Some(out)
}

async fn pump_video_track(
    track: RtcVideoTrack,
    frames: ShareFrameMailbox,
    stream_id: String,
    publisher_id: String,
    events: tokio_mpsc::UnboundedSender<P2PEvent>,
) {
    use futures_util::StreamExt;
    let mut stream = NativeVideoStream::with_options(
        track,
        NativeVideoStreamOptions {
            queue_size_frames: Some(1),
        },
    );
    while let Some(frame) = stream.next().await {
        if let Some(rgba) = decoded_frame_to_rgba(&frame) {
            frames.store(Arc::new(rgba));
        }
        let _ = (&stream_id, &publisher_id, &events);
    }
    stream.close();
}

async fn pump_audio_track(
    track: RtcAudioTrack,
    stream_id: String,
    publisher_id: String,
    events: tokio_mpsc::UnboundedSender<P2PEvent>,
) {
    use futures_util::StreamExt;
    let mut stream = NativeAudioStream::new(track, 48_000, 2);
    while let Some(frame) = stream.next().await {
        if frame.data.is_empty() {
            continue;
        }
        let _ = events.send(P2PEvent::ViewerAudio {
            stream_id: stream_id.clone(),
            samples: frame.data.into_owned(),
            channels: frame.num_channels.min(255) as u8,
            sample_rate: frame.sample_rate,
        });
        let _ = &publisher_id;
    }
    stream.close();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[test]
    fn mailbox_keeps_only_latest_frame_and_counts_drops() {
        let mailbox = ShareFrameMailbox::new();
        for i in 0..5u32 {
            mailbox.store(Arc::new(ShareFrame {
                width: 2,
                height: 2,
                rgba: vec![i as u8; 16],
                timestamp_us: i as i64,
            }));
        }
        let latest = mailbox.latest().expect("必须有最新帧");
        assert_eq!(latest.timestamp_us, 4);
        assert_eq!(latest.rgba[0], 4);
        assert_eq!(mailbox.seq(), 5);
        assert_eq!(mailbox.dropped(), 4, "覆盖旧帧应计入丢弃");
        mailbox.clear();
        assert!(mailbox.latest().is_none());
    }

    #[test]
    fn i420_conversion_produces_expected_rgba_with_timestamp_and_even_dimensions() {
        // 2x2 纯红 I420：Y=76, U=85, V=255 近似红色。
        let data = [76u8, 76, 76, 76, 85, 255];
        let buffer = i420_buffer_from_planes(2, 2, &data).expect("合法 I420");
        let frame = i420_buffer_to_rgba(&buffer, 12345);
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.timestamp_us, 12345);
        assert_eq!(frame.rgba.len(), 2 * 2 * 4);
        // 红色通道应明显高于蓝色通道
        assert!(frame.rgba[0] > 150, "R={}", frame.rgba[0]);
        assert!(frame.rgba[2] < 100, "B={}", frame.rgba[2]);
        assert_eq!(frame.rgba[3], 255);
        assert!(i420_buffer_from_planes(2, 2, &data[..3]).is_none(), "短缓冲拒绝");
    }

    #[test]
    fn capture_i420_roundtrips_to_rgba_without_channel_swap() {
        // BGRA 4x4 solid: R=50, G=20, B=120, A=255
        let mut bgra = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            bgra.extend_from_slice(&[120, 20, 50, 255]);
        }
        let i420 = crate::capture::bgra_to_i420(&bgra, 4, 4, 16);
        let buffer = i420_buffer_from_planes(4, 4, &i420).expect("i420");
        let out = i420_buffer_to_rgba(&buffer, 0);
        let px = &out.rgba[..4];
        assert!((px[0] as i32 - 50).abs() <= 6, "R={}", px[0]);
        assert!((px[1] as i32 - 20).abs() <= 6, "G={}", px[1]);
        assert!((px[2] as i32 - 120).abs() <= 6, "B={}", px[2]);
    }

    #[test]
    fn crop_rgba_clips_to_bounds() {
        let pixels: Vec<u8> = (0..4u8 * 4 * 4).collect();
        let out = crop_rgba(&pixels, 4, 4, 1, 1, 2, 2).unwrap();
        assert_eq!(out.len(), 2 * 2 * 4);
        // 原图 (1,1) 的 RGBA 起始索引为 (1*4+1)*4=20
        assert_eq!(&out[..4], &pixels[20..24]);
        assert_eq!(crop_rgba(&pixels, 4, 4, 1, 1, 10, 10).unwrap().len(), 3 * 3 * 4);
        assert!(crop_rgba(&pixels, 4, 4, 9, 9, 2, 2).is_none());
    }

    #[test]
    fn even_dimension_rounds_down_and_minimum_is_two() {
        assert_eq!(even_dimension(0), 2);
        assert_eq!(even_dimension(1), 2);
        assert_eq!(even_dimension(1921), 1920);
        assert_eq!(even_dimension(1920), 1920);
    }

    #[test]
    fn viewer_timeout_clears_connection_and_allows_retry() {
        let (tx, _rx) = tokio_mpsc::unbounded_channel();
        let frames = ShareFrameMailbox::new();
        frames.store(Arc::new(ShareFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
            timestamp_us: 0,
        }));
        let mut manager = P2PManager::new(vec![], tx, frames.clone());
        manager.start_watch("s1", "u1");
        assert!(manager.is_watching());
        // 未建立连接且超过超时时间 → 失败并清理资源
        manager.viewer.as_mut().unwrap().started =
            Instant::now() - WATCH_CONNECT_TIMEOUT - Duration::from_millis(1);
        assert!(manager.check_watch_timeout());
        assert!(!manager.is_watching());
        assert!(frames.latest().is_none(), "失败清理清空画面邮箱");
        // 重试重新建立观看状态
        manager.start_watch("s1", "u1");
        manager.mark_viewer_connected("s1");
        assert!(manager.viewer_connected());
        assert!(!manager.check_watch_timeout(), "已连接不会超时");
        manager.stop_watch();
        assert!(!manager.is_watching());
    }

    #[test]
    fn p2p_configuration_is_stun_only() {
        let (tx, _rx) = tokio_mpsc::unbounded_channel();
        let manager = P2PManager::new(
            vec![
                IceServerConfig {
                    urls: vec![
                        "stun:stun.example.com:3478".into(),
                        "turn:turn.example.com:3478".into(),
                    ],
                },
                IceServerConfig {
                    urls: vec!["turn:only-turn.example.com:3478".into()],
                },
            ],
            tx,
            ShareFrameMailbox::new(),
        );
        let config = manager.rtc_config();
        assert_eq!(config.ice_servers.len(), 1);
        assert_eq!(config.ice_servers[0].urls, vec!["stun:stun.example.com:3478"]);
        assert!(config.ice_servers[0].username.is_empty());
        assert!(config.ice_servers[0].password.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn p2p_publisher_and_viewer_connect_and_exchange_media() {
        let (tx, mut rx) = tokio_mpsc::unbounded_channel();
        let frames = ShareFrameMailbox::new();
        let mut publisher = P2PManager::new(Vec::new(), tx.clone(), ShareFrameMailbox::new());
        let mut viewer = P2PManager::new(vec![], tx, frames.clone());
        publisher
            .start_publisher("s1", 64, 48, true)
            .expect("启动共享者");
        viewer.start_watch("s1", "publisher");

        let offer = publisher
            .handle_watch_request("viewer", "s1")
            .await
            .expect("offer");
        let answer = viewer
            .handle_offer("publisher", "s1", &offer)
            .await
            .expect("answer");
        publisher
            .handle_answer("viewer", &answer)
            .await
            .expect("set answer");

        let mut connected = false;
        let mut audio_received = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            // 驱动事件循环：转发 ICE 候选并推进媒体
            publisher.push_video_i420(64, 48, &vec![128u8; 64 * 48 * 3 / 2], 1000);
            let _ = publisher.push_publisher_audio(&vec![0i16; 960]).await;
            let Ok(Some(event)) = timeout(Duration::from_millis(100), rx.recv()).await else {
                continue;
            };
            match event {
                P2PEvent::PublisherIce {
                    viewer_id,
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                    ..
                } => {
                    let _ = viewer
                        .handle_publisher_ice("s1", &candidate, sdp_mid.as_deref(), sdp_mline_index)
                        .await;
                    let _ = viewer_id;
                }
                P2PEvent::ViewerIce {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                    ..
                } => {
                    let _ = publisher
                        .handle_viewer_ice(
                            "viewer",
                            &candidate,
                            sdp_mid.as_deref(),
                            sdp_mline_index,
                        )
                        .await;
                }
                P2PEvent::ViewerState { stream_id, state, .. } => {
                    if state == PeerConnectionState::Connected {
                        viewer.mark_viewer_connected(&stream_id);
                        connected = true;
                    }
                }
                P2PEvent::ViewerAudio { samples, .. } => {
                    assert!(!samples.is_empty());
                    audio_received = true;
                }
                _ => {}
            }
            if connected && frames.latest().is_some() && audio_received {
                break;
            }
        }
        assert!(connected, "双端 P2P 应通过本机候选建立连接");
        // 连接后再推若干帧并等待解码画面与系统声音进入接收端
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && (frames.latest().is_none() || !audio_received) {
            publisher.push_video_i420(64, 48, &vec![128u8; 64 * 48 * 3 / 2], 2000);
            let _ = publisher.push_publisher_audio(&vec![0i16; 960]).await;
            if let Ok(Some(event)) = timeout(Duration::from_millis(80), rx.recv()).await {
                match event {
                    P2PEvent::PublisherIce {
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                        ..
                    } => {
                        let _ = viewer
                            .handle_publisher_ice(
                                "s1",
                                &candidate,
                                sdp_mid.as_deref(),
                                sdp_mline_index,
                            )
                            .await;
                    }
                    P2PEvent::ViewerIce {
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                        ..
                    } => {
                        let _ = publisher
                            .handle_viewer_ice(
                                "viewer",
                                &candidate,
                                sdp_mid.as_deref(),
                                sdp_mline_index,
                            )
                            .await;
                    }
                    P2PEvent::ViewerAudio { samples, .. } => {
                        assert!(!samples.is_empty());
                        audio_received = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(frames.latest().is_some(), "观看端应收到解码画面");
        assert!(audio_received, "观看端应收到共享系统声音 PCM");
        publisher.stop_publisher();
        viewer.stop_watch();
        assert!(!publisher.is_publishing());
        assert!(!viewer.is_watching());
    }
}
