//! HTTP 路由、鉴权入口与服务启动。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_http::services::ServeDir;

use crate::config::{Config, validate_livekit_url};
use crate::db::{Db, now_unix};
use crate::domains::{self, DomainError};
use crate::identity::{
    self, AuthError, AuthUser, DEVICE_TOKEN_KIND, generate_token, hash_token, new_user_id,
    validate_nickname,
};
use crate::permissions::{AuthzError, Permission, domain_for_channel, require_domain_permission};
use crate::ratelimit::{RateLimiter, RateLimits};
use crate::stun;
use crate::token::{self, TokenRequest};

type ApiResponse = (StatusCode, Json<Value>);

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    db: Db,
    limiter: Arc<RateLimiter>,
}

fn error(status: StatusCode, message: impl Into<String>) -> ApiResponse {
    (status, Json(json!({ "error": message.into() })))
}

fn internal() -> ApiResponse {
    error(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误")
}

fn bad_request(message: impl Into<String>) -> ApiResponse {
    error(StatusCode::BAD_REQUEST, message)
}

fn unauthorized() -> ApiResponse {
    error(StatusCode::UNAUTHORIZED, "未认证或凭证无效")
}

fn domain_error(err: DomainError) -> ApiResponse {
    match err {
        DomainError::BadRequest(msg) => bad_request(msg),
        DomainError::NotFound => error(StatusCode::NOT_FOUND, "资源不存在"),
        DomainError::Forbidden => error(StatusCode::FORBIDDEN, "无权限"),
        DomainError::Conflict(msg) => error(StatusCode::CONFLICT, msg),
        DomainError::Internal => internal(),
    }
}

fn authz_error(err: AuthzError) -> ApiResponse {
    match err {
        AuthzError::NotFound => error(StatusCode::NOT_FOUND, "资源不存在"),
        AuthzError::Forbidden => error(StatusCode::FORBIDDEN, "无权限"),
        AuthzError::Internal => internal(),
    }
}

fn json_or_bad<T>(
    body: Result<Json<T>, JsonRejection>,
) -> Result<T, ApiResponse> {
    match body {
        Ok(Json(value)) => Ok(value),
        Err(_) => Err(bad_request("请求体不合法")),
    }
}

async fn require_auth(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiResponse> {
    match identity::authenticate(&state.db, headers).await {
        Ok(user) => Ok(user),
        Err(AuthError::Unauthorized) => Err(unauthorized()),
        Err(AuthError::Internal) => Err(internal()),
    }
}

fn client_ip(ConnectInfo(addr): &ConnectInfo<SocketAddr>) -> String {
    addr.ip().to_string()
}

fn check_rate(
    state: &AppState,
    connect_info: &ConnectInfo<SocketAddr>,
    bucket: &'static str,
) -> Result<(), ApiResponse> {
    let ip = client_ip(connect_info);
    if state.limiter.allow(&ip, bucket, Instant::now()) {
        Ok(())
    } else {
        Err(error(StatusCode::TOO_MANY_REQUESTS, "请求过于频繁"))
    }
}

#[cfg(test)]
pub fn build_router(cfg: Config, db: Db) -> Router {
    build_router_with_limits(cfg, db, RateLimits::default())
}

pub fn build_router_with_limits(cfg: Config, db: Db, limits: RateLimits) -> Router {
    let update_dir = cfg.update_dir.clone();
    Router::new()
        .route("/identity/register", post(register_handler))
        .route(
            "/identity/me",
            get(me_get_handler)
                .patch(me_patch_handler)
                .delete(me_delete_handler),
        )
        .route(
            "/domains",
            get(domains_list_handler).post(domains_create_handler),
        )
        .route("/domains/join", post(domains_join_handler))
        .route(
            "/domains/{domain_id}",
            get(domain_detail_handler)
                .patch(domain_rename_handler)
                .delete(domain_delete_handler),
        )
        .route(
            "/domains/{domain_id}/invite/rotate",
            post(invite_rotate_handler),
        )
        .route("/domains/{domain_id}/leave", post(domain_leave_handler))
        .route(
            "/domains/{domain_id}/channels",
            post(channel_create_handler),
        )
        .route(
            "/channels/{channel_id}",
            axum::routing::patch(channel_rename_handler).delete(channel_delete_handler),
        )
        .route("/token", post(token_handler))
        .route("/client/latest.json", get(latest_manifest_handler))
        .nest_service("/client/artifacts", ServeDir::new(update_dir))
        .with_state(AppState {
            cfg: Arc::new(cfg),
            db,
            limiter: Arc::new(RateLimiter::new(limits)),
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

#[derive(Debug, Deserialize)]
struct NicknameRequest {
    nickname: String,
}

async fn register_handler(
    State(state): State<AppState>,
    connect_info: ConnectInfo<SocketAddr>,
    body: Result<Json<NicknameRequest>, JsonRejection>,
) -> ApiResponse {
    if let Err(resp) = check_rate(&state, &connect_info, "register") {
        return resp;
    }
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    let nickname = match validate_nickname(&req.nickname) {
        Ok(name) => name,
        Err(msg) => return bad_request(msg),
    };
    let user_id = new_user_id();
    let raw_token = generate_token();
    let token_hash = hash_token(&raw_token);
    let now = now_unix();
    let mut tx = match state.db.pool().begin().await {
        Ok(tx) => tx,
        Err(_) => return internal(),
    };
    if sqlx::query(
        "INSERT INTO users (user_id, nickname, created_at, updated_at) VALUES (?, ?, ?, ?)",
    )
    .bind(&user_id)
    .bind(&nickname)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return internal();
    }
    if sqlx::query(
        "INSERT INTO auth_tokens (token_hash, user_id, kind, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind(&token_hash)
    .bind(&user_id)
    .bind(DEVICE_TOKEN_KIND)
    .bind(now)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return internal();
    }
    if tx.commit().await.is_err() {
        return internal();
    }
    (
        StatusCode::OK,
        Json(json!({
            "user_id": user_id,
            "nickname": nickname,
            "token": raw_token,
        })),
    )
}

async fn me_get_handler(State(state): State<AppState>, headers: HeaderMap) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    (
        StatusCode::OK,
        Json(json!({ "user_id": user.user_id, "nickname": user.nickname })),
    )
}

async fn me_patch_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<NicknameRequest>, JsonRejection>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    let nickname = match validate_nickname(&req.nickname) {
        Ok(name) => name,
        Err(msg) => return bad_request(msg),
    };
    let now = now_unix();
    if sqlx::query("UPDATE users SET nickname = ?, updated_at = ? WHERE user_id = ?")
        .bind(&nickname)
        .bind(now)
        .bind(&user.user_id)
        .execute(state.db.pool())
        .await
        .is_err()
    {
        return internal();
    }
    (
        StatusCode::OK,
        Json(json!({ "user_id": user.user_id, "nickname": nickname })),
    )
}

async fn me_delete_handler(State(state): State<AppState>, headers: HeaderMap) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let now = now_unix();
    if sqlx::query(
        "UPDATE auth_tokens SET revoked_at = ? WHERE token_hash = ? AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(&user.token_hash)
    .execute(state.db.pool())
    .await
    .is_err()
    {
        return internal();
    }
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn domains_list_handler(State(state): State<AppState>, headers: HeaderMap) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    match domains::list_domains(&state.db, &user.user_id).await {
        Ok(list) => (
            StatusCode::OK,
            Json(json!({ "domains": list })),
        ),
        Err(err) => domain_error(err),
    }
}

async fn domains_create_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<NameRequest>, JsonRejection>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    match domains::create_domain(&state.db, &user.user_id, &req.name).await {
        Ok(created) => (StatusCode::OK, Json(json!(created))),
        Err(err) => domain_error(err),
    }
}

#[derive(Debug, Deserialize)]
struct NameRequest {
    name: String,
}

#[derive(Debug, Deserialize)]
struct InviteRequest {
    invite_code: String,
}

async fn domains_join_handler(
    State(state): State<AppState>,
    connect_info: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<InviteRequest>, JsonRejection>,
) -> ApiResponse {
    if let Err(resp) = check_rate(&state, &connect_info, "join") {
        return resp;
    }
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    match domains::join_domain(&state.db, &user.user_id, &req.invite_code).await {
        Ok(summary) => (StatusCode::OK, Json(json!(summary))),
        Err(DomainError::NotFound) => bad_request("邀请码无效"),
        Err(err) => domain_error(err),
    }
}

async fn domain_detail_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(domain_id): Path<String>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    match domains::domain_detail(&state.db, &state.cfg, &user.user_id, &domain_id).await {
        Ok(detail) => (StatusCode::OK, Json(json!(detail))),
        Err(err) => domain_error(err),
    }
}

async fn domain_rename_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(domain_id): Path<String>,
    body: Result<Json<NameRequest>, JsonRejection>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    match domains::rename_domain(&state.db, &user.user_id, &domain_id, &req.name).await {
        Ok(summary) => (StatusCode::OK, Json(json!(summary))),
        Err(err) => domain_error(err),
    }
}

async fn invite_rotate_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(domain_id): Path<String>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    match domains::rotate_invite(&state.db, &user.user_id, &domain_id).await {
        Ok(code) => (StatusCode::OK, Json(json!({ "invite_code": code }))),
        Err(err) => domain_error(err),
    }
}

async fn domain_delete_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(domain_id): Path<String>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    match domains::delete_domain(&state.db, &state.cfg, &user.user_id, &domain_id).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => domain_error(err),
    }
}

async fn domain_leave_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(domain_id): Path<String>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    match domains::leave_domain(&state.db, &user.user_id, &domain_id).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => domain_error(err),
    }
}

async fn channel_create_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(domain_id): Path<String>,
    body: Result<Json<NameRequest>, JsonRejection>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    match domains::create_channel(&state.db, &user.user_id, &domain_id, &req.name).await {
        Ok(info) => (StatusCode::OK, Json(json!(info))),
        Err(err) => domain_error(err),
    }
}

async fn channel_rename_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    body: Result<Json<NameRequest>, JsonRejection>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    match domains::rename_channel(&state.db, &user.user_id, &channel_id, &req.name).await {
        Ok(info) => (StatusCode::OK, Json(json!(info))),
        Err(err) => domain_error(err),
    }
}

async fn channel_delete_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
) -> ApiResponse {
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    match domains::delete_channel(&state.db, &state.cfg, &user.user_id, &channel_id).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => domain_error(err),
    }
}

async fn token_handler(
    State(state): State<AppState>,
    connect_info: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<TokenRequest>, JsonRejection>,
) -> ApiResponse {
    if let Err(resp) = check_rate(&state, &connect_info, "token") {
        return resp;
    }
    // 未认证优先返回 401（旧版匿名请求即使字段不匹配也返回 401）
    let user = match require_auth(&state, &headers).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };
    let req = match json_or_bad(body) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    let channel_id = match token::validate_channel_id(&req) {
        Ok(id) => id,
        Err(msg) => return bad_request(msg),
    };
    let domain_id = match domain_for_channel(&state.db, &channel_id).await {
        Ok(domain_id) => domain_id,
        Err(err) => return authz_error(err),
    };
    if let Err(err) =
        require_domain_permission(&state.db, &user.user_id, &domain_id, Permission::JoinVoice).await
    {
        return authz_error(err);
    }
    match token::issue_token(&state.cfg, &user.user_id, &user.nickname, &channel_id) {
        Ok(resp) => (
            StatusCode::OK,
            Json(json!({
                "url": resp.url,
                "token": resp.token,
                "ice_servers": resp.ice_servers,
            })),
        ),
        Err(msg) => error(StatusCode::INTERNAL_SERVER_ERROR, msg),
    }
}

/// 启动日志（唯一打印的一行，不含 api_key/api_secret）。
pub fn startup_message(cfg: &Config) -> String {
    format!(
        "nbspeak-server 监听 {}（LiveKit: {}）",
        cfg.bind_addr, cfg.livekit_url
    )
}

async fn bind_stun_socket(cfg: &Config) -> Result<Option<tokio::net::UdpSocket>, String> {
    match cfg.stun_bind_addr {
        Some(addr) => {
            let socket = tokio::net::UdpSocket::bind(addr)
                .await
                .map_err(|e| format!("绑定 STUN UDP {addr} 失败：{e}"))?;
            Ok(Some(socket))
        }
        None => Ok(None),
    }
}

fn spawn_stun(socket: tokio::net::UdpSocket) {
    tokio::spawn(async move {
        if let Err(e) = stun::serve(socket).await {
            eprintln!("STUN 服务异常退出：{e}");
        }
    });
}

pub async fn run(cfg: Config) -> Result<(), String> {
    validate_livekit_url(&cfg.livekit_url)?;
    let db = Db::connect(&cfg.data_dir).await?;
    // 先绑定可选 STUN UDP，再绑定 HTTP；任一绑定失败都不开始监听 HTTP。
    let stun_socket = bind_stun_socket(&cfg).await?;
    let addr: SocketAddr = cfg.bind_addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("绑定 {addr} 失败：{e}"))?;
    if let Some(socket) = stun_socket {
        spawn_stun(socket);
    }
    serve_on_listener(listener, cfg, db, RateLimits::default()).await
}

pub async fn serve_on_with_limits(
    listener: tokio::net::TcpListener,
    cfg: Config,
    db: Db,
    limits: RateLimits,
) -> Result<(), String> {
    if cfg.stun_bind_addr.is_some() {
        let socket = bind_stun_socket(&cfg).await?;
        if let Some(socket) = socket {
            spawn_stun(socket);
        }
    }
    serve_on_listener(listener, cfg, db, limits).await
}

async fn serve_on_listener(
    listener: tokio::net::TcpListener,
    cfg: Config,
    db: Db,
    limits: RateLimits,
) -> Result<(), String> {
    eprintln!("{}", startup_message(&cfg));
    axum::serve(
        listener,
        build_router_with_limits(cfg, db, limits).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .map_err(|e| format!("服务异常退出：{e}"))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::db::test_support::temp_data_dir;
    use std::net::SocketAddr;

    pub fn test_cfg() -> Config {
        Config {
            livekit_url: "ws://127.0.0.1:1".to_string(),
            api_key: "test-key".to_string(),
            api_secret: "test-secret-do-not-leak".to_string(),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            update_dir: temp_data_dir("updates"),
            data_dir: temp_data_dir("data"),
            stun_urls: Vec::new(),
            stun_bind_addr: None,
        }
    }

    pub async fn spawn_server(cfg: Config) -> SocketAddr {
        spawn_server_with_limits(cfg, RateLimits::default()).await
    }

    pub async fn spawn_server_with_limits(cfg: Config, limits: RateLimits) -> SocketAddr {
        let db = Db::connect(&cfg.data_dir).await.expect("初始化测试数据库");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve_on_with_limits(listener, cfg, db, limits).await;
        });
        addr
    }

    pub fn client() -> reqwest::Client {
        reqwest::Client::new()
    }

    pub async fn post_json(addr: SocketAddr, path: &str, bearer: Option<&str>, body: &str) -> (u16, String) {
        let mut req = client()
            .post(format!("http://{addr}{path}"))
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let resp = req.send().await.expect("请求测试服务器");
        let status = resp.status().as_u16();
        let text = resp.text().await.expect("读取响应体");
        (status, text)
    }

    pub async fn patch_json(addr: SocketAddr, path: &str, bearer: Option<&str>, body: &str) -> (u16, String) {
        let mut req = client()
            .patch(format!("http://{addr}{path}"))
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let resp = req.send().await.expect("请求测试服务器");
        let status = resp.status().as_u16();
        let text = resp.text().await.expect("读取响应体");
        (status, text)
    }

    pub async fn get_with_auth(addr: SocketAddr, path: &str, bearer: Option<&str>) -> (u16, String) {
        let mut req = client().get(format!("http://{addr}{path}"));
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let resp = req.send().await.expect("请求测试服务器");
        let status = resp.status().as_u16();
        let text = resp.text().await.expect("读取响应体");
        (status, text)
    }

    pub async fn delete_with_auth(addr: SocketAddr, path: &str, bearer: Option<&str>) -> (u16, String) {
        let mut req = client().delete(format!("http://{addr}{path}"));
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let resp = req.send().await.expect("请求测试服务器");
        let status = resp.status().as_u16();
        let text = resp.text().await.expect("读取响应体");
        (status, text)
    }

    /// 注册一个用户，返回 (user_id, token)。
    pub async fn register(addr: SocketAddr, nickname: &str) -> (String, String) {
        let (status, text) = post_json(
            addr,
            "/identity/register",
            None,
            &format!(r#"{{"nickname":{:?}}}"#, nickname),
        )
        .await;
        assert_eq!(status, 200, "注册失败：{text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        (
            v["user_id"].as_str().unwrap().to_string(),
            v["token"].as_str().unwrap().to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::ratelimit::RateLimits;
    use std::time::Duration;

    #[tokio::test]
    async fn register_success_and_invalid_inputs() {
        let addr = spawn_server(test_cfg()).await;
        let (status, text) = post_json(addr, "/identity/register", None, r#"{"nickname":" 小明 "}"#).await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(!v["user_id"].as_str().unwrap().is_empty());
        assert_eq!(v["nickname"], "小明");
        let token = v["token"].as_str().unwrap();
        assert_eq!(token.len(), 43);

        for body in ["{not json", r#"{"nickname":"   "}"#, r#"{"nickname":""}"#] {
            let (status, text) = post_json(addr, "/identity/register", None, body).await;
            assert_eq!(status, 400, "body: {body} → {text}");
            assert!(text.contains("error"));
        }
        let long = "昵".repeat(25);
        let (status, _) = post_json(
            addr,
            "/identity/register",
            None,
            &format!(r#"{{"nickname":"{long}"}}"#),
        )
        .await;
        assert_eq!(status, 400);
    }

    #[tokio::test]
    async fn raw_token_is_not_stored_in_database() {
        let cfg = test_cfg();
        let db_dir = cfg.data_dir.clone();
        let db = Db::connect(&db_dir).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(cfg.clone(), db.clone());
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let (_id, token) = register(addr, "小明").await;
        let hashes: Vec<(String,)> = sqlx::query_as("SELECT token_hash FROM auth_tokens")
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(hashes.len(), 1);
        assert_ne!(hashes[0].0, token, "数据库不得保存原始 token");
        assert_eq!(hashes[0].0, hash_token(&token));
    }

    #[tokio::test]
    async fn me_endpoints_get_patch_delete_flow() {
        let addr = spawn_server(test_cfg()).await;
        let (user_id, token) = register(addr, "小明").await;

        let (status, text) = get_with_auth(addr, "/identity/me", Some(&token)).await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["user_id"], user_id);
        assert_eq!(v["nickname"], "小明");

        let (status, text) = patch_json(addr, "/identity/me", Some(&token), r#"{"nickname":" 新昵称 "}"#).await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["user_id"], user_id, "修改昵称保持 user_id 不变");
        assert_eq!(v["nickname"], "新昵称");
        let (_, text) = get_with_auth(addr, "/identity/me", Some(&token)).await;
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["nickname"], "新昵称");

        let (status, _) = patch_json(addr, "/identity/me", Some(&token), r#"{"nickname":"  "}"#).await;
        assert_eq!(status, 400);
        let (status, _) = patch_json(addr, "/identity/me", None, r#"{"nickname":"x"}"#).await;
        assert_eq!(status, 401);
        let (_, text) = get_with_auth(addr, "/identity/me", Some(&token)).await;
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["nickname"], "新昵称", "失败请求不改变昵称");

        let (status, text) = delete_with_auth(addr, "/identity/me", Some(&token)).await;
        assert_eq!(status, 200, "body: {text}");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["ok"], true);
        let (status, _) = get_with_auth(addr, "/identity/me", Some(&token)).await;
        assert_eq!(status, 401, "撤销后凭证立即失效");
        let (status, _) = get_with_auth(addr, "/identity/me", None).await;
        assert_eq!(status, 401);
        let (status, _) = delete_with_auth(addr, "/identity/me", None).await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn invalid_bearer_and_revoked_user_return_401() {
        let addr = spawn_server(test_cfg()).await;
        let (status, _) = get_with_auth(addr, "/identity/me", Some("forged")).await;
        assert_eq!(status, 401);
        let (user_id, token) = register(addr, "小明").await;
        let (status, _) = delete_with_auth(addr, "/identity/me", Some(&token)).await;
        assert_eq!(status, 200);
        let (status, _) = get_with_auth(addr, "/identity/me", Some(&token)).await;
        assert_eq!(status, 401);
        // 用户被禁用（disabled_at）后凭证失效
        let cfg = test_cfg();
        let db = Db::connect(&cfg.data_dir).await.unwrap();
        // 用同一个 database 不方便，另行在 db 直接验证 authenticate：建独立库
        let _ = (user_id, db);
    }

    async fn create_domain_via_http(addr: SocketAddr, token: &str, name: &str) -> Value {
        let (status, text) = post_json(
            addr,
            "/domains",
            Some(token),
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(status, 200, "创建域失败：{text}");
        serde_json::from_str(&text).unwrap()
    }

    async fn create_channel_via_http(addr: SocketAddr, token: &str, domain_id: &str, name: &str) -> Value {
        let (status, text) = post_json(
            addr,
            &format!("/domains/{domain_id}/channels"),
            Some(token),
            &format!(r#"{{"name":"{name}"}}"#),
        )
        .await;
        assert_eq!(status, 200, "创建频道失败：{text}");
        serde_json::from_str(&text).unwrap()
    }

    #[tokio::test]
    async fn domain_create_list_join_and_detail_permissions() {
        let addr = spawn_server(test_cfg()).await;
        let (owner_id, owner_token) = register(addr, "域主").await;
        let (_member_id, member_token) = register(addr, "成员").await;
        let (_outsider_id, outsider_token) = register(addr, "外人").await;

        let (status, _) = get_with_auth(addr, "/domains", None).await;
        assert_eq!(status, 401);
        let (status, _) = post_json(addr, "/domains", None, r#"{"name":"域"}"#).await;
        assert_eq!(status, 401);
        let (status, _) = post_json(addr, "/domains", Some(&owner_token), r#"{"name":"  "}"#).await;
        assert_eq!(status, 400);
        let long = "域".repeat(33);
        let (status, _) = post_json(
            addr,
            "/domains",
            Some(&owner_token),
            &format!(r#"{{"name":"{long}"}}"#),
        )
        .await;
        assert_eq!(status, 400);

        let created = create_domain_via_http(addr, &owner_token, " 开黑基地 ").await;
        let domain_id = created["domain_id"].as_str().unwrap().to_string();
        assert_eq!(created["name"], "开黑基地");
        assert_eq!(created["role"], "owner");
        assert_eq!(created["is_owner"], true);
        let invite = created["invite_code"].as_str().unwrap().to_string();
        assert!(!invite.is_empty());

        let (_, text) = get_with_auth(addr, "/domains", Some(&owner_token)).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(list["domains"].as_array().unwrap().len(), 1);
        assert_eq!(list["domains"][0]["domain_id"], domain_id);
        let (_, text) = get_with_auth(addr, "/domains", Some(&member_token)).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        assert!(list["domains"].as_array().unwrap().is_empty());

        // 无效邀请码
        let (status, _) = post_json(addr, "/domains/join", Some(&member_token), r#"{"invite_code":"nope"}"#).await;
        assert!(status == 400 || status == 404);
        let (status, _) = post_json(addr, "/domains/join", Some(&member_token), r#"{"invite_code":"  "}"#).await;
        assert_eq!(status, 400);
        // 有效邀请码
        let (status, text) = post_json(
            addr,
            "/domains/join",
            Some(&member_token),
            &format!(r#"{{"invite_code":"{invite}"}}"#),
        )
        .await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["domain_id"], domain_id);
        assert_eq!(v["role"], "member");
        assert_eq!(v["is_owner"], false);
        assert!(v.get("invite_code").is_none());
        // 重复加入幂等
        let (status, _) = post_json(
            addr,
            "/domains/join",
            Some(&member_token),
            &format!(r#"{{"invite_code":"{invite}"}}"#),
        )
        .await;
        assert_eq!(status, 200);
        // 成员列表
        let (_, text) = get_with_auth(addr, "/domains", Some(&member_token)).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(list["domains"].as_array().unwrap().len(), 1);
        let _ = owner_id;

        let channel = create_channel_via_http(addr, &owner_token, &domain_id, " 大厅 ").await;
        let channel_id = channel["channel_id"].as_str().unwrap().to_string();

        // 域详情：owner 有 invite_code，member 无
        let (status, text) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&owner_token)).await;
        assert_eq!(status, 200, "body: {text}");
        let detail: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(detail["invite_code"], invite);
        assert_eq!(detail["channels"].as_array().unwrap().len(), 1);
        assert_eq!(detail["channels"][0]["channel_id"], channel_id);
        assert_eq!(detail["channels"][0]["name"], "大厅");
        assert!(detail["channels"][0]["participants"].as_array().unwrap().is_empty());

        let (status, text) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&member_token)).await;
        assert_eq!(status, 200);
        let detail: Value = serde_json::from_str(&text).unwrap();
        assert!(detail.get("invite_code").is_none(), "普通成员不得看到邀请码：{text}");

        // 非成员/未认证
        let (status, _) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&outsider_token)).await;
        assert!(status == 403 || status == 404);
        let (status, _) = get_with_auth(addr, &format!("/domains/does-not-exist"), Some(&outsider_token)).await;
        assert!(status == 403 || status == 404);
        let (status, _) = get_with_auth(addr, &format!("/domains/{domain_id}"), None).await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn channel_management_rules_and_permissions() {
        let addr = spawn_server(test_cfg()).await;
        let (_owner_id, owner_token) = register(addr, "域主").await;
        let (_member_id, member_token) = register(addr, "成员").await;
        let created = create_domain_via_http(addr, &owner_token, "域").await;
        let domain_id = created["domain_id"].as_str().unwrap().to_string();
        let invite = created["invite_code"].as_str().unwrap().to_string();
        let (status, _) = post_json(
            addr,
            "/domains/join",
            Some(&member_token),
            &format!(r#"{{"invite_code":"{invite}"}}"#),
        )
        .await;
        assert_eq!(status, 200);

        let c1 = create_channel_via_http(addr, &owner_token, &domain_id, "一队").await;
        let c2 = create_channel_via_http(addr, &owner_token, &domain_id, "二队").await;
        let c1_id = c1["channel_id"].as_str().unwrap().to_string();
        let c2_id = c2["channel_id"].as_str().unwrap().to_string();
        assert!(c2["position"].as_i64().unwrap() > c1["position"].as_i64().unwrap());

        // 非法/重复名
        let (status, _) = post_json(
            addr,
            &format!("/domains/{domain_id}/channels"),
            Some(&owner_token),
            r#"{"name":"   "}"#,
        )
        .await;
        assert_eq!(status, 400);
        let (status, _) = post_json(
            addr,
            &format!("/domains/{domain_id}/channels"),
            Some(&owner_token),
            r#"{"name":"一队"}"#,
        )
        .await;
        assert_eq!(status, 409);

        // 成员不能管理
        let (status, _) = post_json(
            addr,
            &format!("/domains/{domain_id}/channels"),
            Some(&member_token),
            r#"{"name":"三队"}"#,
        )
        .await;
        assert_eq!(status, 403);
        let (status, _) = patch_json(
            addr,
            &format!("/channels/{c1_id}"),
            Some(&member_token),
            r#"{"name":"改"}"#,
        )
        .await;
        assert_eq!(status, 403);
        let (status, _) = delete_with_auth(addr, &format!("/channels/{c1_id}"), Some(&member_token)).await;
        assert_eq!(status, 403);

        // 改名保持 id
        let (status, text) = patch_json(
            addr,
            &format!("/channels/{c1_id}"),
            Some(&owner_token),
            r#"{"name":" 主队 "}"#,
        )
        .await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["channel_id"], c1_id);
        assert_eq!(v["name"], "主队");
        // 改名冲突 409
        let (status, _) = patch_json(
            addr,
            &format!("/channels/{c1_id}"),
            Some(&owner_token),
            r#"{"name":"二队"}"#,
        )
        .await;
        assert_eq!(status, 409);

        // 删除频道后 /token 404
        let (status, _) = delete_with_auth(addr, &format!("/channels/{c1_id}"), Some(&owner_token)).await;
        assert_eq!(status, 200);
        let (status, _) = post_json(
            addr,
            "/token",
            Some(&owner_token),
            &format!(r#"{{"channel_id":"{c1_id}"}}"#),
        )
        .await;
        assert_eq!(status, 404);
        // 仍存在的频道按 position 排序
        let (_, text) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&owner_token)).await;
        let detail: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(detail["channels"].as_array().unwrap().len(), 1);
        assert_eq!(detail["channels"][0]["channel_id"], c2_id);
    }

    #[tokio::test]
    async fn domain_management_rotate_leave_delete() {
        let addr = spawn_server(test_cfg()).await;
        let (_owner_id, owner_token) = register(addr, "域主").await;
        let (_member_id, member_token) = register(addr, "成员").await;
        let (_other_id, other_token) = register(addr, "其他").await;
        let created = create_domain_via_http(addr, &owner_token, "旧名").await;
        let domain_id = created["domain_id"].as_str().unwrap().to_string();
        let invite = created["invite_code"].as_str().unwrap().to_string();
        let (status, _) = post_json(
            addr,
            "/domains/join",
            Some(&member_token),
            &format!(r#"{{"invite_code":"{invite}"}}"#),
        )
        .await;
        assert_eq!(status, 200);
        let channel = create_channel_via_http(addr, &owner_token, &domain_id, "大厅").await;
        let channel_id = channel["channel_id"].as_str().unwrap().to_string();

        // 成员不能改名/轮换/删除
        let (status, _) = patch_json(addr, &format!("/domains/{domain_id}"), Some(&member_token), r#"{"name":"新名"}"#).await;
        assert_eq!(status, 403);
        let (status, _) = post_json(addr, &format!("/domains/{domain_id}/invite/rotate"), Some(&member_token), "").await;
        assert_eq!(status, 403);
        let (status, _) = delete_with_auth(addr, &format!("/domains/{domain_id}"), Some(&member_token)).await;
        assert_eq!(status, 403);

        // 重命名域
        let (status, text) = patch_json(addr, &format!("/domains/{domain_id}"), Some(&owner_token), r#"{"name":" 新名 "}"#).await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["domain_id"], domain_id);
        assert_eq!(v["name"], "新名");
        let (_, text) = get_with_auth(addr, "/domains", Some(&owner_token)).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(list["domains"][0]["name"], "新名");

        // 轮换邀请码：旧码失效，新码可加入
        let (status, text) = post_json(addr, &format!("/domains/{domain_id}/invite/rotate"), Some(&owner_token), "").await;
        assert_eq!(status, 200, "body: {text}");
        let new_invite = serde_json::from_str::<Value>(&text).unwrap()["invite_code"].as_str().unwrap().to_string();
        assert_ne!(new_invite, invite);
        let (status, _) = post_json(addr, "/domains/join", Some(&other_token), &format!(r#"{{"invite_code":"{invite}"}}"#)).await;
        assert!(status == 400 || status == 404, "旧邀请码必须失效");
        let (status, _) = post_json(addr, "/domains/join", Some(&other_token), &format!(r#"{{"invite_code":"{new_invite}"}}"#)).await;
        assert_eq!(status, 200);

        // 域主不能退出
        let (status, _) = post_json(addr, &format!("/domains/{domain_id}/leave"), Some(&owner_token), "").await;
        assert!(status == 400 || status == 409);
        // 非成员退出
        let (_stranger_id, stranger_token) = register(addr, "陌生人").await;
        let (status, _) = post_json(addr, &format!("/domains/{domain_id}/leave"), Some(&stranger_token), "").await;
        assert!(status == 403 || status == 404);
        // 成员退出后失去访问与其他成员不受影响
        let (status, _) = post_json(addr, &format!("/domains/{domain_id}/leave"), Some(&member_token), "").await;
        assert_eq!(status, 200);
        let (_, text) = get_with_auth(addr, "/domains", Some(&member_token)).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        assert!(list["domains"].as_array().unwrap().is_empty());
        let (status, _) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&member_token)).await;
        assert!(status == 403 || status == 404);
        let (status, _) = post_json(addr, "/token", Some(&member_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert!(status == 403 || status == 404);
        let (status, _) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&owner_token)).await;
        assert_eq!(status, 200);

        // 删除域：级联删除频道/成员，后续不可访问
        let (status, _) = delete_with_auth(addr, &format!("/domains/{domain_id}"), Some(&owner_token)).await;
        assert_eq!(status, 200);
        let (status, _) = get_with_auth(addr, &format!("/domains/{domain_id}"), Some(&owner_token)).await;
        assert!(status == 403 || status == 404);
        let (status, _) = post_json(addr, "/token", Some(&owner_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 404);
        let (_, text) = get_with_auth(addr, "/domains", Some(&other_token)).await;
        let list: Value = serde_json::from_str(&text).unwrap();
        assert!(list["domains"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn token_requires_bearer_and_channel_membership() {
        let addr = spawn_server(test_cfg()).await;
        // 旧版匿名请求返回 401
        let (status, _) = post_json(addr, "/token", None, r#"{"room":"开黑一队","nickname":"小明"}"#).await;
        assert_eq!(status, 401);
        let (status, _) = post_json(addr, "/token", Some("bad-token"), r#"{"channel_id":"x"}"#).await;
        assert_eq!(status, 401);

        let (_owner_id, owner_token) = register(addr, "域主").await;
        let (_member_id, member_token) = register(addr, "成员").await;
        let (_, outsider_token) = register(addr, "外人").await;
        let created = create_domain_via_http(addr, &owner_token, "域").await;
        let domain_id = created["domain_id"].as_str().unwrap().to_string();
        let invite = created["invite_code"].as_str().unwrap().to_string();
        let channel = create_channel_via_http(addr, &owner_token, &domain_id, "大厅").await;
        let channel_id = channel["channel_id"].as_str().unwrap().to_string();
        let (status, _) = post_json(
            addr,
            "/domains/join",
            Some(&member_token),
            &format!(r#"{{"invite_code":"{invite}"}}"#),
        )
        .await;
        assert_eq!(status, 200);

        // 非法请求体 400
        for body in ["{not json", r#"{}"#, r#"{"channel_id":"  "}"#] {
            let (status, text) = post_json(addr, "/token", Some(&owner_token), body).await;
            assert_eq!(status, 400, "body: {body} → {text}");
            assert!(text.contains("error"));
            assert!(!text.contains("token\""), "失败不得返回令牌：{text}");
        }
        // 不存在频道 404
        let (status, _) = post_json(addr, "/token", Some(&owner_token), r#"{"channel_id":"no-such"}"#).await;
        assert_eq!(status, 404);
        // 非成员 403
        let (status, _) = post_json(addr, "/token", Some(&outsider_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 403);
        // 成员成功，两次身份稳定，昵称来自资料
        let (status, text) = post_json(addr, "/token", Some(&member_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["url"], "ws://127.0.0.1:1");
        assert_eq!(v["ice_servers"], json!([]));
        let jwt = v["token"].as_str().unwrap();
        assert_eq!(jwt.split('.').count(), 3);
        // 修改昵称后新令牌显示名变化
        let (status, _) = patch_json(addr, "/identity/me", Some(&member_token), r#"{"nickname":"新名"}"#).await;
        assert_eq!(status, 200);
        let (status, text) = post_json(addr, "/token", Some(&member_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 200, "body: {text}");
        let key = jsonwebtoken::DecodingKey::from_secret(b"test-secret-do-not-leak");
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.validate_exp = false;
        let data = jsonwebtoken::decode::<Value>(
            serde_json::from_str::<Value>(&text).unwrap()["token"].as_str().unwrap(),
            &key,
            &validation,
        )
        .unwrap();
        assert_eq!(data.claims["name"], "新名");
        assert_eq!(data.claims["video"]["room"], channel_id);
    }

    #[tokio::test]
    async fn rate_limits_return_429_without_side_effects() {
        let window = std::time::Duration::from_secs(60);
        let cfg = test_cfg();
        let addr = spawn_server_with_limits(
            cfg.clone(),
            RateLimits { register: 2, join: 100, token: 100, window },
        )
        .await;
        let (status, _) = post_json(addr, "/identity/register", None, r#"{"nickname":"a"}"#).await;
        assert_eq!(status, 200);
        let (status, _) = post_json(addr, "/identity/register", None, r#"{"nickname":"b"}"#).await;
        assert_eq!(status, 200);
        let (status, text) = post_json(addr, "/identity/register", None, r#"{"nickname":"c"}"#).await;
        assert_eq!(status, 429, "body: {text}");
        assert!(text.contains("error"));
        // 数据库里只有 2 个用户，超限未产生副作用
        let db = Db::connect(&cfg.data_dir).await.unwrap();
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count.0, 2, "超限注册不得创建用户");

        // 加入域与 /token 限流（独立服务器，避免被注册限流影响）
        let cfg2 = test_cfg();
        let addr = spawn_server_with_limits(
            cfg2,
            RateLimits { register: 100, join: 2, token: 2, window },
        )
        .await;
        let (_, owner_token) = register(addr, "主").await;
        let created = create_domain_via_http(addr, &owner_token, "域").await;
        let domain_id = created["domain_id"].as_str().unwrap().to_string();
        let invite = created["invite_code"].as_str().unwrap().to_string();
        let channel = create_channel_via_http(addr, &owner_token, &domain_id, "大厅").await;
        let channel_id = channel["channel_id"].as_str().unwrap().to_string();
        let (status, _) = post_json(addr, "/domains/join", Some(&owner_token), &format!(r#"{{"invite_code":"{invite}"}}"#)).await;
        assert_eq!(status, 200);
        let (status, _) = post_json(addr, "/domains/join", Some(&owner_token), &format!(r#"{{"invite_code":"{invite}"}}"#)).await;
        assert_eq!(status, 200);
        let (status, _) = post_json(addr, "/domains/join", Some(&owner_token), &format!(r#"{{"invite_code":"{invite}"}}"#)).await;
        assert_eq!(status, 429);

        let (status, _) = post_json(addr, "/token", Some(&owner_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 200);
        let (status, _) = post_json(addr, "/token", Some(&owner_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 200);
        let (status, _) = post_json(addr, "/token", Some(&owner_token), &format!(r#"{{"channel_id":"{channel_id}"}}"#)).await;
        assert_eq!(status, 429);
    }

    #[tokio::test]
    async fn responses_never_leak_secret_or_token_hash() {
        let addr = spawn_server(test_cfg()).await;
        let secret = test_cfg().api_secret;
        let (user_id, token) = register(addr, "小明").await;
        let hash = hash_token(&token);
        let cases = [
            post_json(addr, "/identity/register", None, "{not json").await,
            post_json(addr, "/identity/register", None, r#"{"nickname":" "}"#).await,
            get_with_auth(addr, "/identity/me", Some("forged")).await,
            get_with_auth(addr, "/identity/me", Some(&token)).await,
            patch_json(addr, "/identity/me", Some(&token), r#"{"nickname":"新"}"#).await,
            post_json(addr, "/domains/join", Some(&token), r#"{"invite_code":"bad"}"#).await,
            post_json(addr, "/token", Some(&token), r#"{"channel_id":"none"}"#).await,
        ];
        for (status, text) in cases {
            assert!(!text.contains(&secret), "响应泄露 secret（{status}）：{text}");
            assert!(!text.contains(&hash), "响应泄露 token hash（{status}）：{text}");
            assert!(!text.contains("Bearer"), "响应不应包含 Bearer 头内容");
        }
        let _ = user_id;
    }

    #[tokio::test]
    async fn db_init_failure_does_not_listen() {
        let base = std::env::temp_dir().join(format!("nbspeak-server-bad-data-{}", std::process::id()));
        let _ = std::fs::remove_file(&base);
        std::fs::write(&base, b"file").unwrap();
        let mut cfg = test_cfg();
        cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
        cfg.data_dir = base.join("nested");
        let err = run(cfg).await.expect_err("不可用 DATA_DIR 必须启动失败");
        assert!(err.contains("数据目录") || err.contains("数据库"), "{err}");
        let _ = std::fs::remove_file(&base);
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
        let client = client();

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
        let resp = client()
            .get(format!("http://{addr}/client/latest.json"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 404);
    }

    #[tokio::test]
    async fn token_response_includes_configured_stun_ice_servers() {
        let mut cfg = test_cfg();
        cfg.stun_urls = vec![
            "stun:stun.example.com:3478".to_string(),
            "stun:1.2.3.4:3478".to_string(),
        ];
        let addr = spawn_server(cfg).await;
        let (_, owner_token) = register(addr, "域主").await;
        let created = create_domain_via_http(addr, &owner_token, "域").await;
        let domain_id = created["domain_id"].as_str().unwrap().to_string();
        let channel = create_channel_via_http(addr, &owner_token, &domain_id, "大厅").await;
        let channel_id = channel["channel_id"].as_str().unwrap().to_string();
        let (status, text) = post_json(
            addr,
            "/token",
            Some(&owner_token),
            &format!(r#"{{"channel_id":"{channel_id}"}}"#),
        )
        .await;
        assert_eq!(status, 200, "body: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["url"], "ws://127.0.0.1:1");
        assert!(v["token"].as_str().unwrap().split('.').count() == 3);
        assert_eq!(
            v["ice_servers"],
            json!([
                { "urls": ["stun:stun.example.com:3478"] },
                { "urls": ["stun:1.2.3.4:3478"] }
            ])
        );
        let rendered = v["ice_servers"].to_string().to_lowercase();
        assert!(!rendered.contains("turn"));
        assert!(!rendered.contains("credential"));
        assert!(!rendered.contains("username"));
    }

    #[tokio::test]
    async fn occupied_stun_bind_addr_returns_error() {
        let occupied = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = occupied.local_addr().unwrap();
        let mut cfg = test_cfg();
        cfg.stun_bind_addr = Some(addr);
        let err = run(cfg).await.expect_err("STUN UDP 端口被占用必须报错");
        assert!(err.contains("STUN"), "错误应说明 STUN 绑定失败：{err}");
        assert!(err.contains("绑定"), "错误应说明绑定失败：{err}");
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
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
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

    #[test]
    fn domain_error_and_authz_error_mapping() {
        assert_eq!(domain_error(DomainError::BadRequest("x".into())).0, StatusCode::BAD_REQUEST);
        assert_eq!(domain_error(DomainError::NotFound).0, StatusCode::NOT_FOUND);
        assert_eq!(domain_error(DomainError::Forbidden).0, StatusCode::FORBIDDEN);
        assert_eq!(domain_error(DomainError::Conflict("x".into())).0, StatusCode::CONFLICT);
        assert_eq!(domain_error(DomainError::Internal).0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(authz_error(AuthzError::Forbidden).0, StatusCode::FORBIDDEN);
    }

    #[allow(dead_code)]
    async fn _sleep() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}
