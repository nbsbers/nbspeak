//! 本地 SVG 图标与自绘控件（三点、信号条、麦克风电平填充等）。

use rune::{Color, El, Icon, col, el, row, text};
use rune_kit::{Kit, Palette};

use crate::session::snapshot::ConnectionQuality;
use crate::ui::state::UiState;

pub static DOTS: Icon = Icon {
    name: "nbspeak-dots",
    view: 16.0,
    body: r#"<circle cx="3" cy="8" r="1.4" fill="currentColor"/><circle cx="8" cy="8" r="1.4" fill="currentColor"/><circle cx="13" cy="8" r="1.4" fill="currentColor"/>"#,
};

pub static MIC: Icon = Icon {
    name: "nbspeak-mic",
    view: 16.0,
    body: r#"<rect x="5.5" y="1.5" width="5" height="8" rx="2.5" stroke="currentColor" stroke-width="1.3"/><path d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.5M5.5 14.5h5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

pub static SPEAKER: Icon = Icon {
    name: "nbspeak-speaker",
    view: 16.0,
    body: r#"<path d="M2 6h2.5L8 3v10L4.5 10H2V6Z" fill="currentColor"/><path d="M10.5 5.5a3.5 3.5 0 0 1 0 5M12.5 3.5a6 6 0 0 1 0 9" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

pub static EXIT: Icon = Icon {
    name: "nbspeak-exit",
    view: 16.0,
    body: r#"<path d="M6.5 2H3v12h3.5M9 5l3 3-3 3M12 8H6.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

pub static SETTINGS: Icon = Icon {
    name: "nbspeak-settings",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.2" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M8 1.5v1.8M8 12.7v1.8M1.5 8h1.8M12.7 8h1.8M3.4 3.4l1.3 1.3M11.3 11.3l1.3 1.3M12.6 3.4l-1.3 1.3M4.7 11.3l-1.3 1.3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>"#,
};

pub static PLUS: Icon = Icon {
    name: "nbspeak-plus",
    view: 16.0,
    body: r#"<path d="M8 3v10M3 8h10" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

pub static BACK: Icon = Icon {
    name: "nbspeak-back",
    view: 16.0,
    body: r#"<path d="M10 3L5 8l5 5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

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
            el()
                .key(format!("{key}-bar-{i}"))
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
pub fn mic_level_icon(
    level: f32,
    muted: bool,
    joined: bool,
    k: &Kit,
    key: &str,
) -> El {
    let c = &k.c;
    const INNER_H: f32 = 16.0;
    const CAPSULE_H: f32 = 20.0;
    let fill_h = mic_fill_height(level, muted, joined, INNER_H);
    let border_color = if muted { c.danger.fg } else if joined { c.text_base } else { c.text_faint };
    let fill_color = if muted { c.warning.fg } else { c.bg_accent };
    let help_label = if muted {
        "已静音"
    } else if joined {
        "麦克风"
    } else {
        "麦克风（未加入）"
    };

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
            el()
                .key(format!("{key}-fill"))
                .w(12.0)
                .h(fill_h)
                .radius(5.0)
                .fill(fill_color),
        );

    let mut content = col()
        .key(key)
        .items_center()
        .gap(1.0)
        .help(help_label)
        .child(capsule)
        .child(el().w(2.0).h(3.0).fill(border_color))
        .child(el().w(8.0).h(1.5).radius(1.0).fill(border_color));
    if muted {
        content = content.child(
            text("／")
                .key(format!("{key}-slash"))
                .font(k.ty.small_medium)
                .color(c.danger.fg),
        );
    }
    content
}

/// 当前底栏/设置页电平（静音或未加入为 0）。
pub fn display_level(s: &UiState) -> f32 {
    if s.local_muted || !s.is_joined() {
        0.0
    } else {
        s.level
    }
}
