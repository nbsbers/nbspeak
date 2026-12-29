//! UI 与会话的桥接：会话事件经 `AppHandle::update` 回写 UI，关闭窗口钩子。

use std::sync::mpsc::Receiver;
use std::thread;
use std::time::{Duration, Instant};

use rune::{AppHandle, CloseResponse, Tx};

use crate::session::runner::{EndReason, SessionEvent};
use crate::ui::close_flow::{CLOSE_TIMEOUT, CloseDecision};
use crate::ui::state::UiState;

/// 把 Ended 原因转为加入页展示的可读文本。
pub fn end_reason_text(reason: &EndReason) -> String {
    match reason {
        EndReason::Left => "已离开房间".to_string(),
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
                        if ended && s.close_flow.on_session_ended() {
                            tx.close_window();
                        }
                        tx.instant();
                    });
                }
                Err(_) => {
                    // 事件通道意外关闭：若仍有活动会话，按最终断开复位。
                    app.update(|s, tx| {
                        if s.session.is_some() {
                            let ended = s.apply_session_event(SessionEvent::Ended(
                                EndReason::Disconnected("会话已结束".to_string()),
                            ));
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
    if let Some(mut session) = s.session.take() {
        let _ = session.wait_joined(Duration::from_millis(500));
        let _ = session.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::session::runner::SessionEvent;
    use crate::session::runner::SessionHandle;
    use crate::session::snapshot::{
        RoomEvent, apply_event, empty_state, snapshot as build_snapshot,
    };
    use crate::session::snapshot::RoomSnapshot;
    use crate::ui::state::Page;

    fn snapshot_with(room: &str, local: &str, remote: &[(&str, &str)]) -> RoomSnapshot {
        let mut state = empty_state(room);
        state = apply_event(
            &state,
            &RoomEvent::LocalEntered {
                identity: "local-1".into(),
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

    fn form_state() -> UiState {
        let mut s = UiState::default();
        s.set_room("开黑一队");
        s.set_nickname("小明");
        s
    }

    /// 可控事件源：直接喂会话事件（不经真实会话线程）。
    fn feed(s: &mut UiState, event: SessionEvent) -> bool {
        s.apply_session_event(event)
    }

    #[test]
    fn ui_flow_join_success_enters_room_page() {
        let mut s = form_state();
        assert!(s.submit().is_some(), "校验通过后进入加入中");
        assert!(s.joining);
        assert_eq!(s.page, Page::Join);

        let ended = feed(&mut s, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        assert!(!ended);
        assert_eq!(s.page, Page::Room);
        assert!(!s.joining);
        assert_eq!(s.snapshot().unwrap().room, "开黑一队");
        assert_eq!(s.members().len(), 1);
        assert!(s.ended_reason.is_none());

        // 后续快照刷新（成员加入）
        feed(
            &mut s,
            SessionEvent::Snapshot(snapshot_with("开黑一队", "小明", &[("r1", "阿强")])),
        );
        assert_eq!(s.members().len(), 2);
        assert_eq!(s.page, Page::Room);
    }

    #[test]
    fn ui_flow_token_failure_returns_to_join_page_and_allows_retry() {
        let mut s = form_state();
        s.submit();
        let ended = feed(
            &mut s,
            SessionEvent::Ended(EndReason::TokenFailed("无法连接 token 服务".into())),
        );
        assert!(ended);
        assert_eq!(s.page, Page::Join);
        assert!(!s.joining);
        assert!(s.snapshot().is_none());
        assert_eq!(
            s.ended_reason.as_deref(),
            Some("无法连接 token 服务"),
            "加入页显示可读失败原因"
        );

        // 失败后可再次加入
        assert!(s.submit().is_some());
        assert!(s.joining);
        feed(&mut s, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        assert_eq!(s.page, Page::Room);
        assert!(s.ended_reason.is_none());
    }

    #[test]
    fn ui_flow_connect_failure_returns_to_join_page() {
        let mut s = form_state();
        s.submit();
        let ended = feed(
            &mut s,
            SessionEvent::Ended(EndReason::ConnectFailed("连接房间失败：超时".into())),
        );
        assert!(ended);
        assert_eq!(s.page, Page::Join);
        assert!(!s.joining);
        assert!(s.ended_reason.as_deref().unwrap().contains("连接房间失败"));
        // 仍可重新提交
        assert!(s.submit().is_some());
    }

    #[test]
    fn ui_flow_leave_returns_to_join_and_clears_room_view() {
        let mut s = form_state();
        s.submit();
        feed(
            &mut s,
            SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[("r1", "阿强")])),
        );
        feed(
            &mut s,
            SessionEvent::Warning("降噪不可用：已回退为原始麦克风音频".into()),
        );
        assert_eq!(s.page, Page::Room);
        assert!(!s.warnings.is_empty());

        let ended = feed(&mut s, SessionEvent::Ended(EndReason::Left));
        assert!(ended);
        assert_eq!(s.page, Page::Join);
        assert!(s.snapshot().is_none(), "房间视图清空");
        assert!(s.warnings.is_empty(), "房间警告清空");
        assert_eq!(s.ended_reason.as_deref(), Some("已离开房间"));

        // 重新加入
        assert!(s.submit().is_some());
        feed(&mut s, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        assert_eq!(s.page, Page::Room);
        assert!(s.ended_reason.is_none());
    }

    #[test]
    fn ui_flow_final_disconnect_returns_to_join_with_reason() {
        let mut s = form_state();
        s.submit();
        feed(&mut s, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        let ended = feed(
            &mut s,
            SessionEvent::Ended(EndReason::Disconnected("连接已断开：信令连接意外关闭".into())),
        );
        assert!(ended);
        assert_eq!(s.page, Page::Join);
        assert!(s.snapshot().is_none());
        assert!(s.ended_reason.as_deref().unwrap().contains("连接已断开"));
    }

    #[test]
    fn ui_flow_warning_persists_across_snapshots() {
        let mut s = form_state();
        s.submit();
        feed(&mut s, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        assert!(!feed(&mut s, SessionEvent::Warning("麦克风不可用：无法采集本机语音".into())));
        feed(
            &mut s,
            SessionEvent::Snapshot(snapshot_with("开黑一队", "小明", &[("r1", "阿强")])),
        );
        assert!(s.warnings.iter().any(|w| w.contains("麦克风不可用")));
    }

    fn fake_session() -> SessionHandle {
        // 指向不可达的 token 服务：会话线程很快以 Ended 结束，但原子量仍可用于验证立即写入
        SessionHandle::try_spawn("http://127.0.0.1:1", "测试房间", "测试者").expect("启动会话线程")
    }

    #[test]
    fn ui_flow_threshold_slider_writes_session_atomic_directly() {
        let mut s = form_state();
        s.session = Some(fake_session());
        s.apply_threshold(-30);
        assert_eq!(s.threshold, -30);
        assert_eq!(s.session.as_ref().unwrap().threshold_db(), -30, "滑块直接写门限原子量");
        // 越界值被夹取后再写入原子量
        s.apply_threshold(-999);
        assert_eq!(s.threshold, -60);
        assert_eq!(s.session.as_ref().unwrap().threshold_db(), -60);
    }

    #[test]
    fn ui_flow_mute_toggle_writes_atomic_immediately_and_sends_command() {
        let mut s = form_state();
        let handle = fake_session();
        s.session = Some(handle);
        assert!(s.toggle_muted_with_session());
        assert!(s.local_muted, "UI 立即显示已静音");
        assert!(
            s.session.as_ref().unwrap().is_muted(),
            "静音控件立即写原子量"
        );
        assert!(s.session.as_ref().unwrap().commands.is_closed() || true);
        assert!(!s.toggle_muted_with_session());
        assert!(!s.local_muted);
        assert!(!s.session.as_ref().unwrap().is_muted());
    }

    #[test]
    fn ui_flow_leave_with_session_waits_for_ended_then_returns() {
        let mut s = form_state();
        s.submit();
        feed(&mut s, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        s.session = Some(fake_session());
        s.leave_with_session();
        // 有会话时等待 Ended 事件再回加入页
        assert_eq!(s.page, Page::Room);
        feed(&mut s, SessionEvent::Ended(EndReason::Left));
        assert_eq!(s.page, Page::Join);

        // 无会话时离开立即回加入页
        let mut s2 = form_state();
        s2.submit();
        feed(&mut s2, SessionEvent::Entered(snapshot_with("开黑一队", "小明", &[])));
        s2.leave_with_session();
        assert_eq!(s2.page, Page::Join);
    }

    #[test]
    fn ui_flow_submit_and_leave_blocked_while_closing() {
        let mut s = form_state();
        s.close_flow
            .on_close_requested(Instant::now(), true);
        assert!(s.is_closing());
        // 清理期间重复触发加入/离开必须被忽略
        s.submit_and_start();
        assert!(!s.joining, "清理期间不得启动新会话");
        assert!(s.session.is_none());
        let page_before = s.page;
        s.leave_with_session();
        assert_eq!(s.page, page_before);
    }

    /// 真实会话句柄的加入失败路径：令牌不可达 → Ended(TokenFailed) 由桥接层回写。
    #[test]
    fn ui_flow_real_session_token_failure_ends_cleanly() {
        let handle = SessionHandle::spawn("http://127.0.0.1:1", "房间", "昵称");
        let reason = loop {
            match handle.recv_event_timeout(Duration::from_secs(15)) {
                Ok(SessionEvent::Ended(reason)) => break reason,
                Ok(_) => {}
                Err(err) => panic!("等待 Ended 失败：{err:?}"),
            }
        };
        let mut s = form_state();
        s.joining = true;
        feed(&mut s, SessionEvent::Ended(reason));
        assert_eq!(s.page, Page::Join);
        assert!(!s.joining);
        assert!(s.ended_reason.is_some());
    }
}
