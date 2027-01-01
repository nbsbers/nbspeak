//! 双栏主页面：左栏域导航、右栏频道/成员/提示区、底部控制栏、三点菜单与弹层。

use rune::{Cx, El, ScrollSpec, SurfaceFit, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, KitCx, Menu, MenuItem,
    Slider, Switch, TextInput,
};

use crate::api::ChannelDetail;
use crate::session::screen_share::WatchPhase;
use crate::session::snapshot::Member;
use crate::ui::icons::{
    APP_WINDOW, CLOSE, DOTS, EXIT, HEADPHONES, MAXIMIZE, MINIMIZE, MONITOR, MUTE, PLUS, RETRY,
    SCREEN_SHARE, SETTINGS, SPEAKER, display_level, level_bar, mic_state_icon, muted_member_icon,
    signal_bars,
};
use crate::ui::state::{
    ConfirmAction, ModalState, SHARE_SIDEBAR_WIDTH, UiState, domain_avatar_char,
};

pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    let k = cx.kit();
    let c = &k.c;
    let mut layer: Vec<El> = Vec::new();

    let rail = build_rail(s, &k);
    let share_view = s.is_share_view();
    let right = build_right(
        s,
        &k,
        &mut layer,
        share_view.then_some(SHARE_SIDEBAR_WIDTH),
    );
    let page = if share_view {
        let stage = build_share_stage(s, &k);
        row()
            .key("main-page")
            .w_full()
            .h_full()
            .fill(c.bg_base)
            .child(rail)
            .child(stage)
            .child(right)
    } else {
        row()
            .key("main-page")
            .w_full()
            .h_full()
            .fill(c.bg_base)
            .child(rail)
            .child(right)
    };

    build_modal(s, &k, &mut layer);
    build_share_picker(s, &k, &mut layer);

    rune_kit::root(page, layer)
}

fn build_rail(s: &UiState, k: &Kit) -> El {
    let c = &k.c;
    let mut rail = col()
        .key("main-rail")
        .w(64.0)
        .h_full()
        .fill(c.layer_01)
        .py(8.0)
        .gap(6.0)
        .items_center();

    let mut domains_col = col()
        .key("domain-rail-list")
        .w_full()
        .gap(6.0)
        .items_center();
    for domain in &s.domains {
        let selected = s.selected_domain_id.as_deref() == Some(domain.domain_id.as_str());
        let avatar_text = domain_avatar_char(&domain.name);
        let id_avatar = domain.domain_id.clone();
        let avatar = el()
            .key(format!("domain-avatar-{}", domain.domain_id))
            .size(38.0, 38.0)
            .center()
            .radius(12.0)
            .fill(if selected { c.bg_accent } else { c.layer_03 })
            .border(1.0, if selected { c.bg_accent } else { c.border_base })
            .role("button")
            .help(domain.name.clone())
            .on_press(move |s: &mut UiState| s.select_domain(&id_avatar))
            .child(
                text(avatar_text)
                    .font(k.ty.ui_medium)
                    .color(if selected { c.text_contrast } else { c.text_base }),
            );
        domains_col = domains_col.child(
            col()
                .key(format!("domain-item-{}", domain.domain_id))
                .items_center()
                .child(avatar),
        );
    }
    rail = rail.child(
        col()
            .key("domain-rail-scroll")
            .w_full()
            .grow(1.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(domains_col),
    );

    let add = IconButton::new(&PLUS)
        .variant(IconButtonVariant::GhostMuted)
        .label("创建或加入域")
        .on_press(|s: &mut UiState| s.open_add_domain())
        .build(k)
        .key("add-domain-btn");
    let settings = IconButton::new(&SETTINGS)
        .variant(IconButtonVariant::GhostMuted)
        .label("设置")
        .on_press(|s: &mut UiState| s.open_settings())
        .build(k)
        .key("open-settings");
    rail.child(add).child(settings)
}

fn build_right(
    s: &UiState,
    k: &Kit,
    layer: &mut Vec<El>,
    fixed_width: Option<f32>,
) -> El {
    let c = &k.c;
    let mut content = col()
        .key("main-content")
        .w_full()
        .grow(1.0)
        .gap(8.0)
        .px(14.0)
        .py(10.0)
        .scroll(ScrollSpec { stick_bottom: false });

    // 域标题与域三点菜单（域菜单触发按钮位于右侧 header）
    let domain_name = s
        .detail
        .as_ref()
        .map(|d| d.name.clone())
        .or_else(|| {
            s.selected_domain_id.as_deref().and_then(|id| {
                s.domains
                    .iter()
                    .find(|d| d.domain_id == id)
                    .map(|d| d.name.clone())
            })
        })
        .unwrap_or_else(|| "—".to_string());
    let mut header = row()
        .key("domain-header")
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text(domain_name)
                .key("domain-title")
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0)
                .truncate(),
        );
    if let Some(domain_id) = s.selected_domain_id.clone() {
        let owner = s
            .detail
            .as_ref()
            .map(|d| d.is_owner)
            .or_else(|| {
                s.domains
                    .iter()
                    .find(|d| d.domain_id == domain_id)
                    .map(|d| d.is_owner)
            })
            .unwrap_or(false);
        let invite_code = s
            .detail
            .as_ref()
            .filter(|d| d.domain_id == domain_id)
            .and_then(|d| d.invite_code.clone());
        header = header.child(domain_menu_trigger(
            s,
            &domain_id,
            owner,
            invite_code,
            k,
            layer,
        ));
    }
    content = content.child(header);

    // 频道列表
    let mut channels_col = col().key("channel-list").w_full().gap(8.0);
    if let Some(detail) = &s.detail {
        if detail.channels.is_empty() {
            channels_col = channels_col.child(
                text("—")
                    .key("channels-empty")
                    .font(k.ty.small)
                    .color(c.text_faint),
            );
        }
        for channel in &detail.channels {
            channels_col = channels_col.child(channel_card(s, detail.is_owner, channel, k, layer));
        }
    } else if s.detail_loading {
        channels_col = channels_col.child(
            text("加载中…")
                .key("channels-loading")
                .font(k.ty.small)
                .color(c.text_muted),
        );
    } else {
        channels_col = channels_col.child(
            text("—")
                .key("channels-empty")
                .font(k.ty.small)
                .color(c.text_faint),
        );
    }
    content = content.child(channels_col);

    // 提示区：错误、结束原因、警告、已复制
    let mut notices = col().key("main-notices").w_full().gap(4.0);
    if let Some(error) = &s.main_error {
        notices = notices.child(
            text(error.clone())
                .key("main-error")
                .font(k.ty.small_medium)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    if let Some(reason) = &s.ended_reason {
        notices = notices.child(
            text(reason.clone())
                .key("ended-reason")
                .font(k.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    let warnings = s.active_warnings();
    if !warnings.is_empty() {
        notices = notices.child(
            col()
                .key("main-warnings")
                .w_full()
                .gap(2.0)
                .children(warnings.iter().enumerate().map(|(i, warning)| {
                    row()
                        .key(format!("main-warning-{i}"))
                        .w_full()
                        .px(8.0)
                        .py(4.0)
                        .radius(k.radius.sm)
                        .fill(c.warning.bg)
                        .border(1.0, c.warning.border)
                        .child(
                            text(warning.clone())
                                .font(k.ty.small_medium)
                                .color(c.warning.fg),
                        )
                })),
        );
    }
    if let Some(notice) = &s.share_notice {
        notices = notices.child(
            text(notice.clone())
                .key("share-notice")
                .font(k.ty.small_medium)
                .color(c.warning.fg)
                .wrap(),
        );
    }
    if s.show_copied() {
        notices = notices.child(
            text("已复制")
                .key("copied-feedback")
                .font(k.ty.small_medium)
                .color(c.success.fg),
        );
    }
    content = content.child(notices);

    // 底部高控制栏
    let footer = build_footer(s, k);
    let mut right = col()
        .key("main-right")
        .h_full()
        .min_w(0.0)
        .child(content)
        .child(footer);
    if let Some(width) = fixed_width {
        right = right.w(width).min_w(width).max_w(width);
    } else {
        right = right.grow(1.0);
    }
    right
}

fn domain_menu_trigger(
    s: &UiState,
    domain_id: &str,
    is_owner: bool,
    invite_code: Option<String>,
    k: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let trigger = IconButton::new(&DOTS)
        .variant(IconButtonVariant::GhostMuted)
        .side(24.0)
        .label("域菜单")
        .build(k)
        .key(format!("domain-menu-btn-{domain_id}"));
    let id_toggle = domain_id.to_string();
    let mut menu = Menu::new(format!("domain-menu-{domain_id}"))
        .trigger(trigger)
        .open(s.is_domain_menu_open(domain_id))
        .on_close(|s: &mut UiState| s.close_menu())
        .on_toggle(move |s: &mut UiState| {
            if s.is_domain_menu_open(&id_toggle) {
                s.close_menu();
            } else {
                s.open_domain_menu(&id_toggle);
            }
        });
    if is_owner {
        let id = domain_id.to_string();
        menu = menu.item(
            MenuItem::new("新建频道")
                .key(format!("domain-menu-create-channel-{domain_id}"))
                .on_select(move |s: &mut UiState| s.open_create_channel(&id)),
        );
        let id = domain_id.to_string();
        menu = menu.item(
            MenuItem::new("重命名域")
                .key(format!("domain-menu-rename-{domain_id}"))
                .on_select(move |s: &mut UiState| s.open_rename_domain(&id)),
        );
        if let Some(code) = invite_code {
            menu = menu.item(
                MenuItem::new("复制邀请码")
                    .key(format!("domain-menu-copy-invite-{domain_id}"))
                    .description(code)
                    .on_select(|s: &mut UiState| s.copy_invite_code()),
            );
        }
        let id = domain_id.to_string();
        menu = menu.item(
            MenuItem::new("重置邀请码")
                .key(format!("domain-menu-rotate-invite-{domain_id}"))
                .on_select(move |s: &mut UiState| s.request_rotate_invite(&id)),
        );
        let id = domain_id.to_string();
        menu = menu.item(
            MenuItem::new("删除域")
                .key(format!("domain-menu-delete-{domain_id}"))
                .danger(true)
                .on_select(move |s: &mut UiState| s.request_delete_domain(&id)),
        );
    } else {
        let id = domain_id.to_string();
        menu = menu.item(
            MenuItem::new("复制域名")
                .key(format!("domain-menu-copy-name-{domain_id}"))
                .on_select(move |s: &mut UiState| s.copy_domain_name(&id)),
        );
        let id = domain_id.to_string();
        menu = menu.item(
            MenuItem::new("退出域")
                .key(format!("domain-menu-leave-{domain_id}"))
                .danger(true)
                .on_select(move |s: &mut UiState| s.request_leave_domain(&id)),
        );
    }
    menu.build(k, layer)
}

fn channel_card(
    s: &UiState,
    owner: bool,
    channel: &ChannelDetail,
    k: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let c = &k.c;
    let channel_id = channel.channel_id.clone();
    let joined = s.joined_channel_id.as_deref() == Some(channel_id.as_str());
    let joining = s.joining_channel_id.as_deref() == Some(channel_id.as_str());
    let realtime_members: Vec<Member> = if joined {
        s.members().to_vec()
    } else {
        channel
            .participants
            .iter()
            .map(|p| Member {
                identity: p.user_id.clone(),
                name: p.name.clone(),
                is_local: false,
                muted: false,
                speaking: false,
            })
            .collect()
    };

    let open_area = row()
        .key(format!("channel-open-{}", channel_id))
        .grow(1.0)
        .center_y()
        .gap(6.0)
        .child(
            text(channel.name.clone())
                .key(format!("channel-name-{}", channel_id))
                .font(if joined { k.ty.ui_medium } else { k.ty.small_medium })
                .color(c.text_base)
                .truncate(),
        );
    let open_area = if joining {
        open_area.child(
            text("加入中…")
                .key(format!("channel-joining-{}", channel_id))
                .font(k.ty.small)
                .color(c.text_muted),
        )
    } else {
        open_area
    };

    let trigger = IconButton::new(&DOTS)
        .variant(IconButtonVariant::GhostMuted)
        .side(20.0)
        .label("频道菜单")
        .build(k)
        .key(format!("channel-menu-btn-{}", channel_id));
    let id_toggle = channel_id.clone();
    let mut menu = Menu::new(format!("channel-menu-{}", channel_id))
        .trigger(trigger)
        .open(s.is_channel_menu_open(&channel_id))
        .on_close(|s: &mut UiState| s.close_menu())
        .on_toggle(move |s: &mut UiState| {
            if s.is_channel_menu_open(&id_toggle) {
                s.close_menu();
            } else {
                s.open_channel_menu(&id_toggle);
            }
        });

    if joined {
        let id = channel_id.clone();
        menu = menu.item(
            MenuItem::new("离开频道")
                .key(format!("channel-menu-leave-{}", id))
                .on_select(move |s: &mut UiState| {
                    s.close_menu();
                    s.leave_voice();
                }),
        );
    } else {
        let id = channel_id.clone();
        menu = menu.item(
            MenuItem::new("加入频道")
                .key(format!("channel-menu-join-{}", id))
                .on_select(move |s: &mut UiState| {
                    s.close_menu();
                    s.join_channel(&id);
                }),
        );
    }
    let id = channel_id.clone();
    menu = menu.item(
        MenuItem::new("复制频道名称")
            .key(format!("channel-menu-copy-{}", channel_id))
            .on_select(move |s: &mut UiState| s.copy_channel_name(&id)),
    );
    if owner {
        let id = channel_id.clone();
        menu = menu.item(
            MenuItem::new("重命名频道")
                .key(format!("channel-menu-rename-{}", id))
                .on_select(move |s: &mut UiState| s.open_rename_channel(&id)),
        );
        let id = channel_id.clone();
        menu = menu.item(
            MenuItem::new("删除频道")
                .key(format!("channel-menu-delete-{}", id))
                .danger(true)
                .on_select(move |s: &mut UiState| s.request_delete_channel(&id)),
        );
    }
    let trigger_el = menu.build(k, layer);

    let header = row()
        .key(format!("channel-header-{}", channel_id))
        .w_full()
        .center_y()
        .gap(4.0)
        .child(open_area)
        .child(trigger_el);

    let mut members_col = col()
        .key(format!("channel-members-{}", channel_id))
        .w_full()
        .gap(4.0);
    for member in &realtime_members {
        members_col = members_col.child(if joined {
            joined_member_row(member, s, k)
        } else {
            row()
                .key(format!("channel-{}-member-{}", channel_id, member.identity))
                .w_full()
                .h(34.0)
                .px(4.0)
                .center_y()
                .child(
                    text(member.name.clone())
                        .key(format!(
                            "channel-{}-member-name-{}",
                            channel_id, member.identity
                        ))
                        .font(k.ty.small)
                        .color(c.text_muted),
                )
        });
    }

    let id_double = channel_id.clone();
    let mut card = col()
        .key(format!("channel-{}", channel_id))
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(6.0)
        .radius(k.radius.md)
        .border(1.0, if joined { c.bg_accent } else { c.border_base })
        .fill(if joined { c.layer_03 } else { c.layer_02 })
        .on_double_press(move |s: &mut UiState| s.join_channel(&id_double))
        .child(header);
    if joined {
        if let Some(shares) = build_channel_shares(s, k) {
            card = card.child(shares);
        }
    }
    if !realtime_members.is_empty() {
        card = card.child(members_col);
    }
    card
}

fn build_channel_shares(s: &UiState, k: &Kit) -> Option<El> {
    let c = &k.c;
    let has_local = s.screen_share.local_share.is_some();
    let has_remote = !s.screen_share.shares.is_empty();
    if !has_local && !has_remote {
        return None;
    }
    let mut list = col().key("share-list").w_full().gap(4.0);
    if let Some(local) = &s.screen_share.local_share {
        let mut row_content = row()
            .key("share-local-item")
            .grow(1.0)
            .center_y()
            .gap(6.0)
            .child(rune::icon(&SCREEN_SHARE, 16.0).color(c.text_base))
            .child(
                text(if s.nickname.is_empty() {
                    "我".to_string()
                } else {
                    s.nickname.clone()
                })
                .key("share-local-name")
                .font(k.ty.small_medium)
                .color(c.text_base)
                .grow(1.0)
                .truncate(),
            );
        if !local.system_audio_available {
            row_content = row_content.child(
                text("系统声音不可用")
                    .key("share-local-audio-unavailable")
                    .font(k.ty.small)
                    .color(c.warning.fg),
            );
        }
        row_content = row_content.child(
            text("共享中")
                .key("share-local-status")
                .font(k.ty.small)
                .color(c.success.fg),
        );
        list = list.child(
            row()
                .key("share-local")
                .w_full()
                .px(6.0)
                .py(4.0)
                .radius(k.radius.sm)
                .border(1.0, c.success.fg)
                .fill(c.layer_02)
                .center_y()
                .gap(4.0)
                .child(row_content)
                .child(
                    IconButton::new(&CLOSE)
                        .variant(IconButtonVariant::GhostMuted)
                        .side(22.0)
                        .label("停止共享")
                        .on_press(|s: &mut UiState| s.stop_sharing())
                        .build(k)
                        .key("share-local-stop"),
                ),
        );
    }
    for share in &s.screen_share.shares {
        let stream_id = share.stream_id.clone();
        let selected = s
            .screen_share
            .watch
            .as_ref()
            .is_some_and(|w| w.stream_id == share.stream_id && w.phase.is_active());
        let failed = s.share_failed_stream.as_deref() == Some(share.stream_id.as_str());
        let mut item_content = row()
            .key(format!("share-item-{}", share.stream_id))
            .grow(1.0)
            .center_y()
            .gap(6.0)
            .role("button")
            .help(share.publisher_name.clone())
            .child(
                rune::icon(&SCREEN_SHARE, 16.0)
                    .key(format!("share-item-icon-{}", share.stream_id))
                    .color(if selected { c.bg_accent } else { c.text_muted }),
            )
            .child(
                text(share.publisher_name.clone())
                    .key(format!("share-item-name-{}", share.stream_id))
                    .font(k.ty.small_medium)
                    .color(c.text_base)
                    .grow(1.0)
                    .truncate(),
            );
        if failed {
            item_content = item_content.child(
                text("连接失败")
                    .key(format!("share-failed-{}", share.stream_id))
                    .font(k.ty.small)
                    .color(c.danger.fg),
            );
        } else if selected {
            item_content = item_content.child(
                text("观看中")
                    .key(format!("share-watching-{}", share.stream_id))
                    .font(k.ty.small)
                    .color(c.bg_accent),
            );
        }
        let id_click = stream_id.clone();
        let item_content = item_content.on_press(move |s: &mut UiState, tx: &mut rune::Tx| {
            s.toggle_watch_share(&id_click);
            s.sync_share_window(tx);
        });
        let mut row_el = row()
            .key(format!("share-row-{}", stream_id))
            .w_full()
            .px(6.0)
            .py(4.0)
            .radius(k.radius.sm)
            .border(
                1.0,
                if selected {
                    c.bg_accent
                } else if failed {
                    c.danger.border
                } else {
                    c.border_base
                },
            )
            .fill(c.layer_02)
            .center_y()
            .gap(4.0)
            .child(item_content);
        if failed {
            row_el = row_el.child(
                IconButton::new(&RETRY)
                    .variant(IconButtonVariant::GhostMuted)
                    .side(22.0)
                    .label("重试")
                    .on_press(|s: &mut UiState, tx: &mut rune::Tx| {
                        s.retry_watch();
                        s.sync_share_window(tx);
                    })
                    .build(k)
                    .key(format!("share-retry-{}", stream_id)),
            );
        } else if selected {
            row_el = row_el.child(
                IconButton::new(&CLOSE)
                    .variant(IconButtonVariant::GhostMuted)
                    .side(22.0)
                    .label("停止观看")
                    .on_press(|s: &mut UiState, tx: &mut rune::Tx| {
                        s.stop_watching();
                        s.sync_share_window(tx);
                    })
                    .build(k)
                    .key(format!("share-stop-{}", stream_id)),
            );
        }
        list = list.child(row_el);
    }
    Some(list)
}

fn joined_member_row(m: &Member, s: &UiState, k: &Kit) -> El {
    let c = &k.c;
    let speaking = m.speaking;
    let mut content = row()
        .w_full()
        .h(34.0)
        .gap(6.0)
        .center_y()
        .child(
            text(m.name.clone())
                .key(format!("member-name-{}", m.identity))
                .font(k.ty.small_medium)
                .color(c.text_base)
                .grow(1.0)
                .truncate(),
        );
    if m.muted {
        content = content.child(muted_member_icon(
            k,
            &format!("member-muted-{}", m.identity),
        ));
    }
    if m.is_local {
        content = content.child(
            el()
                .size(22.0, 22.0)
                .center()
                .child(
                    el()
                        .key(format!("member-me-{}", m.identity))
                        .h(18.0)
                        .px(5.0)
                        .radius(k.radius.sm)
                        .fill(c.bg_accent)
                        .center()
                        .child(
                            text("我")
                                .font(k.ty.small_medium)
                                .color(c.text_contrast),
                        ),
                ),
        );
    }
    if !m.is_local {
        let id = m.identity.clone();
        let volume_btn = IconButton::new(&SPEAKER)
            .variant(IconButtonVariant::GhostMuted)
            .side(22.0)
            .label("成员音量")
            .on_press(move |s: &mut UiState| s.toggle_volume_panel(&id))
            .build(k)
            .key(format!("member-volume-btn-{}", m.identity));
        content = content.child(volume_btn);
    }

    let mut container = col()
        .key(format!("member-{}", m.identity))
        .w_full()
        .px(8.0)
        .radius(k.radius.sm)
        .border(1.0, if speaking { c.success.fg } else { c.border_base })
        .fill(c.layer_02)
        .help(if speaking { "正在说话" } else { "成员" })
        .child(content);

    if !m.is_local && s.volume_panel_member.as_deref() == Some(m.identity.as_str()) {
        let volume = s.member_volume(&m.identity);
        let id = m.identity.clone();
        let slider = Slider::new(format!("member-volume-slider-{}", m.identity), volume as f32)
            .range(0.0..=200.0)
            .step(10.0)
            .label("成员音量")
            .hide_label()
            .fill()
            .value_text(format!("{volume}%"))
            .on_change(move |s: &mut UiState, value, _| {
                s.set_member_volume(&id, value.round() as u8);
            })
            .build(k);
        container = container.child(
            row()
                .key(format!("member-volume-panel-{}", m.identity))
                .w_full()
                .center_y()
                .gap(6.0)
                .pb(6.0)
                .child(slider)
                .child(
                    text(format!("{volume}%"))
                        .key(format!("member-volume-value-{}", m.identity))
                        .font(k.ty.small)
                        .color(c.text_muted),
                ),
        );
    }
    container
}

fn build_footer(s: &UiState, k: &Kit) -> El {
    let c = &k.c;
    let joined = s.is_joined();
    let reconnecting = s.is_reconnecting();
    let quality = s.connection_quality();

    let signal = signal_bars(quality, reconnecting, joined, k, "connection-quality");

    let nickname = text(if s.nickname.is_empty() { "—" } else { &s.nickname })
        .key("footer-nickname")
        .font(k.ty.ui_medium)
        .color(c.text_base)
        .grow(1.0)
        .truncate();
    let top = row()
        .key("footer-top")
        .w_full()
        .center_y()
        .gap(8.0)
        .child(nickname)
        .child(signal);

    let master_slider = Slider::new("master-volume-slider", s.master_volume as f32)
        .range(0.0..=100.0)
        .step(5.0)
        .label("整体音量")
        .hide_label()
        .fill()
        .value_text(format!("{}%", s.master_volume))
        .on_change(|s: &mut UiState, value, _| s.set_master_volume(value.round() as u8))
        .build(k);
    let volume_row = row()
        .key("footer-volume")
        .w_full()
        .center_y()
        .gap(8.0)
        .child(rune::icon(&HEADPHONES, 16.0).color(c.icon_muted))
        .child(master_slider)
        .child(
            text(format!("{}%", s.master_volume))
                .key("master-volume-value")
                .font(k.ty.small)
                .color(c.text_muted),
        );

    let level = display_level(s);
    let mic_icon = mic_state_icon(s.local_muted, joined, k, "footer-mic-icon");
    let mic_button = el()
        .key("footer-mute")
        .px(6.0)
        .py(4.0)
        .radius(k.radius.md)
        .border(1.0, if s.local_muted { c.danger.border } else { c.border_base })
        .fill(if s.local_muted { c.danger.bg } else { c.layer_02 })
        .role("button")
        .disabled(!joined)
        .help(if s.local_muted { "取消静音" } else { "静音" })
        .on_press(|s: &mut UiState| s.toggle_mute())
        .child(mic_icon);
    let meter = level_bar(level, s.local_muted, joined, k, "footer-mic-level");
    let mic_group = row()
        .key("footer-mic-group")
        .center_y()
        .gap(8.0)
        .child(mic_button)
        .child(meter);

    let sharing = s.is_sharing_local();
    let share_button = IconButton::new(&SCREEN_SHARE)
        .variant(IconButtonVariant::GhostMuted)
        .side(34.0)
        .label(if sharing { "停止共享" } else { "屏幕共享" })
        .disabled(!joined)
        .on_press(|s: &mut UiState, tx: &mut rune::Tx| {
            s.toggle_share_button();
            s.sync_share_window(tx);
        })
        .build(k)
        .key("footer-share");

    let leave_button = IconButton::new(&EXIT)
        .variant(IconButtonVariant::GhostDanger)
        .side(34.0)
        .label("离开")
        .disabled(!joined)
        .on_press(|s: &mut UiState| s.leave_voice())
        .build(k)
        .key("footer-leave");

    let mut controls = row()
        .key("footer-controls")
        .w_full()
        .center_y()
        .gap(8.0)
        .child(mic_group)
        .child(el().grow(1.0))
        .child(share_button);
    if sharing {
        controls = controls.child(
            text("共享中")
                .key("footer-share-active")
                .font(k.ty.small)
                .color(c.success.fg),
        );
    }
    let controls = controls.child(leave_button);

    col()
        .key("footer")
        .w_full()
        .gap(6.0)
        .px(14.0)
        .py(8.0)
        .fill(c.layer_02)
        .border(1.0, c.border_base)
        .child(top)
        .child(volume_row)
        .child(controls)
}

fn build_share_stage(s: &UiState, k: &Kit) -> El {
    let c = &k.c;
    let Some(watch) = s.screen_share.watch.as_ref() else {
        return col().key("share-stage").grow(1.0).h_full();
    };
    let publisher_id = watch.publisher_id.clone();
    let volume = s.share_volume(&publisher_id);

    let top = row()
        .key("share-stage-top")
        .w_full()
        .center_y()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .child(
            text(watch.publisher_name.clone())
                .key("share-publisher-name")
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0)
                .truncate(),
        )
        .child(
            IconButton::new(if s.share_fullscreen {
                &MINIMIZE
            } else {
                &MAXIMIZE
            })
            .variant(IconButtonVariant::GhostMuted)
            .side(30.0)
            .label(if s.share_fullscreen {
                "退出全屏"
            } else {
                "全屏"
            })
            .on_press(|s: &mut UiState, tx: &mut rune::Tx| s.toggle_share_fullscreen(tx))
            .build(k)
            .key("share-fullscreen"),
        )
        .child(
            IconButton::new(&CLOSE)
                .variant(IconButtonVariant::GhostDanger)
                .side(30.0)
                .label("停止观看")
                .on_press(|s: &mut UiState, tx: &mut rune::Tx| {
                    s.stop_watching();
                    s.sync_share_window(tx);
                })
                .build(k)
                .key("share-stop-watching"),
        );

    let mut video_area = col()
        .key("share-video-area")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center();
    match &watch.phase {
        WatchPhase::Connecting => {
            video_area = video_area.child(
                text("连接中…")
                    .key("share-status-connecting")
                    .font(k.ty.ui_medium)
                    .color(c.text_muted),
            );
        }
        WatchPhase::Connected => {
            video_area = video_area.child(
                el().key("share-video-surface")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .native_surface(&s.share_surface, SurfaceFit::Fit),
            );
        }
        WatchPhase::Failed(_) => {
            video_area = video_area.child(
                text("连接失败")
                    .key("share-status-failed")
                    .font(k.ty.ui_medium)
                    .color(c.danger.fg),
            );
        }
    }
    if !watch.system_audio_available {
        video_area = video_area.child(
            text("系统声音不可用")
                .key("share-audio-unavailable")
                .font(k.ty.small)
                .color(c.warning.fg),
        );
    }

    let volume_icon = if volume == 0 { &MUTE } else { &SPEAKER };
    let publisher_for_slider = publisher_id.clone();
    let slider = Slider::new("share-volume-slider", volume as f32)
        .range(0.0..=200.0)
        .step(10.0)
        .label("共享音量")
        .hide_label()
        .fill()
        .value_text(format!("{volume}%"))
        .on_change(move |s: &mut UiState, value, _| {
            let stepped = ((value / 10.0).round() * 10.0).clamp(0.0, 200.0) as u8;
            s.set_share_volume(&publisher_for_slider, stepped);
        })
        .build(k);
    let bottom = row()
        .key("share-volume-row")
        .w_full()
        .center_y()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .child(
            rune::icon(volume_icon, 16.0)
                .key(if volume == 0 {
                    "share-volume-icon-mute"
                } else {
                    "share-volume-icon"
                })
                .color(if volume == 0 { c.danger.fg } else { c.icon_muted }),
        )
        .child(slider)
        .child(
            text(format!("{volume}%"))
                .key("share-volume-value")
                .font(k.ty.small)
                .color(c.text_muted),
        );

    col()
        .key("share-stage")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(top)
        .child(video_area)
        .child(bottom)
}

fn build_share_picker(s: &UiState, k: &Kit, layer: &mut Vec<El>) {
    let c = &k.c;
    let Some(picker) = &s.share_picker else {
        return;
    };
    let mut content = col()
        .key("share-picker-body")
        .w_full()
        .gap(8.0);
    if picker.loading {
        content = content.child(
            text("加载中…")
                .key("share-picker-loading")
                .font(k.ty.small)
                .color(c.text_muted),
        );
    }
    if let Some(err) = &picker.error {
        content = content.child(
            text(err.clone())
                .key("share-picker-error")
                .font(k.ty.small)
                .color(c.danger.fg),
        );
    }
    let mut sources = col()
        .key("share-picker-sources")
        .w_full()
        .gap(4.0)
        .h(220.0)
        .scroll(ScrollSpec { stick_bottom: false });
    for source in &picker.sources {
        let selected = picker.selected_id.as_deref() == Some(source.id.as_str());
        let id = source.id.clone();
        let thumb = match &source.thumbnail {
            Some(pixels) => el()
                .key(format!("share-source-thumb-{}", source.id))
                .w(84.0)
                .h(48.0)
                .radius(k.radius.sm)
                .pixels_fit(pixels, SurfaceFit::Fit),
            None => el()
                .key(format!("share-source-thumb-placeholder-{}", source.id))
                .w(84.0)
                .h(48.0)
                .center()
                .radius(k.radius.sm)
                .fill(c.layer_03)
                .child(
                    rune::icon(
                        if source.is_window {
                            &APP_WINDOW
                        } else {
                            &MONITOR
                        },
                        18.0,
                    )
                    .color(c.text_faint),
                ),
        };
        sources = sources.child(
            row()
                .key(format!("share-source-{}", source.id))
                .w_full()
                .h(54.0)
                .px(6.0)
                .center_y()
                .gap(8.0)
                .radius(k.radius.sm)
                .border(1.0, if selected { c.bg_accent } else { c.border_base })
                .fill(if selected { c.layer_03 } else { c.layer_02 })
                .role("button")
                .help(source.title.clone())
                .on_press(move |s: &mut UiState| s.select_share_source(&id))
                .child(thumb)
                .child(
                    text(source.title.clone())
                        .key(format!("share-source-title-{}", source.id))
                        .font(k.ty.small_medium)
                        .color(c.text_base)
                        .grow(1.0)
                        .truncate(),
                ),
        );
    }
    content = content.child(sources);
    let audio_switch = Switch::new(picker.with_audio)
        .label("系统声音")
        .hide_label()
        .on_toggle(|s: &mut UiState| s.toggle_share_with_audio())
        .build(k)
        .key("share-picker-audio-switch")
        .help("系统声音");
    content = content.child(
        row()
            .key("share-picker-audio-row")
            .w_full()
            .center_y()
            .gap(8.0)
            .child(
                text("系统声音")
                    .font(k.ty.small)
                    .color(c.text_muted)
                    .grow(1.0),
            )
            .child(audio_switch),
    );
    let cancel = Button::new("取消")
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut UiState| s.cancel_share_picker())
        .build(k)
        .key("share-picker-cancel");
    let confirm = Button::new("共享")
        .variant(ButtonVariant::Submit)
        .disabled(picker.loading || picker.selected_source().is_none())
        .on_press(|s: &mut UiState| s.confirm_share_picker())
        .build(k)
        .key("share-picker-confirm");
    let footer = row()
        .w_full()
        .justify_end()
        .gap(8.0)
        .child(cancel)
        .child(confirm);
    Dialog::new("modal-share-picker", "屏幕共享")
        .open(true)
        .fit()
        .width(380.0)
        .close_button(false)
        .on_close(|s: &mut UiState| s.cancel_share_picker())
        .child(content)
        .footer(footer)
        .build(k, layer);
}

fn dialog_footer(k: &Kit, confirm_label: &str, danger: bool, submitting: bool) -> El {
    let cancel = Button::new("取消")
        .variant(ButtonVariant::Neutral)
        .disabled(submitting)
        .on_press(|s: &mut UiState| s.close_modal())
        .build(k)
        .key("modal-cancel");
    let variant = if danger {
        ButtonVariant::Danger
    } else {
        ButtonVariant::Submit
    };
    let confirm = Button::new(confirm_label)
        .variant(variant)
        .disabled(submitting)
        .on_press(|s: &mut UiState| s.confirm_current_modal())
        .build(k)
        .key("modal-confirm");
    row().w_full().justify_end().gap(8.0).child(cancel).child(confirm)
}

pub(crate) fn build_modal(s: &UiState, k: &Kit, layer: &mut Vec<El>) {
    let c = &k.c;
    let Some(modal) = &s.modal else {
        return;
    };
    let (key, title, content, footer): (String, String, El, El) = match modal {
        ModalState::AddDomain {
            name,
            invite,
            error,
            submitting,
        } => {
            let name_filled = !name.text.trim().is_empty();
            let invite_filled = !invite.text.trim().is_empty();
            let name_disabled = invite_filled || *submitting;
            let invite_disabled = name_filled || *submitting;
            let name_input = TextInput::new(name)
                .label("域名")
                .placeholder("输入域名")
                .width(None)
                .disabled(name_disabled)
                .on_edit(|s: &mut UiState| match &mut s.modal {
                    Some(ModalState::AddDomain { name, .. }) => name,
                    _ => unreachable!(),
                })
                .on_change(|s: &mut UiState, _| {
                    if let Some(ModalState::AddDomain { error, .. }) = &mut s.modal {
                        *error = None;
                    }
                })
                .build(k)
                .key("modal-domain-name");
            let invite_input = TextInput::new(invite)
                .label("邀请码")
                .placeholder("输入邀请码")
                .width(None)
                .disabled(invite_disabled)
                .on_edit(|s: &mut UiState| match &mut s.modal {
                    Some(ModalState::AddDomain { invite, .. }) => invite,
                    _ => unreachable!(),
                })
                .on_change(|s: &mut UiState, _| {
                    if let Some(ModalState::AddDomain { error, .. }) = &mut s.modal {
                        *error = None;
                    }
                })
                .build(k)
                .key("modal-invite-code");
            let mut content = col()
                .key("modal-add-domain-body")
                .w_full()
                .gap(8.0)
                .child(
                    col()
                        .key("modal-domain-name-field")
                        .w_full()
                        .gap(4.0)
                        .disabled(name_disabled)
                        .child(text("域名").font(k.ty.small_medium).color(c.text_muted))
                        .child(name_input),
                )
                .child(
                    col()
                        .key("modal-invite-code-field")
                        .w_full()
                        .gap(4.0)
                        .disabled(invite_disabled)
                        .child(text("邀请码").font(k.ty.small_medium).color(c.text_muted))
                        .child(invite_input),
                );
            if let Some(err) = error {
                content = content.child(text(err.clone()).font(k.ty.small).color(c.danger.fg));
            }
            let buttons = row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .child(
                    Button::new("取消")
                        .variant(ButtonVariant::Neutral)
                        .disabled(*submitting)
                        .on_press(|s: &mut UiState| s.close_modal())
                        .build(k)
                        .key("modal-cancel"),
                )
                .child(
                    Button::new("加入")
                        .variant(ButtonVariant::Neutral)
                        .disabled(*submitting || name_filled)
                        .on_press(|s: &mut UiState| s.submit_add_domain_join())
                        .build(k)
                        .key("modal-domain-join"),
                )
                .child(
                    Button::new("创建")
                        .variant(ButtonVariant::Submit)
                        .disabled(*submitting || invite_filled)
                        .on_press(|s: &mut UiState| s.submit_add_domain_create())
                        .build(k)
                        .key("modal-domain-create"),
                );
            (
                "modal-add-domain".to_string(),
                "创建或加入域".to_string(),
                content,
                buttons,
            )
        }
        ModalState::CreateChannel {
            name,
            error,
            submitting,
            ..
        } => {
            let state = &s.modal;
            let name_input = TextInput::new(name)
                .label("频道名")
                .width(None)
                .on_edit(|s: &mut UiState| match &mut s.modal {
                    Some(ModalState::CreateChannel { name, .. }) => name,
                    _ => unreachable!("创建频道弹层"),
                })
                .build(k)
                .key("modal-name");
            let _ = state;
            let mut content = col().w_full().gap(8.0).child(name_input);
            if let Some(err) = error {
                content = content.child(text(err.clone()).font(k.ty.small).color(c.danger.fg));
            }
            (
                "modal-create-channel".to_string(),
                "新建频道".to_string(),
                content,
                dialog_footer(k, "创建", false, *submitting),
            )
        }
        ModalState::RenameDomain { name, error, submitting, .. } => {
            let name_input = TextInput::new(name)
                .label("域名")
                .width(None)
                .on_edit(|s: &mut UiState| match &mut s.modal {
                    Some(ModalState::RenameDomain { name, .. }) => name,
                    _ => unreachable!("重命名域弹层"),
                })
                .build(k)
                .key("modal-name");
            let mut content = col().w_full().gap(8.0).child(name_input);
            if let Some(err) = error {
                content = content.child(text(err.clone()).font(k.ty.small).color(c.danger.fg));
            }
            (
                "modal-rename-domain".to_string(),
                "重命名域".to_string(),
                content,
                dialog_footer(k, "保存", false, *submitting),
            )
        }
        ModalState::RenameChannel { name, error, submitting, .. } => {
            let name_input = TextInput::new(name)
                .label("频道名")
                .width(None)
                .on_edit(|s: &mut UiState| match &mut s.modal {
                    Some(ModalState::RenameChannel { name, .. }) => name,
                    _ => unreachable!("重命名频道弹层"),
                })
                .build(k)
                .key("modal-name");
            let mut content = col().w_full().gap(8.0).child(name_input);
            if let Some(err) = error {
                content = content.child(text(err.clone()).font(k.ty.small).color(c.danger.fg));
            }
            (
                "modal-rename-channel".to_string(),
                "重命名频道".to_string(),
                content,
                dialog_footer(k, "保存", false, *submitting),
            )
        }
        ModalState::Confirm {
            action,
            error,
            submitting,
        } => {
            let (title, confirm_label) = match action {
                ConfirmAction::DeleteChannel { .. } => ("删除频道？", "删除"),
                ConfirmAction::DeleteDomain { .. } => ("删除域？", "删除"),
                ConfirmAction::LeaveDomain { .. } => ("退出域？", "退出"),
                ConfirmAction::RotateInvite { .. } => ("重置邀请码？", "重置"),
                ConfirmAction::ResetIdentity => ("重置本机身份？", "重置"),
            };
            let mut content = col().key("modal-confirm-body").w_full().gap(6.0);
            if let Some(err) = error {
                content = content.child(text(err.clone()).font(k.ty.small).color(c.danger.fg));
            }
            (
                "modal-confirm".to_string(),
                title.to_string(),
                content,
                dialog_footer(k, confirm_label, true, *submitting),
            )
        }
    };

    Dialog::new(key, title)
        .open(true)
        .fit()
        .width(300.0)
        .close_button(false)
        .on_close(|s: &mut UiState| s.close_modal())
        .child(content)
        .footer(footer)
        .build(k, layer);
}

impl UiState {
    /// 弹层确认按钮统一入口（根据当前弹层类型分发）。
    pub fn confirm_current_modal(&mut self) {
        match &self.modal {
            Some(ModalState::CreateChannel { .. }) => self.submit_create_channel(),
            Some(ModalState::RenameDomain { .. }) => self.submit_rename_domain(),
            Some(ModalState::RenameChannel { .. }) => self.submit_rename_channel(),
            Some(ModalState::Confirm { .. }) => self.confirm_modal(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ApiError;
    use crate::clipboard::MemoryClipboard;
    use crate::session::runner::SessionEvent;
    use crate::session::snapshot::{ConnectionQuality, ConnectionState};
    use crate::ui::icons::{SignalColor, signal_visual};
    use crate::ui::state::{
        Page, WARN_DENOISE_UNAVAILABLE, WARN_MIC_UNAVAILABLE,
        WARN_OUTPUT_UNAVAILABLE, WARN_RECONNECTING, fake_session,
    };
    use crate::ui::SCENES;
    use rune::a11y::{Action, ActionData};
    use rune::{Env, Runtime};

    const SIZE: (f32, f32) = (420.0, 640.0);

    fn runtime(mut state: UiState) -> Runtime<UiState> {
        if state.token_base == crate::ui::state::default_token_url() {
            state.token_base = "http://127.0.0.1:1".to_string();
        }
        runtime_with_size(state, SIZE)
    }

    fn runtime_with_size(mut state: UiState, size: (f32, f32)) -> Runtime<UiState> {
        if state.token_base == crate::ui::state::default_token_url() {
            state.token_base = "http://127.0.0.1:1".to_string();
        }
        let mut rt = Runtime::new(state, crate::ui::view, size, Env::new(true, 1.0));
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

    fn click(rt: &mut Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("找不到元素 {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn double_click(rt: &mut Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("找不到元素 {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn a11y_text(rt: &Runtime<UiState>) -> String {
        rt.accessibility_json().to_string()
    }

    fn member_snapshot(channel: &str, speaking_remote: bool, muted_local: bool, level: f32) -> crate::session::snapshot::RoomSnapshot {
        let members = vec![
            crate::ui::state::member("u1", "小明", true, muted_local, false),
            crate::ui::state::member("u2", "阿强", false, false, speaking_remote),
            crate::ui::state::member("u3", "小美", false, true, false),
        ];
        let mut snap = crate::ui::state::snapshot_with_quality(
            channel,
            ConnectionState::Connected,
            ConnectionQuality::Excellent,
            members,
        );
        snap.meter_db = crate::ui::state::dbfs_from_level(level);
        snap
    }

    #[test]
    fn home_channels_renders_two_columns_avatars_channels_and_members() {
        let rt = runtime_scene("home-channels");
        for key in [
            "main-page",
            "main-rail",
            "domain-rail-list",
            "domain-avatar-d1",
            "domain-avatar-d2",
            "domain-menu-btn-d1",
            "add-domain-btn",
            "open-settings",
            "domain-header",
            "domain-title",
            "channel-list",
            "channel-c1",
            "channel-c2",
            "footer",
            "footer-nickname",
            "connection-quality",
            "master-volume-slider",
            "footer-mute",
            "footer-leave",
        ] {
            assert!(has_key(&rt, key), "主页面缺少元素 {key}");
        }
        let tree = a11y_text(&rt);
        for needle in ["开", "N", "开黑基地", "大厅", "二队", "阿强", "小美", "小明"] {
            assert!(tree.contains(needle), "主页面缺少 {needle}: {tree}");
        }
        // 未加入频道不显示实时说话/静音状态与成员音量入口
        assert!(!has_key(&rt, "member-muted-u3"));
        assert!(!has_key(&rt, "member-volume-btn-u2"));
        assert!(!tree.contains("说话中"));
        assert!(!tree.contains("双击"));
        // 空频道不显示横条占位
        assert!(!has_key(&rt, "channel-empty-c2"), "没人的频道不应显示横条");
        assert!(!has_key(&rt, "channel-c2-member-u2"));
        // 普通成员看不到邀请码与新建频道；右栏不放创建/加入域，左栏域头像不带三点
        assert!(!has_key(&rt, "invite-code"));
        assert!(!has_key(&rt, "create-channel-btn"));
        assert!(!has_key(&rt, "add-domain-inline"));
        assert!(!has_key(&rt, "domain-menu-btn-d2"));
        // 成员的 item 高度一致
        let h1 = find_el(&rt, "channel-c1-member-u2").rect[3];
        let h2 = find_el(&rt, "channel-c1-member-u3").rect[3];
        assert!((h1 - h2).abs() < 0.01, "成员 item 高度应一致：{h1} vs {h2}");
    }

    #[test]
    fn owner_home_actions_live_in_domain_header_menu() {
        let mut rt = runtime_scene("home-owner");
        // 邀请码与新建频道不在 header 常驻显示
        assert!(!has_key(&rt, "invite-code"));
        assert!(!has_key(&rt, "create-channel-btn"));
        assert!(!has_key(&rt, "add-domain-inline"));
        // 三点在右侧域 header 内
        assert!(has_key(&rt, "domain-menu-btn-d1"));
        let title = find_el(&rt, "domain-title");
        let menu_btn = find_el(&rt, "domain-menu-btn-d1");
        assert!(
            menu_btn.rect[0] > title.rect[0],
            "域三点菜单应在右侧 header 标题之后"
        );
        click(&mut rt, "domain-menu-btn-d1");
        assert!(rt.state.is_domain_menu_open("d1"));
        assert!(has_key(&rt, "domain-menu-create-channel-d1"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("INV8K2"), "邀请码应显示在域菜单中：{tree}");
        assert!(tree.contains("邀请码"));
    }

    #[test]
    fn domain_avatar_click_switches_selected_domain() {
        let mut rt = runtime_scene("home-channels");
        click(&mut rt, "domain-avatar-d2");
        assert_eq!(rt.state.selected_domain_id.as_deref(), Some("d2"));
    }

    #[test]
    fn domain_three_dot_menu_permissions_and_no_switch_or_join() {
        // 普通成员域菜单
        let mut rt = runtime_scene("home-channels");
        click(&mut rt, "domain-menu-btn-d1");
        assert!(rt.state.is_domain_menu_open("d1"));
        assert_eq!(rt.state.selected_domain_id.as_deref(), Some("d1"));
        assert!(!rt.state.is_joining());
        for key in ["domain-menu-copy-name-d1", "domain-menu-leave-d1"] {
            assert!(has_key(&rt, key), "成员域菜单缺少 {key}");
        }
        for key in [
            "domain-menu-create-channel-d1",
            "domain-menu-rename-d1",
            "domain-menu-copy-invite-d1",
            "domain-menu-rotate-invite-d1",
            "domain-menu-delete-d1",
        ] {
            assert!(!has_key(&rt, key), "成员不应看到 {key}");
        }
        // 打开另一个菜单时互斥：模态菜单先拦截外部点击，旧菜单关闭，最多只剩新菜单或全关
        click(&mut rt, "channel-menu-btn-c1");
        assert!(!rt.state.is_domain_menu_open("d1"));
        if !rt.state.is_channel_menu_open("c1") {
            click(&mut rt, "channel-menu-btn-c1");
        }
        assert!(rt.state.is_channel_menu_open("c1"));
        // 关闭
        rt.update(|s, _| s.close_menu());
        rt.invalidate();
        rt.frame(0.0);
        assert!(!has_key(&rt, "channel-menu-join-c1"));

        // 域主域菜单
        let mut rt = runtime_scene("home-owner");
        click(&mut rt, "domain-menu-btn-d1");
        for key in [
            "domain-menu-create-channel-d1",
            "domain-menu-rename-d1",
            "domain-menu-copy-invite-d1",
            "domain-menu-rotate-invite-d1",
            "domain-menu-delete-d1",
        ] {
            assert!(has_key(&rt, key), "域主域菜单缺少 {key}");
        }
        assert!(!has_key(&rt, "domain-menu-leave-d1"));
        assert!(!has_key(&rt, "domain-menu-copy-name-d1"));
    }

    #[test]
    fn channel_menu_join_leave_copy_and_owner_items() {
        let mut rt = runtime_scene("home-channels");
        click(&mut rt, "channel-menu-btn-c1");
        assert!(rt.state.is_channel_menu_open("c1"));
        for key in ["channel-menu-join-c1", "channel-menu-copy-c1"] {
            assert!(has_key(&rt, key), "频道菜单缺少 {key}");
        }
        assert!(!has_key(&rt, "channel-menu-leave-c1"));
        assert!(!has_key(&rt, "channel-menu-rename-c1"));
        assert!(!has_key(&rt, "channel-menu-delete-c1"));
        // 选择“加入频道”只加入，不切页
        click(&mut rt, "channel-menu-join-c1");
        assert!(rt.state.is_joining());
        assert_eq!(rt.state.page, Page::Main);
        assert!(rt.state.is_channel_menu_open("c1") == false);

        // 域主频道菜单额外有重命名、删除；当前频道显示离开
        let mut rt = runtime_scene("home-owner");
        rt.state.session = Some(fake_session());
        rt.state.apply_snapshot(member_snapshot("c1", false, false, 0.0));
        rt.invalidate();
        rt.frame(0.0);
        click(&mut rt, "channel-menu-btn-c1");
        assert!(has_key(&rt, "channel-menu-leave-c1"));
        assert!(!has_key(&rt, "channel-menu-join-c1"));
        assert!(has_key(&rt, "channel-menu-rename-c1"));
        assert!(has_key(&rt, "channel-menu-delete-c1"));
    }

    #[test]
    fn double_click_channel_joins_and_stays_on_main() {
        let mut rt = runtime_scene("home-channels");
        // 单击不加入
        click(&mut rt, "channel-open-c2");
        assert!(!rt.state.is_joining());
        double_click(&mut rt, "channel-open-c2");
        assert!(rt.state.is_joining(), "双击频道应进入加入中");
        assert_eq!(rt.state.joining_channel_id.as_deref(), Some("c2"));
        assert_eq!(rt.state.page, Page::Main);
        // 加入中重复双击不改变目标
        let mut rt2 = runtime_scene("home-channels");
        rt2.state.joining_channel_id = Some("c1".into());
        rt2.invalidate();
        rt2.frame(0.0);
        double_click(&mut rt2, "channel-open-c2");
        assert_eq!(rt2.state.joining_channel_id.as_deref(), Some("c1"));

        // 卡片下方成员区域/空白区域双击同样进入频道
        let mut rt3 = runtime_scene("home-channels");
        let card = find_el(&rt3, "channel-c1");
        let x = card.rect[0] + card.rect[2] * 0.5;
        let y = card.rect[1] + card.rect[3] - 4.0;
        rt3.pointer_down(x, y);
        rt3.pointer_up(x, y);
        rt3.frame(0.0);
        rt3.pointer_down(x, y);
        rt3.pointer_up(x, y);
        rt3.frame(0.0);
        assert_eq!(
            rt3.state.joining_channel_id.as_deref(),
            Some("c1"),
            "双击频道卡片任意区域都应加入"
        );
    }

    #[test]
    fn local_muted_icon_precedes_me_badge_and_aligns_with_remote_muted() {
        let rt = runtime_scene("home-muted");
        let local_muted = find_el(&rt, "member-muted-u1");
        let me = find_el(&rt, "member-me-u1");
        let remote_muted = find_el(&rt, "member-muted-u3");
        let remote_speaker = find_el(&rt, "member-volume-btn-u2");
        assert!(
            local_muted.rect[0] < me.rect[0],
            "本机静音图标应位于“我”左侧"
        );
        let local_cx = local_muted.rect[0] + local_muted.rect[2] * 0.5;
        let remote_cx = remote_muted.rect[0] + remote_muted.rect[2] * 0.5;
        assert!(
            (local_cx - remote_cx).abs() < 0.6,
            "本机与远端静音图标应垂直对齐：{local_cx} vs {remote_cx}"
        );
        let me_cx = me.rect[0] + me.rect[2] * 0.5;
        let spk_cx = remote_speaker.rect[0] + remote_speaker.rect[2] * 0.5;
        assert!(
            (me_cx - spk_cx).abs() < 0.6,
            "“我”与喇叭图标应垂直对齐：{me_cx} vs {spk_cx}"
        );
    }

    #[test]
    fn footer_signal_bars_quality_colors_and_disabled_states() {
        // 映射函数
        assert_eq!(signal_visual(ConnectionQuality::Excellent, false, true).bars, 4);
        assert_eq!(signal_visual(ConnectionQuality::Excellent, false, true).color, SignalColor::Green);
        assert_eq!(signal_visual(ConnectionQuality::Good, false, true).bars, 3);
        assert_eq!(signal_visual(ConnectionQuality::Poor, false, true).bars, 2);
        assert_eq!(signal_visual(ConnectionQuality::Lost, false, true).bars, 1);
        assert_eq!(signal_visual(ConnectionQuality::Lost, false, true).color, SignalColor::Red);
        assert_eq!(signal_visual(ConnectionQuality::Unknown, false, false).bars, 0);
        assert_eq!(signal_visual(ConnectionQuality::Unknown, false, false).label, "未连接");
        assert_eq!(signal_visual(ConnectionQuality::Excellent, true, true).bars, 2);
        assert_eq!(signal_visual(ConnectionQuality::Excellent, true, true).label, "重连中");

        // 未加入：灰色空闲、静音/离开禁用
        let rt = runtime_scene("home-channels");
        let tree = a11y_text(&rt);
        assert!(tree.contains("未连接"));
        assert!(!tree.contains("优秀"));
        assert!(find_el(&rt, "footer-leave").disabled, "未加入离开按钮禁用");
        let mute = find_el(&rt, "footer-mute");
        assert!(mute.disabled, "未加入静音键禁用");
        assert_eq!(find_el(&rt, "footer-mic-level-fill").rect[2], 0.0);
        assert!(has_key(&rt, "footer-mic-icon-mic"));
        assert!(!has_key(&rt, "footer-mic-icon-slash"));
        for i in 0..4 {
            assert!(has_key(&rt, &format!("connection-quality-bar-{i}")));
        }

        // 良好：3 格青绿色，第 4 格灰色
        let mut state = UiState::default();
        crate::ui::scene_home_in_voice(&mut state);
        state.apply_snapshot(crate::ui::state::snapshot_with_quality(
            "c1",
            ConnectionState::Connected,
            ConnectionQuality::Good,
            vec![crate::ui::state::member("u1", "小明", true, false, false)],
        ));
        let rt = runtime(state);
        let active = find_el(&rt, "connection-quality-bar-2").fill;
        let inactive = find_el(&rt, "connection-quality-bar-3").fill;
        assert_ne!(active, inactive, "激活柱条与灰色柱条颜色不同");
        assert!(a11y_text(&rt).contains("良好"));

        // 重连中：橙色 2 格
        let rt = runtime_scene("home-reconnecting");
        assert!(a11y_text(&rt).contains("重连中"));
        let active = find_el(&rt, "connection-quality-bar-1").fill;
        let inactive = find_el(&rt, "connection-quality-bar-2").fill;
        assert_ne!(active, inactive);
    }

    #[test]
    fn footer_mic_level_bar_and_mute_leave_controls() {
        let rt = runtime_scene("home-speaking");
        let fill = find_el(&rt, "footer-mic-level-fill");
        assert!(
            (fill.rect[2] - 0.72 * 72.0).abs() < 0.6,
            "电平横条宽度应随电平变化：{}",
            fill.rect[2]
        );
        assert!(has_key(&rt, "footer-mic-icon-mic"));
        assert!(!has_key(&rt, "footer-mic-icon-slash"));
        assert!(a11y_text(&rt).contains("阿强") || a11y_text(&rt).contains("小明"));
        // 静音按钮点击立即切换并归零电平条
        let mut rt = rt;
        click(&mut rt, "footer-mute");
        assert!(rt.state.local_muted);
        rt.invalidate();
        rt.settle_all();
        rt.frame(0.0);
        assert_eq!(find_el(&rt, "footer-mic-level-fill").rect[2], 0.0);
        assert!(has_key(&rt, "footer-mic-icon-slash"));
        assert!(!has_key(&rt, "footer-mic-icon-mic"));
        click(&mut rt, "footer-mute");
        assert!(!rt.state.local_muted);

        // 静音场景
        let rt = runtime_scene("home-muted");
        assert_eq!(find_el(&rt, "footer-mic-level-fill").rect[2], 0.0);
        assert!(has_key(&rt, "footer-mic-icon-slash"));
        assert!(a11y_text(&rt).contains("小明"));
        // 已加入：离开可用
        assert!(!find_el(&rt, "footer-leave").disabled);
    }

    #[test]
    fn master_volume_slider_and_value() {
        let mut state = UiState::default();
        crate::ui::scene_home_in_voice(&mut state);
        let mut rt = runtime(state);
        assert_eq!(rt.state.master_volume, 100);
        assert!(rt.accessibility_action(
            "master-volume-slider",
            Action::SetValue,
            Some(ActionData::NumericValue(35.0)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.master_volume, 35);
        assert!(a11y_text(&rt).contains("35%"));
        // 新语音会话恢复默认 100（通过 Ended 路径）
        rt.state.session = Some(fake_session());
        rt.state.apply_session_event(SessionEvent::Ended(crate::session::runner::EndReason::Left));
        assert_eq!(rt.state.master_volume, 100);
    }

    #[test]
    fn joined_members_speaking_muted_and_volume_ui() {
        let mut state = UiState::default();
        crate::ui::scene_home_speaking(&mut state);
        let prefs_root = std::env::temp_dir().join(format!("nbspeak-main-ui-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefs_root);
        state.set_prefs_root(prefs_root.clone());
        let mut rt = runtime(state);
        // 说话高亮来自快照活跃说话人集合：仅边框变绿，底色不变且无省略号提示
        assert!(!has_key(&rt, "member-speaking-u2"));
        assert!(!has_key(&rt, "member-speaking-u1"));
        let speaking = find_el(&rt, "member-u2");
        let idle = find_el(&rt, "member-u3");
        assert_ne!(speaking.border_color, idle.border_color, "说话成员边框应高亮");
        assert_eq!(speaking.fill, idle.fill, "说话成员不改变整行底色");
        // 本机“我”、静音标记
        assert!(has_key(&rt, "member-me-u1"));
        assert!(has_key(&rt, "member-muted-u3"));
        assert!(!has_key(&rt, "member-volume-btn-u1"), "本机无成员音量");
        assert!(has_key(&rt, "member-volume-btn-u2"));
        // 所有成员 item 高度一致；“我”与喇叭图标垂直对齐（同一右侧槽位居中）
        let h1 = find_el(&rt, "member-u1").rect[3];
        let h2 = find_el(&rt, "member-u2").rect[3];
        let h3 = find_el(&rt, "member-u3").rect[3];
        assert!(
            (h1 - h2).abs() < 0.01 && (h2 - h3).abs() < 0.01,
            "成员 item 高度应一致：{h1}, {h2}, {h3}"
        );
        let me = find_el(&rt, "member-me-u1");
        let spk = find_el(&rt, "member-volume-btn-u2");
        let me_cx = me.rect[0] + me.rect[2] * 0.5;
        let spk_cx = spk.rect[0] + spk.rect[2] * 0.5;
        assert!(
            (me_cx - spk_cx).abs() < 0.6,
            "“我”与喇叭图标应垂直对齐：{me_cx} vs {spk_cx}"
        );
        // 展开远端成员音量面板
        click(&mut rt, "member-volume-btn-u2");
        assert_eq!(rt.state.volume_panel_member.as_deref(), Some("u2"));
        assert!(has_key(&rt, "member-volume-slider-u2"));
        let node = rt
            .accessibility_json();
        // 通过无障碍设值调整成员音量
        assert!(rt.accessibility_action(
            "member-volume-slider-u2",
            Action::SetValue,
            Some(ActionData::NumericValue(40.0)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.member_volume("u2"), 40);
        assert_eq!(rt.state.member_volume("u3"), 100, "不同成员互不影响");
        assert_eq!(crate::audio_prefs::AudioPrefs::load(&prefs_root).volume_for("u2"), 40);
        assert!(rt.accessibility_json().to_string().contains("40%"));
        // 再次点击收起
        click(&mut rt, "member-volume-btn-u2");
        assert_eq!(rt.state.volume_panel_member, None);
        let _ = &node;
        let _ = std::fs::remove_dir_all(&prefs_root);
    }

    #[test]
    fn warnings_area_supports_multiple_and_reconnect() {
        let rt = runtime_scene("home-denoise-warn");
        assert!(has_key(&rt, "main-warnings"));
        assert!(a11y_text(&rt).contains(WARN_DENOISE_UNAVAILABLE));

        let mut state = UiState::default();
        crate::ui::scene_home_in_voice(&mut state);
        state.set_warnings(vec![
            WARN_DENOISE_UNAVAILABLE.to_string(),
            WARN_MIC_UNAVAILABLE.to_string(),
            WARN_OUTPUT_UNAVAILABLE.to_string(),
        ]);
        let rt = runtime(state);
        let tree = a11y_text(&rt);
        for (i, warning) in [
            WARN_DENOISE_UNAVAILABLE,
            WARN_MIC_UNAVAILABLE,
            WARN_OUTPUT_UNAVAILABLE,
        ]
        .iter()
        .enumerate()
        {
            assert!(has_key(&rt, &format!("main-warning-{i}")));
            assert!(tree.contains(warning));
        }

        let rt = runtime_scene("home-reconnecting");
        let tree = a11y_text(&rt);
        assert!(tree.contains(WARN_RECONNECTING));
        // 重连中成员列表保留
        assert!(has_key(&rt, "member-u1"));
        assert!(has_key(&rt, "member-u2"));
    }

    #[test]
    fn copy_invite_channel_name_feedback_and_clipboard() {
        let clipboard = MemoryClipboard::new();
        let shared = clipboard.shared();
        let mut state = UiState::default();
        crate::ui::scene_home_owner(&mut state);
        state.set_clipboard(Box::new(clipboard));
        let mut rt = runtime(state);
        click(&mut rt, "domain-menu-btn-d1");
        click(&mut rt, "domain-menu-copy-invite-d1");
        assert!(shared.lock().unwrap().as_deref() == Some("INV8K2"));
        assert!(rt.state.menu.is_none());
        assert!(has_key(&rt, "copied-feedback"), "应显示已复制反馈");
        assert!(a11y_text(&rt).contains("已复制"));

        click(&mut rt, "channel-menu-btn-c2");
        click(&mut rt, "channel-menu-copy-c2");
        assert_eq!(shared.lock().unwrap().as_deref(), Some("二队"));
    }

    #[test]
    fn modal_validation_and_confirm_cancel_flows() {
        // 新建频道弹层：空白拦截（入口在域菜单）
        let mut rt = runtime_scene("home-owner");
        click(&mut rt, "domain-menu-btn-d1");
        click(&mut rt, "domain-menu-create-channel-d1");
        assert!(has_key(&rt, "modal-create-channel-dialog"));
        click(&mut rt, "modal-confirm");
        assert!(a11y_text(&rt).contains("频道名不能为空"));
        // 取消无变化
        click(&mut rt, "modal-cancel");
        assert!(!has_key(&rt, "modal-create-channel-dialog"));
        assert_eq!(rt.state.detail.as_ref().unwrap().channels.len(), 2);

        // 重命名域弹层预填并校验
        click(&mut rt, "domain-menu-btn-d1");
        click(&mut rt, "domain-menu-rename-d1");
        assert!(has_key(&rt, "modal-rename-domain-dialog"));
        let tree = a11y_text(&rt);
        assert!(tree.contains("开黑基地"));
        click(&mut rt, "modal-cancel");

        // 删除频道确认取消
        click(&mut rt, "channel-menu-btn-c2");
        click(&mut rt, "channel-menu-delete-c2");
        let tree = a11y_text(&rt);
        assert!(tree.contains("删除频道？"));
        assert!(tree.contains("取消"));
        assert!(tree.contains("删除"));
        assert!(!tree.contains("确定要删除"), "确认弹层不得含说明段落");
        click(&mut rt, "modal-cancel");
        assert!(rt.state.detail.as_ref().unwrap().channels.iter().any(|c| c.channel_id == "c2"));

        // 退出域确认
        let mut rt = runtime_scene("home-channels");
        click(&mut rt, "domain-menu-btn-d1");
        click(&mut rt, "domain-menu-leave-d1");
        assert!(a11y_text(&rt).contains("退出域？"));
        click(&mut rt, "modal-cancel");
        assert_eq!(rt.state.domains.len(), 2);
    }

    #[test]
    fn menu_delete_and_leave_clear_voice_and_update_ui() {
        let mut state = UiState::default();
        crate::ui::scene_home_in_voice(&mut state);
        let mut rt = runtime(state);
        rt.state.apply_delete_channel_result("c1", Ok(()));
        rt.invalidate();
        rt.frame(0.0);
        assert!(!rt.state.is_joined());
        assert!(!rt.state.detail.as_ref().unwrap().channels.iter().any(|c| c.channel_id == "c1"));
        assert!(a11y_text(&rt).contains("未连接"));
    }

    #[test]
    fn menu_operation_401_clears_identity_and_returns_to_identity_setup() {
        let mut rt = runtime_scene("home-owner");
        click(&mut rt, "domain-menu-btn-d1");
        click(&mut rt, "domain-menu-rename-d1");
        rt.state
            .apply_rename_domain_result(Err(ApiError::Unauthorized));
        rt.invalidate();
        rt.frame(0.0);
        assert_eq!(rt.state.page, Page::IdentitySetup);
        assert!(rt.state.menu.is_none());
        assert!(rt.state.modal.is_none());
        assert!(rt.state.user_id.is_none());
        assert!(has_key(&rt, "identity-page"));
        assert!(a11y_text(&rt).contains("本机身份已失效"));
    }

    #[test]
    fn add_domain_and_settings_navigation() {
        let mut rt = runtime_scene("home-empty");
        assert!(!has_key(&rt, "add-domain-inline"));
        click(&mut rt, "add-domain-btn");
        assert!(has_key(&rt, "modal-add-domain-dialog"));
        assert!(has_key(&rt, "modal-domain-name"));
        assert!(has_key(&rt, "modal-invite-code"));
        click(&mut rt, "modal-cancel");
        click(&mut rt, "open-settings");
        assert_eq!(rt.state.page, Page::Settings);
        assert!(has_key(&rt, "settings-page"));
    }

    #[test]
    fn add_domain_modal_has_labels_and_mutually_exclusive_fields_and_buttons() {
        let mut rt = runtime_scene("home-empty");
        click(&mut rt, "add-domain-btn");
        let tree = a11y_text(&rt);
        for needle in ["域名", "邀请码", "输入域名", "输入邀请码"] {
            assert!(tree.contains(needle), "创建/加入域弹层缺少提示 {needle}: {tree}");
        }
        // 空表单：两个输入框和两个按钮均可用
        assert!(!find_el(&rt, "modal-domain-name").disabled);
        assert!(!find_el(&rt, "modal-invite-code").disabled);
        assert!(!find_el(&rt, "modal-domain-join").disabled);
        assert!(!find_el(&rt, "modal-domain-create").disabled);

        // 输入域名：禁用邀请码输入框与加入按钮，保留创建按钮
        rt.update(|s, _| {
            if let Some(ModalState::AddDomain { name, .. }) = &mut s.modal {
                *name = rune::TextEdit::new("开黑基地");
            }
        });
        rt.invalidate();
        rt.frame(0.0);
        assert!(!find_el(&rt, "modal-domain-name").disabled);
        assert!(find_el(&rt, "modal-invite-code").disabled);
        assert!(find_el(&rt, "modal-domain-join").disabled);
        assert!(!find_el(&rt, "modal-domain-create").disabled);

        // 反之输入邀请码：禁用域名输入框与创建按钮，保留加入按钮
        rt.update(|s, _| {
            if let Some(ModalState::AddDomain { name, invite, .. }) = &mut s.modal {
                *name = rune::TextEdit::new("");
                *invite = rune::TextEdit::new("INV8K2");
            }
        });
        rt.invalidate();
        rt.frame(0.0);
        assert!(find_el(&rt, "modal-domain-name").disabled);
        assert!(!find_el(&rt, "modal-invite-code").disabled);
        assert!(!find_el(&rt, "modal-domain-join").disabled);
        assert!(find_el(&rt, "modal-domain-create").disabled);
    }

    #[test]
    fn share_button_disabled_without_channel_and_source_picker_flow() {
        let rt = runtime_scene("home-channels");
        assert!(has_key(&rt, "footer-share"));
        assert!(find_el(&rt, "footer-share").disabled, "未加入频道禁用共享入口");

        // 来源选择器：来源列表、缩略图占位、系统声音默认开启、取消/确认
        let mut rt = runtime_scene("home-share-picker");
        for key in [
            "modal-share-picker-dialog",
            "share-picker-body",
            "share-picker-sources",
            "share-source-display:1",
            "share-source-window:42",
            "share-picker-audio-switch",
            "share-picker-cancel",
            "share-picker-confirm",
        ] {
            assert!(has_key(&rt, key), "来源选择器缺少 {key}");
        }
        let tree = a11y_text(&rt);
        for needle in ["屏幕共享", "显示器 1", "游戏窗口", "系统声音", "取消", "共享"] {
            assert!(tree.contains(needle), "来源选择器缺少 {needle}: {tree}");
        }
        assert!(rt.state.share_picker.as_ref().unwrap().with_audio, "系统声音默认开启");
        assert_eq!(
            rt.state.share_picker.as_ref().unwrap().selected_id.as_deref(),
            Some("display:1")
        );
        click(&mut rt, "share-source-window:42");
        assert_eq!(
            rt.state.share_picker.as_ref().unwrap().selected_id.as_deref(),
            Some("window:42")
        );
        click(&mut rt, "share-picker-audio-switch");
        assert!(!rt.state.share_picker.as_ref().unwrap().with_audio);
        click(&mut rt, "share-picker-confirm");
        assert!(rt.state.share_picker.is_none(), "确认后关闭来源选择器");

        let mut rt = runtime_scene("home-share-picker");
        click(&mut rt, "share-picker-cancel");
        assert!(rt.state.share_picker.is_none(), "取消关闭来源选择器");

        // 来源映射字段
        let item = crate::ui::state::ShareSourceItem::from_entry(
            crate::capture::ScreenSourceEntry {
                id: "window:7".into(),
                title: "窗口 7".into(),
                kind: crate::capture::SourceKind::Window,
                handle: Some(7),
            },
        );
        assert!(item.is_window);
        assert_eq!(item.handle, Some(7));
        assert_eq!(item.width, 1280);
        assert_eq!(item.height, 720);
    }

    #[test]
    fn share_list_only_joined_click_switches_watch_and_stops() {
        let rt = runtime_scene("home-channels");
        assert!(!has_key(&rt, "share-list"), "未加入频道不得显示共享列表");

        let mut rt = runtime_scene("home-shares");
        for key in ["share-list", "share-item-s1", "share-item-s2"] {
            assert!(has_key(&rt, key), "共享列表缺少 {key}");
        }
        let tree = a11y_text(&rt);
        assert!(tree.contains("阿强") && tree.contains("小美"));

        click(&mut rt, "share-item-s2");
        assert_eq!(
            rt.state.screen_share.watch.as_ref().unwrap().stream_id,
            "s2"
        );
        assert!(rt.state.share_window_expanded, "开始观看后扩展窗口");
        rt.invalidate();
        rt.frame(0.0);
        assert!(has_key(&rt, "share-stage"));
        assert!(has_key(&rt, "share-status-connecting"));
        rt.state.screen_share.watch.as_mut().unwrap().phase = WatchPhase::Connected;
        rt.invalidate();
        rt.frame(0.0);
        assert!(has_key(&rt, "share-video-surface"));

        // 切换观看目标
        click(&mut rt, "share-item-s1");
        assert_eq!(
            rt.state.screen_share.watch.as_ref().unwrap().stream_id,
            "s1"
        );
        assert_eq!(rt.state.screen_share.shares.len(), 2, "切换不影响共享列表");

        // 停止观看：只结束观看，不影响共享者列表
        rt.invalidate();
        rt.frame(0.0);
        click(&mut rt, "share-stop-s1");
        assert!(rt.state.screen_share.watch.is_none());
        assert!(!rt.state.share_window_expanded, "停止观看恢复默认窗口");
        assert_eq!(rt.state.screen_share.shares.len(), 2);
        rt.invalidate();
        rt.frame(0.0);
        assert!(!has_key(&rt, "share-stage"));
        assert!(has_key(&rt, "share-item-s1"));
    }

    #[test]
    fn watching_expands_twitch_layout_fullscreen_and_restores_default() {
        let state = {
            let mut s = UiState::default();
            crate::ui::scene_home_watching(&mut s);
            s
        };
        assert_eq!(state.desired_share_window_size(), (1180.0, 700.0));
        let mut rt = runtime_with_size(state, (1180.0, 700.0));
        for key in [
            "main-page",
            "main-rail",
            "share-stage",
            "share-stage-top",
            "share-publisher-name",
            "share-video-area",
            "share-video-surface",
            "share-fullscreen",
            "share-stop-watching",
            "share-volume-slider",
            "share-audio-unavailable",
            "main-right",
            "channel-list",
            "footer",
            "master-volume-slider",
        ] {
            assert!(has_key(&rt, key), "扩展观看布局缺少 {key}");
        }
        let stage = find_el(&rt, "share-stage");
        let right = find_el(&rt, "main-right");
        assert!(stage.rect[0] < right.rect[0], "视频区应在左侧，侧栏在右侧");
        assert!(
            stage.rect[2] > right.rect[2],
            "视频区应占主要宽度：{} vs {}",
            stage.rect[2],
            right.rect[2]
        );
        assert!(
            (right.rect[2] - 280.0).abs() < 2.0,
            "右侧栏应约 280 宽：{}",
            right.rect[2]
        );
        let tree = a11y_text(&rt);
        assert!(tree.contains("阿强"));
        assert!(tree.contains("系统声音不可用"));
        assert!(tree.contains("全屏"));

        // 全屏切换
        click(&mut rt, "share-fullscreen");
        assert!(rt.state.share_fullscreen);
        assert!(a11y_text(&rt).contains("退出全屏"));
        click(&mut rt, "share-fullscreen");
        assert!(!rt.state.share_fullscreen);
        assert!(rt.state.is_share_view(), "退出全屏保持观看");

        // 侧栏底部主音量仍可操作
        assert!(rt.accessibility_action(
            "master-volume-slider",
            Action::SetValue,
            Some(ActionData::NumericValue(55.0)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.master_volume, 55);

        // 停止观看恢复默认窗口和布局
        click(&mut rt, "share-stop-watching");
        assert!(!rt.state.share_window_expanded);
        assert_eq!(rt.state.desired_share_window_size(), (420.0, 640.0));
        rt.invalidate();
        rt.frame(0.0);
        assert!(!has_key(&rt, "share-stage"));
        assert!(has_key(&rt, "channel-c1"));
        assert!(has_key(&rt, "footer"));
    }

    #[test]
    fn share_volume_slider_mutes_clamps_and_persists_by_publisher() {
        let prefs_root = std::env::temp_dir().join(format!(
            "nbspeak-share-volume-ui-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&prefs_root);
        let mut state = UiState::default();
        crate::ui::scene_home_watching(&mut state);
        state.set_prefs_root(prefs_root.clone());
        let mut rt = runtime_with_size(state, (1180.0, 700.0));
        assert!(has_key(&rt, "share-volume-slider"));
        assert!(rt.accessibility_action(
            "share-volume-slider",
            Action::SetValue,
            Some(ActionData::NumericValue(50.0)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.share_volume("u2"), 50);
        assert_eq!(rt.state.share_volume("u3"), 100, "不同共享者互不影响");
        let loaded = crate::audio_prefs::AudioPrefs::load(&prefs_root);
        assert_eq!(loaded.share_volume_for("u2"), 50);
        assert!(a11y_text(&rt).contains("50%"));

        // 0% 静音图标
        assert!(rt.accessibility_action(
            "share-volume-slider",
            Action::SetValue,
            Some(ActionData::NumericValue(0.0)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.share_volume("u2"), 0);
        assert!(has_key(&rt, "share-volume-icon-mute"));
        assert!(!has_key(&rt, "share-volume-icon"));
        assert_eq!(
            crate::audio_prefs::AudioPrefs::load(&prefs_root).share_volume_for("u2"),
            0
        );

        // 200% 上限与 clamp
        assert!(rt.accessibility_action(
            "share-volume-slider",
            Action::SetValue,
            Some(ActionData::NumericValue(200.0)),
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.share_volume("u2"), 200);
        rt.state.set_share_volume("u2", 255);
        assert_eq!(rt.state.share_volume("u2"), 200);
        assert_eq!(
            crate::audio_prefs::AudioPrefs::load(&prefs_root).share_volume_for("u2"),
            200
        );
        let _ = std::fs::remove_dir_all(&prefs_root);
    }

    #[test]
    fn share_states_connecting_failed_retry_on_publish_and_local_share() {
        let rt = runtime_scene("home-share-connecting");
        assert!(has_key(&rt, "share-status-connecting"));
        assert!(!has_key(&rt, "share-video-surface"));
        assert!(a11y_text(&rt).contains("连接中"));

        let mut rt = runtime_scene("home-share-failed");
        assert!(!has_key(&rt, "share-stage"));
        assert!(has_key(&rt, "share-failed-s1"));
        assert!(has_key(&rt, "share-retry-s1"));
        assert!(a11y_text(&rt).contains("连接失败"));
        click(&mut rt, "share-retry-s1");
        assert_eq!(
            rt.state.screen_share.watch.as_ref().unwrap().stream_id,
            "s1"
        );
        assert!(rt.state.share_failed_stream.is_none());
        assert!(rt.state.share_window_expanded);

        let mut state = UiState::default();
        crate::ui::scene_home_in_voice(&mut state);
        state.apply_session_event(SessionEvent::ScreenShareNotice("共享已结束".into()));
        let rt = runtime(state);
        assert!(has_key(&rt, "share-notice"));
        assert!(a11y_text(&rt).contains("共享已结束"));

        let mut rt = runtime_scene("home-sharing");
        for key in [
            "share-local",
            "share-local-status",
            "share-local-audio-unavailable",
            "share-local-stop",
            "footer-share-active",
        ] {
            assert!(has_key(&rt, key), "本机共享状态缺少 {key}");
        }
        click(&mut rt, "share-local-stop");
        assert!(!rt.state.is_sharing_local());
        rt.invalidate();
        rt.frame(0.0);
        assert!(!has_key(&rt, "footer-share-active"));
    }

    #[test]
    fn share_frame_mailbox_merges_latest_frame_and_watch_cleanup_on_end() {
        let mut state = UiState::default();
        crate::ui::scene_home_watching(&mut state);
        let mailbox = crate::session::p2p::ShareFrameMailbox::new();
        mailbox.store(std::sync::Arc::new(crate::session::p2p::ShareFrame {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
            timestamp_us: 1,
        }));
        mailbox.store(std::sync::Arc::new(crate::session::p2p::ShareFrame {
            width: 2,
            height: 2,
            rgba: vec![8; 16],
            timestamp_us: 2,
        }));
        state.share_frames = Some(mailbox.clone());
        assert!(state.apply_share_frame());
        assert!(!state.apply_share_frame(), "同序号帧不重复上传");
        assert_eq!(state.share_frame_seq, 2);
        mailbox.store(std::sync::Arc::new(crate::session::p2p::ShareFrame {
            width: 2,
            height: 2,
            rgba: vec![16; 16],
            timestamp_us: 3,
        }));
        assert!(state.apply_share_frame());
        assert_eq!(state.share_frame_seq, 3);

        // 会话结束：清理共享状态、画面邮箱与窗口
        state.session = Some(crate::ui::state::fake_session());
        state.apply_session_event(SessionEvent::Ended(
            crate::session::runner::EndReason::Left,
        ));
        assert!(state.screen_share.shares.is_empty());
        assert!(state.screen_share.watch.is_none());
        assert!(state.screen_share.local_share.is_none());
        assert!(state.share_frames.is_none());
        assert!(!state.share_fullscreen);
        assert_eq!(state.desired_share_window_size(), (420.0, 640.0));

        // 关闭流程仍先通知会话离开
        state.session = Some(crate::ui::state::fake_session());
        let mut rt = runtime(state);
        let mut response = None;
        rt.update(|s, tx| {
            response = Some(crate::ui::on_close_request(s, tx));
        });
        assert!(matches!(response, Some(rune::CloseResponse::Defer)));
    }

    #[test]
    fn all_scenes_render_concise_ui_without_manual_text() {
        let forbidden = [
            "双击", "教程", "说明", "操作步骤", "请先", "已知限制", "正在加入房间",
            "连接质量：", "本机电平", "说话中", "使用说明", "提示：",
        ];
        for name in [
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
            let rt = runtime_scene(name);
            let tree = a11y_text(&rt);
            for needle in forbidden {
                assert!(
                    !tree.contains(needle),
                    "场景 {name} 不应出现说明/长文案 {needle}: {tree}"
                );
            }
        }
    }
}


