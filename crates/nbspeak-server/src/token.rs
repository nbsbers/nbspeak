//! 频道令牌签发纯函数。

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const TOKEN_TTL: Duration = Duration::from_secs(12 * 3600);

#[derive(Debug, Deserialize)]
pub struct TokenRequest {
    pub channel_id: String,
}

#[derive(Debug, Serialize)]
pub struct TokenResponse {
    pub url: String,
    pub token: String,
}

/// 校验请求体中的 `channel_id`：裁剪后不能为空。
pub fn validate_channel_id(req: &TokenRequest) -> Result<String, String> {
    let trimmed = req.channel_id.trim();
    if trimmed.is_empty() {
        return Err("channel_id 不能为空".to_string());
    }
    Ok(trimmed.to_string())
}

/// 签发房间限定 JWT：使用稳定 user_id 与资料昵称；允许发布/订阅音频、
/// 禁止发布数据、显示名为昵称、TTL 12 小时。
pub fn issue_token(
    cfg: &crate::config::Config,
    user_id: &str,
    nickname: &str,
    channel_id: &str,
) -> Result<TokenResponse, String> {
    use livekit_api::access_token::{AccessToken, VideoGrants};

    let grants = VideoGrants {
        room: channel_id.to_string(),
        room_join: true,
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(false),
        can_update_own_metadata: Some(true),
        ..Default::default()
    };
    let token = AccessToken::with_api_key(&cfg.api_key, &cfg.api_secret)
        .with_identity(user_id)
        .with_name(nickname)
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
            data_dir: std::env::temp_dir().join("nbspeak-server-test-data"),
        }
    }

    #[test]
    fn empty_channel_id_is_rejected() {
        assert!(validate_channel_id(&TokenRequest { channel_id: "".into() }).is_err());
        assert!(validate_channel_id(&TokenRequest { channel_id: "  ".into() }).is_err());
        assert_eq!(
            validate_channel_id(&TokenRequest { channel_id: " ch-1 ".into() }).unwrap(),
            "ch-1"
        );
    }

    #[test]
    fn issued_token_verifies_with_stable_identity_and_nickname() {
        let cfg = test_cfg();
        let resp = issue_token(&cfg, "user-uuid-1", "小明", "channel-uuid-1").expect("签发必须成功");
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
        assert_eq!(claims.sub, "user-uuid-1");
        assert_eq!(claims.name, "小明");
        assert_eq!(claims.grants.room, "channel-uuid-1");
        assert!(claims.grants.room_join);
        assert_eq!(claims.grants.can_publish, Some(true));
        assert_eq!(claims.grants.can_subscribe, Some(true));
        assert_eq!(claims.grants.can_publish_data, Some(false));
        assert_eq!(claims.grants.can_update_own_metadata, Some(true));
        assert_eq!(claims.exp - claims.nbf, 12 * 3600);
    }

    #[test]
    fn repeated_issue_for_same_user_keeps_identity() {
        let cfg = test_cfg();
        let a = issue_token(&cfg, "u1", "小明", "c1").unwrap();
        let b = issue_token(&cfg, "u1", "小明", "c1").unwrap();
        let key = jsonwebtoken::DecodingKey::from_secret(cfg.api_secret.as_bytes());
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.validate_exp = false;
        let d1 = jsonwebtoken::decode::<serde_json::Value>(&a.token, &key, &validation).unwrap();
        let d2 = jsonwebtoken::decode::<serde_json::Value>(&b.token, &key, &validation).unwrap();
        assert_eq!(d1.claims["sub"], d2.claims["sub"]);
        assert_eq!(d1.claims["sub"], "u1");
        assert_eq!(d1.claims["name"], "小明");
    }

    #[test]
    fn token_error_message_does_not_leak_secret() {
        let cfg = test_cfg();
        let resp = issue_token(&cfg, "u1", "小明", "c1").expect("正常签发必须成功");
        assert!(!resp.token.contains(&cfg.api_secret));
        assert!(!resp.url.contains(&cfg.api_secret));
    }
}
