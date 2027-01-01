//! UI 模块：身份设置页、双栏主页面、设置页与界面接线。

pub mod close_flow;
pub mod flow;
pub mod icons;
pub mod identity;
pub mod main;
pub mod settings;
pub mod state;

use rune::{Cx, El};

use crate::api::{ChannelDetail, DomainDetail, DomainSummary, MemberInfo};
use crate::audio::devices::AudioDevice;
use crate::capture::{ScreenSourceEntry, SourceKind};
use crate::identity_store::StoredIdentity;
use crate::session::screen_share::{
    LocalShareState, ScreenShareSnapshot, ShareInfo, WatchPhase, WatchState,
};
use crate::session::snapshot::ConnectionQuality;
use crate::session::snapshot::ConnectionState;

pub use flow::{end_reason_text, on_close, on_close_request};
pub use state::{
    ConfirmAction, DEFAULT_TOKEN_URL, ModalState, Page, UiState, WARN_DENOISE_UNAVAILABLE,
    WARN_MIC_UNAVAILABLE, WARN_OUTPUT_UNAVAILABLE, WARN_RECONNECTING, domain_avatar_char,
    validate_channel_name, validate_domain_name, validate_nickname,
};

/// 按当前页面渲染身份设置页、主页面或设置页。
pub fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    match s.page {
        Page::IdentitySetup => identity::view(s, cx),
        Page::Main => main::view(s, cx),
        Page::Settings => settings::view(s, cx),
    }
}

// ---------- `--scene` 命名状态 ----------

fn base_state() -> UiState {
    let mut s = UiState::default();
    let identity = StoredIdentity {
        user_id: "u1".into(),
        nickname: "小明".into(),
        token: "scene-token".into(),
    };
    s.user_id = Some(identity.user_id);
    s.nickname = identity.nickname.clone();
    s.token = Some(identity.token);
    s.settings_nickname = rune::TextEdit::new(identity.nickname);
    s.page = Page::Main;
    s
}

fn member_info(user_id: &str, name: &str) -> MemberInfo {
    MemberInfo {
        user_id: user_id.into(),
        name: name.into(),
    }
}

fn channels(with_participants: bool) -> Vec<ChannelDetail> {
    vec![
        ChannelDetail {
            channel_id: "c1".into(),
            name: "大厅".into(),
            position: 0,
            participants: if with_participants {
                vec![member_info("u2", "阿强"), member_info("u3", "小美")]
            } else {
                Vec::new()
            },
        },
        ChannelDetail {
            channel_id: "c2".into(),
            name: "二队".into(),
            position: 1,
            participants: Vec::new(),
        },
    ]
}

fn detail(owner: bool) -> DomainDetail {
    DomainDetail {
        domain_id: "d1".into(),
        name: "开黑基地".into(),
        role: if owner { "owner" } else { "member" }.into(),
        is_owner: owner,
        invite_code: owner.then(|| "INV8K2".to_string()),
        channels: channels(true),
    }
}

fn domain(domain_id: &str, name: &str, owner: bool) -> DomainSummary {
    DomainSummary {
        domain_id: domain_id.into(),
        name: name.into(),
        role: if owner { "owner" } else { "member" }.into(),
        is_owner: owner,
    }
}

fn joined_state(
    connection: ConnectionState,
    quality: ConnectionQuality,
    local_muted: bool,
    speaking_remote: bool,
    level: f32,
) -> UiState {
    let mut s = base_state();
    s.domains = vec![domain("d1", "开黑基地", false), domain("d2", "nbspeak", true)];
    s.selected_domain_id = Some("d1".into());
    s.detail = Some(detail(false));
    let members = vec![
        state::member("u1", "小明", true, local_muted, false),
        state::member("u2", "阿强", false, false, speaking_remote),
        state::member("u3", "小美", false, true, false),
    ];
    let mut snap = state::snapshot_with_quality("c1", connection, quality, members);
    snap.meter_db = state::dbfs_from_level(level);
    s.session = Some(state::fake_session());
    s.apply_snapshot(snap);
    s
}

/// `identity-setup`：首次启动身份设置页。
pub(crate) fn scene_identity_setup(s: &mut UiState) {
    *s = UiState::default();
}

/// `home-empty`：无域空主页。
pub(crate) fn scene_home_empty(s: &mut UiState) {
    *s = base_state();
}

/// `home-channels`：普通成员看到频道与轮询成员。
pub(crate) fn scene_home_channels(s: &mut UiState) {
    let mut s2 = base_state();
    s2.domains = vec![domain("d1", "开黑基地", false), domain("d2", "nbspeak", true)];
    s2.selected_domain_id = Some("d1".into());
    s2.detail = Some(detail(false));
    *s = s2;
}

/// `home-owner`：域主看到邀请码与管理入口。
pub(crate) fn scene_home_owner(s: &mut UiState) {
    let mut s2 = base_state();
    s2.domains = vec![domain("d1", "开黑基地", true)];
    s2.selected_domain_id = Some("d1".into());
    s2.detail = Some(detail(true));
    *s = s2;
}

/// `home-in-voice`：已加入频道，本机+远端成员与底部控制栏。
pub(crate) fn scene_home_in_voice(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
}

/// `home-speaking`：远端成员说话高亮 + 本机电平填充。
pub(crate) fn scene_home_speaking(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Good,
        false,
        true,
        0.72,
    );
}

/// `home-muted`：本机静音。
pub(crate) fn scene_home_muted(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        true,
        false,
        0.0,
    );
}

/// `home-denoise-warn`：降噪不可用警告。
pub(crate) fn scene_home_denoise_warn(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    s.set_warning(WARN_DENOISE_UNAVAILABLE);
}

/// `home-reconnecting`：重连中。
pub(crate) fn scene_home_reconnecting(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Reconnecting,
        ConnectionQuality::Poor,
        false,
        false,
        0.0,
    );
}

fn sample_share(stream_id: &str, publisher_id: &str, name: &str) -> ShareInfo {
    ShareInfo {
        stream_id: stream_id.into(),
        publisher_id: publisher_id.into(),
        publisher_name: name.into(),
        source_title: "屏幕 1".into(),
        has_audio: true,
        started_at_ms: 1,
    }
}

/// `home-shares`：已加入频道且有两名远端成员共享，未观看。
pub(crate) fn scene_home_shares(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    s.screen_share = ScreenShareSnapshot {
        shares: vec![
            sample_share("s1", "u2", "阿强"),
            sample_share("s2", "u3", "小美"),
        ],
        local_share: None,
        watch: None,
    };
}

/// `home-share-connecting`：正在连接观看共享（视频区显示连接中）。
pub(crate) fn scene_home_share_connecting(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    let share = sample_share("s1", "u2", "阿强");
    s.screen_share = ScreenShareSnapshot {
        shares: vec![share.clone()],
        local_share: None,
        watch: Some(WatchState {
            stream_id: share.stream_id.clone(),
            publisher_id: share.publisher_id.clone(),
            publisher_name: share.publisher_name.clone(),
            phase: WatchPhase::Connecting,
            system_audio_available: true,
        }),
    };
    s.share_window_expanded = true;
}

/// `home-watching`：正在观看共享（扩展直播页布局）。
pub(crate) fn scene_home_watching(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    let share = sample_share("s1", "u2", "阿强");
    s.screen_share = ScreenShareSnapshot {
        shares: vec![share.clone()],
        local_share: None,
        watch: Some(WatchState {
            stream_id: share.stream_id.clone(),
            publisher_id: share.publisher_id.clone(),
            publisher_name: share.publisher_name.clone(),
            phase: WatchPhase::Connected,
            system_audio_available: false,
        }),
    };
    s.share_window_expanded = true;
}

/// `home-share-failed`：观看失败恢复默认窗口，共享条目显示失败与重试。
pub(crate) fn scene_home_share_failed(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    s.screen_share = ScreenShareSnapshot {
        shares: vec![sample_share("s1", "u2", "阿强")],
        local_share: None,
        watch: None,
    };
    s.share_failed_stream = Some("s1".into());
    s.share_failed_message = Some("连接失败".into());
}

/// `home-sharing`：本机正在共享屏幕且系统声音不可用。
pub(crate) fn scene_home_sharing(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    s.screen_share = ScreenShareSnapshot {
        shares: vec![],
        local_share: Some(LocalShareState {
            stream_id: "s-local".into(),
            source_title: "显示器 1".into(),
            has_audio: false,
            system_audio_available: false,
            started_at_ms: 1,
        }),
        watch: None,
    };
}

/// `home-share-picker`：已打开共享来源选择器。
pub(crate) fn scene_home_share_picker(s: &mut UiState) {
    *s = joined_state(
        ConnectionState::Connected,
        ConnectionQuality::Excellent,
        false,
        false,
        0.0,
    );
    s.open_share_picker();
    s.apply_share_sources_result(Ok(vec![
        ScreenSourceEntry {
            id: "display:1".into(),
            title: "显示器 1".into(),
            kind: SourceKind::Monitor,
            handle: None,
        },
        ScreenSourceEntry {
            id: "window:42".into(),
            title: "游戏窗口".into(),
            kind: SourceKind::Window,
            handle: Some(42),
        },
    ]));
}

/// `settings-default`：设置页默认状态。
pub(crate) fn scene_settings_default(s: &mut UiState) {
    let mut s2 = base_state();
    s2.page = Page::Settings;
    s2.input_devices = vec![
        AudioDevice {
            id: "Mic (Realtek(R) Audio)".into(),
            name: "麦克风 (Realtek(R) Audio)".into(),
        },
        AudioDevice {
            id: "USB 麦克风".into(),
            name: "USB 麦克风".into(),
        },
    ];
    s2.output_devices = vec![
        AudioDevice {
            id: "Speakers (Realtek(R) Audio)".into(),
            name: "扬声器 (Realtek(R) Audio)".into(),
        },
        AudioDevice {
            id: "Headphones".into(),
            name: "头戴式耳机".into(),
        },
    ];
    s2.input_device = Some("USB 麦克风".into());
    s2.output_device = Some("Headphones".into());
    *s = s2;
}

/// 全部命名场景。
pub static SCENES: &[(&str, fn(&mut UiState))] = &[
    ("identity-setup", scene_identity_setup),
    ("home-empty", scene_home_empty),
    ("home-channels", scene_home_channels),
    ("home-owner", scene_home_owner),
    ("home-in-voice", scene_home_in_voice),
    ("home-speaking", scene_home_speaking),
    ("home-muted", scene_home_muted),
    ("home-denoise-warn", scene_home_denoise_warn),
    ("home-reconnecting", scene_home_reconnecting),
    ("home-shares", scene_home_shares),
    ("home-share-connecting", scene_home_share_connecting),
    ("home-watching", scene_home_watching),
    ("home-share-failed", scene_home_share_failed),
    ("home-sharing", scene_home_sharing),
    ("home-share-picker", scene_home_share_picker),
    ("settings-default", scene_settings_default),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_scenes_are_registered_and_valid() {
        let names: Vec<&str> = SCENES.iter().map(|(n, _)| *n).collect();
        for expected in [
            "identity-setup",
            "home-empty",
            "home-channels",
            "home-owner",
            "home-in-voice",
            "home-speaking",
            "home-muted",
            "home-denoise-warn",
            "home-reconnecting",
            "settings-default",
        ] {
            assert!(names.contains(&expected), "缺少场景 {expected}");
        }
        assert!(!names.iter().any(|n| n.starts_with("join-") || n.starts_with("room-")));
        for (name, f) in SCENES {
            let mut s = UiState::default();
            f(&mut s);
            match *name {
                "identity-setup" => assert_eq!(s.page, Page::IdentitySetup),
                "settings-default" => assert_eq!(s.page, Page::Settings),
                _ => assert_eq!(s.page, Page::Main),
            }
            if *name == "home-in-voice"
                || *name == "home-speaking"
                || *name == "home-muted"
                || *name == "home-denoise-warn"
                || *name == "home-reconnecting"
            {
                assert!(s.snapshot().is_some(), "{name} 必须带房间快照");
                assert!(s.is_joined(), "{name} 应在语音中");
            }
        }
    }
}
