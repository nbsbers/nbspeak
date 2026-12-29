//! 请求校验与令牌签发纯函数。

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const MAX_ROOM_LEN: usize = 32;
pub const MAX_NICKNAME_LEN: usize = 24;
pub const TOKEN_TTL: Duration = Duration::from_secs(12 * 3600);

#[derive(Debug, Deserialize)]
pub struct JoinRequest {
    pub room: String,
    pub nickname: String,
}

#[derive(Debug, Clone)]
pub struct JoinInput {
    pub room: String,
    pub nickname: String,
    pub identity: String,
}

#[derive(Debug, Serialize)]
pub struct TokenResponse {
    pub url: String,
    pub token: String,
}

/// 裁剪首尾空白并按 Unicode 标量值校验长度；每次生成 UUID v4 身份。
pub fn validate_join(req: &JoinRequest) -> Result<JoinInput, String> {
    let room = req.room.trim();
    let nickname = req.nickname.trim();
    if room.is_empty() {
        return Err("room 不能为空".to_string());
    }
    if room.chars().count() > MAX_ROOM_LEN {
        return Err(format!("room 长度不能超过 {MAX_ROOM_LEN} 个字符"));
    }
    if nickname.is_empty() {
        return Err("nickname 不能为空".to_string());
    }
    if nickname.chars().count() > MAX_NICKNAME_LEN {
        return Err(format!("nickname 长度不能超过 {MAX_NICKNAME_LEN} 个字符"));
    }
    Ok(JoinInput {
        room: room.to_string(),
        nickname: nickname.to_string(),
        identity: uuid::Uuid::new_v4().to_string(),
    })
}

/// 签发房间限定 JWT：允许发布/订阅音频、禁止发布数据、显示名为昵称、TTL 12 小时。
/// 签发失败折叠为通用错误，不回显内部细节。
pub fn issue_token(cfg: &crate::config::Config, input: &JoinInput) -> Result<TokenResponse, String> {
    use livekit_api::access_token::{AccessToken, VideoGrants};

    let grants = VideoGrants {
        room: input.room.clone(),
        room_join: true,
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(false),
        // 允许成员改自己的显示名（room-session 规格要求昵称变化同步到成员列表）
        can_update_own_metadata: Some(true),
        ..Default::default()
    };
    let token = AccessToken::with_api_key(&cfg.api_key, &cfg.api_secret)
        .with_identity(&input.identity)
        .with_name(&input.nickname)
        .with_ttl(TOKEN_TTL)
        .with_grants(grants)
        .to_jwt()
        .map_err(|_| "令牌签发失败".to_string())?;
    Ok(TokenResponse {
        url: cfg.livekit_url.clone(),
        token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn test_cfg() -> Config {
        Config {
            livekit_url: "ws://127.0.0.1:7880".to_string(),
            api_key: "devkey".to_string(),
            api_secret: "devsecret".to_string(),
            bind_addr: "127.0.0.1:8787".parse().unwrap(),
            update_dir: std::env::temp_dir().join("nbspeak-server-test-updates"),
        }
    }

    fn join(room: &str, nickname: &str) -> JoinRequest {
        JoinRequest {
            room: room.to_string(),
            nickname: nickname.to_string(),
        }
    }

    #[test]
    fn empty_inputs_are_rejected() {
        assert!(validate_join(&join("", "a")).is_err());
        assert!(validate_join(&join("   ", "a")).is_err());
        assert!(validate_join(&join("r", "")).is_err());
        assert!(validate_join(&join("r", "\t\n")).is_err());
    }

    #[test]
    fn oversized_inputs_are_rejected() {
        let room33 = "房".repeat(33);
        let room32 = "房".repeat(32);
        let nick25 = "昵".repeat(25);
        let nick24 = "昵".repeat(24);
        assert!(validate_join(&join(&room33, "a")).is_err());
        assert!(validate_join(&join(&room32, "a")).is_ok());
        assert!(validate_join(&join("r", &nick25)).is_err());
        assert!(validate_join(&join("r", &nick24)).is_ok());
        assert!(validate_join(&join(&"a".repeat(33), "a")).is_err());
        assert!(validate_join(&join(&"a".repeat(32), "a")).is_ok());
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        let input = validate_join(&join("  开黑一队  ", "\t 小明 \n")).expect("必须校验通过");
        assert_eq!(input.room, "开黑一队");
        assert_eq!(input.nickname, "小明");
    }

    #[test]
    fn identity_differs_between_calls() {
        let input1 = validate_join(&join("r", "a")).unwrap();
        let input2 = validate_join(&join("r", "a")).unwrap();
        assert_ne!(input1.identity, input2.identity);
        assert_eq!(
            input1.identity.split('-').map(str::len).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
    }

    #[test]
    fn issued_token_verifies_with_hs256_and_carries_expected_claims() {
        let cfg = test_cfg();
        let input = validate_join(&join("  开黑一队 ", "小明")).unwrap();
        let resp = issue_token(&cfg, &input).expect("签发必须成功");
        assert_eq!(resp.url, cfg.livekit_url);

        #[derive(serde::Deserialize)]
        struct Grants {
            room: String,
            #[serde(rename = "roomJoin")]
            room_join: bool,
            #[serde(rename = "canPublish")]
            can_publish: Option<bool>,
            #[serde(rename = "canSubscribe")]
            can_subscribe: Option<bool>,
            #[serde(rename = "canPublishData")]
            can_publish_data: Option<bool>,
            #[serde(rename = "canUpdateOwnMetadata")]
            can_update_own_metadata: Option<bool>,
        }
        #[derive(serde::Deserialize)]
        struct Claims {
            sub: String,
            name: String,
            #[serde(rename = "video")]
            grants: Grants,
            nbf: i64,
            exp: i64,
        }

        let key = jsonwebtoken::DecodingKey::from_secret(cfg.api_secret.as_bytes());
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.validate_exp = false;
        validation.leeway = 0;
        let data = jsonwebtoken::decode::<Claims>(&resp.token, &key, &validation)
            .expect("HS256 验签必须通过");
        let claims = data.claims;
        assert_eq!(claims.sub, input.identity);
        assert_eq!(claims.name, "小明");
        assert_eq!(claims.grants.room, "开黑一队");
        assert!(claims.grants.room_join);
        assert_eq!(claims.grants.can_publish, Some(true));
        assert_eq!(claims.grants.can_subscribe, Some(true));
        assert_eq!(claims.grants.can_publish_data, Some(false));
        assert_eq!(claims.grants.can_update_own_metadata, Some(true));
        assert_eq!(claims.exp - claims.nbf, 12 * 3600);
    }

    #[test]
    fn token_error_message_does_not_leak_secret() {
        let cfg = test_cfg();
        let input = validate_join(&join("r", "a")).unwrap();
        let resp = issue_token(&cfg, &input).expect("正常签发必须成功");
        assert!(!resp.token.contains(&cfg.api_secret));
        assert!(!resp.url.contains(&cfg.api_secret));
    }
}
