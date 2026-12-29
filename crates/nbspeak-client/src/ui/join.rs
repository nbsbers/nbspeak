//! 加入页。
//!
//! 字段：token 服务地址（默认 `http://127.0.0.1:8787`）、房间名、昵称；
//! 提交前做本地校验，非法时只在对应字段下显示中文提示且不发起请求；
//! 校验通过后进入“加入中”状态并禁用加入按钮（会话接线见 6.3 TODO）。
//!
//! 无头验证（已实际运行）：
//! ```text
//! cargo run -p nbspeak-client -- --snap target/join-default.png
//! cargo run -p nbspeak-client -- --snap target/join-errors.png --scene join-errors
//! cargo run -p nbspeak-client -- --snap target/join-submitting.png --scene join-submitting
//! cargo run -p nbspeak-client -- --tree target/join-default.json
//! cargo run -p nbspeak-client -- --tree target/join-errors.json --scene join-errors
//! cargo run -p nbspeak-client -- --tree target/join-submitting.json --scene join-submitting
//! ```

use rune::{Cx, El, TextStyle, col, row, text};
use rune_kit::{Button, ButtonVariant, Field, KitCx, TextInput};

use super::state::{DEFAULT_TOKEN_URL, NICKNAME_MAX_LEN, ROOM_MAX_LEN, UiState};

/// 提交加入：校验通过后置“加入中”并启动会话（会话事件经桥接层回写 UiState）。
pub(crate) fn submit_from_ui(s: &mut UiState) {
    s.submit_and_start();
}

pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    let k = cx.kit();
    let c = &k.c;

    let title_style = TextStyle::new(24.0, 640.0).lh(32.0);

    // token 服务地址输入
    let token_input = TextInput::new(&s.token_url)
        .label("Token 服务地址")
        .placeholder(DEFAULT_TOKEN_URL)
        .width(None)
        .invalid(s.errors.token_url.is_some())
        .on_edit(|s: &mut UiState| &mut s.token_url)
        .on_change(|s: &mut UiState, _| s.on_token_url_edited())
        .on_submit(|s: &mut UiState, _| submit_from_ui(s))
        .build(&k)
        .key("join-token-url");
    let token_field = Field::new()
        .label("Token 服务地址")
        .control(token_input)
        .error_opt(s.errors.token_url.clone())
        .build(&k)
        .key("join-token-field");

    // 房间名输入
    let room_input = TextInput::new(&s.room)
        .label("房间名")
        .placeholder("例如：开黑一队")
        .width(None)
        .invalid(s.errors.room.is_some())
        .on_edit(|s: &mut UiState| &mut s.room)
        .on_change(|s: &mut UiState, _| s.on_room_edited())
        .on_submit(|s: &mut UiState, _| submit_from_ui(s))
        .build(&k)
        .key("join-room");
    let room_field = Field::new()
        .label("房间名")
        .control(room_input)
        .suffix(format!("1–{ROOM_MAX_LEN} 个字符"))
        .error_opt(s.errors.room.clone())
        .build(&k)
        .key("join-room-field");

    // 昵称输入
    let nickname_input = TextInput::new(&s.nickname)
        .label("昵称")
        .placeholder("例如：小明")
        .width(None)
        .invalid(s.errors.nickname.is_some())
        .on_edit(|s: &mut UiState| &mut s.nickname)
        .on_change(|s: &mut UiState, _| s.on_nickname_edited())
        .on_submit(|s: &mut UiState, _| submit_from_ui(s))
        .build(&k)
        .key("join-nickname");
    let nickname_field = Field::new()
        .label("昵称")
        .control(nickname_input)
        .suffix(format!("1–{NICKNAME_MAX_LEN} 个字符"))
        .error_opt(s.errors.nickname.clone())
        .build(&k)
        .key("join-nickname-field");

    // 加入按钮：加入中禁用并显示“加入中…”
    let submit_label = if s.joining { "加入中…" } else { "加入" };
    let submit = Button::new(submit_label)
        .variant(ButtonVariant::Submit)
        .disabled(s.joining)
        .on_press(|s: &mut UiState| submit_from_ui(s))
        .build(&k)
        .key("join-submit");

    let mut form = col()
        .key("join-form")
        .w_full()
        .gap(14.0)
        .child(token_field)
        .child(room_field)
        .child(nickname_field)
        .child(row().w_full().child(submit));

    if s.joining {
        form = form.child(
            row()
                .key("join-pending")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text("正在加入房间…")
                        .key("join-pending-text")
                        .font(k.ty.ui_medium)
                        .color(c.text_muted),
                ),
        );
    }

    if let Some(reason) = &s.ended_reason {
        form = form.child(
            row()
                .key("join-ended")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(format!("上次会话已结束：{reason}"))
                        .key("join-ended-text")
                        .font(k.ty.small_medium)
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }

    col()
        .key("join-page")
        .w_full()
        .h_full()
        .px(24.0)
        .py(28.0)
        .gap(20.0)
        .fill(c.bg_base)
        .child(
            col()
                .key("join-header")
                .w_full()
                .gap(4.0)
                .child(text("nbspeak").key("join-title").font(title_style).color(c.text_base))
                .child(
                    text("输入房间名与昵称，加入语音房间")
                        .key("join-subtitle")
                        .font(k.ty.small)
                        .color(c.text_muted),
                ),
        )
        .child(form)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::SCENES;
    use rune::{Env, Key, KeyEvent, Mods, Runtime};
    use rune_kit::Kit;

    const SIZE: (f32, f32) = (420.0, 640.0);

    /// 渲染一个状态并返回 Runtime（已提交第一帧）。
    fn runtime(state: UiState) -> Runtime<UiState> {
        let mut rt = Runtime::new(state, view, SIZE, Env::new(true, 1.0));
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
        runtime(state)
    }

    fn has_key(rt: &Runtime<UiState>, key: &str) -> bool {
        rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
    }

    fn a11y_text(rt: &Runtime<UiState>) -> String {
        rt.accessibility_json().to_string()
    }

    fn click(rt: &mut Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("找不到元素 {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    #[test]
    fn ui_join_renders_default_fields_and_button() {
        let rt = runtime(UiState::default());
        for key in [
            "join-page",
            "join-token-field",
            "join-token-url",
            "join-room-field",
            "join-room",
            "join-nickname-field",
            "join-nickname",
            "join-submit",
        ] {
            assert!(has_key(&rt, key), "默认加入页缺少关键元素 {key}");
        }
        let tree = a11y_text(&rt);
        for needle in ["Token 服务地址", "房间名", "昵称", "加入", "http://127.0.0.1:8787"] {
            assert!(tree.contains(needle), "无障碍树缺少文案 {needle}: {tree}");
        }
        // 默认值直接写在输入缓冲里
        assert_eq!(rt.state.token_url_text(), "http://127.0.0.1:8787");
        // 默认未加入中：按钮可用
        let submit = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("join-submit"))
            .expect("join-submit");
        assert!(!submit.disabled, "默认加入按钮应可用");
        assert_eq!(submit.label.as_deref(), Some("加入"));
    }

    #[test]
    fn ui_join_errors_scene_shows_three_field_errors() {
        let rt = runtime_scene("join-errors");
        let tree = a11y_text(&rt);
        for needle in [
            "token 服务地址需为合法的 http:// 或 https:// URL",
            "房间名不能为空",
            "昵称不能超过 24 个字符",
        ] {
            assert!(tree.contains(needle), "错误态缺少提示 {needle}: {tree}");
        }
        assert!(rt.state.errors.room.is_some());
        assert!(rt.state.errors.nickname.is_some());
        assert!(rt.state.errors.token_url.is_some());
        assert!(!rt.state.joining, "错误态不是加入中");
    }

    #[test]
    fn ui_join_invalid_submit_does_not_join_and_shows_errors() {
        let mut state = UiState::default();
        state.set_token_url("not-a-url");
        state.set_room("   ");
        state.set_nickname("昵".repeat(25));
        let mut rt = runtime(state);
        click(&mut rt, "join-submit");
        assert!(rt.state.errors.token_url.is_some());
        assert!(rt.state.errors.room.is_some());
        assert!(rt.state.errors.nickname.is_some());
        assert!(!rt.state.joining, "非法输入不得进入加入中");
        let tree = a11y_text(&rt);
        for needle in [
            "token 服务地址需为合法的 http:// 或 https:// URL",
            "房间名不能为空",
            "昵称不能超过 24 个字符",
        ] {
            assert!(tree.contains(needle), "提交后应显示提示 {needle}: {tree}");
        }
    }

    #[test]
    fn ui_join_valid_submit_enters_joining_and_disables_button() {
        let mut state = UiState::default();
        state.set_room("  开黑一队  ");
        state.set_nickname(" 小明 ");
        let mut rt = runtime(state);
        click(&mut rt, "join-submit");
        assert!(rt.state.joining, "合法提交进入加入中");
        assert!(rt.state.errors.is_empty());
        rt.frame(0.0);
        let submit = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("join-submit"))
            .expect("join-submit");
        assert!(submit.disabled, "加入中必须禁用加入按钮");
        assert_eq!(submit.label.as_deref(), Some("加入中…"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("正在加入房间…"), "加入中状态文案缺失: {tree}");
        // 加入中再次点击不重复触发
        click(&mut rt, "join-submit");
        assert!(rt.state.joining);
    }

    #[test]
    fn ui_join_submitting_scene_disables_button_and_shows_pending() {
        let rt = runtime_scene("join-submitting");
        assert!(rt.state.joining);
        let submit = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("join-submit"))
            .expect("join-submit");
        assert!(submit.disabled, "加入中场景按钮必须禁用");
        assert_eq!(submit.label.as_deref(), Some("加入中…"));
        assert!(has_key(&rt, "join-pending"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("正在加入房间…"));
        assert!(tree.contains("加入中…"));
    }

    #[test]
    fn ui_join_default_scene_is_join_page() {
        let rt = runtime_scene("join-default");
        assert_eq!(rt.state.page, crate::ui::Page::Join);
        assert!(!rt.state.joining);
        assert!(has_key(&rt, "join-page"));
        assert!(a11y_text(&rt).contains("加入"));
    }

    #[test]
    fn ui_join_typing_updates_state_and_clears_error() {
        let mut state = UiState::default();
        state.set_room("   ");
        state.set_nickname("小明");
        assert!(state.submit().is_none());
        assert!(state.errors.room.is_some());

        let mut rt = runtime(state);
        // 点击房间名输入框获取焦点并键入文字
        click(&mut rt, "join-room");
        rt.key(KeyEvent { key: Key::Text("开黑".into()), mods: Mods::default() });
        rt.frame(0.0);
        assert!(rt.state.room_text().contains("开黑"), "输入应写入 UiState: {:?}", rt.state.room_text());
        assert!(rt.state.errors.room.is_none(), "房间名修正后错误消失");
        // 其余字段保持合法，按钮可提交
        click(&mut rt, "join-submit");
        assert!(rt.state.joining);
    }

    #[test]
    fn ui_join_kit_neutral_compiles() {
        // 保证 rune-kit 依赖（TextInput/Field/Button）在默认 feature 下可用
        let k = Kit::neutral(true);
        let edit = rune::TextEdit::new("x");
        let _ = TextInput::new(&edit).build(&k);
    }
}
