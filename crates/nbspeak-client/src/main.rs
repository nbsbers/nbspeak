#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! nbspeak-client 入口。
//!
//! `rune::run` 启动 Rune 窗口（支持无头 `--snap`/`--tree`/`--script` 工具参数）；
//! `--selfcheck` 做链接冒烟：把 LiveKit Room、cpal 默认设备与 GigaEdge 垫片
//! 接进同一个二进制并逐项报告可用性。

use rune::AppSpec;

use cpal::traits::{DeviceTrait, HostTrait};

use nbspeak_client::ui::{self, SCENES, UiState};

fn main() {
    // 一键更新助手进程（--apply-update）：等待旧进程退出、替换安装目录并重启新版本
    nbspeak_client::update::handle_apply_update_if_asked();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("{}", nbspeak_client::update::version_banner());
        return;
    }

    // 链接冒烟模式：不开窗口，逐项验证原生依赖可加载后退出
    if args.iter().any(|arg| arg == "--selfcheck") {
        let ok = selfcheck();
        if !ok {
            std::process::exit(1);
        }
        return;
    }
    let tooling = args.iter().any(|arg| {
        matches!(arg.as_str(), "--snap" | "--tree" | "--script")
    });
    if !tooling {
        nbspeak_client::update::spawn_startup_cleanup();
    }
    let spec = AppSpec {
        scenes: SCENES,
        ..AppSpec::new("nbspeak", (420.0, 640.0), UiState::default, ui::view)
    };
    let app = rune::App::new(spec);
    let handle = app.handle();
    app.init(move || {
        let mut state = UiState::default();
        state.app_handle = Some(handle);
        if !tooling {
            state.init_from_storage();
        }
        state
    })
    .on_close_request(ui::on_close_request)
    .on_close(ui::on_close)
    .run();
}

/// 把 LiveKit、cpal 与 GigaEdge 垫片接进同一个二进制；全部可用返回 true。
fn selfcheck() -> bool {
    let mut ok = true;

    // cpal：默认输入/输出设备 API
    let host = cpal::default_host();
    let input = host
        .default_input_device()
        .map(|d| d.name().unwrap_or_else(|_| "<unnamed>".into()));
    let output = host
        .default_output_device()
        .map(|d| d.name().unwrap_or_else(|_| "<unnamed>".into()));
    println!("cpal 默认输入设备: {}", input.as_deref().unwrap_or("<无>"));
    println!("cpal 默认输出设备: {}", output.as_deref().unwrap_or("<无>"));

    // LiveKit：Room::connect 符号可用（不发起连接）
    let _connect = livekit::Room::connect;
    let _options = livekit::RoomOptions::default();
    println!("LiveKit Room 符号: 已链接");

    // GigaEdge：垫片与 SDK DLL 可加载（不初始化模型）
    let shim = nbspeak_client::gigaedge::GigaEdge::shim_available();
    println!("GigaEdge 垫片: {}", if shim { "已加载" } else { "<缺失>" });
    ok &= shim;

    println!("selfcheck: {}", if ok { "通过" } else { "失败" });
    ok
}
