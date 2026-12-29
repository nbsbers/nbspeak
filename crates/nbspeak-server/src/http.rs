//! `POST /token` 路由与服务启动。

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tower_http::services::ServeDir;

use crate::config::{validate_livekit_url, Config};
use crate::token::{issue_token, validate_join, JoinRequest};

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
}

pub fn build_router(cfg: Config) -> Router {
    let update_dir = cfg.update_dir.clone();
    Router::new()
        .route("/token", post(token_handler))
        .route("/client/latest.json", get(latest_manifest_handler))
        .nest_service("/client/artifacts", ServeDir::new(update_dir))
        .with_state(AppState {
            cfg: Arc::new(cfg),
        })
}

/// 客户端更新清单：直接读取发布目录中的签名 `latest.json`，不存在返回 404。
async fn latest_manifest_handler(State(state): State<AppState>) -> Response {
    match tokio::fs::read(state.cfg.update_dir.join("latest.json")).await {
        Ok(bytes) => {
            let mut resp = Response::new(Body::from(bytes));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/json"),
            );
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-cache"),
            );
            resp
        }
        Err(_) => {
            let mut resp = Response::new(Body::from(br#"{"error":"manifest not found"}"#.to_vec()));
            *resp.status_mut() = StatusCode::NOT_FOUND;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/json"),
            );
            resp
        }
    }
}

/// 启动日志（唯一打印的一行，不含 api_key/api_secret）。
pub fn startup_message(cfg: &Config) -> String {
    format!(
        "nbspeak-server 监听 {}（LiveKit: {}）",
        cfg.bind_addr, cfg.livekit_url
    )
}

pub async fn run(cfg: Config) -> Result<(), String> {
    validate_livekit_url(&cfg.livekit_url)?;
    let addr: SocketAddr = cfg.bind_addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("绑定 {addr} 失败：{e}"))?;
    serve_on(listener, cfg).await
}

pub async fn serve_on(listener: tokio::net::TcpListener, cfg: Config) -> Result<(), String> {
    eprintln!("{}", startup_message(&cfg));
    axum::serve(listener, build_router(cfg))
        .await
        .map_err(|e| format!("服务异常退出：{e}"))
}

async fn token_handler(
    State(state): State<AppState>,
    body: Result<Json<JoinRequest>, JsonRejection>,
) -> (StatusCode, Json<serde_json::Value>) {
    let req = match body {
        Ok(Json(req)) => req,
        Err(_) => {
            // 不回显原始请求体或反序列化细节
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "请求体必须是合法 JSON 且包含 room 与 nickname 字段"})),
            );
        }
    };
    match validate_join(&req) {
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))),
        Ok(input) => match issue_token(&state.cfg, &input) {
            Err(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "令牌签发失败"})),
            ),
            Ok(resp) => (
                StatusCode::OK,
                Json(json!({"url": resp.url, "token": resp.token})),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::net::TcpListener as StdListener;

    fn test_cfg() -> Config {
        Config {
            livekit_url: "ws://127.0.0.1:7880".to_string(),
            api_key: "test-key".to_string(),
            api_secret: "test-secret-do-not-leak".to_string(),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            update_dir: std::env::temp_dir().join("nbspeak-server-test-updates"),
        }
    }

    async fn spawn_server(cfg: Config) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve_on(listener, cfg).await;
        });
        addr
    }

    async fn post_json(addr: SocketAddr, body: &str) -> (u16, String) {
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("http://{addr}/token"))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .expect("请求测试服务器");
        let status = resp.status().as_u16();
        let text = resp.text().await.expect("读取响应体");
        (status, text)
    }

    #[tokio::test]
    async fn valid_request_returns_200_with_url_and_token() {
        let addr = spawn_server(test_cfg()).await;
        let (status, text) = post_json(addr, r#"{"room":"  开黑一队 ","nickname":" 小明 "}"#).await;
        assert_eq!(status, 200, "body: {text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["url"], "ws://127.0.0.1:7880");
        let token = v["token"].as_str().expect("token 必须是字符串");
        assert_eq!(token.split('.').count(), 3, "必须是三段式 JWT");
    }

    #[tokio::test]
    async fn invalid_json_returns_400() {
        let addr = spawn_server(test_cfg()).await;
        let (status, text) = post_json(addr, "{not json").await;
        assert_eq!(status, 400);
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(v["error"].as_str().is_some());
    }

    #[tokio::test]
    async fn missing_fields_return_400() {
        let addr = spawn_server(test_cfg()).await;
        let (status, text) = post_json(addr, r#"{"room":"r"}"#).await;
        assert_eq!(status, 400);
        assert!(text.contains("error"));
        let (status, text) = post_json(addr, r#"{"nickname":"n"}"#).await;
        assert_eq!(status, 400);
        assert!(text.contains("error"));
    }

    #[tokio::test]
    async fn validation_failures_return_400() {
        let addr = spawn_server(test_cfg()).await;
        for body in [
            r#"{"room":"   ","nickname":"n"}"#,
            r#"{"room":"r","nickname":"  "}"#,
            r#"{"room":"r","nickname":"this nickname is way too long for the limit"}"#,
        ] {
            let (status, text) = post_json(addr, body).await;
            assert_eq!(status, 400, "body: {body} → {text}");
            assert!(text.contains("error"));
        }
    }

    #[tokio::test]
    async fn responses_never_leak_secret() {
        let addr = spawn_server(test_cfg()).await;
        let secret = test_cfg().api_secret;
        let cases = [
            r#"{"room":"r","nickname":"n"}"#,
            "{not json",
            r#"{"room":"   ","nickname":"n"}"#,
        ];
        for body in cases {
            let (_status, text) = post_json(addr, body).await;
            assert!(!text.contains(&secret), "响应泄露 secret：{text}");
        }
    }

    #[tokio::test]
    async fn client_manifest_and_artifact_are_served_from_update_dir() {
        let dir = std::env::temp_dir().join(format!("nbspeak-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("latest.json"), r#"{"ok":true}"#).unwrap();
        std::fs::write(dir.join("a.bin"), b"abc").unwrap();
        let mut cfg = test_cfg();
        cfg.update_dir = dir.clone();
        let addr = spawn_server(cfg).await;
        let client = reqwest::Client::new();

        let resp = client
            .get(format!("http://{addr}/client/latest.json"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.text().await.unwrap(), r#"{"ok":true}"#);

        let resp = client
            .get(format!("http://{addr}/client/artifacts/a.bin"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.bytes().await.unwrap().as_ref(), b"abc");

        let resp = client
            .get(format!("http://{addr}/client/artifacts/missing.bin"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 404);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_manifest_returns_404() {
        let mut cfg = test_cfg();
        cfg.update_dir = std::env::temp_dir().join("nbspeak-server-test-no-such-dir");
        let addr = spawn_server(cfg).await;
        let resp = reqwest::Client::new()
            .get(format!("http://{addr}/client/latest.json"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 404);
    }

    #[test]
    fn startup_message_never_contains_secrets() {
        let cfg = test_cfg();
        let msg = startup_message(&cfg);
        assert!(!msg.contains(&cfg.api_secret));
        assert!(!msg.contains(&cfg.api_key));
        assert!(msg.contains(&cfg.bind_addr.to_string()));
        assert!(msg.contains(&cfg.livekit_url));
    }

    #[tokio::test]
    async fn occupied_port_returns_error() {
        let occupied = StdListener::bind("127.0.0.1:0").unwrap();
        let addr = occupied.local_addr().unwrap();
        let mut cfg = test_cfg();
        cfg.bind_addr = addr;
        let err = run(cfg).await.expect_err("端口被占用必须报错");
        assert!(err.contains("绑定"), "错误应说明绑定失败：{err}");
    }

    #[tokio::test]
    async fn illegal_livekit_url_is_rejected_before_serving() {
        let mut cfg = test_cfg();
        cfg.livekit_url = "http://example.com".to_string();
        let err = run(cfg).await.expect_err("非法 LIVEKIT_URL 必须报错");
        assert!(err.contains("ws"), "错误应说明只接受 ws/wss：{err}");
    }
}
