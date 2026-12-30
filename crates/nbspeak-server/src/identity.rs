//! 设备身份：昵称校验、用户标识、凭证生成/哈希与 Bearer 鉴权。

use axum::http::HeaderMap;
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::db::{Db, now_unix};

pub const MAX_NICKNAME_LEN: usize = 24;
pub const MAX_DOMAIN_NAME_LEN: usize = 32;
pub const MAX_CHANNEL_NAME_LEN: usize = 32;
pub const DEVICE_TOKEN_KIND: &str = "device";

/// 经鉴权的当前用户。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthUser {
    pub user_id: String,
    pub nickname: String,
    pub token_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    Unauthorized,
    Internal,
}

/// 校验昵称：trim 后 1–24 个 Unicode 标量。
pub fn validate_nickname(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err("昵称不能为空".to_string());
    }
    if len > MAX_NICKNAME_LEN {
        return Err(format!("昵称不能超过 {MAX_NICKNAME_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

/// 校验域名：trim 后 1–32 个 Unicode 标量。
pub fn validate_domain_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err("域名不能为空".to_string());
    }
    if len > MAX_DOMAIN_NAME_LEN {
        return Err(format!("域名不能超过 {MAX_DOMAIN_NAME_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

/// 校验频道名：trim 后 1–32 个 Unicode 标量。
pub fn validate_channel_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err("频道名不能为空".to_string());
    }
    if len > MAX_CHANNEL_NAME_LEN {
        return Err(format!("频道名不能超过 {MAX_CHANNEL_NAME_LEN} 个字符"));
    }
    Ok(trimmed.to_string())
}

pub fn new_user_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 生成 256-bit 随机凭证（Base64URL 无填充，43 字符）。
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// 生成 128-bit 随机邀请码（Base64URL 无填充，22 字符）。
pub fn generate_invite_code() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// SHA-256 哈希并输出小写十六进制。
pub fn hash_token(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 从请求头解析 `Authorization: Bearer <token>`。
pub fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let rest = value.strip_prefix("Bearer ")?;
    let token = rest.trim();
    if token.is_empty() { None } else { Some(token) }
}

/// 校验 Bearer 凭证并查询当前用户。
pub async fn authenticate(db: &Db, headers: &HeaderMap) -> Result<AuthUser, AuthError> {
    let Some(raw) = extract_bearer(headers) else {
        return Err(AuthError::Unauthorized);
    };
    let token_hash = hash_token(raw);
    let now = now_unix();
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT u.user_id, u.nickname \
         FROM auth_tokens t JOIN users u ON u.user_id = t.user_id \
         WHERE t.token_hash = ? \
           AND t.revoked_at IS NULL \
           AND (t.expires_at IS NULL OR t.expires_at > ?) \
           AND u.disabled_at IS NULL",
    )
    .bind(&token_hash)
    .bind(now)
    .fetch_optional(db.pool())
    .await
    .map_err(|_| AuthError::Internal)?;
    let Some((user_id, nickname)) = row else {
        return Err(AuthError::Unauthorized);
    };
    Ok(AuthUser {
        user_id,
        nickname,
        token_hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn nickname_validation_trims_and_checks_scalar_length() {
        assert_eq!(validate_nickname(" 小明 ").unwrap(), "小明");
        assert_eq!(validate_nickname(&"昵".repeat(24)).unwrap().chars().count(), 24);
        assert!(validate_nickname(&"昵".repeat(25)).is_err());
        assert!(validate_nickname("   ").is_err());
        assert!(validate_nickname("").is_err());
    }

    #[test]
    fn domain_and_channel_name_boundaries() {
        assert_eq!(validate_domain_name(" 开黑基地 ").unwrap(), "开黑基地");
        assert_eq!(validate_domain_name(&"域".repeat(32)).unwrap().chars().count(), 32);
        assert!(validate_domain_name(&"域".repeat(33)).is_err());
        assert!(validate_domain_name("  ").is_err());
        assert_eq!(validate_channel_name(" 大厅 ").unwrap(), "大厅");
        assert!(validate_channel_name(&"频".repeat(33)).is_err());
    }

    #[test]
    fn tokens_are_unpredictable_and_hash_is_not_reversible() {
        let mut seen = HashSet::new();
        for _ in 0..64 {
            let t = generate_token();
            assert!(seen.insert(t.clone()), "凭证不得重复");
            assert_eq!(t.len(), 43, "256-bit Base64URL 无填充应为 43 字符");
            let h = hash_token(&t);
            assert_eq!(h.len(), 64, "SHA-256 十六进制为 64 字符");
            assert!(!h.contains(&t));
            assert_ne!(h, t);
        }
        assert_ne!(hash_token("a"), "a");
        assert_eq!(hash_token("a"), hash_token("a"));
        let invite = generate_invite_code();
        assert_eq!(invite.len(), 22);
        assert_ne!(generate_invite_code(), invite);
    }

    #[test]
    fn user_ids_are_uuid_v4() {
        let id = new_user_id();
        assert_eq!(
            id.split('-').map(str::len).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    }
}
