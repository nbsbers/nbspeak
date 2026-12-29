//! nbspeak-server：LiveKit 房间令牌签发服务。

mod config;
mod http;
mod token;

fn main() {
    let cfg = match config::Config::from_env() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("nbspeak-server 启动失败：{e}");
            std::process::exit(2);
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("构建 Tokio runtime 失败");
    if let Err(e) = rt.block_on(http::run(cfg)) {
        eprintln!("nbspeak-server 运行失败：{e}");
        std::process::exit(3);
    }
}
