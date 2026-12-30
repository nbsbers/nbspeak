//! 设置页：身份（昵称/重置）、麦克风（电平图标/门限）、更新。

use rune::{Cx, El, col, row, text};
use rune_kit::{
    Button, ButtonVariant, KitCx, Select, SelectAppearance, SelectOption, Slider, TextInput,
};

use crate::audio::devices::DEFAULT_DEVICE_ID;
use crate::update::{CLIENT_VERSION, UpdateStatus};
use crate::ui::icons::{display_level, level_bar, mic_state_icon};
use crate::ui::main::build_modal;
use crate::ui::state::{
    THRESHOLD_MAX, THRESHOLD_MIN, THRESHOLD_STEP, UiState,
};

pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    let k = cx.kit();
    let c = &k.c;
    let mut layer: Vec<El> = Vec::new();

    let header = row()
        .key("settings-header")
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text("设置")
                .key("settings-title")
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0),
        )
        .child(
            Button::new("返回")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut UiState| s.back_to_main())
                .build(&k)
                .key("settings-back"),
        );

    // 身份
    let nickname_input = TextInput::new(&s.settings_nickname)
        .label("昵称")
        .width(None)
        .invalid(s.settings_error.is_some())
        .on_edit(|s: &mut UiState| &mut s.settings_nickname)
        .on_change(|s: &mut UiState, _| {
            if s.settings_error.is_some() {
                s.settings_error = None;
            }
        })
        .on_submit(|s: &mut UiState, _| s.save_settings_nickname())
        .build(&k)
        .key("settings-nickname");
    let save_label = if s.settings_saving { "保存中…" } else { "保存" };
    let mut identity = col()
        .key("settings-identity")
        .w_full()
        .gap(6.0)
        .child(text("身份").font(k.ty.small_medium).color(c.text_muted))
        .child(nickname_input)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    Button::new(save_label)
                        .variant(ButtonVariant::Submit)
                        .disabled(s.settings_saving)
                        .on_press(|s: &mut UiState| s.save_settings_nickname())
                        .build(&k)
                        .key("settings-save"),
                )
                .child(
                    Button::new("重置本机身份")
                        .variant(ButtonVariant::Danger)
                        .on_press(|s: &mut UiState| s.request_reset_identity())
                        .build(&k)
                        .key("settings-reset"),
                ),
        );
    if let Some(error) = &s.settings_error {
        identity = identity.child(
            text(error.clone())
                .key("settings-error")
                .font(k.ty.small_medium)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    if let Some(status) = &s.settings_status {
        identity = identity.child(
            text(status.clone())
                .key("settings-status")
                .font(k.ty.small_medium)
                .color(c.success.fg),
        );
    }

    let in_voice = s.session.is_some();

    // 设备（输入/输出）
    let input_options: Vec<SelectOption> = std::iter::once(SelectOption::new(
        DEFAULT_DEVICE_ID,
        "系统默认",
    ))
    .chain(
        s.input_devices
            .iter()
            .map(|d| SelectOption::new(d.id.clone(), d.name.clone())),
    )
    .collect();
    let output_options: Vec<SelectOption> = std::iter::once(SelectOption::new(
        DEFAULT_DEVICE_ID,
        "系统默认",
    ))
    .chain(
        s.output_devices
            .iter()
            .map(|d| SelectOption::new(d.id.clone(), d.name.clone())),
    )
    .collect();
    let input_select = Select::options("settings-input-device", input_options)
        .appearance(SelectAppearance::Field)
        .fill()
        .current(Some(s.input_device_option()))
        .label("输入设备")
        .help(if in_voice { "语音中" } else { "输入设备" })
        .disabled(in_voice)
        .open_state(&s.input_device_select, |s: &mut UiState| {
            &mut s.input_device_select
        })
        .on_choose(|s: &mut UiState, id, _| {
            let next = (id != DEFAULT_DEVICE_ID).then(|| id.to_string());
            s.set_input_device(next);
        })
        .build(&k, &mut layer);
    let output_select = Select::options("settings-output-device", output_options)
        .appearance(SelectAppearance::Field)
        .fill()
        .current(Some(s.output_device_option()))
        .label("输出设备")
        .help(if in_voice { "语音中" } else { "输出设备" })
        .disabled(in_voice)
        .open_state(&s.output_device_select, |s: &mut UiState| {
            &mut s.output_device_select
        })
        .on_choose(|s: &mut UiState, id, _| {
            let next = (id != DEFAULT_DEVICE_ID).then(|| id.to_string());
            s.set_output_device(next);
        })
        .build(&k, &mut layer);
    let device_section = col()
        .key("settings-devices")
        .w_full()
        .gap(6.0)
        .child(text("设备").font(k.ty.small_medium).color(c.text_muted))
        .child(
            row()
                .key("settings-input-device-row")
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text("输入设备")
                        .key("settings-input-device-label")
                        .font(k.ty.small)
                        .color(c.text_muted),
                )
                .child(input_select),
        )
        .child(
            row()
                .key("settings-output-device-row")
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text("输出设备")
                        .key("settings-output-device-label")
                        .font(k.ty.small)
                        .color(c.text_muted),
                )
                .child(output_select),
        );

    // 麦克风
    let level = display_level(s);
    let joined = s.is_joined();
    let mic_icon = mic_state_icon(s.local_muted, joined, &k, "settings-mic-icon");
    let meter = level_bar(level, s.local_muted, joined, &k, "settings-mic-level");
    let threshold_slider = Slider::new("settings-threshold-slider", s.threshold as f32)
        .range(THRESHOLD_MIN as f32..=THRESHOLD_MAX as f32)
        .step(THRESHOLD_STEP as f32)
        .label("噪声门限")
        .hide_label()
        .fill()
        .value_text(format!("{} dBFS", s.threshold))
        .on_change(|s: &mut UiState, value, _| s.apply_threshold(value.round() as i32))
        .build(&k);
    let mic_section = col()
        .key("settings-mic")
        .w_full()
        .gap(6.0)
        .child(text("麦克风").font(k.ty.small_medium).color(c.text_muted))
        .child(
            row()
                .key("settings-mic-row")
                .w_full()
                .center_y()
                .gap(12.0)
                .child(mic_icon)
                .child(meter),
        )
        .child(
            row()
                .key("settings-threshold-header")
                .w_full()
                .center_y()
                .child(
                    text("噪声门限")
                        .font(k.ty.small_medium)
                        .color(c.text_muted)
                        .grow(1.0),
                )
                .child(
                    text(format!("{} dBFS", s.threshold))
                        .key("settings-threshold-value")
                        .font(k.ty.small_medium)
                        .color(c.text_base),
                ),
        )
        .child(threshold_slider);

    // 更新
    let update_label = if in_voice && s.page == crate::ui::Page::Settings {
        "语音中"
    } else if matches!(s.update, UpdateStatus::Idle) {
        "检查更新"
    } else {
        s.update.button_label()
    };
    let update_disabled = !s.can_check_update();
    let update_button = Button::new(update_label)
        .variant(ButtonVariant::Neutral)
        .disabled(update_disabled)
        .help(if update_disabled && in_voice { "语音中" } else { "检查更新" })
        .on_press(|s: &mut UiState| s.start_update())
        .build(&k)
        .key("settings-update-btn");
    let mut update_section = col()
        .key("settings-update")
        .w_full()
        .gap(6.0)
        .child(text("更新").font(k.ty.small_medium).color(c.text_muted))
        .child(
            row()
                .key("settings-version-row")
                .w_full()
                .center_y()
                .gap(6.0)
                .child(text("当前版本").font(k.ty.small).color(c.text_muted))
                .child(
                    text(format!("v{CLIENT_VERSION}"))
                        .key("settings-version")
                        .font(k.ty.small_medium)
                        .color(c.text_base),
                ),
        )
        .child(row().w_full().child(update_button));
    if let Some(status) = update_status_text(s) {
        update_section = update_section.child(
            text(status)
                .key("settings-update-status")
                .font(k.ty.small)
                .color(if matches!(s.update, UpdateStatus::Failed(_)) {
                    c.warning.fg
                } else {
                    c.text_muted
                }),
        );
    }

    let page = col()
        .key("settings-page")
        .w_full()
        .h_full()
        .fill(c.bg_base)
        .px(20.0)
        .py(16.0)
        .gap(14.0)
        .child(header)
        .child(identity)
        .child(device_section)
        .child(mic_section)
        .child(update_section);

    build_modal(s, &k, &mut layer);
    rune_kit::root(page, layer)
}

/// 设置页更新区简短状态。
pub fn update_status_text(s: &UiState) -> Option<String> {
    if s.session.is_some() && s.page == crate::ui::Page::Settings {
        return Some("语音中".to_string());
    }
    match &s.update {
        UpdateStatus::Idle => None,
        UpdateStatus::Checking => Some("检查中…".to_string()),
        UpdateStatus::Downloading { .. } => Some("下载中…".to_string()),
        UpdateStatus::UpToDate { .. } => Some("已是最新".to_string()),
        UpdateStatus::Restarting { .. } => Some("重启中…".to_string()),
        UpdateStatus::Failed(message) => Some(message.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ApiError, Profile};
    use crate::ui::state::{dbfs_from_level, member, snapshot};
    use crate::session::snapshot::{ConnectionState, RoomSnapshot};
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    const SIZE: (f32, f32) = (420.0, 640.0);

    fn runtime(state: UiState) -> Runtime<UiState> {
        let mut rt = Runtime::new(state, crate::ui::view, SIZE, Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn has_key(rt: &Runtime<UiState>, key: &str) -> bool {
        rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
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

    fn settings_state() -> UiState {
        let mut s = UiState::default();
        s.page = crate::ui::Page::Settings;
        s.user_id = Some("u1".into());
        s.token = Some("tok".into());
        s.nickname = "小明".into();
        s.set_settings_nickname("小明");
        s
    }

    fn joined_snapshot(level: f32) -> RoomSnapshot {
        let mut snap = snapshot(
            "c1",
            ConnectionState::Connected,
            vec![
                member("u1", "小明", true, false, false),
                member("u2", "阿强", false, false, true),
            ],
        );
        snap.meter_db = dbfs_from_level(level);
        snap
    }

    #[test]
    fn settings_default_renders_concise_sections() {
        let rt = runtime(settings_state());
        for key in [
            "settings-page",
            "settings-back",
            "settings-identity",
            "settings-nickname",
            "settings-save",
            "settings-reset",
            "settings-devices",
            "settings-input-device-trigger",
            "settings-output-device-trigger",
            "settings-mic",
            "settings-mic-icon",
            "settings-mic-level",
            "settings-threshold-slider",
            "settings-threshold-value",
            "settings-update",
            "settings-version",
            "settings-update-btn",
        ] {
            assert!(has_key(&rt, key), "缺少设置元素 {key}");
        }
        let tree = a11y_text(&rt);
        for needle in [
            "设置",
            "身份",
            "昵称",
            "设备",
            "输入设备",
            "输出设备",
            "系统默认",
            "麦克风",
            "噪声门限",
            "-40 dBFS",
            "更新",
            "当前版本",
            "检查更新",
        ] {
            assert!(tree.contains(needle), "设置页缺少 {needle}: {tree}");
        }
        assert!(!has_key(&rt, "settings-error"));
        assert!(!has_key(&rt, "settings-update-status"));
        for forbidden in ["双击", "说明", "教程", "已知限制", "解释"] {
            assert!(!tree.contains(forbidden), "设置页不应出现说明文案 {forbidden}: {tree}");
        }
    }

    #[test]
    fn device_select_choices_update_state_and_persist() {
        use crate::audio::devices::AudioDevice;
        let prefs_root = std::env::temp_dir().join(format!(
            "nbspeak-settings-devices-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&prefs_root);
        let mut state = settings_state();
        state.set_prefs_root(prefs_root.clone());
        state.input_devices = vec![
            AudioDevice {
                id: "mic_usb".into(),
                name: "USB 麦克风".into(),
            },
            AudioDevice {
                id: "mic_array".into(),
                name: "阵列麦克风".into(),
            },
        ];
        state.output_devices = vec![
            AudioDevice {
                id: "out_spk".into(),
                name: "扬声器".into(),
            },
            AudioDevice {
                id: "out_hp".into(),
                name: "耳机".into(),
            },
        ];
        let mut rt = runtime(state);
        assert_eq!(rt.state.input_device_option(), DEFAULT_DEVICE_ID);
        assert_eq!(rt.state.output_device_option(), DEFAULT_DEVICE_ID);

        click(&mut rt, "settings-input-device-trigger");
        assert!(rt.state.input_device_select.is_open());
        click(&mut rt, "settings-input-device-option-mic_usb");
        assert_eq!(rt.state.input_device.as_deref(), Some("mic_usb"));
        assert_eq!(rt.state.input_device_option(), "mic_usb");
        assert!(!rt.state.input_device_select.is_open());

        click(&mut rt, "settings-output-device-trigger");
        click(&mut rt, "settings-output-device-option-out_hp");
        assert_eq!(rt.state.output_device.as_deref(), Some("out_hp"));
        let loaded = crate::audio_prefs::AudioPrefs::load(&prefs_root);
        assert_eq!(loaded.input_device.as_deref(), Some("mic_usb"));
        assert_eq!(loaded.output_device.as_deref(), Some("out_hp"));

        // 选回系统默认会清空设备选择并持久化
        click(&mut rt, "settings-input-device-trigger");
        click(&mut rt, "settings-input-device-option-__system_default__");
        assert_eq!(rt.state.input_device, None);
        assert_eq!(rt.state.input_device_option(), DEFAULT_DEVICE_ID);
        let loaded = crate::audio_prefs::AudioPrefs::load(&prefs_root);
        assert_eq!(loaded.input_device, None);
        let _ = std::fs::remove_dir_all(&prefs_root);
    }

    #[test]
    fn device_selects_disabled_while_in_voice() {
        let mut state = settings_state();
        state.session = Some(crate::ui::state::fake_session());
        state.apply_snapshot(joined_snapshot(0.0));
        let mut rt = runtime(state);
        assert!(find_el(&rt, "settings-input-device-trigger").disabled);
        assert!(find_el(&rt, "settings-output-device-trigger").disabled);
        click(&mut rt, "settings-input-device-trigger");
        assert!(!rt.state.input_device_select.is_open(), "语音中不可展开设备选择");
        click(&mut rt, "settings-output-device-trigger");
        assert!(!rt.state.output_device_select.is_open(), "语音中不可展开设备选择");
    }

    #[test]
    fn threshold_slider_keyboard_steps_and_clamps() {
        let mut rt = runtime(settings_state());
        rt.update(|_, tx| tx.focus("settings-threshold-slider", true));
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.threshold, -39);
        rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.threshold, -20);
        rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.threshold, -60);
        assert!(a11y_text(&rt).contains("-60 dBFS"));
    }

    #[test]
    fn mic_level_bar_reflects_local_level_and_is_zero_when_not_joined() {
        // 未加入：电平条为空，麦克风为普通图标
        let rt = runtime(settings_state());
        let fill = find_el(&rt, "settings-mic-level-fill");
        assert_eq!(fill.rect[2], 0.0, "未加入时电平条应为空");
        assert!(has_key(&rt, "settings-mic-icon-mic"));
        assert!(!has_key(&rt, "settings-mic-icon-slash"));

        // 已加入且 level 0.5：横向电平条宽度约为 72 * 0.5
        let mut s = settings_state();
        s.session = Some(crate::ui::state::fake_session());
        s.apply_snapshot(joined_snapshot(0.5));
        let rt = runtime(s);
        let fill = find_el(&rt, "settings-mic-level-fill");
        assert!(
            (fill.rect[2] - 36.0).abs() < 0.6,
            "电平条宽度应随本机电平变化：{}",
            fill.rect[2]
        );

        // 静音时归零并切换为斜杠麦克风
        let mut s = settings_state();
        s.session = Some(crate::ui::state::fake_session());
        s.apply_snapshot(joined_snapshot(0.5));
        s.local_muted = true;
        let rt = runtime(s);
        assert_eq!(find_el(&rt, "settings-mic-level-fill").rect[2], 0.0);
        assert!(has_key(&rt, "settings-mic-icon-slash"));
    }

    #[test]
    fn nickname_invalid_is_intercepted_locally() {
        let mut rt = runtime(settings_state());
        rt.state.set_settings_nickname("   ");
        click(&mut rt, "settings-save");
        assert!(!rt.state.settings_saving);
        assert_eq!(rt.state.settings_error.as_deref(), Some("昵称不能为空"));
        rt.state.set_settings_nickname("昵".repeat(25));
        click(&mut rt, "settings-save");
        assert!(rt.state.settings_error.as_deref().unwrap().contains("24"));
    }

    #[test]
    fn nickname_save_updates_display_and_status() {
        let mut state = settings_state();
        state.session = Some(crate::ui::state::fake_session());
        state.apply_snapshot(joined_snapshot(0.0));
        let mut rt = runtime(state);
        rt.state.set_settings_nickname(" 新名 ");
        rt.state.settings_saving = true;
        rt.state.apply_settings_nickname_result(Ok(Profile {
            user_id: "u1".into(),
            nickname: "新名".into(),
        }));
        rt.invalidate();
        rt.frame(0.0);
        assert_eq!(rt.state.nickname, "新名");
        assert!(a11y_text(&rt).contains("已保存"));
        assert!(has_key(&rt, "settings-status"));
    }

    #[test]
    fn nickname_error_stays_on_settings_and_401_returns_to_identity() {
        let mut state = settings_state();
        state.settings_saving = true;
        state.apply_settings_nickname_result(Err(ApiError::Server("服务返回错误".into())));
        assert_eq!(state.page, crate::ui::Page::Settings);
        assert_eq!(state.settings_error.as_deref(), Some("服务返回错误"));
        state.settings_saving = true;
        state.apply_settings_nickname_result(Err(ApiError::Unauthorized));
        assert_eq!(state.page, crate::ui::Page::IdentitySetup);
        assert_eq!(state.identity_error.as_deref(), Some("本机身份已失效"));
    }

    #[test]
    fn update_disabled_in_voice_with_short_status() {
        let mut state = settings_state();
        state.session = Some(crate::ui::state::fake_session());
        state.apply_snapshot(joined_snapshot(0.0));
        let mut rt = runtime(state);
        let button = find_el(&rt, "settings-update-btn");
        assert!(button.disabled, "语音中更新按钮禁用");
        assert_eq!(button.label.as_deref(), Some("语音中"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("语音中"));
        assert!(!tree.contains("请先离开"));
        let before = rt.state.update.clone();
        click(&mut rt, "settings-update-btn");
        assert_eq!(rt.state.update, before, "语音中不触发更新");
    }

    #[test]
    fn reset_identity_requires_confirmation_and_cancel_keeps_state() {
        let mut state = settings_state();
        state.session = Some(crate::ui::state::fake_session());
        state.apply_snapshot(joined_snapshot(0.0));
        let mut rt = runtime(state);
        click(&mut rt, "settings-reset");
        assert!(has_key(&rt, "modal-confirm-dialog"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("重置本机身份？"));
        assert!(tree.contains("取消"));
        assert!(tree.contains("重置"));
        click(&mut rt, "modal-cancel");
        assert!(rt.state.user_id.is_some());
        assert_eq!(rt.state.page, crate::ui::Page::Settings);
        assert!(rt.state.is_joined(), "取消重置不离开语音");

        click(&mut rt, "settings-reset");
        click(&mut rt, "modal-confirm");
        assert_eq!(rt.state.page, crate::ui::Page::IdentitySetup);
        assert!(rt.state.user_id.is_none());
        assert!(rt.state.session.is_none());
        assert!(rt.state.snapshot().is_none());
    }

    #[test]
    fn back_button_returns_to_main_preserving_voice() {
        let mut state = settings_state();
        let mut s = settings_state();
        s.page = crate::ui::Page::Main;
        s.domains = vec![crate::api::DomainSummary {
            domain_id: "d1".into(),
            name: "域".into(),
            role: "member".into(),
            is_owner: false,
        }];
        s.selected_domain_id = Some("d1".into());
        s.session = Some(crate::ui::state::fake_session());
        s.apply_snapshot(joined_snapshot(0.0));
        s.open_settings();
        let mut rt = runtime(s);
        click(&mut rt, "settings-back");
        assert_eq!(rt.state.page, crate::ui::Page::Main);
        assert!(rt.state.is_joined());
        let _ = &mut state;
    }
}
