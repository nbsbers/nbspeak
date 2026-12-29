//! 房间页。
//!
//! 显示：房间名、连接状态（正常/重连中）、警告区（可同时多条）、成员列表
//! （本机“我”标识、静音标记、说话高亮）、本机实时电平表、噪声门限滑块
//! （-60..-20 dBFS，步长 1，默认 -40）、静音控件（显示“已静音”）、离开按钮。
//!
//! 无头验证（已实际运行）：
//! ```text
//! cargo run -p nbspeak-client -- --snap target/room-initial.png --scene room-initial
//! cargo run -p nbspeak-client -- --snap target/room-speaking.png --scene room-speaking
//! cargo run -p nbspeak-client -- --snap target/room-muted.png --scene room-muted
//! cargo run -p nbspeak-client -- --snap target/room-denoise-warn.png --scene room-denoise-warn
//! cargo run -p nbspeak-client -- --snap target/room-reconnecting.png --scene room-reconnecting
//! cargo run -p nbspeak-client -- --tree target/room-initial.json --scene room-initial
//! cargo run -p nbspeak-client -- --tree target/room-speaking.json --scene room-speaking
//! cargo run -p nbspeak-client -- --tree target/room-muted.json --scene room-muted
//! cargo run -p nbspeak-client -- --tree target/room-denoise-warn.json --scene room-denoise-warn
//! cargo run -p nbspeak-client -- --tree target/room-reconnecting.json --scene room-reconnecting
//! ```

use rune::{Cx, El, ScrollSpec, TextStyle, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, KitCx, Palette, Slider};

use super::state::{THRESHOLD_MAX, THRESHOLD_MIN, THRESHOLD_STEP, UiState};
use crate::session::snapshot::Member;

/// 电平表轨道可用宽度（420 窗口宽 - 左右各 20 内边距）。
pub const LEVEL_METER_WIDTH: f32 = 380.0;

/// 把 0..=1 的电平换算为电平条填充宽度（点）。
pub fn level_bar_width(level: f32) -> f32 {
    let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    level * LEVEL_METER_WIDTH
}

fn badge(label: &str, key: String, k: &Kit, c: &Palette) -> El {
    row()
        .key(key)
        .px(6.0)
        .py(2.0)
        .radius(k.radius.sm)
        .fill(c.bg_accent)
        .child(text(label).font(k.ty.small_medium).color(c.text_contrast))
}

fn member_row(m: &Member, k: &Kit, c: &Palette) -> El {
    let highlight = m.speaking;
    let mut row_el = row()
        .key(format!("member-{}", m.identity))
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .radius(k.radius.md)
        .center_y()
        .border(1.0, if highlight { c.success.fg } else { c.border_base })
        .fill(if highlight { c.success.bg } else { c.layer_02 })
        .child(
            text(m.name.clone())
                .key(format!("member-name-{}", m.identity))
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0),
        );

    if m.is_local {
        row_el = row_el.child(badge("我", format!("member-me-{}", m.identity), k, c));
    }
    if m.speaking {
        row_el = row_el.child(
            text("说话中")
                .key(format!("member-speaking-{}", m.identity))
                .font(k.ty.small_medium)
                .color(c.success.fg),
        );
    }
    if m.muted {
        row_el = row_el.child(
            text("静音")
                .key(format!("member-muted-{}", m.identity))
                .font(k.ty.small_medium)
                .color(c.text_muted),
        );
    }
    row_el
}

pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    let k = cx.kit();
    let c = &k.c;

    let room_name = s.snapshot().map(|x| x.room.clone()).unwrap_or_default();
    let reconnecting = s.is_reconnecting();
    let status_text = if reconnecting { "重连中" } else { "正常" };
    let status_color = if reconnecting { c.warning.fg } else { c.success.fg };
    let members = s.members();

    let title_style = TextStyle::new(20.0, 640.0).lh(26.0);

    // 顶部：房间名 + 连接状态
    let header = row()
        .key("room-header")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            col()
                .key("room-title-block")
                .gap(2.0)
                .grow(1.0)
                .child(text("房间").key("room-title-label").font(k.ty.small).color(c.text_muted))
                .child(
                    text(room_name)
                        .key("room-name")
                        .font(title_style)
                        .color(c.text_base)
                        .truncate(),
                ),
        )
        .child(
            row()
                .key("room-status-badge")
                .px(10.0)
                .py(4.0)
                .radius(k.radius.lg)
                .center_y()
                .fill(c.layer_03)
                .border(1.0, status_color)
                .child(
                    text(format!("连接状态：{status_text}"))
                        .key("room-status")
                        .font(k.ty.small_medium)
                        .color(status_color),
                ),
        );

    // 警告区：显式警告（降噪/麦克风/输出设备不可用）+ 重连中派生警告，可同时多条
    let warnings = s.active_warnings();
    let mut body = col().key("room-body").w_full().gap(10.0);

    if !warnings.is_empty() {
        let mut zone = col().key("room-warnings").w_full().gap(6.0);
        for (i, warning) in warnings.iter().enumerate() {
            zone = zone.child(
                row()
                    .key(format!("room-warning-{i}"))
                    .w_full()
                    .px(10.0)
                    .py(6.0)
                    .gap(8.0)
                    .radius(k.radius.md)
                    .center_y()
                    .fill(c.warning.bg)
                    .border(1.0, c.warning.border)
                    .child(
                        text("!")
                            .key(format!("room-warning-mark-{i}"))
                            .font(k.ty.small_medium)
                            .color(c.warning.fg),
                    )
                    .child(
                        text(warning.clone())
                            .key(format!("room-warning-text-{i}"))
                            .font(k.ty.small_medium)
                            .color(c.warning.fg)
                            .wrap()
                            .grow(1.0),
                    ),
            );
        }
        body = body.child(zone);
    }

    // 成员列表
    let mut members_col = col().key("room-members").w_full().gap(6.0).child(
        row()
            .key("room-members-header")
            .w_full()
            .center_y()
            .child(
                text("成员")
                    .key("room-members-title")
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .grow(1.0),
            )
            .child(
                text(format!("{} 人", members.len()))
                    .key("room-members-count")
                    .font(k.ty.small)
                    .color(c.text_muted),
            ),
    );
    if members.is_empty() {
        members_col = members_col.child(
            text("等待成员加入…")
                .key("room-members-empty")
                .font(k.ty.small)
                .color(c.text_muted),
        );
    } else {
        for m in members {
            members_col = members_col.child(member_row(m, &k, c));
        }
    }
    body = body.child(members_col);

    // 本机实时电平表
    let filled = level_bar_width(s.level);
    let meter = col()
        .key("room-level")
        .w_full()
        .gap(4.0)
        .child(
            row()
                .key("room-level-header")
                .w_full()
                .center_y()
                .child(
                    text("本机电平")
                        .key("room-level-title")
                        .font(k.ty.small_medium)
                        .color(c.text_muted)
                        .grow(1.0),
                )
                .child(
                    text(format!("{:.0}%", s.level * 100.0))
                        .key("room-level-value")
                        .font(k.ty.small)
                        .color(c.text_muted),
                ),
        )
        .child(
            row()
                .key("room-level-track")
                .w_full()
                .h(8.0)
                .radius(4.0)
                .fill(c.layer_03)
                .child(
                    el()
                        .key("room-level-fill")
                        .w(filled)
                        .h(8.0)
                        .radius(4.0)
                        .fill(c.bg_accent),
                ),
        );
    body = body.child(meter);

    // 噪声门限滑块：-60..-20 dBFS，步长 1，默认 -40
    let threshold_slider = Slider::new("room-threshold-slider", s.threshold as f32)
        .range(THRESHOLD_MIN as f32..=THRESHOLD_MAX as f32)
        .step(THRESHOLD_STEP as f32)
        .label("噪声门限")
        .hide_label()
        .fill()
        .value_text(format!("{} dBFS", s.threshold))
        .on_change(|s: &mut UiState, v, _| {
            s.apply_threshold(v.round() as i32);
        })
        .build(&k);
    let threshold = col()
        .key("room-threshold")
        .w_full()
        .gap(2.0)
        .child(
            row()
                .key("room-threshold-header")
                .w_full()
                .center_y()
                .child(
                    text("噪声门限")
                        .key("room-threshold-title")
                        .font(k.ty.small_medium)
                        .color(c.text_muted)
                        .grow(1.0),
                )
                .child(
                    text(format!("{} dBFS", s.threshold))
                        .key("room-threshold-value")
                        .font(k.ty.small_medium)
                        .color(c.text_base),
                ),
        )
        .child(threshold_slider)
        .child(
            row()
                .key("room-threshold-bounds")
                .w_full()
                .child(
                    text(format!("{THRESHOLD_MIN} dBFS"))
                        .key("room-threshold-min")
                        .font(k.ty.small)
                        .color(c.text_faint)
                        .grow(1.0),
                )
                .child(
                    text(format!("{THRESHOLD_MAX} dBFS"))
                        .key("room-threshold-max")
                        .font(k.ty.small)
                        .color(c.text_faint),
                ),
        );
    body = body.child(threshold);

    // 静音控件（显示“已静音”）与离开按钮
    let mute_label = if s.local_muted { "已静音" } else { "静音" };
    let mute_variant = if s.local_muted { ButtonVariant::Warning } else { ButtonVariant::Neutral };
    let mute_button = Button::new(mute_label)
        .variant(mute_variant)
        .on_press(|s: &mut UiState| {
            let _ = s.toggle_muted_with_session();
        })
        .build(&k)
        .key("room-mute");
    let leave_button = Button::new("离开")
        .variant(ButtonVariant::Danger)
        .on_press(|s: &mut UiState| {
            s.leave_with_session();
        })
        .build(&k)
        .key("room-leave");
    let controls = row()
        .key("room-controls")
        .w_full()
        .gap(10.0)
        .child(mute_button)
        .child(leave_button);
    body = body.child(controls);

    col()
        .key("room-page")
        .w_full()
        .h_full()
        .fill(c.bg_base)
        .child(
            col()
                .key("room-scroll")
                .w_full()
                .h_full()
                .grow(1.0)
                .padding(20.0)
                .gap(12.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(header)
                .child(body),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::snapshot::ConnectionState;
    use crate::ui::SCENES;
    use crate::ui::state::{
        WARN_DENOISE_UNAVAILABLE, WARN_MIC_UNAVAILABLE, WARN_OUTPUT_UNAVAILABLE,
        WARN_RECONNECTING, member, snapshot,
    };
    use rune::a11y::{Action, ActionData};
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    const SIZE: (f32, f32) = (420.0, 640.0);

    /// 用给定状态渲染（走 `ui::view` 页面调度，测试用）。
    fn runtime(mut state: UiState) -> Runtime<UiState> {
        state.page = crate::ui::Page::Room;
        let mut rt = Runtime::new(state, crate::ui::view, SIZE, Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn runtime_scene(name: &str) -> Runtime<UiState> {
        let mut state = UiState::default();
        let (_, f) = SCENES
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("缺少场景 {name}"));
        f(&mut state);
        let mut rt = Runtime::new(state, crate::ui::view, SIZE, Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    /// 当前在场（非退出动画中）的元素里是否存在 key。
    fn has_key(rt: &Runtime<UiState>, key: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.key.as_deref() == Some(key))
    }

    fn find_el(rt: &Runtime<UiState>, key: &str) -> rune::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("找不到元素 {key}"))
    }

    fn a11y(rt: &Runtime<UiState>) -> rune::rune_json::Value {
        rt.accessibility_json()
    }

    fn a11y_text(rt: &Runtime<UiState>) -> String {
        a11y(rt).to_string()
    }

    fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"]
            .as_array()?
            .iter()
            .find_map(|c| find_a11y(c, key))
    }

    fn click(rt: &mut Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("找不到元素 {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn press_key(rt: &mut Runtime<UiState>, key: Key) {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }

    fn initial_state() -> UiState {
        let mut s = UiState::default();
        crate::ui::scene_room_initial(&mut s);
        s
    }

    fn snapshot_with(s: &UiState, members: Vec<Member>) -> crate::session::snapshot::RoomSnapshot {
        let _ = s;
        snapshot("开黑一队", ConnectionState::Connected, members)
    }

    // ================= 初始房间 =================

    #[test]
    fn ui_room_initial_shows_room_name_status_members_and_controls() {
        let rt = runtime_scene("room-initial");
        for key in [
            "room-page",
            "room-header",
            "room-name",
            "room-status",
            "room-members",
            "member-local-1",
            "member-remote-1",
            "member-remote-2",
            "member-me-local-1",
            "member-name-local-1",
            "room-level",
            "room-level-track",
            "room-level-fill",
            "room-threshold",
            "room-threshold-slider",
            "room-threshold-value",
            "room-mute",
            "room-leave",
        ] {
            assert!(has_key(&rt, key), "初始房间缺少关键元素 {key}");
        }
        let tree = a11y_text(&rt);
        for needle in [
            "开黑一队",
            "连接状态：正常",
            "小明",
            "我",
            "阿强",
            "小美",
            "本机电平",
            "噪声门限",
            "-40 dBFS",
            "静音",
            "离开",
        ] {
            assert!(tree.contains(needle), "初始房间无障碍树缺少 {needle}: {tree}");
        }
        assert!(!has_key(&rt, "room-warnings"), "初始房间没有警告");
        assert_eq!(find_el(&rt, "room-mute").label.as_deref(), Some("静音"));
        assert!(!find_el(&rt, "room-mute").disabled);
        assert!(!find_el(&rt, "room-leave").disabled);
        // 门限滑块无障碍属性：值、范围与步长
        let tree_json = a11y(&rt);
        let node = find_a11y(&tree_json, "room-threshold-slider").expect("门限滑块 a11y 节点");
        assert_eq!(node["role"], "slider");
        assert_eq!(node["name"], "噪声门限");
        assert_eq!(node["value"], "-40 dBFS");
        assert_eq!(
            node["range"],
            rune::rune_json::json!([-40.0, -60.0, -20.0, 1.0]),
            "滑块范围 -60..-20、步长 1"
        );
    }

    // ================= 成员增删 / 静音标记 / 说话高亮 =================

    #[test]
    fn ui_room_members_add_and_remove_update_view() {
        let mut rt = runtime(initial_state());
        assert!(has_key(&rt, "member-remote-1"));
        assert!(!has_key(&rt, "member-remote-3"));

        // 新增远端成员
        let mut members = rt.state.members().to_vec();
        members.push(member("remote-3", "大壮", false, false, false));
        let next = snapshot_with(&rt.state, members);
        rt.state.apply_snapshot(next);
        rt.invalidate();
        rt.frame(0.0);
        assert!(has_key(&rt, "member-remote-3"), "新增成员应出现在列表");
        assert!(a11y_text(&rt).contains("大壮"));

        // 移除远端成员
        let members: Vec<_> = rt
            .state
            .members()
            .iter()
            .filter(|m| m.identity != "remote-1")
            .cloned()
            .collect();
        let next = snapshot_with(&rt.state, members);
        rt.state.apply_snapshot(next);
        rt.invalidate();
        rt.frame(0.0);
        assert!(!has_key(&rt, "member-remote-1"), "离开的成员应从列表移除");
        assert!(!a11y_text(&rt).contains("阿强"));
        assert!(has_key(&rt, "member-remote-2"));
        assert!(has_key(&rt, "member-local-1"), "本机成员保留");
    }

    #[test]
    fn ui_room_speaking_scene_highlights_speaker_and_updates_level_meter() {
        let rt = runtime_scene("room-speaking");
        assert!(has_key(&rt, "member-speaking-remote-1"), "说话成员应有高亮标记");
        assert!(!has_key(&rt, "member-speaking-remote-2"));
        assert!(!has_key(&rt, "member-speaking-local-1"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("说话中"), "说话高亮文案缺失: {tree}");
        // 说话成员行的底色与边框不同于非说话成员
        let speaking = find_el(&rt, "member-remote-1");
        let idle = find_el(&rt, "member-remote-2");
        assert_ne!(speaking.fill, idle.fill, "说话成员应高亮底色");
        // 本机电平表：room-speaking 场景 level = 0.72 → 填充宽度约为 0.72 * 380
        let fill = find_el(&rt, "room-level-fill").rect;
        assert!(
            (fill[2] - 0.72 * LEVEL_METER_WIDTH).abs() < 1.0,
            "电平条宽度应随 level 变化，实际 {}",
            fill[2]
        );
        assert!(tree.contains("72%"), "电平百分比缺失: {tree}");
    }

    #[test]
    fn ui_room_muted_scene_shows_muted_marks_and_button() {
        let rt = runtime_scene("room-muted");
        assert_eq!(
            find_el(&rt, "room-mute").label.as_deref(),
            Some("已静音"),
            "静音控件显示已静音"
        );
        assert!(has_key(&rt, "member-muted-local-1"), "本机成员行带静音标记");
        let tree = a11y_text(&rt);
        assert!(tree.contains("已静音"), "已静音文案缺失: {tree}");
        assert!(tree.contains("静音"), "成员静音标记缺失: {tree}");
        // 非静音成员没有静音标记
        assert!(!has_key(&rt, "member-muted-remote-1"));
        // 电平表在静音场景归零
        assert!(find_el(&rt, "room-level-fill").rect[2] < 0.5);
    }

    #[test]
    fn ui_room_toggle_mute_button_updates_control_and_local_member() {
        let mut rt = runtime(initial_state());
        assert!(!rt.state.local_muted);
        click(&mut rt, "room-mute");
        assert!(rt.state.local_muted, "点击静音控件切换本机静音状态");
        rt.frame(0.0);
        assert_eq!(find_el(&rt, "room-mute").label.as_deref(), Some("已静音"));
        assert!(a11y_text(&rt).contains("已静音"));
        click(&mut rt, "room-mute");
        assert!(!rt.state.local_muted);
        rt.frame(0.0);
        assert_eq!(find_el(&rt, "room-mute").label.as_deref(), Some("静音"));
    }

    // ================= 滑块范围与步长（真实键盘交互） =================

    #[test]
    fn ui_room_threshold_slider_keyboard_steps_by_one_and_clamps() {
        let mut rt = runtime(initial_state());
        assert_eq!(rt.state.threshold, -40);
        rt.update(|_, tx| tx.focus("room-threshold-slider", true));
        rt.frame(0.0);

        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.threshold, -39, "右方向键 +1 dBFS");
        press_key(&mut rt, Key::Left);
        assert_eq!(rt.state.threshold, -40, "左方向键 -1 dBFS");
        press_key(&mut rt, Key::PageUp);
        assert_eq!(rt.state.threshold, -30, "PageUp 走 10 步");
        press_key(&mut rt, Key::End);
        assert_eq!(rt.state.threshold, -20, "End 到达上限 -20");
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.threshold, -20, "上限不可越过");
        press_key(&mut rt, Key::Home);
        assert_eq!(rt.state.threshold, -60, "Home 到达下限 -60");
        press_key(&mut rt, Key::Left);
        assert_eq!(rt.state.threshold, -60, "下限不可越过");

        rt.frame(0.0);
        let tree = a11y_text(&rt);
        assert!(tree.contains("-60 dBFS"), "门限数值显示应更新: {tree}");
        let tree_json = a11y(&rt);
        let node = find_a11y(&tree_json, "room-threshold-slider").expect("滑块 a11y 节点");
        assert_eq!(node["range"], rune::rune_json::json!([-60.0, -60.0, -20.0, 1.0]));
    }

    #[test]
    fn ui_room_threshold_slider_a11y_set_value_snaps_to_step() {
        let mut rt = runtime(initial_state());
        assert!(rt.accessibility_action(
            "room-threshold-slider",
            Action::SetValue,
            Some(ActionData::NumericValue(-32.4)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.threshold, -32, "无障碍设值按步长 1 取整");
        assert!(rt.accessibility_action("room-threshold-slider", Action::Increment, None));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.threshold, -31);
    }

    // ================= 警告显示与重连状态 =================

    #[test]
    fn ui_room_denoise_warning_scene_shows_warning() {
        let rt = runtime_scene("room-denoise-warn");
        assert!(has_key(&rt, "room-warnings"));
        assert!(has_key(&rt, "room-warning-0"));
        let tree = a11y_text(&rt);
        assert!(tree.contains(WARN_DENOISE_UNAVAILABLE), "降噪警告缺失: {tree}");
        assert!(tree.contains("降噪不可用"));
        // 正常连接仍然显示正常
        assert!(tree.contains("连接状态：正常"));
    }

    #[test]
    fn ui_room_multiple_warnings_render_together() {
        let mut s = initial_state();
        s.set_warning(WARN_DENOISE_UNAVAILABLE);
        s.set_warning(WARN_MIC_UNAVAILABLE);
        s.set_warning(WARN_OUTPUT_UNAVAILABLE);
        let rt = runtime(s);
        for i in 0..3 {
            assert!(has_key(&rt, &format!("room-warning-{i}")), "第 {i} 条警告应显示");
        }
        let tree = a11y_text(&rt);
        assert!(tree.contains("降噪不可用"));
        assert!(tree.contains("麦克风不可用"));
        assert!(tree.contains("输出设备不可用"));
    }

    #[test]
    fn ui_room_reconnecting_scene_shows_status_and_warning_and_keeps_members() {
        let rt = runtime_scene("room-reconnecting");
        assert!(rt.state.is_reconnecting());
        let tree = a11y_text(&rt);
        assert!(tree.contains("连接状态：重连中"), "重连中状态缺失: {tree}");
        assert!(tree.contains(WARN_RECONNECTING), "重连警告缺失: {tree}");
        assert!(tree.contains("重连中"));
        // 重连中保留成员列表
        assert!(has_key(&rt, "member-local-1"));
        assert!(has_key(&rt, "member-remote-1"));
        assert!(has_key(&rt, "member-remote-2"));
    }

    #[test]
    fn ui_room_all_five_scenes_render() {
        for name in [
            "room-initial",
            "room-speaking",
            "room-muted",
            "room-denoise-warn",
            "room-reconnecting",
        ] {
            let rt = runtime_scene(name);
            assert!(has_key(&rt, "room-page"), "{name} 未渲染房间页");
            assert!(has_key(&rt, "room-name"), "{name} 缺少房间名");
            assert!(has_key(&rt, "room-threshold-slider"), "{name} 缺少门限滑块");
            assert!(has_key(&rt, "room-mute"), "{name} 缺少静音控件");
            assert!(has_key(&rt, "room-leave"), "{name} 缺少离开按钮");
        }
    }

    #[test]
    fn ui_room_leave_button_returns_to_join_page() {
        let mut rt = runtime(initial_state());
        click(&mut rt, "room-leave");
        assert_eq!(rt.state.page, crate::ui::Page::Join);
        rt.frame(0.0);
        assert!(has_key(&rt, "join-page"), "离开后回到加入页");
        assert!(!has_key(&rt, "room-page"));
    }
}
