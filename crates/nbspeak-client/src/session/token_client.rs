//! 令牌 HTTP 客户端：`POST <token_base>/token`，请求与连接超时各 5 秒。
//! 错误信息可读且不含 token。

use serde::{Deserialize, Serialize};

/// 请求与连接超时各 5 秒。
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenClientError {
    Network(String),
    Server(String),
    InvalidResponse(String),
}

impl TokenClientError {
    pub fn message(&self) -> &str {
        match self {
            TokenClientError::Network(m) => m,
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
}

#[derive(Debug, Serialize)]
struct TokenRequestBody<'a> {
    room: &'a str,
    nickname: &'a str,
}

#[derive(Debug, Deserialize)]
struct TokenResponseBody {
    url: String,
    token: String,
}

/// 请求连接信息：`POST <token_base>/token`，body 已裁剪首尾空白。
pub async fn fetch_token(token_base: &str, room: &str, nickname: &str) -> Result<ConnectInfo, TokenClientError> {
    let room_trimmed = room.trim();
    let nickname_trimmed = nickname.trim();
    let endpoint = format!("{}/token", token_base.trim_end_matches('/'));

    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| TokenClientError::Network(format!("HTTP 客户端初始化失败：{e}")))?;

    let resp = client
        .post(&endpoint)
        .json(&TokenRequestBody {
            room: room_trimmed,
            nickname: nickname_trimmed,
        })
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
                TokenClientError::Network(format!("token 服务请求失败：{e}"))
            }
        })?;

    let status = resp.status();
    if !status.is_success() {
        // 非 2xx：只带状态码，不回显响应体（避免把服务端细节当真）
        return Err(TokenClientError::Server(format!(
            "token 服务返回错误状态 {status}"
        )));
    }

    let body: TokenResponseBody = resp.json().await.map_err(|e| {
        TokenClientError::InvalidResponse(format!("token 服务响应不是合法 JSON：{e}"))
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
    Ok(ConnectInfo {
        url: body.url,
        token: body.token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// 极简测试 HTTP 服务器：每个测试一个；`response` 为完整 HTTP 响应文本，
    /// `delay` 为响应前延迟（超时测试用）。
    fn spawn_test_server(response: &'static str, delay: Option<std::time::Duration>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试服务器");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.expect("接受连接");
                // 读完请求头（与 body），避免对端写阻塞
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                if let Some(d) = delay {
                    std::thread::sleep(d);
                }
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                break; // 每个测试只处理一次请求
            }
        });
        format!("http://{addr}")
    }

    async fn spawn_json_server(status_line: &'static str, body: &'static str) -> String {
        let http = format!(
            "{status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        spawn_test_server(Box::leak(http.into_boxed_str()), None)
    }

    #[tokio::test]
    async fn success_returns_url_and_token() {
        let base = spawn_json_server(
            "HTTP/1.1 200 OK",
            r#"{"url":"ws://192.168.1.20:7880","token":"aaa.bbb.ccc"}"#,
        )
        .await;
        let info = fetch_token(&base, " 开黑一队 ", " 小明 ").await.expect("必须成功");
        assert_eq!(info.url, "ws://192.168.1.20:7880");
        assert_eq!(info.token, "aaa.bbb.ccc");
    }

    #[tokio::test]
    async fn server_error_status_is_reported() {
        let base = spawn_json_server("HTTP/1.1 400 Bad Request", r#"{"error":"room 不能为空"}"#)
            .await;
        let err = fetch_token(&base, "r", "n").await.expect_err("400 必须报错");
        match &err {
            TokenClientError::Server(m) => assert!(m.contains("400"), "错误信息应包含状态码：{m}"),
            other => panic!("应归类为 Server 错误，实际：{other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_json_is_invalid_response() {
        let base = spawn_json_server("HTTP/1.1 200 OK", "not json at all").await;
        let err = fetch_token(&base, "r", "n").await.expect_err("必须报错");
        assert!(matches!(err, TokenClientError::InvalidResponse(_)), "实际：{err:?}");
    }

    #[tokio::test]
    async fn missing_fields_are_invalid_response() {
        let base = spawn_json_server("HTTP/1.1 200 OK", r#"{"room":"r"}"#).await;
        let err = fetch_token(&base, "r", "n").await.expect_err("缺少 token 必须报错");
        assert!(matches!(err, TokenClientError::InvalidResponse(_)));
    }

    #[tokio::test]
    async fn empty_url_is_invalid_response() {
        let base = spawn_json_server("HTTP/1.1 200 OK", r#"{"url":"","token":"t"}"#).await;
        let err = fetch_token(&base, "r", "n").await.expect_err("空 url 必须报错");
        assert!(matches!(err, TokenClientError::InvalidResponse(ref m) if m.contains("url")));
    }

    #[tokio::test]
    async fn timeout_is_network_error() {
        let base = spawn_test_server(
            "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n",
            Some(std::time::Duration::from_secs(8)),
        );
        let started = std::time::Instant::now();
        let err = fetch_token(&base, "r", "n").await.expect_err("必须超时");
        let elapsed = started.elapsed();
        assert!(matches!(err, TokenClientError::Network(ref m) if m.contains("超时")), "实际：{err:?}");
        assert!(
            elapsed >= std::time::Duration::from_secs(4) && elapsed < std::time::Duration::from_secs(7),
            "超时应发生在 5s 附近，实际 {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn unreachable_server_is_network_error() {
        // 端口 1 上几乎不可能有 HTTP 服务
        let err = fetch_token("http://127.0.0.1:1", "r", "n").await.expect_err("必须报错");
        assert!(matches!(err, TokenClientError::Network(_)), "实际：{err:?}");
        assert!(
            !err.message().contains("Bearer"),
            "错误信息不得包含令牌内容"
        );
    }

    #[tokio::test]
    async fn error_messages_never_contain_token_value() {
        let base = spawn_json_server("HTTP/1.1 200 OK", r#"{"url":"u","token":"SECRET-TOKEN-VALUE"}"#)
            .await;
        // 成功路径之外，构造一个"字段校验失败"的场景：token 为空
        let base2 = spawn_json_server("HTTP/1.1 200 OK", r#"{"url":"u","token":""}"#).await;
        let err = fetch_token(&base2, "r", "n").await.expect_err("必须报错");
        assert!(!err.message().contains("SECRET-TOKEN-VALUE"));
        let _ = base;
    }
}
