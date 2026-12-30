//! 环境变量配置加载与校验。

use std::net::SocketAddr;
use std::path::PathBuf;

pub const DEFAULT_LIVEKIT_URL: &str = "ws://127.0.0.1:7880";
pub const DEFAULT_API_KEY: &str = "devkey";
pub const DEFAULT_API_SECRET: &str = "secret";
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";
pub const DEFAULT_UPDATE_DIR: &str = "/var/lib/nbspeak/releases";
pub const DEFAULT_DATA_DIR: &str = "data";

#[derive(Clone)]
pub struct Config {
    pub livekit_url: String,
    pub api_key: String,
    pub api_secret: String,
    pub bind_addr: SocketAddr,
    pub update_dir: PathBuf,
    pub data_dir: PathBuf,
}

// secret 不随 Debug 输出泄露
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("livekit_url", &self.livekit_url)
            .field("api_key", &self.api_key)
            .field("api_secret", &"<redacted>")
            .field("bind_addr", &self.bind_addr)
            .field("update_dir", &self.update_dir)
            .field("data_dir", &self.data_dir)
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Config, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// `lookup` 返回 `None` 表示环境变量未设置。
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let livekit_url = match lookup("LIVEKIT_URL") {
            Some(raw) => validate_livekit_url(&raw)?,
            None => DEFAULT_LIVEKIT_URL.to_string(),
        };
        let api_key = lookup("LIVEKIT_API_KEY").unwrap_or_else(|| DEFAULT_API_KEY.to_string());
        let api_secret =
            lookup("LIVEKIT_API_SECRET").unwrap_or_else(|| DEFAULT_API_SECRET.to_string());
        let bind_addr = match lookup("BIND_ADDR") {
            Some(raw) => validate_bind_addr(&raw)?,
            None => DEFAULT_BIND_ADDR.parse().expect("默认 BIND_ADDR 必须合法"),
        };
        let update_dir = lookup("UPDATE_DIR")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_UPDATE_DIR));
        let data_dir = lookup("DATA_DIR")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR));
        Ok(Config {
            livekit_url,
            api_key,
            api_secret,
            bind_addr,
            update_dir,
            data_dir,
        })
    }
}

/// 只接受带主机名的 `ws://` 或 `wss://`，返回原字符串。
pub fn validate_livekit_url(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw)
        .map_err(|e| format!("LIVEKIT_URL 无法解析：{raw:?}（{e}）"))?;
    match parsed.scheme() {
        "ws" | "wss" => {}
        other => {
            return Err(format!(
                "LIVEKIT_URL 只接受 ws:// 或 wss:// 地址，当前协议为 {other:?}"
            ));
        }
    }
    if parsed.host_str().map(str::is_empty).unwrap_or(true) {
        return Err(format!("LIVEKIT_URL 必须包含主机名：{raw:?}"));
    }
    Ok(raw.to_string())
}

pub fn validate_bind_addr(raw: &str) -> Result<SocketAddr, String> {
    raw.parse::<SocketAddr>()
        .map_err(|e| format!("BIND_ADDR 不是合法的绑定地址：{raw:?}（{e}）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_from(pairs: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_lookup(|key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn defaults_apply_when_unset() {
        let cfg = cfg_from(&[]).expect("零配置必须成功");
        assert_eq!(cfg.livekit_url, "ws://127.0.0.1:7880");
        assert_eq!(cfg.api_key, "devkey");
        assert_eq!(cfg.api_secret, "secret");
        assert_eq!(cfg.bind_addr.to_string(), "127.0.0.1:8787");
        assert_eq!(cfg.update_dir, PathBuf::from(DEFAULT_UPDATE_DIR));
        assert_eq!(cfg.data_dir, PathBuf::from(DEFAULT_DATA_DIR));
    }

    #[test]
    fn explicit_data_dir_is_used() {
        let cfg = cfg_from(&[("DATA_DIR", "/var/lib/nbspeak/data")]).expect("显式 DATA_DIR 必须成功");
        assert_eq!(cfg.data_dir, PathBuf::from("/var/lib/nbspeak/data"));
    }

    #[test]
    fn blank_data_dir_falls_back_to_default() {
        let cfg = cfg_from(&[("DATA_DIR", "   ")]).expect("空白 DATA_DIR 使用默认值");
        assert_eq!(cfg.data_dir, PathBuf::from(DEFAULT_DATA_DIR));
    }

    #[test]
    fn valid_lan_config_is_accepted() {
        let cfg = cfg_from(&[
            ("LIVEKIT_URL", "ws://192.168.1.20:7880"),
            ("LIVEKIT_API_KEY", "k1"),
            ("LIVEKIT_API_SECRET", "s1"),
            ("BIND_ADDR", "0.0.0.0:8787"),
        ])
        .expect("合法局域网配置必须成功");
        assert_eq!(cfg.livekit_url, "ws://192.168.1.20:7880");
        assert_eq!(cfg.bind_addr.to_string(), "0.0.0.0:8787");
        assert_eq!(cfg.api_key, "k1");
        assert_eq!(cfg.api_secret, "s1");
    }

    #[test]
    fn plain_http_url_is_rejected() {
        let err = cfg_from(&[("LIVEKIT_URL", "http://example.com")]).expect_err("http:// 必须被拒绝");
        assert!(err.contains("ws"), "错误信息应说明只接受 ws/wss：{err}");
    }

    #[test]
    fn url_without_host_is_rejected() {
        assert!(cfg_from(&[("LIVEKIT_URL", "ws://")]).is_err());
    }

    #[test]
    fn unparseable_url_is_rejected() {
        assert!(cfg_from(&[("LIVEKIT_URL", "not a url")]).is_err());
    }

    #[test]
    fn invalid_bind_addr_is_rejected() {
        assert!(cfg_from(&[("BIND_ADDR", "8787")]).is_err());
        assert!(cfg_from(&[("BIND_ADDR", "localhost:8787")]).is_err());
    }

    #[test]
    fn debug_output_never_contains_secret() {
        let cfg = cfg_from(&[("LIVEKIT_API_SECRET", "super-secret-value")]).expect("配置必须成功");
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("super-secret-value"));
        assert!(rendered.contains("<redacted>"));
    }
}
