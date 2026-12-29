//! UI 模块：加入页、房间页与界面接线。
//!
//! - [`state`]：不依赖 Rune 运行时的 UI 状态与纯更新逻辑；
//! - [`join`]：加入页视图（token 服务地址 / 房间名 / 昵称 / 加入按钮 / 字段错误）；
//! - [`room`]：房间页视图（房间名 / 连接状态 / 警告区 / 成员列表 / 电平表 / 门限滑块 /
//!   静音控件 / 离开按钮）；
//! - [`SCENES`]：`--scene <name>` 使用的命名状态（加入页 3 个 + 房间页 5 个）。
//!
//! 无头验证示例：
//! ```text
//! cargo run -p nbspeak-client -- --snap target/join-default.png
//! cargo run -p nbspeak-client -- --tree target/join-default.json
//! cargo run -p nbspeak-client -- --snap target/room-initial.png --scene room-initial
//! cargo run -p nbspeak-client -- --tree target/room-initial.json --scene room-initial
//! ```

pub mod close_flow;
pub mod flow;
pub mod join;
pub mod room;
pub mod state;

use rune::{Cx, El};

use crate::session::snapshot::{ConnectionState, Member};

pub use flow::{end_reason_text, on_close, on_close_request};
pub use state::{
    DEFAULT_TOKEN_URL, Field, FieldErrors, JoinRequest, Page, UiState, WARN_DENOISE_UNAVAILABLE,
    WARN_MIC_UNAVAILABLE, WARN_OUTPUT_UNAVAILABLE, WARN_RECONNECTING,
};

/// 按当前页面渲染加入页或房间页。
pub fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    match s.page {
        Page::Join => join::view(s, cx),
        Page::Room => room::view(s, cx),
    }
}

// ---------- `--scene` 命名状态 ----------

/// `join-default`：加入页默认状态（默认地址已填、其余为空、未加入中）。
pub(crate) fn scene_join_default(s: &mut UiState) {
    *s = UiState::default();
}

/// `join-errors`：加入页字段错误态（非法 URL、空白房间名、超长昵称）。
pub(crate) fn scene_join_errors(s: &mut UiState) {
    *s = UiState::default();
    s.set_token_url("not-a-url");
    s.set_room("   ");
    s.set_nickname("这是一个超过二十四个字符的昵称用来展示昵称过长错误提示");
    let _ = s.submit();
}

/// `join-submitting`：加入页加入中状态（合法输入、按钮禁用并显示“加入中…”）。
pub(crate) fn scene_join_submitting(s: &mut UiState) {
    *s = UiState::default();
    s.set_room("开黑一队");
    s.set_nickname("小明");
    let _ = s.submit();
}

fn room_members(local_muted: bool, speaking_remote: bool) -> Vec<Member> {
    vec![
        state::member("local-1", "小明", true, local_muted, false),
        state::member("remote-1", "阿强", false, false, speaking_remote),
        state::member("remote-2", "小美", false, false, false),
    ]
}

fn room_state(
    local_muted: bool,
    speaking_remote: bool,
    connection: ConnectionState,
    level: f32,
) -> UiState {
    let mut s = UiState::default();
    s.set_room("开黑一队");
    s.set_nickname("小明");
    let mut snap = state::snapshot("开黑一队", connection, room_members(local_muted, speaking_remote));
    // 电平以 dBFS 记在快照里，apply_snapshot 负责换算回 0..=1 的 level。
    snap.meter_db = state::dbfs_from_level(level);
    s.apply_snapshot(snap);
    s
}

/// `room-initial`：初始房间（正常连接，本机 + 2 名远端成员，无警告，电平 0）。
pub(crate) fn scene_room_initial(s: &mut UiState) {
    *s = room_state(false, false, ConnectionState::Connected, 0.0);
}

/// `room-speaking`：有人说话（远端“阿强”说话高亮，本机电平 72%）。
pub(crate) fn scene_room_speaking(s: &mut UiState) {
    *s = room_state(false, true, ConnectionState::Connected, 0.72);
}

/// `room-muted`：本机静音（静音控件显示“已静音”，本机成员带静音标记，电平归零）。
pub(crate) fn scene_room_muted(s: &mut UiState) {
    *s = room_state(true, false, ConnectionState::Connected, 0.0);
}

/// `room-denoise-warn`：降噪不可用警告。
pub(crate) fn scene_room_denoise_warn(s: &mut UiState) {
    *s = room_state(false, false, ConnectionState::Connected, 0.0);
    s.set_warning(WARN_DENOISE_UNAVAILABLE);
}

/// `room-reconnecting`：重连中（状态显示“重连中”，警告区出现重连警告，成员保留）。
pub(crate) fn scene_room_reconnecting(s: &mut UiState) {
    *s = room_state(false, false, ConnectionState::Reconnecting, 0.0);
}

/// 全部命名场景（加入页 3 个 + 房间页 5 个）。
pub static SCENES: &[(&str, fn(&mut UiState))] = &[
    ("join-default", scene_join_default),
    ("join-errors", scene_join_errors),
    ("join-submitting", scene_join_submitting),
    ("room-initial", scene_room_initial),
    ("room-speaking", scene_room_speaking),
    ("room-muted", scene_room_muted),
    ("room-denoise-warn", scene_room_denoise_warn),
    ("room-reconnecting", scene_room_reconnecting),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// 场景清单与任务约定一致，且每个场景都能运行。
    #[test]
    fn ui_scenes_are_registered() {
        let names: Vec<&str> = SCENES.iter().map(|(n, _)| *n).collect();
        for expected in [
            "join-default",
            "join-errors",
            "join-submitting",
            "room-initial",
            "room-speaking",
            "room-muted",
            "room-denoise-warn",
            "room-reconnecting",
        ] {
            assert!(names.contains(&expected), "缺少场景 {expected}");
        }
        for (name, f) in SCENES {
            let mut s = UiState::default();
            f(&mut s);
            if name.starts_with("join-") {
                assert_eq!(s.page, Page::Join, "{name} 应停留在加入页");
            } else {
                assert_eq!(s.page, Page::Room, "{name} 应显示房间页");
                assert!(s.snapshot().is_some(), "{name} 必须带房间快照");
            }
        }
    }
}
