//! 身份设置页：产品名、昵称输入、创建按钮、字段错误。

use rune::{Cx, El, TextStyle, col, row, text};
use rune_kit::{Button, ButtonVariant, KitCx, TextInput};

use crate::ui::state::UiState;

pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    let k = cx.kit();
    let c = &k.c;
    let title_style = TextStyle::new(24.0, 640.0).lh(32.0);

    let input = TextInput::new(&s.identity_input)
        .label("昵称")
        .width(None)
        .invalid(s.identity_error.is_some())
        .on_edit(|s: &mut UiState| &mut s.identity_input)
        .on_change(|s: &mut UiState, _| {
            if s.identity_error.is_some() {
                s.identity_error = None;
            }
        })
        .on_submit(|s: &mut UiState, _| s.submit_identity())
        .build(&k)
        .key("identity-nickname");

    let label = col()
        .key("identity-nickname-field")
        .w_full()
        .gap(4.0)
        .child(text("昵称").font(k.ty.small_medium).color(c.text_muted))
        .child(input);

    let submit_label = if s.identity_submitting { "创建中…" } else { "创建" };
    let submit = Button::new(submit_label)
        .variant(ButtonVariant::Submit)
        .disabled(s.identity_submitting)
        .on_press(|s: &mut UiState| s.submit_identity())
        .build(&k)
        .key("identity-submit");

    let mut body = col()
        .key("identity-page")
        .w_full()
        .h_full()
        .fill(c.bg_base)
        .justify_center()
        .px(24.0)
        .gap(16.0)
        .child(text("nbspeak").key("identity-title").font(title_style).color(c.text_base))
        .child(label)
        .child(row().w_full().child(submit));

    if let Some(error) = &s.identity_error {
        body = body.child(
            text(error.clone())
                .key("identity-error")
                .font(k.ty.small_medium)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ApiError, RegisteredIdentity};
    use crate::ui::state::Page;
    use rune::{Env, Runtime};

    const SIZE: (f32, f32) = (420.0, 640.0);

    fn runtime(state: UiState) -> Runtime<UiState> {
        let mut rt = Runtime::new(state, crate::ui::view, SIZE, Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn has_key(rt: &Runtime<UiState>, key: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.key.as_deref() == Some(key))
    }

    fn find_el(rt: &Runtime<UiState>, key: &str) -> rune::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("找不到元素 {key}"))
    }

    fn click(rt: &mut Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("找不到元素 {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn a11y_text(rt: &Runtime<UiState>) -> String {
        rt.accessibility_json().to_string()
    }

    #[test]
    fn renders_only_necessary_controls() {
        let rt = runtime(UiState::default());
        for key in ["identity-page", "identity-title", "identity-nickname", "identity-submit"] {
            assert!(has_key(&rt, key), "缺少元素 {key}");
        }
        let tree = a11y_text(&rt);
        assert!(tree.contains("nbspeak"));
        assert!(tree.contains("昵称"));
        assert!(tree.contains("创建"));
        assert!(!has_key(&rt, "identity-error"));
        for forbidden in ["请输入", "教程", "说明", "加入房间", "服务器"] {
            assert!(!tree.contains(forbidden), "身份设置页不应出现说明文字 {forbidden}: {tree}");
        }
    }

    #[test]
    fn blank_nickname_shows_short_error_without_request() {
        let mut rt = runtime(UiState::default());
        click(&mut rt, "identity-submit");
        assert!(!rt.state.identity_submitting);
        let tree = a11y_text(&rt);
        assert!(tree.contains("昵称不能为空"), "{tree}");
        assert!(has_key(&rt, "identity-error"));
    }

    #[test]
    fn valid_submit_disables_button_while_pending() {
        let mut state = UiState::default();
        state.set_identity_input(" 小明 ");
        let mut rt = runtime(state);
        click(&mut rt, "identity-submit");
        assert!(rt.state.identity_submitting);
        let button = find_el(&rt, "identity-submit");
        assert!(button.disabled, "提交中按钮禁用");
        assert_eq!(button.label.as_deref(), Some("创建中…"));
    }

    #[test]
    fn server_error_recovers_and_shows_message() {
        let mut state = UiState::default();
        state.set_identity_input("小明");
        state.identity_submitting = true;
        let mut rt = runtime(state);
        rt.state
            .apply_register_result(Err(ApiError::BadRequest("昵称不能为空".into())));
        rt.invalidate();
        rt.frame(0.0);
        assert!(!rt.state.identity_submitting);
        assert!(a11y_text(&rt).contains("昵称不能为空"));
        let button = find_el(&rt, "identity-submit");
        assert!(!button.disabled);
    }

    #[test]
    fn successful_register_enters_main_page() {
        let mut state = UiState::default();
        state.set_identity_input("小明");
        state.identity_submitting = true;
        let mut rt = runtime(state);
        rt.state.apply_register_result(Ok(RegisteredIdentity {
            user_id: "u1".into(),
            nickname: "小明".into(),
            token: "tok".into(),
        }));
        assert_eq!(rt.state.page, Page::Main);
        rt.invalidate();
        rt.frame(0.0);
        assert!(!has_key(&rt, "identity-page"));
        assert!(has_key(&rt, "main-page"));
    }
}
