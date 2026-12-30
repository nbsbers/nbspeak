//! 本地 SVG 图标与自绘控件（三点、信号条、麦克风电平填充等）。
//!
//! 静态图标路径来自 Lucide（ISC License，lucide-static v1.96.0）；
//! 麦克风电平等动态控件在本地组合绘制。

use rune::{Color, El, Icon, col, el, row};
use rune_kit::{Kit, Palette};

use crate::session::snapshot::ConnectionQuality;
use crate::ui::state::UiState;

pub static DOTS: Icon = Icon {
    name: "lucide-ellipsis",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="1" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="19" cy="12" r="1" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="5" cy="12" r="1" fill="none" stroke="currentColor" stroke-width="2"/>"#,
};

pub static MIC: Icon = Icon {
    name: "lucide-mic",
    view: 24.0,
    body: r#"<path d="M12 19v3" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M19 10v2a7 7 0 0 1-14 0v-2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><rect x="9" y="2" width="6" height="13" rx="3" fill="none" stroke="currentColor" stroke-width="2"/>"#,
};

pub static MIC_OFF: Icon = Icon {
    name: "lucide-mic-off",
    view: 24.0,
    body: r#"<path d="M12 19v3" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M15 9.34V5a3 3 0 0 0-5.68-1.33" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M16.95 16.95A7 7 0 0 1 5 12v-2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M18.89 13.23A7 7 0 0 0 19 12v-2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="m2 2 20 20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M9 9v3a3 3 0 0 0 5.12 2.12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SPEAKER: Icon = Icon {
    name: "lucide-volume-2",
    view: 24.0,
    body: r#"<path d="M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M16 9a5 5 0 0 1 0 6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M19.364 18.364a9 9 0 0 0 0-12.728" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static EXIT: Icon = Icon {
    name: "lucide-log-out",
    view: 24.0,
    body: r#"<path d="m16 17 5-5-5-5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M21 12H9" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SETTINGS: Icon = Icon {
    name: "lucide-settings",
    view: 24.0,
    body: r#"<path d="M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><circle cx="12" cy="12" r="3" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static PLUS: Icon = Icon {
    name: "lucide-plus",
    view: 24.0,
    body: r#"<path d="M5 12h14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M12 5v14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static BACK: Icon = Icon {
    name: "lucide-chevron-left",
    view: 24.0,
    body: r#"<path d="m15 18-6-6 6-6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// 已静音成员使用的斜杠麦克风图标（Lucide mic-off）。
pub fn muted_member_icon(k: &Kit, key: &str) -> El {
    rune::icon(&MIC_OFF, 14.0)
        .key(key)
        .color(k.c.text_muted)
        .role("img")
        .help("已静音")
}

/// 连接质量对应的信号条视觉。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalVisual {
    pub bars: usize,
    pub color: SignalColor,
    pub label: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalColor {
    Green,
    Teal,
    Orange,
    Red,
    Gray,
}

impl SignalColor {
    pub fn resolve(self, c: &Palette) -> Color {
        match self {
            SignalColor::Green => c.success.fg,
            SignalColor::Teal => c.info.fg,
            SignalColor::Orange => c.warning.fg,
            SignalColor::Red => c.danger.fg,
            SignalColor::Gray => c.text_faint,
        }
    }
}

/// 映射 LiveKit 连接质量（含重连与未加入状态）。
pub fn signal_visual(quality: ConnectionQuality, reconnecting: bool, joined: bool) -> SignalVisual {
    if reconnecting {
        return SignalVisual {
            bars: 2,
            color: SignalColor::Orange,
            label: "重连中",
        };
    }
    if !joined {
        return SignalVisual {
            bars: 0,
            color: SignalColor::Gray,
            label: "未连接",
        };
    }
    match quality {
        ConnectionQuality::Excellent => SignalVisual {
            bars: 4,
            color: SignalColor::Green,
            label: "优秀",
        },
        ConnectionQuality::Good => SignalVisual {
            bars: 3,
            color: SignalColor::Teal,
            label: "良好",
        },
        ConnectionQuality::Poor => SignalVisual {
            bars: 2,
            color: SignalColor::Orange,
            label: "较差",
        },
        ConnectionQuality::Lost => SignalVisual {
            bars: 1,
            color: SignalColor::Red,
            label: "中断",
        },
        ConnectionQuality::Unknown => SignalVisual {
            bars: 0,
            color: SignalColor::Gray,
            label: "未连接",
        },
    }
}

/// 蜂窝信号条（4 根由低到高柱条 + 颜色 + 无障碍 help）。
pub fn signal_bars(
    quality: ConnectionQuality,
    reconnecting: bool,
    joined: bool,
    k: &Kit,
    key: &str,
) -> El {
    let c = &k.c;
    let visual = signal_visual(quality, reconnecting, joined);
    let active_color = visual.color.resolve(c);
    let heights = [4.0f32, 7.0, 10.0, 13.0];
    let mut bars_row = row()
        .key(key)
        .items_end()
        .gap(1.5)
        .role("img")
        .help(visual.label);
    for (i, height) in heights.iter().enumerate() {
        let active = i < visual.bars;
        let fill = if active {
            active_color
        } else {
            c.border_strong
        };
        bars_row = bars_row.child(
            el().key(format!("{key}-bar-{i}"))
                .w(3.0)
                .h(*height)
                .radius(1.0)
                .fill(fill),
        );
    }
    bars_row
}

/// 麦克风图标内部填充高度占比（纯函数，供测试与视图共用）。
pub fn mic_fill_height(level: f32, muted: bool, joined: bool, inner_height: f32) -> f32 {
    if muted || !joined {
        return 0.0;
    }
    let level = if level.is_finite() {
        level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    level * inner_height
}

/// 麦克风电平图标：图标内部从底部向上的填充高度占比表示本机电平。
/// 静音时改用带覆盖斜杠的 Lucide mic-off 图标。
pub fn mic_level_icon(level: f32, muted: bool, joined: bool, k: &Kit, key: &str) -> El {
    let c = &k.c;
    const INNER_H: f32 = 16.0;
    const CAPSULE_H: f32 = 20.0;
    let fill_h = mic_fill_height(level, muted, joined, INNER_H);
    let border_color = if muted {
        c.danger.fg
    } else if joined {
        c.text_base
    } else {
        c.text_faint
    };
    let fill_color = if muted { c.warning.fg } else { c.bg_accent };
    let help_label = if muted {
        "已静音"
    } else if joined {
        "麦克风"
    } else {
        "麦克风（未加入）"
    };

    if muted {
        return el()
            .key(key)
            .size(20.0, 26.0)
            .center()
            .role("img")
            .help(help_label)
            .child(el().key(format!("{key}-fill")).size(0.0, 0.0).a11y_hidden())
            .child(
                rune::icon(&MIC_OFF, 22.0)
                    .key(format!("{key}-slash"))
                    .color(c.danger.fg),
            );
    }

    let capsule = col()
        .key(format!("{key}-capsule"))
        .w(14.0)
        .h(CAPSULE_H)
        .radius(7.0)
        .border(1.0, border_color)
        .fill(c.layer_02)
        .items_center()
        .justify_end()
        .px(1.0)
        .py(1.0)
        .child(
            el().key(format!("{key}-fill"))
                .w(12.0)
                .h(fill_h)
                .radius(5.0)
                .fill(fill_color),
        );

    col()
        .key(key)
        .w(20.0)
        .items_center()
        .gap(1.0)
        .role("img")
        .help(help_label)
        .child(capsule)
        .child(el().w(2.0).h(3.0).fill(border_color))
        .child(el().w(8.0).h(1.5).radius(1.0).fill(border_color))
}

/// 当前底栏/设置页电平（静音或未加入为 0）。
pub fn display_level(s: &UiState) -> f32 {
    if s.local_muted || !s.is_joined() {
        0.0
    } else {
        s.level
    }
}
