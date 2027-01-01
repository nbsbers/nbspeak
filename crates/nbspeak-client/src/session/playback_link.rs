//! 远端音频播放链路：按轨道 SID 订阅 NativeAudioStream，写入有界混音器，单输出设备播放。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::StreamExt;
use livekit::prelude::{RemoteTrack, Room, TrackSource};
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::webrtc::prelude::RtcAudioTrack;

use crate::audio::playback::{Mixer, OutputPlayer};
use crate::audio::sfx::SoundEffect;
use crate::session::notices::WARN_OUTPUT_UNAVAILABLE;
use crate::session::runner::SessionEvent;

/// 远端音频帧源（真实实现 = LiveKit NativeAudioStream；测试用桩）。
pub trait FrameSource: Send + 'static {
    fn next_frame(&mut self) -> Pin<Box<dyn Future<Output = Option<Vec<i16>>> + Send + '_>>;
}

impl<T: FrameSource + ?Sized> FrameSource for Box<T> {
    fn next_frame(&mut self) -> Pin<Box<dyn Future<Output = Option<Vec<i16>>> + Send + '_>> {
        (**self).next_frame()
    }
}

struct NativeStreamSource {
    stream: NativeAudioStream,
}

impl FrameSource for NativeStreamSource {
    fn next_frame(&mut self) -> Pin<Box<dyn Future<Output = Option<Vec<i16>>> + Send + '_>> {
        Box::pin(async move {
            self.stream
                .next()
                .await
                .map(|frame| frame.data.into_owned())
        })
    }
}

struct TrackTask {
    identity: String,
    handle: tokio::task::AbortHandle,
}

fn lock_mixer(mixer: &Mutex<Mixer<String>>) -> MutexGuard<'_, Mixer<String>> {
    mixer.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn share_key(publisher_id: &str) -> String {
    format!("share:{publisher_id}")
}

/// 会话的播放链路：混音器 + 输出设备 + 每个远端轨道的读取任务。
pub struct PlaybackLink {
    mixer: Arc<Mutex<Mixer<String>>>,
    player: Option<OutputPlayer<String>>,
    tasks: HashMap<String, TrackTask>,
    /// identity(user_id) → 线性增益（0.0..=2.0）。
    member_gains: BTreeMap<String, f32>,
    /// 共享系统声音读取任务：key = `share:{publisher_user_id}`。
    share_tasks: HashMap<String, TrackTask>,
    /// 共享者 user_id → 线性增益（0.0..=2.0），与成员语音增益隔离。
    share_gains: BTreeMap<String, f32>,
}

impl PlaybackLink {
    /// `player` 为 None 时只混音不播放（输出设备不可用，调用方已转为警告）。
    pub fn new(
        mixer: Arc<Mutex<Mixer<String>>>,
        player: Option<OutputPlayer<String>>,
    ) -> PlaybackLink {
        PlaybackLink {
            mixer,
            player,
            tasks: HashMap::new(),
            member_gains: BTreeMap::new(),
            share_tasks: HashMap::new(),
            share_gains: BTreeMap::new(),
        }
    }

    /// 按成员设置音量百分比（0..=200），更新该成员现有全部音轨并保留给新音轨/重连。
    pub fn set_member_volume(&mut self, identity: &str, volume: u8) {
        let gain = (volume.min(200) as f32) / 100.0;
        self.member_gains.insert(identity.to_string(), gain);
        let sids: Vec<String> = self
            .tasks
            .iter()
            .filter(|(_, task)| task.identity == identity)
            .map(|(sid, _)| sid.clone())
            .collect();
        let mut mixer = lock_mixer(&self.mixer);
        for sid in sids {
            mixer.set_source_gain(&sid, gain);
        }
    }

    /// 整体输出音量百分比（0..=100）。
    pub fn set_master_volume(&mut self, volume: u8) {
        let gain = (volume.min(100) as f32) / 100.0;
        lock_mixer(&self.mixer).set_master_gain(gain);
    }

    pub fn member_gain(&self, identity: &str) -> f32 {
        self.member_gains.get(identity).copied().unwrap_or(1.0)
    }

    /// 按共享者设置共享系统声音音量百分比（0..=200），更新现有 `share:{id}` 源增益。
    /// 与成员语音增益完全隔离。
    pub fn set_share_volume(&mut self, publisher_id: &str, volume: u8) {
        let gain = (volume.min(200) as f32) / 100.0;
        self.share_gains.insert(publisher_id.to_string(), gain);
        let key = share_key(publisher_id);
        lock_mixer(&self.mixer).set_source_gain(&key, gain);
    }

    /// 某共享者当前的共享系统声音线性增益（默认 1.0）。
    pub fn share_gain(&self, publisher_id: &str) -> f32 {
        self.share_gains
            .get(publisher_id)
            .copied()
            .unwrap_or(1.0)
    }

    /// 确保 `share:{publisher_id}` 混音源存在并应用共享者增益；返回是否新建。
    pub fn ensure_share_source(&mut self, publisher_id: &str) -> bool {
        let key = share_key(publisher_id);
        let gain = self.share_gain(publisher_id);
        let created = {
            let mut mixer = lock_mixer(&self.mixer);
            let created = mixer.add_source(key.clone());
            mixer.set_source_gain(&key, gain);
            created
        };
        if created {
            self.share_gains
                .entry(publisher_id.to_string())
                .or_insert(gain);
        }
        created
    }

    /// 直接写入已归一化的 48 kHz 单声道共享系统声音采样；源不存在时自动创建。
    pub fn push_share_pcm(&mut self, publisher_id: &str, mono_48k: &[f32]) {
        self.ensure_share_source(publisher_id);
        let key = share_key(publisher_id);
        lock_mixer(&self.mixer).push(&key, mono_48k);
    }

    /// 将交错 i16 PCM（任意声道/采样率）下混重采样为 48 kHz 单声道并写入共享源。
    pub fn push_share_frames(
        &mut self,
        publisher_id: &str,
        samples: &[i16],
        channels: usize,
        sample_rate: u32,
    ) {
        let pcm = crate::audio::share_audio::pcm_i16_to_f32_mono_48k(
            samples,
            channels,
            sample_rate,
        );
        self.push_share_pcm(publisher_id, &pcm);
    }

    pub fn mixer(&self) -> &Arc<Mutex<Mixer<String>>> {
        &self.mixer
    }

    pub fn has_output(&self) -> bool {
        self.player.is_some()
    }

    /// 播放频道事件音效：独立通路，不经过语音处理、成员音量或软限幅。
    pub fn play_sfx(&mut self, effect: SoundEffect) {
        let samples = crate::audio::sfx::samples(effect);
        if samples.is_empty() {
            return;
        }
        lock_mixer(&self.mixer).play_sfx(samples);
    }

    /// 混音器当前源数量。
    pub fn source_count(&self) -> usize {
        lock_mixer(&self.mixer).source_count()
    }

    /// 活跃读取任务数量（成员轨道 + 共享系统声音）。
    pub fn active_task_count(&self) -> usize {
        self.tasks.len() + self.share_tasks.len()
    }

    pub fn has_track(&self, sid: &str) -> bool {
        self.tasks.contains_key(sid)
    }

    pub fn buffered(&self, sid: &str) -> Option<usize> {
        lock_mixer(&self.mixer).buffered(&sid.to_string())
    }

    pub fn total_buffered(&self) -> usize {
        lock_mixer(&self.mixer).total_buffered()
    }

    /// 订阅一路远端音频（按 SID 去重）；返回是否新建了源。
    pub fn subscribe_reader(
        &mut self,
        sid: impl Into<String>,
        identity: impl Into<String>,
        mut reader: impl FrameSource,
    ) -> bool {
        let sid = sid.into();
        if self.tasks.contains_key(&sid) {
            return false;
        }
        let identity = identity.into();
        let gain = self.member_gain(&identity);
        {
            let mut mixer = lock_mixer(&self.mixer);
            if !mixer.add_source(sid.clone()) {
                return false;
            }
            mixer.set_source_gain(&sid, gain);
        }
        let mixer = Arc::clone(&self.mixer);
        let key = sid.clone();
        let handle = tokio::spawn(async move {
            while let Some(samples) = reader.next_frame().await {
                if samples.is_empty() {
                    continue;
                }
                let normalized: Vec<f32> =
                    samples.iter().map(|s| *s as f32 / 32_768.0).collect();
                lock_mixer(&mixer).push(&key, &normalized);
            }
        });
        self.tasks.insert(
            sid,
            TrackTask {
                identity,
                handle: handle.abort_handle(),
            },
        );
        true
    }

    /// 订阅一条已订阅的远端音频轨道（NativeAudioStream，48 kHz 单声道）。
    pub fn subscribe_audio_track(
        &mut self,
        sid: impl Into<String>,
        identity: impl Into<String>,
        rtc_track: RtcAudioTrack,
    ) -> bool {
        let stream = NativeAudioStream::new(rtc_track, 48_000, 1);
        self.subscribe_reader(sid, identity, NativeStreamSource { stream })
    }

    /// 订阅共享系统声音帧源到独立 `share:{publisher_id}` 源。
    /// 已存在时先移除旧任务/源再重建，继承该共享者保存的共享音量。
    pub fn subscribe_share_reader(
        &mut self,
        publisher_id: impl Into<String>,
        mut reader: impl FrameSource,
    ) -> bool {
        let publisher_id = publisher_id.into();
        let key = share_key(&publisher_id);
        // 重建前清理旧任务/旧缓冲（保留 share_gains 以便继承）。
        let _ = self.stop_share(&publisher_id);
        let gain = self.share_gain(&publisher_id);
        {
            let mut mixer = lock_mixer(&self.mixer);
            if !mixer.add_source(key.clone()) {
                return false;
            }
            mixer.set_source_gain(&key, gain);
        }
        self.share_gains
            .entry(publisher_id)
            .or_insert(gain);
        let mixer = Arc::clone(&self.mixer);
        let push_key = key.clone();
        let handle = tokio::spawn(async move {
            while let Some(samples) = reader.next_frame().await {
                if samples.is_empty() {
                    continue;
                }
                let normalized: Vec<f32> =
                    samples.iter().map(|s| *s as f32 / 32_768.0).collect();
                lock_mixer(&mixer).push(&push_key, &normalized);
            }
        });
        self.share_tasks.insert(
            key,
            TrackTask {
                identity: String::new(),
                handle: handle.abort_handle(),
            },
        );
        true
    }

    /// 订阅一路共享系统声音轨道（NativeAudioStream，48 kHz 单声道）。
    pub fn subscribe_share_track(
        &mut self,
        publisher_id: impl Into<String>,
        rtc_track: RtcAudioTrack,
    ) -> bool {
        let stream = NativeAudioStream::new(rtc_track, 48_000, 1);
        self.subscribe_share_reader(publisher_id, NativeStreamSource { stream })
    }

    /// 停止观看某共享：中止其读取任务并移除混音源与缓冲；保留 share_gains
    /// 供同一会话重新观看继承，直到 shutdown 才清空。
    pub fn stop_share(&mut self, publisher_id: &str) -> bool {
        let key = share_key(publisher_id);
        let had_task = self
            .share_tasks
            .remove(&key)
            .map(|task| task.handle.abort())
            .is_some();
        let had_source = lock_mixer(&self.mixer).remove_source(&key);
        had_task || had_source
    }

    /// 停止全部共享系统声音源与任务（保留 share_gains）。
    pub fn stop_all_shares(&mut self) -> bool {
        let mut ids: std::collections::BTreeSet<String> = self
            .share_tasks
            .keys()
            .filter_map(|k| k.strip_prefix("share:").map(str::to_string))
            .collect();
        for id in self.share_gains.keys() {
            ids.insert(id.clone());
        }
        let mut stopped = false;
        for id in ids {
            stopped |= self.stop_share(&id);
        }
        stopped
    }

    /// 退订成员轨道：中止读取任务并移除混音源（不处理 share 源，共享用 stop_share）。
    pub fn unsubscribe(&mut self, sid: &str) -> bool {
        if sid.starts_with("share:") {
            return false;
        }
        let had_task = self
            .tasks
            .remove(sid)
            .map(|task| task.handle.abort())
            .is_some();
        let had_source = lock_mixer(&self.mixer).remove_source(&sid.to_string());
        had_task || had_source
    }

    /// 远端成员离开：中止并移除其全部音频源。
    pub fn on_participant_left(&mut self, identity: &str) {
        let sids: Vec<String> = self
            .tasks
            .iter()
            .filter(|(_, task)| task.identity == identity)
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in sids {
            self.unsubscribe(&sid);
        }
    }

    fn drop_stale(&mut self, wanted: &HashSet<String>) {
        let stale: Vec<String> = self
            .tasks
            .keys()
            .filter(|sid| !wanted.contains(*sid))
            .cloned()
            .collect();
        for sid in stale {
            self.unsubscribe(&sid);
        }
    }

    /// 对账：保留仍在列表中的源（不重复创建），移除过期源，补建缺失源。
    pub fn reconcile(&mut self, current: Vec<(String, String, Box<dyn FrameSource>)>) {
        let wanted: HashSet<String> = current.iter().map(|(sid, _, _)| sid.clone()).collect();
        self.drop_stale(&wanted);
        for (sid, identity, reader) in current {
            self.subscribe_reader(sid, identity, reader);
        }
    }

    /// 从房间读取已订阅的远端麦克风轨道并对账（加入与重连后调用）。
    pub fn reconcile_from_room(&mut self, room: &Room) {
        let mut wanted = HashSet::new();
        let mut tracks: Vec<(String, String, RtcAudioTrack)> = Vec::new();
        for participant in room.remote_participants().into_values() {
            let identity = participant.identity().as_str().to_string();
            for publication in participant.track_publications().into_values() {
                if publication.source() != TrackSource::Microphone {
                    continue;
                }
                if let Some(RemoteTrack::Audio(audio)) = publication.track() {
                    let sid = publication.sid().to_string();
                    wanted.insert(sid.clone());
                    tracks.push((sid, identity.clone(), audio.rtc_track()));
                }
            }
        }
        self.drop_stale(&wanted);
        for (sid, identity, rtc_track) in tracks {
            self.subscribe_audio_track(sid, identity, rtc_track);
        }
    }

    /// 轮询输出设备运行期错误：以警告事件通知，不结束会话。
    pub fn poll_errors(&mut self, events: &std_mpsc::Sender<SessionEvent>) -> bool {
        let mut warned = false;
        if let Some(player) = &mut self.player {
            while let Some(err) = player.try_recv_error() {
                let _ = events.send(SessionEvent::Warning(format!(
                    "{WARN_OUTPUT_UNAVAILABLE}（{err}）"
                )));
                warned = true;
            }
        }
        warned
    }

    /// 离开/断开：中止读取任务 → 暂停并 Drop 输出流 → 清空混音器与会话内增益。
    pub fn shutdown(&mut self) {
        for (_, task) in self.tasks.drain() {
            task.handle.abort();
        }
        for (_, task) in self.share_tasks.drain() {
            task.handle.abort();
        }
        if let Some(mut player) = self.player.take() {
            player.shutdown();
        }
        lock_mixer(&self.mixer).clear();
        self.member_gains.clear();
        self.share_gains.clear();
    }
}

impl Drop for PlaybackLink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use crate::audio::playback::MIX_BUFFER_SAMPLES;

    fn new_link() -> PlaybackLink {
        PlaybackLink::new(Arc::new(Mutex::new(Mixer::new(MIX_BUFFER_SAMPLES))), None)
    }

    /// 只推一帧固定采样后结束。
    struct OneShotSource(Option<Vec<i16>>);
    impl FrameSource for OneShotSource {
        fn next_frame(&mut self) -> Pin<Box<dyn Future<Output = Option<Vec<i16>>> + Send + '_>> {
            Box::pin(async move { self.0.take() })
        }
    }

    /// 无限源：每 2ms 推一帧，记录被拉取次数。
    struct EndlessSource {
        counter: Arc<AtomicU32>,
    }
    impl FrameSource for EndlessSource {
        fn next_frame(&mut self) -> Pin<Box<dyn Future<Output = Option<Vec<i16>>> + Send + '_>> {
            let counter = Arc::clone(&self.counter);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(2)).await;
                counter.fetch_add(1, Ordering::SeqCst);
                Some(vec![1000i16; 16])
            })
        }
    }

    #[tokio::test]
    async fn playback_session_duplicate_subscribe_is_ignored() {
        let mut link = new_link();
        let first = link.subscribe_reader("TS1", "r1", OneShotSource(Some(vec![1000; 100])));
        let second = link.subscribe_reader("TS1", "r1", OneShotSource(Some(vec![1000; 100]))); 
        assert!(first);
        assert!(!second, "重复订阅必须被忽略");
        assert_eq!(link.source_count(), 1);
        assert_eq!(link.active_task_count(), 1);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(link.buffered("TS1"), Some(100), "不得产生双份音频");
        link.shutdown();
    }

    #[tokio::test]
    async fn playback_session_samples_normalize_into_mixer() {
        let mut link = new_link();
        // 16384 / 32768 = 0.5
        link.subscribe_reader("TS1", "r1", OneShotSource(Some(vec![16384; 100])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let mut out = vec![0.0f32; 100];
        lock_mixer(link.mixer()).mix_into(&mut out);
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6));
    }

    #[tokio::test]
    async fn playback_session_unsubscribe_removes_source_and_ends_task() {
        let mut link = new_link();
        let counter = Arc::new(AtomicU32::new(0));
        link.subscribe_reader("TS1", "r1", EndlessSource { counter: Arc::clone(&counter) });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let pulled = counter.load(Ordering::SeqCst);
        assert!(pulled > 0);

        assert!(link.unsubscribe("TS1"));
        assert!(!link.unsubscribe("TS1"), "重复退订返回 false");
        assert_eq!(link.source_count(), 0);
        assert_eq!(link.active_task_count(), 0);

        let after = counter.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(counter.load(Ordering::SeqCst), after, "退订后读取任务应已中止");
    }

    #[tokio::test]
    async fn playback_session_participant_leave_removes_all_sources() {
        let mut link = new_link();
        let counter = Arc::new(AtomicU32::new(0));
        link.subscribe_reader("TS1", "r1", EndlessSource { counter: Arc::clone(&counter) });
        link.subscribe_reader("TS2", "r1", EndlessSource { counter: Arc::clone(&counter) });
        link.subscribe_reader("TS3", "r2", EndlessSource { counter: Arc::clone(&counter) });
        assert_eq!(link.source_count(), 3);

        link.on_participant_left("r1");
        assert_eq!(link.source_count(), 1);
        assert!(!link.has_track("TS1"));
        assert!(!link.has_track("TS2"));
        assert!(link.has_track("TS3"));
        link.shutdown();
    }

    #[tokio::test]
    async fn playback_session_reconcile_keeps_existing_and_refreshes() {
        let mut link = new_link();
        let counter = Arc::new(AtomicU32::new(0));
        link.subscribe_reader("TS1", "r1", EndlessSource { counter: Arc::clone(&counter) });

        // 重连对账：TS1 仍在（不重复），新增 TS2
        link.reconcile(vec![
            (
                "TS1".into(),
                "r1".into(),
                Box::new(EndlessSource { counter: Arc::clone(&counter) }) as Box<dyn FrameSource>,
            ),
            (
                "TS2".into(),
                "r2".into(),
                Box::new(EndlessSource { counter: Arc::clone(&counter) }) as Box<dyn FrameSource>,
            ),
        ]);
        assert_eq!(link.source_count(), 2, "对账后不重复");
        assert_eq!(link.active_task_count(), 2);

        // 再来一次相同对账：数量不变
        link.reconcile(vec![
            (
                "TS1".into(),
                "r1".into(),
                Box::new(EndlessSource { counter: Arc::clone(&counter) }) as Box<dyn FrameSource>,
            ),
            (
                "TS2".into(),
                "r2".into(),
                Box::new(EndlessSource { counter: Arc::clone(&counter) }) as Box<dyn FrameSource>,
            ),
        ]);
        assert_eq!(link.source_count(), 2);

        // TS1 消失：对账移除过期源
        link.reconcile(vec![(
            "TS2".into(),
            "r2".into(),
            Box::new(EndlessSource { counter: Arc::clone(&counter) }) as Box<dyn FrameSource>,
        )]);
        assert_eq!(link.source_count(), 1);
        assert!(!link.has_track("TS1"));
        assert!(link.has_track("TS2"));
        link.shutdown();
        assert_eq!(link.source_count(), 0);
    }

    #[tokio::test]
    async fn playback_session_reader_sequence_is_preserved() {
        let mut link = new_link();
        struct SeqSource(VecDeque<i16>);
        impl FrameSource for SeqSource {
            fn next_frame(
                &mut self,
            ) -> Pin<Box<dyn Future<Output = Option<Vec<i16>>> + Send + '_>> {
                Box::pin(async move {
                    if self.0.is_empty() {
                        None
                    } else {
                        let chunk: Vec<i16> = self.0.drain(..2).collect();
                        Some(chunk)
                    }
                })
            }
        }
        link.subscribe_reader("TS1", "r1", SeqSource(VecDeque::from([100, 200, 300, 400])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(link.buffered("TS1"), Some(4));
        let mut out = vec![0.0f32; 4];
        lock_mixer(link.mixer()).mix_into(&mut out);
        let expected: Vec<f32> = [100.0f32, 200.0, 300.0, 400.0]
            .iter()
            .map(|v| v / 32768.0)
            .collect();
        assert_eq!(out, expected);
    }

    #[tokio::test]
    async fn member_volume_applies_to_all_tracks_of_identity_and_inherits_on_new_tracks() {
        let mut link = new_link();
        link.set_member_volume("u1", 50);
        link.set_member_volume("u2", 200);
        assert!((link.member_gain("u1") - 0.5).abs() < 1e-6);
        assert!((link.member_gain("u2") - 2.0).abs() < 1e-6);

        link.subscribe_reader("TS1", "u1", OneShotSource(Some(vec![10000; 10])));
        link.subscribe_reader("TS2", "u1", OneShotSource(Some(vec![10000; 10])));
        link.subscribe_reader("TS3", "u2", OneShotSource(Some(vec![10000; 10])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        {
            let mixer = lock_mixer(link.mixer());
            assert_eq!(mixer.source_gain(&"TS1".to_string()), Some(0.5));
            assert_eq!(mixer.source_gain(&"TS2".to_string()), Some(0.5));
            assert_eq!(mixer.source_gain(&"TS3".to_string()), Some(2.0));
        }
        // 更新已存在成员的增益：所有轨道同步，其他成员不变
        link.set_member_volume("u1", 0);
        {
            let mixer = lock_mixer(link.mixer());
            assert_eq!(mixer.source_gain(&"TS1".to_string()), Some(0.0));
            assert_eq!(mixer.source_gain(&"TS2".to_string()), Some(0.0));
            assert_eq!(mixer.source_gain(&"TS3".to_string()), Some(2.0));
        }
        // 新音轨（含重连/新发布）继承之前保存的增益
        link.subscribe_reader("TS4", "u1", OneShotSource(Some(vec![100; 4])));
        assert_eq!(lock_mixer(link.mixer()).source_gain(&"TS4".to_string()), Some(0.0));
        link.shutdown();
        assert_eq!(link.member_gain("u1"), 1.0, "清空清理会话内增益");
    }

    fn mix_n(link: &mut PlaybackLink, n: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; n];
        lock_mixer(link.mixer()).mix_into(&mut out);
        out
    }

    #[test]
    fn share_gain_is_independent_from_member_gain_and_defaults_100() {
        let mut link = new_link();
        assert!((link.share_gain("u2") - 1.0).abs() < 1e-6);
        link.set_member_volume("u2", 40);
        assert!((link.member_gain("u2") - 0.4).abs() < 1e-6);
        assert!(
            (link.share_gain("u2") - 1.0).abs() < 1e-6,
            "设置成员音量不影响该用户共享音量"
        );
        link.set_share_volume("u2", 60);
        assert!((link.share_gain("u2") - 0.6).abs() < 1e-6);
        assert!(
            (link.member_gain("u2") - 0.4).abs() < 1e-6,
            "设置共享音量不影响该成员语音音量"
        );
        link.set_share_volume("u2", 255);
        assert!((link.share_gain("u2") - 2.0).abs() < 1e-6, "共享音量上限 200%");
        assert!((link.member_gain("u2") - 0.4).abs() < 1e-6);
        link.set_member_volume("u2", 0);
        assert!((link.share_gain("u2") - 2.0).abs() < 1e-6);
        link.shutdown();
        assert!((link.share_gain("u2") - 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn share_zero_percent_mutes_only_share_and_consumes_buffer() {
        let mut link = new_link();
        link.subscribe_reader("TS1", "u1", OneShotSource(Some(vec![16384; 4])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        link.set_share_volume("u2", 0);
        link.push_share_pcm("u2", &[0.5; 4]);
        let out = mix_n(&mut link, 4);
        for s in &out {
            assert!(
                (*s - 0.5).abs() < 1e-5,
                "共享 0% 必须静音且不影响成员语音，实际 {s}"
            );
        }
        assert_eq!(
            link.buffered("share:u2"),
            Some(0),
            "0% 仍消费共享缓冲"
        );
        assert_eq!(
            lock_mixer(link.mixer()).source_gain(&"share:u2".to_string()),
            Some(0.0)
        );
        link.shutdown();
    }

    #[test]
    fn share_200_percent_is_soft_limited_without_wrapping() {
        let mut link = new_link();
        link.set_share_volume("u2", 200);
        link.push_share_pcm("u2", &[0.8, -0.8]);
        let out = mix_n(&mut link, 2);
        assert!(out[0] > 0.99 && out[0] < 1.0, "正向软限幅：{}", out[0]);
        assert!(out[1] < -0.99 && out[1] > -1.0, "反向软限幅且不回绕：{}", out[1]);
        link.shutdown();
    }

    #[tokio::test]
    async fn stop_share_removes_source_and_task_but_keeps_member_voice() {
        let mut link = new_link();
        let member_counter = Arc::new(AtomicU32::new(0));
        let share_counter = Arc::new(AtomicU32::new(0));
        link.subscribe_reader(
            "TS1",
            "u1",
            EndlessSource {
                counter: Arc::clone(&member_counter),
            },
        );
        link.subscribe_share_reader(
            "u2",
            EndlessSource {
                counter: Arc::clone(&share_counter),
            },
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(link.source_count(), 2);
        assert_eq!(link.active_task_count(), 2);
        assert!(link.buffered("share:u2").unwrap() > 0);
        assert!(link.buffered("TS1").unwrap() > 0);

        link.set_share_volume("u2", 60);
        assert!(link.stop_share("u2"));
        assert!(!link.stop_share("u2"), "重复 stop_share 返回 false");
        assert_eq!(link.source_count(), 1);
        assert_eq!(link.active_task_count(), 1);
        assert_eq!(link.buffered("share:u2"), None, "共享源与缓冲已移除");
        assert!(link.has_track("TS1"), "成员轨道保留");
        assert!(link.buffered("TS1").is_some());
        assert!(
            !link.unsubscribe("share:u2"),
            "unsubscribe 不处理 share 源"
        );

        let stopped_at = share_counter.load(Ordering::SeqCst);
        let member_before = member_counter.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            share_counter.load(Ordering::SeqCst),
            stopped_at,
            "共享读取任务已中止"
        );
        assert!(
            member_counter.load(Ordering::SeqCst) > member_before,
            "成员语音任务继续读取"
        );
        assert!(
            (link.share_gain("u2") - 0.6).abs() < 1e-6,
            "stop_share 保留会话内共享增益供重新观看继承"
        );
        link.shutdown();
    }

    #[tokio::test]
    async fn resubscribe_share_rebuilds_and_inherits_gain() {
        let mut link = new_link();
        link.set_share_volume("u2", 60);
        assert!(link.subscribe_share_reader("u2", OneShotSource(Some(vec![10000; 10]))));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            lock_mixer(link.mixer()).source_gain(&"share:u2".to_string()),
            Some(0.6)
        );
        assert_eq!(link.buffered("share:u2"), Some(10));
        assert_eq!(link.source_count(), 1);

        // 重复订阅：先移除旧任务/旧缓冲再重建，不能产生双份音频
        assert!(link.subscribe_share_reader("u2", OneShotSource(Some(vec![10000; 4]))));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(link.source_count(), 1);
        assert_eq!(link.active_task_count(), 1);
        assert_eq!(link.buffered("share:u2"), Some(4));
        let gain = lock_mixer(link.mixer())
            .source_gain(&"share:u2".to_string())
            .unwrap();
        assert!((gain - 0.6).abs() < 1e-6, "重新订阅继承共享增益");
        let out = mix_n(&mut link, 4);
        let expected = 10000.0 / 32768.0 * 0.6;
        assert!(out.iter().all(|s| (*s - expected).abs() < 1e-5));
        link.shutdown();
    }

    #[tokio::test]
    async fn subscriber_left_does_not_remove_share_source() {
        let mut link = new_link();
        link.subscribe_reader("TS1", "u2", OneShotSource(Some(vec![10000; 4])));
        link.subscribe_share_reader("u2", OneShotSource(Some(vec![10000; 4])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(link.source_count(), 2);
        link.on_participant_left("u2");
        assert_eq!(link.source_count(), 1, "仅移除成员轨道");
        assert!(!link.has_track("TS1"));
        assert_eq!(link.buffered("share:u2"), Some(4), "共享源保留");
        assert_eq!(link.active_task_count(), 1);
        link.shutdown();
    }

    #[tokio::test]
    async fn shutdown_clears_share_gains_sources_and_tasks() {
        let mut link = new_link();
        link.set_share_volume("u2", 60);
        link.subscribe_share_reader("u2", OneShotSource(Some(vec![10000; 20])));
        link.subscribe_reader("TS1", "u1", OneShotSource(Some(vec![10000; 20])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        link.shutdown();
        assert_eq!(link.source_count(), 0);
        assert_eq!(link.active_task_count(), 0);
        assert_eq!(link.buffered("share:u2"), None);
        assert!((link.share_gain("u2") - 1.0).abs() < 1e-6, "shutdown 清空共享增益");
        assert!((link.member_gain("u1") - 1.0).abs() < 1e-6);
        assert!(!link.stop_share("u2"));
    }

    #[tokio::test]
    async fn switching_share_stops_old_and_keeps_new_and_member() {
        let mut link = new_link();
        link.subscribe_reader("TS1", "u1", OneShotSource(Some(vec![4096; 4])));
        link.subscribe_share_reader("u2", OneShotSource(Some(vec![10000; 4])));
        link.subscribe_share_reader("u3", OneShotSource(Some(vec![20000; 4])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        link.set_share_volume("u2", 50);
        link.set_share_volume("u3", 150);
        {
            let mixer = lock_mixer(link.mixer());
            assert_eq!(mixer.source_gain(&"share:u2".to_string()), Some(0.5));
            assert_eq!(mixer.source_gain(&"share:u3".to_string()), Some(1.5));
        }
        assert_eq!(link.source_count(), 3);
        // 切换观看：停止旧共享 u2，u3 与成员语音保留
        assert!(link.stop_share("u2"));
        assert_eq!(link.source_count(), 2);
        assert_eq!(link.buffered("share:u2"), None);
        assert_eq!(link.buffered("share:u3"), Some(4));
        assert_eq!(link.buffered("TS1"), Some(4));
        {
            let mixer = lock_mixer(link.mixer());
            assert_eq!(mixer.source_gain(&"share:u3".to_string()), Some(1.5));
        }
        link.shutdown();
    }

    #[tokio::test]
    async fn share_reader_frames_are_normalized_and_scaled_by_share_gain() {
        let mut link = new_link();
        link.set_share_volume("u2", 50);
        link.subscribe_share_reader("u2", OneShotSource(Some(vec![16384; 4])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let out = mix_n(&mut link, 4);
        for s in &out {
            assert!((*s - 0.25).abs() < 1e-5, "0.5 * 0.5 = 0.25，实际 {s}");
        }
        link.shutdown();
    }

    #[tokio::test]
    async fn p2p_share_frames_mix_with_member_and_survive_stop_share() {
        let mut link = new_link();
        link.subscribe_reader("TS1", "u1", OneShotSource(Some(vec![16384; 8])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        link.set_share_volume("u2", 50);
        // 4 帧 48k 立体声 i16 → 单声道 0.5，共享增益 0.5
        let stereo: Vec<i16> = [16384i16; 8].to_vec();
        link.push_share_frames("u2", &stereo, 2, 48_000);
        let out = mix_n(&mut link, 4);
        for s in &out {
            assert!(
                (*s - 0.75).abs() < 1e-5,
                "成员 0.5 + 共享 0.25 = 0.75，实际 {s}"
            );
        }
        // 停止共享后成员语音剩余缓冲继续正常播放
        assert!(link.stop_share("u2"));
        let out2 = mix_n(&mut link, 4);
        for s in &out2 {
            assert!((*s - 0.5).abs() < 1e-5, "成员语音保留：{s}");
        }
        link.shutdown();
    }

    #[tokio::test]
    async fn write_share_pcm_44k_stereo_mixes_with_member_voice() {
        use crate::audio::share_audio::write_share_pcm;
        let mut link = new_link();
        link.subscribe_reader("TS1", "u1", OneShotSource(Some(vec![16384; 200])));
        tokio::time::sleep(Duration::from_millis(30)).await;
        link.set_share_volume("u2", 50);
        // 0.1 秒 44.1k 立体声：4410 帧 = 8820 i16，下混重采样到 48k ≈ 4800 单声道
        let stereo: Vec<i16> = vec![16384i16; 4410 * 2];
        write_share_pcm(&mut link, "u2", &stereo, 2, 44_100);
        let buffered = link.buffered("share:u2").unwrap();
        assert!(
            (buffered as i64 - 4800).abs() <= 16,
            "44.1k→48k 后长度≈4800，实际 {buffered}"
        );
        let out = mix_n(&mut link, 100);
        for s in &out {
            assert!(
                (*s - 0.75).abs() < 1e-3,
                "成员 0.5 + 共享 0.5*0.5，实际 {s}"
            );
        }
        link.shutdown();
    }

    #[test]
    fn share_source_buffer_is_bounded_to_200ms_and_drops_oldest() {
        let mut link = new_link();
        link.set_share_volume("u2", 100);
        let samples: Vec<f32> = (0..MIX_BUFFER_SAMPLES + 100)
            .map(|i| (i as f32 / 10_000.0).fract() - 0.5)
            .collect();
        link.push_share_pcm("u2", &samples);
        assert_eq!(link.buffered("share:u2"), Some(MIX_BUFFER_SAMPLES));
        let out = mix_n(&mut link, 1);
        assert!(
            (out[0] - samples[100]).abs() < 1e-6,
            "共享源超限丢弃最旧 100 个采样"
        );
        link.shutdown();
    }
}
