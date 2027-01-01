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
    pub stun_urls: Vec<String>,
    pub stun_bind_addr: Option<SocketAddr>,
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
            .field("stun_urls", &self.stun_urls)
            .field("stun_bind_addr", &self.stun_bind_addr)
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
        let stun_urls = match lookup("STUN_URLS") {
            Some(raw) => parse_stun_urls(&raw)?,
            None => Vec::new(),
        };
        let stun_bind_addr = match lookup("STUN_BIND_ADDR") {
            Some(raw) => validate_stun_bind_addr(&raw)?,
            None => None,
        };
        Ok(Config {
            livekit_url,
            api_key,
            api_secret,
            bind_addr,
            update_dir,
            data_dir,
            stun_urls,
            stun_bind_addr,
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

/// 解析逗号分隔的 `STUN_URLS`：逐项 trim 并忽略空项，每项必须是带主机与端口的 `stun:` URL。
pub fn parse_stun_urls(raw: &str) -> Result<Vec<String>, String> {
    let mut urls = Vec::new();
    for item in raw.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        urls.push(validate_stun_url(trimmed)?);
    }
    Ok(urls)
}

/// 校验 `stun:host:port` 形式，返回去除首尾空白后的原字符串。
pub fn validate_stun_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("stun:")
        .ok_or_else(|| format!("STUN_URLS 只接受 stun: 地址：{trimmed:?}"))?;
    if rest.is_empty() {
        return Err(format!("STUN_URLS 必须包含主机与端口：{trimmed:?}"));
    }
    // 借 http URL 解析器校验 host:port（兼容 IPv6 方括号与端口范围）。
    let parsed = url::Url::parse(&format!("http://{rest}"))
        .map_err(|e| format!("STUN_URLS 无法解析：{trimmed:?}（{e}）"))?;
    if parsed.username() != "" || parsed.password().is_some() {
        return Err(format!("STUN_URLS 不应包含凭据：{trimmed:?}"));
    }
    if parsed.host_str().map(str::is_empty).unwrap_or(true) {
        return Err(format!("STUN_URLS 必须包含主机：{trimmed:?}"));
    }
    if parsed.port().is_none() {
        return Err(format!("STUN_URLS 必须显式包含端口：{trimmed:?}"));
    }
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!("STUN_URLS 只接受 stun:主机:端口 形式：{trimmed:?}"));
    }
    Ok(trimmed.to_string())
}

/// 解析可选 `STUN_BIND_ADDR`：未设置或空白返回 `None`，否则必须是合法 UDP SocketAddr。
pub fn validate_stun_bind_addr(raw: &str) -> Result<Option<SocketAddr>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<SocketAddr>()
        .map(Some)
        .map_err(|e| format!("STUN_BIND_ADDR 不是合法的绑定地址：{trimmed:?}（{e}）"))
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
        assert!(cfg.stun_urls.is_empty());
        assert_eq!(cfg.stun_bind_addr, None);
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
    fn multiple_stun_urls_are_trimmed_and_keep_order() {
        let cfg = cfg_from(&[(
            "STUN_URLS",
            " stun:stun.example.com:3478 , , stun:1.2.3.4:3478, stun:[::1]:3478 ",
        )])
        .expect("合法 STUN_URLS 必须成功");
        assert_eq!(
            cfg.stun_urls,
            vec![
                "stun:stun.example.com:3478",
                "stun:1.2.3.4:3478",
                "stun:[::1]:3478",
            ]
        );
    }

    #[test]
    fn blank_stun_urls_yield_empty_list() {
        let cfg = cfg_from(&[("STUN_URLS", "   ,  ")]).expect("空白 STUN_URLS 视为未配置");
        assert!(cfg.stun_urls.is_empty());
    }

    #[test]
    fn invalid_stun_urls_are_rejected() {
        for raw in [
            "http://stun.example.com:3478",
            "turn:stun.example.com:3478",
            "stun.example.com:3478",
            "stun:stun.example.com",
            "stun::3478",
            "stun:",
            "stun:stun.example.com:99999",
            "stun:user@stun.example.com:3478",
            "stun:stun.example.com:3478/path",
        ] {
            let err = cfg_from(&[("STUN_URLS", raw)]).expect_err(&format!("{raw:?} 必须被拒绝"));
            assert!(err.contains("STUN_URLS"), "错误信息应指向 STUN_URLS：{err}");
        }
        // 多地址中任一项非法即失败
        assert!(cfg_from(&[("STUN_URLS", "stun:ok.example.com:3478,stun:bad.example.com")]).is_err());
    }

    #[test]
    fn valid_stun_bind_addr_is_parsed() {
        let cfg = cfg_from(&[("STUN_BIND_ADDR", " 0.0.0.0:3478 ")])
            .expect("合法 STUN_BIND_ADDR 必须成功");
        assert_eq!(cfg.stun_bind_addr, Some("0.0.0.0:3478".parse().unwrap()));
    }

    #[test]
    fn blank_stun_bind_addr_is_none() {
        let cfg = cfg_from(&[("STUN_BIND_ADDR", "  ")]).expect("空白 STUN_BIND_ADDR 视为未配置");
        assert_eq!(cfg.stun_bind_addr, None);
    }

    #[test]
    fn invalid_stun_bind_addr_is_rejected() {
        for raw in ["3478", "localhost:3478", "0.0.0.0", "0.0.0.0:99999"] {
            let err = cfg_from(&[("STUN_BIND_ADDR", raw)])
                .expect_err(&format!("{raw:?} 必须被拒绝"));
            assert!(err.contains("STUN_BIND_ADDR"), "错误信息应指向 STUN_BIND_ADDR：{err}");
        }
    }

    #[test]
    fn debug_output_never_contains_secret() {
        let cfg = cfg_from(&[
            ("LIVEKIT_API_SECRET", "super-secret-value"),
            ("STUN_URLS", "stun:stun.example.com:3478"),
            ("STUN_BIND_ADDR", "0.0.0.0:3478"),
        ])
        .expect("配置必须成功");
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("super-secret-value"));
        assert!(rendered.contains("<redacted>"));
        assert!(rendered.contains("stun:stun.example.com:3478"));
        assert!(rendered.contains("0.0.0.0:3478"));
    }
}

