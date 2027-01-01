//! UI 与会话的桥接：会话事件经 `AppHandle::update` 回写 UI，关闭窗口钩子。

use std::sync::mpsc::Receiver;
use std::thread;
use std::time::{Duration, Instant};

use rune::{AppHandle, CloseResponse, Tx};

use crate::session::runner::{EndReason, SessionEvent};
use crate::ui::close_flow::{CLOSE_TIMEOUT, CloseDecision};
use crate::ui::state::UiState;

/// 把 Ended 原因转为简短提示文本。
pub fn end_reason_text(reason: &EndReason) -> String {
    match reason {
        EndReason::Left => "已离开频道".to_string(),
        EndReason::Unauthorized => "本机身份已失效".to_string(),
        EndReason::TokenFailed(message)
        | EndReason::ConnectFailed(message)
        | EndReason::Disconnected(message) => message.clone(),
    }
}

/// 会话桥接线程：事件到达后通过 `AppHandle::update` 在 UI 线程更新状态。
pub(crate) fn spawn_session_bridge(events: Receiver<SessionEvent>, app: AppHandle<UiState>) {
    let _ = thread::Builder::new()
        .name("nbspeak session bridge".to_string())
        .spawn(move || loop {
            match events.recv() {
                Ok(event) => {
                    app.update(move |s, tx| {
                        let ended = s.apply_session_event(event);
                        s.sync_share_window(tx);
                        if ended && s.close_flow.on_session_ended() {
                            tx.close_window();
                        }
                        tx.instant();
                    });
                }
                Err(_) => {
                    app.update(|s, tx| {
                        if s.session.is_some() {
                            let ended = s.apply_session_event(SessionEvent::Ended(
                                EndReason::Disconnected("会话已结束".to_string()),
                            ));
                            s.sync_share_window(tx);
                            if ended && s.close_flow.on_session_ended() {
                                tx.close_window();
                            }
                            tx.instant();
                        }
                    });
                    break;
                }
            }
        });
}

/// `on_close_request`：存在活动会话时延迟关闭（发离开信号并等待 Ended，最多 2 秒）。
pub fn on_close_request(s: &mut UiState, _tx: &mut Tx) -> CloseResponse {
    let has_session = s.session.is_some();
    let first = !s.close_flow.is_closing();
    match s.close_flow.on_close_requested(Instant::now(), has_session) {
        CloseDecision::CloseNow => CloseResponse::Close,
        CloseDecision::Defer => {
            if first {
                if let Some(session) = &s.session {
                    let _ = session.leave();
                }
                if let Some(app) = s.app_handle.clone() {
                    thread::spawn(move || {
                        thread::sleep(CLOSE_TIMEOUT);
                        app.update(|s, tx| {
                            if s.close_flow.on_timeout(Instant::now()) {
                                tx.close_window();
                            }
                        });
                    });
                }
            }
            CloseResponse::Defer
        }
    }
}

/// `on_close`：窗口真正关闭时回收会话线程（若仍在）。
pub fn on_close(s: &mut UiState, _tx: &mut Tx) {
    s.stop_mic_test();
    if let Some(mut session) = s.session.take() {
        let _ = session.leave();
        let _ = session.wait_joined(Duration::from_millis(500));
        let _ = session.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::runner::{SessionEvent, SessionHandle, SessionOptions};
    use crate::session::snapshot::{
        ConnectionState, RoomEvent, RoomSnapshot, apply_event, empty_state,
        snapshot as build_snapshot,
    };
    use crate::ui::state::{Page, member, snapshot as state_snapshot};

    fn snapshot_with(channel: &str, local: &str, remote: &[(&str, &str)]) -> RoomSnapshot {
        let mut state = empty_state(channel);
        state = apply_event(
            &state,
            &RoomEvent::LocalEntered {
                identity: "u1".into(),
                name: local.into(),
            },
        );
        for (identity, name) in remote {
            state = apply_event(
                &state,
                &RoomEvent::ParticipantConnected {
                    identity: identity.to_string(),
                    name: name.to_string(),
                },
            );
        }
        build_snapshot(&state)
    }

    fn main_state() -> UiState {
        let mut s = UiState::default();
        s.page = Page::Main;
        s.user_id = Some("u1".into());
        s.token = Some("tok".into());
        s.nickname = "小明".into();
        s.session_channel_id = Some("c1".into());
        s
    }

    fn fake_session() -> SessionHandle {
        SessionHandle::try_spawn(SessionOptions::new(
            "http://127.0.0.1:1",
            "c1",
            "tok",
        ))
        .expect("启动会话线程")
    }

    #[test]
    fn entered_and_snapshot_stay_on_main_page() {
        let mut s = main_state();
        s.session = Some(fake_session());
        assert!(!s.apply_session_event(SessionEvent::Entered(snapshot_with(
            "c1",
            "小明",
            &[],
        ))));
        assert_eq!(s.page, Page::Main);
        assert!(s.is_joined());
        assert_eq!(s.joined_channel_id.as_deref(), Some("c1"));
        s.apply_session_event(SessionEvent::Snapshot(snapshot_with(
            "c1",
            "小明",
            &[("u2", "阿强")],
        )));
        assert_eq!(s.members().len(), 2);
        assert_eq!(s.page, Page::Main);
    }

    #[test]
    fn token_failure_stays_on_main_and_shows_reason() {
        let mut s = main_state();
        s.session = Some(fake_session());
        s.joining_channel_id = Some("c1".into());
        let ended = s.apply_session_event(SessionEvent::Ended(EndReason::TokenFailed(
            "无法连接 token 服务".into(),
        )));
        assert!(ended);
        assert_eq!(s.page, Page::Main);
        assert!(!s.is_joining());
        assert!(s.snapshot().is_none());
        assert_eq!(s.ended_reason.as_deref(), Some("无法连接 token 服务"));
        assert!(s.session.is_none());
    }

    #[test]
    fn connect_failure_and_disconnect_stay_on_main_with_reason() {
        let mut s = main_state();
        s.session = Some(fake_session());
        s.joining_channel_id = Some("c1".into());
        s.apply_session_event(SessionEvent::Ended(EndReason::ConnectFailed(
            "连接房间失败：超时".into(),
        )));
        assert_eq!(s.page, Page::Main);
        assert!(s.ended_reason.as_deref().unwrap().contains("连接房间失败"));

        let mut s = main_state();
        s.apply_snapshot(state_snapshot(
            "c1",
            ConnectionState::Connected,
            vec![member("u1", "小明", true, false, false)],
        ));
        s.session = Some(fake_session());
        s.apply_session_event(SessionEvent::Ended(EndReason::Disconnected(
            "连接已断开：信令连接意外关闭".into(),
        )));
        assert_eq!(s.page, Page::Main);
        assert!(s.snapshot().is_none());
        assert!(s.ended_reason.as_deref().unwrap().contains("连接已断开"));
    }

    #[test]
    fn leave_clears_voice_and_keeps_main_page() {
        let mut s = main_state();
        s.session = Some(fake_session());
        s.apply_session_event(SessionEvent::Entered(snapshot_with(
            "c1",
            "小明",
            &[("u2", "阿强")],
        )));
        assert!(s.is_joined());
        s.leave_voice();
        s.apply_session_event(SessionEvent::Ended(EndReason::Left));
        assert_eq!(s.page, Page::Main);
        assert!(!s.is_joined());
        assert!(s.snapshot().is_none());
        assert_eq!(s.master_volume, 100);
    }

    #[test]
    fn warnings_persist_across_snapshots() {
        let mut s = main_state();
        s.session = Some(fake_session());
        s.apply_session_event(SessionEvent::Entered(snapshot_with("c1", "小明", &[])));
        s.apply_session_event(SessionEvent::Warning("麦克风不可用：无法采集".into()));
        s.apply_session_event(SessionEvent::Snapshot(snapshot_with(
            "c1",
            "小明",
            &[("u2", "阿强")],
        )));
        assert!(s.warnings.iter().any(|w| w.contains("麦克风不可用")));
    }

    #[test]
    fn threshold_and_mute_write_session_atoms_immediately() {
        let mut s = main_state();
        s.session = Some(fake_session());
        s.apply_snapshot(state_snapshot(
            "c1",
            ConnectionState::Connected,
            vec![member("u1", "小明", true, false, false)],
        ));
        s.apply_threshold(-30);
        assert_eq!(s.threshold, -30);
        assert_eq!(s.session.as_ref().unwrap().threshold_db(), -30);
        s.apply_threshold(-999);
        assert_eq!(s.threshold, -60);
        assert_eq!(s.session.as_ref().unwrap().threshold_db(), -60);
        assert!(s.toggle_muted_with_session());
        assert!(s.local_muted);
        assert!(s.session.as_ref().unwrap().is_muted());
        assert!(!s.toggle_muted_with_session());
        assert!(!s.local_muted);
    }

    #[test]
    fn closing_blocks_join_and_leave() {
        let mut s = main_state();
        s.close_flow.on_close_requested(Instant::now(), true);
        assert!(s.is_closing());
        s.join_channel("c1");
        assert!(!s.is_joining());
        assert!(s.session.is_none());
        let before = s.page;
        s.leave_voice();
        assert_eq!(s.page, before);
    }

    #[test]
    fn real_session_token_failure_ends_cleanly() {
        let handle = SessionHandle::spawn(SessionOptions::new(
            "http://127.0.0.1:1",
            "c1",
            "tok",
        ));
        let reason = loop {
            match handle.recv_event_timeout(Duration::from_secs(15)) {
                Ok(SessionEvent::Ended(reason)) => break reason,
                Ok(_) => {}
                Err(err) => panic!("等待 Ended 失败：{err:?}"),
            }
        };
        let mut s = main_state();
        s.session = Some(fake_session());
        s.joining_channel_id = Some("c1".into());
        s.apply_session_event(SessionEvent::Ended(reason));
        assert_eq!(s.page, Page::Main);
        assert!(!s.is_joining());
        assert!(s.ended_reason.is_some());
    }
}
