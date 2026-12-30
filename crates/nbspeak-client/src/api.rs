//! 身份、域与频道 HTTP API 客户端（阻塞调用，供后台线程使用）。

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound,
    BadRequest(String),
    Conflict(String),
    TooMany,
    Network(String),
    Server(String),
    InvalidResponse(String),
}

impl ApiError {
    pub fn message(&self) -> String {
        match self {
            ApiError::Unauthorized => "本机身份已失效".to_string(),
            ApiError::Forbidden => "无权限".to_string(),
            ApiError::NotFound => "资源不存在".to_string(),
            ApiError::BadRequest(m) => m.clone(),
            ApiError::Conflict(m) => m.clone(),
            ApiError::TooMany => "请求过于频繁".to_string(),
            ApiError::Network(m) => m.clone(),
            ApiError::Server(m) => m.clone(),
            ApiError::InvalidResponse(m) => m.clone(),
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(self, ApiError::Unauthorized)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub user_id: String,
    pub nickname: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredIdentity {
    pub user_id: String,
    pub nickname: String,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainSummary {
    pub domain_id: String,
    pub name: String,
    pub role: String,
    pub is_owner: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedDomain {
    pub domain_id: String,
    pub name: String,
    pub role: String,
    pub is_owner: bool,
    pub invite_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub channel_id: String,
    pub name: String,
    pub position: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    pub user_id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDetail {
    pub channel_id: String,
    pub name: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub participants: Vec<MemberInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainDetail {
    pub domain_id: String,
    pub name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default)]
    pub invite_code: Option<String>,
    #[serde(default)]
    pub channels: Vec<ChannelDetail>,
}

#[derive(Serialize)]
struct NicknameBody<'a> {
    nickname: &'a str,
}
#[derive(Serialize)]
struct NameBody<'a> {
    name: &'a str,
}
#[derive(Serialize)]
struct InviteBody<'a> {
    invite_code: &'a str,
}
#[derive(Deserialize)]
struct InviteResponse {
    invite_code: String,
}
#[derive(Deserialize)]
struct DomainsListResponse {
    domains: Vec<DomainSummary>,
}
#[derive(Deserialize)]
struct OkResponse {
    #[allow(dead_code)]
    ok: bool,
}

#[derive(Clone)]
pub struct ApiClient {
    base_url: String,
    token: Option<String>,
}

impl ApiClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        ApiClient {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: None,
        }
    }

    pub fn with_token(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        ApiClient {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: Some(token.into()),
        }
    }

    fn http(&self) -> Result<reqwest::blocking::Client, ApiError> {
        reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| ApiError::Network("HTTP 客户端初始化失败".to_string()))
    }

    fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&str>,
        auth: bool,
    ) -> Result<T, ApiError> {
        let client = self.http()?;
        let url = format!("{}{}", self.base_url, path);
        let mut req = client.request(method, &url);
        if let Some(body) = body {
            req = req
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        if auth {
            if let Some(token) = &self.token {
                req = req.header("authorization", format!("Bearer {token}"));
            }
        }
        let resp = req.send().map_err(|e| {
            if e.is_timeout() {
                ApiError::Network("请求超时".to_string())
            } else if e.is_connect() {
                ApiError::Network("无法连接服务".to_string())
            } else {
                ApiError::Network(format!("请求失败：{e}"))
            }
        })?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            let message = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .filter(|m| !m.trim().is_empty());
            return Err(match status.as_u16() {
                401 => ApiError::Unauthorized,
                403 => ApiError::Forbidden,
                404 => ApiError::NotFound,
                400 => ApiError::BadRequest(message.unwrap_or_else(|| "请求不合法".to_string())),
                409 => ApiError::Conflict(message.unwrap_or_else(|| "已存在".to_string())),
                429 => ApiError::TooMany,
                _ => ApiError::Server("服务返回错误".to_string()),
            });
        }
        serde_json::from_str::<T>(&text)
            .map_err(|_| ApiError::InvalidResponse("响应格式无效".to_string()))
    }

    pub fn register(&self, nickname: &str) -> Result<RegisteredIdentity, ApiError> {
        let body = serde_json::to_string(&NicknameBody { nickname }).unwrap_or_default();
        self.send_json(reqwest::Method::POST, "/identity/register", Some(&body), false)
    }

    pub fn patch_nickname(&self, nickname: &str) -> Result<Profile, ApiError> {
        let body = serde_json::to_string(&NicknameBody { nickname }).unwrap_or_default();
        self.send_json(reqwest::Method::PATCH, "/identity/me", Some(&body), true)
    }

    pub fn delete_me(&self) -> Result<(), ApiError> {
        let _: OkResponse = self.send_json(reqwest::Method::DELETE, "/identity/me", None, true)?;
        Ok(())
    }

    pub fn list_domains(&self) -> Result<Vec<DomainSummary>, ApiError> {
        let resp: DomainsListResponse =
            self.send_json(reqwest::Method::GET, "/domains", None, true)?;
        Ok(resp.domains)
    }

    pub fn create_domain(&self, name: &str) -> Result<CreatedDomain, ApiError> {
        let body = serde_json::to_string(&NameBody { name }).unwrap_or_default();
        self.send_json(reqwest::Method::POST, "/domains", Some(&body), true)
    }

    pub fn join_domain(&self, invite_code: &str) -> Result<DomainSummary, ApiError> {
        let body = serde_json::to_string(&InviteBody { invite_code }).unwrap_or_default();
        self.send_json(reqwest::Method::POST, "/domains/join", Some(&body), true)
    }

    pub fn domain_detail(&self, domain_id: &str) -> Result<DomainDetail, ApiError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/domains/{domain_id}"),
            None,
            true,
        )
    }

    pub fn rename_domain(&self, domain_id: &str, name: &str) -> Result<DomainSummary, ApiError> {
        let body = serde_json::to_string(&NameBody { name }).unwrap_or_default();
        self.send_json(
            reqwest::Method::PATCH,
            &format!("/domains/{domain_id}"),
            Some(&body),
            true,
        )
    }

    pub fn rotate_invite(&self, domain_id: &str) -> Result<String, ApiError> {
        let resp: InviteResponse = self.send_json(
            reqwest::Method::POST,
            &format!("/domains/{domain_id}/invite/rotate"),
            None,
            true,
        )?;
        Ok(resp.invite_code)
    }

    pub fn delete_domain(&self, domain_id: &str) -> Result<(), ApiError> {
        let _: OkResponse = self.send_json(
            reqwest::Method::DELETE,
            &format!("/domains/{domain_id}"),
            None,
            true,
        )?;
        Ok(())
    }

    pub fn leave_domain(&self, domain_id: &str) -> Result<(), ApiError> {
        let _: OkResponse = self.send_json(
            reqwest::Method::POST,
            &format!("/domains/{domain_id}/leave"),
            None,
            true,
        )?;
        Ok(())
    }

    pub fn create_channel(&self, domain_id: &str, name: &str) -> Result<ChannelInfo, ApiError> {
        let body = serde_json::to_string(&NameBody { name }).unwrap_or_default();
        self.send_json(
            reqwest::Method::POST,
            &format!("/domains/{domain_id}/channels"),
            Some(&body),
            true,
        )
    }

    pub fn rename_channel(&self, channel_id: &str, name: &str) -> Result<ChannelInfo, ApiError> {
        let body = serde_json::to_string(&NameBody { name }).unwrap_or_default();
        self.send_json(
            reqwest::Method::PATCH,
            &format!("/channels/{channel_id}"),
            Some(&body),
            true,
        )
    }

    pub fn delete_channel(&self, channel_id: &str) -> Result<(), ApiError> {
        let _: OkResponse = self.send_json(
            reqwest::Method::DELETE,
            &format!("/channels/{channel_id}"),
            None,
            true,
        )?;
        Ok(())
    }

    /// 成员音量不写服务端：显式保留空实现防止误调用。
    #[allow(dead_code)]
    pub fn member_volumes(&self) -> BTreeMap<String, u8> {
        BTreeMap::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_once(response: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Some(stream) = listener.incoming().next() {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), rx)
    }

    fn json_response(status: &'static str, body: &'static str) -> &'static str {
        Box::leak(
            format!(
                "{status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    #[test]
    fn register_posts_nickname_and_parses_identity() {
        let (base, rx) = spawn_once(json_response(
            "HTTP/1.1 200 OK",
            r#"{"user_id":"u1","nickname":"小明","token":"tok"}"#,
        ));
        let client = ApiClient::new(base);
        let id = client.register("小明").unwrap();
        assert_eq!(id.user_id, "u1");
        assert_eq!(id.nickname, "小明");
        assert_eq!(id.token, "tok");
        let req = rx.recv().unwrap();
        assert!(req.starts_with("POST /identity/register"), "{req}");
        assert!(req.contains("\"nickname\""));
    }

    #[test]
    fn authenticated_call_carries_bearer_and_maps_statuses() {
        let (base, rx) = spawn_once(json_response("HTTP/1.1 401 Unauthorized", r#"{"error":"x"}"#));
        let client = ApiClient::with_token(base, "secret-token");
        let err = client.patch_nickname("新名").unwrap_err();
        assert_eq!(err, ApiError::Unauthorized);
        assert!(!err.message().contains("secret-token"));
        let req = rx.recv().unwrap();
        assert!(req.contains("Authorization: Bearer secret-token") || req.contains("authorization: Bearer secret-token"), "{req}");
        assert!(req.starts_with("PATCH /identity/me"), "{req}");

        for (status, expected) in [
            ("403 Forbidden", ApiError::Forbidden),
            ("404 Not Found", ApiError::NotFound),
            ("409 Conflict", ApiError::Conflict("频道名已存在".into())),
            ("429 Too Many Requests", ApiError::TooMany),
        ] {
            let body = if status.starts_with("409") {
                r#"{"error":"频道名已存在"}"#
            } else {
                r#"{"error":"e"}"#
            };
            let http = format!("HTTP/1.1 {status}");
            let (base, _rx) = spawn_once(json_response(Box::leak(http.into_boxed_str()), body));
            let client = ApiClient::with_token(base, "t");
            let err = client.list_domains().unwrap_err();
            assert_eq!(err, expected, "状态 {status}");
        }
    }

    #[test]
    fn domain_detail_parses_participants_and_optional_invite() {
        let (base, _rx) = spawn_once(json_response(
            "HTTP/1.1 200 OK",
            r#"{"domain_id":"d1","name":"域","role":"member","is_owner":false,"channels":[{"channel_id":"c1","name":"大厅","position":0,"participants":[{"user_id":"u1","name":"小明"}]}]}"#,
        ));
        let client = ApiClient::with_token(base, "t");
        let detail = client.domain_detail("d1").unwrap();
        assert_eq!(detail.name, "域");
        assert!(detail.invite_code.is_none());
        assert_eq!(detail.channels.len(), 1);
        assert_eq!(detail.channels[0].participants[0].name, "小明");
    }
}
