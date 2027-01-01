//! nbspeak-server：设备身份、域/频道与 LiveKit 房间令牌服务。

mod config;
mod db;
mod domains;
mod http;
mod identity;
mod permissions;
mod presence;
mod ratelimit;
mod stun;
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
