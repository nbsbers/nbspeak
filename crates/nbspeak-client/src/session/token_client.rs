//! 令牌 HTTP 客户端：`POST <token_base>/token`，Bearer 凭证 + `{channel_id}`。
//! 请求与连接超时各 5 秒；错误信息可读且不含凭证。

use serde::{Deserialize, Serialize};

const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenClientError {
    Network(String),
    Unauthorized,
    Forbidden,
    NotFound,
    Server(String),
    InvalidResponse(String),
}

impl TokenClientError {
    pub fn message(&self) -> &str {
        match self {
            TokenClientError::Network(m) => m,
            TokenClientError::Unauthorized => "本机身份已失效",
            TokenClientError::Forbidden => "无权限加入该频道",
            TokenClientError::NotFound => "频道不存在",
            TokenClientError::Server(m) => m,
            TokenClientError::InvalidResponse(m) => m,
        }
    }
}

/// 成功获取的连接信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectInfo {
    pub url: String,
    pub token: String,
    /// P2P 屏幕共享使用的 STUN 服务器地址列表（不含 TURN/凭据）。
    pub ice_servers: Vec<IceServerConfig>,
}

/// 一组 ICE 服务器地址；客户端只保留 STUN 地址。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
}

#[derive(Debug, Serialize)]
struct TokenRequestBody<'a> {
    channel_id: &'a str,
}

#[derive(Debug, Deserialize)]
struct IceServerBody {
    #[serde(default)]
    urls: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponseBody {
    url: String,
    token: String,
    #[serde(default)]
    ice_servers: Vec<IceServerBody>,
}

fn is_stun_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("stun:") || lower.starts_with("stuns:")
}

/// 请求连接信息：`POST <token_base>/token`，Bearer 凭证，body `{channel_id}`。
pub async fn fetch_token(
    token_base: &str,
    channel_id: &str,
    bearer_token: &str,
) -> Result<ConnectInfo, TokenClientError> {
    let channel = channel_id.trim();
    let endpoint = format!("{}/token", token_base.trim_end_matches('/'));

    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| TokenClientError::Network("HTTP 客户端初始化失败".to_string()))?;

    let resp = client
        .post(&endpoint)
        .header("authorization", format!("Bearer {bearer_token}"))
        .json(&TokenRequestBody { channel_id: channel })
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                TokenClientError::Network(format!(
                    "连接 token 服务超时（{REQUEST_TIMEOUT:?}）：{endpoint}"
                ))
            } else if e.is_connect() {
                TokenClientError::Network(format!("无法连接 token 服务：{endpoint}"))
            } else {
                TokenClientError::Network("token 服务请求失败".to_string())
            }
        })?;

    let status = resp.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 => TokenClientError::Unauthorized,
            403 => TokenClientError::Forbidden,
            404 => TokenClientError::NotFound,
            code => TokenClientError::Server(format!("token 服务返回错误状态 {code}")),
        });
    }

    let body: TokenResponseBody = resp.json().await.map_err(|_| {
        TokenClientError::InvalidResponse("token 服务响应不是合法 JSON".to_string())
    })?;

    if body.url.trim().is_empty() {
        return Err(TokenClientError::InvalidResponse(
            "token 服务响应缺少 url 字段".to_string(),
        ));
    }
    if body.token.trim().is_empty() {
        return Err(TokenClientError::InvalidResponse(
            "token 服务响应缺少 token 字段".to_string(),
        ));
    }
    let ice_servers = body
        .ice_servers
        .into_iter()
        .filter_map(|server| {
            let urls: Vec<String> = server
                .urls
                .into_iter()
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty() && is_stun_url(url))
                .collect();
            (!urls.is_empty()).then_some(IceServerConfig { urls })
        })
        .collect();
    Ok(ConnectInfo {
        url: body.url,
        token: body.token,
        ice_servers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// 极简测试 HTTP 服务器：读取请求并返回一次响应。
    fn spawn_test_server(
        response: &'static str,
        delay: Option<std::time::Duration>,
    ) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试服务器");
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Some(stream) = listener.incoming().next() {
                let mut stream = stream.expect("接受连接");
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
                if let Some(d) = delay {
                    std::thread::sleep(d);
                }
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), rx)
    }

    fn spawn_json_server(status_line: &'static str, body: &'static str) -> String {
        let http = format!(
            "{status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        spawn_test_server(Box::leak(http.into_boxed_str()), None).0
    }

    #[tokio::test]
    async fn success_returns_url_and_token_with_bearer_and_channel_body() {
        let body = r#"{"url":"ws://192.168.1.20:7880","token":"aaa.bbb.ccc"}"#;
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (base, rx) = spawn_test_server(Box::leak(http.into_boxed_str()), None);
        let info = fetch_token(&base, "  ch-1 ", "device-token-123")
            .await
            .expect("必须成功");
        assert_eq!(info.url, "ws://192.168.1.20:7880");
        assert_eq!(info.token, "aaa.bbb.ccc");
        assert!(info.ice_servers.is_empty(), "旧响应缺少 ice_servers 时为空列表");
        let req = rx.recv().unwrap();
        assert!(req.contains("Bearer device-token-123"), "请求必须携带 Bearer：{req}");
        assert!(req.contains("\"channel_id\""), "请求体必须使用 channel_id：{req}");
        assert!(!req.contains("nickname"));
        let lower = req.to_ascii_lowercase();
        let body_pos = lower.find("channel_id").unwrap();
        assert!(req[body_pos..].contains("ch-1") || req.contains("\"ch-1\""));
    }

    #[tokio::test]
    async fn unauthorized_is_classified_without_leaking_token() {
        let base = spawn_json_server("HTTP/1.1 401 Unauthorized", r#"{"error":"未认证"}"#);
        let err = fetch_token(&base, "c", "secret-device-token").await.unwrap_err();
        assert_eq!(err, TokenClientError::Unauthorized);
        assert!(!err.message().contains("secret-device-token"));
    }

    #[tokio::test]
    async fn forbidden_not_found_and_server_errors_are_classified() {
        for (status, expected) in [
            ("HTTP/1.1 403 Forbidden", TokenClientError::Forbidden),
            ("HTTP/1.1 404 Not Found", TokenClientError::NotFound),
        ] {
            let base = spawn_json_server(status, r#"{"error":"e"}"#);
            let err = fetch_token(&base, "c", "t").await.unwrap_err();
            assert_eq!(err, expected, "状态 {status}");
        }
        let base = spawn_json_server("HTTP/1.1 400 Bad Request", r#"{"error":"bad"}"#);
        let err = fetch_token(&base, "c", "t").await.unwrap_err();
        assert!(matches!(err, TokenClientError::Server(ref m) if m.contains("400")));
    }

    #[tokio::test]
    async fn invalid_json_and_missing_fields_are_invalid_response() {
        let base = spawn_json_server("HTTP/1.1 200 OK", "not json");
        assert!(matches!(
            fetch_token(&base, "c", "t").await.unwrap_err(),
            TokenClientError::InvalidResponse(_)
        ));
        let base = spawn_json_server("HTTP/1.1 200 OK", r#"{"room":"r"}"#);
        assert!(matches!(
            fetch_token(&base, "c", "t").await.unwrap_err(),
            TokenClientError::InvalidResponse(_)
        ));
        let base = spawn_json_server("HTTP/1.1 200 OK", r#"{"url":"","token":"t"}"#);
        assert!(matches!(
            fetch_token(&base, "c", "t").await.unwrap_err(),
            TokenClientError::InvalidResponse(ref m) if m.contains("url")
        ));
    }

    #[tokio::test]
    async fn parses_stun_servers_and_ignores_turn_and_credentials() {
        let body = r#"{"url":"ws://127.0.0.1:7880","token":"a.b.c","ice_servers":[{"urls":["stun:stun.example.com:3478","stun:1.2.3.4:3478"],"username":"u","password":"p"},{"urls":["turn:turn.example.com:3478"]},{"urls":["  "]}],"extra":1}"#;
        let base = spawn_json_server("HTTP/1.1 200 OK", body);
        let info = fetch_token(&base, "c", "t").await.expect("必须成功");
        assert_eq!(
            info.ice_servers,
            vec![IceServerConfig {
                urls: vec![
                    "stun:stun.example.com:3478".to_string(),
                    "stun:1.2.3.4:3478".to_string()
                ]
            }]
        );
    }

    #[tokio::test]
    async fn malformed_ice_servers_are_invalid_response() {
        for body in [
            r#"{"url":"ws://x","token":"t","ice_servers":"bad"}"#,
            r#"{"url":"ws://x","token":"t","ice_servers":[{"urls":"not-array"}]}"#,
            r#"{"url":"ws://x","token":"t","ice_servers":[{"urls":[1]}]}"#,
        ] {
            let base = spawn_json_server("HTTP/1.1 200 OK", body);
            assert!(
                matches!(
                    fetch_token(&base, "c", "t").await.unwrap_err(),
                    TokenClientError::InvalidResponse(_)
                ),
                "畸形 ice_servers 必须报 InvalidResponse：{body}"
            );
        }
    }

    #[tokio::test]
    async fn timeout_is_network_error() {
        let (base, _rx) = spawn_test_server(
            "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n",
            Some(std::time::Duration::from_secs(8)),
        );
        let started = std::time::Instant::now();
        let err = fetch_token(&base, "c", "t").await.unwrap_err();
        let elapsed = started.elapsed();
        assert!(matches!(err, TokenClientError::Network(ref m) if m.contains("超时")));
        assert!(
            elapsed >= std::time::Duration::from_secs(4) && elapsed < std::time::Duration::from_secs(7),
            "超时应发生在 5s 附近，实际 {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn unreachable_server_is_network_error_without_token() {
        let err = fetch_token("http://127.0.0.1:1", "c", "secret").await.unwrap_err();
        assert!(matches!(err, TokenClientError::Network(_)));
        assert!(!err.message().contains("secret"));
        assert!(!err.message().contains("Bearer"));
    }
}
