//! 基于 LiveKit RoomService 的频道在线成员查询（短超时、失败降级为空）。

use std::collections::HashMap;
use std::time::Duration;

use livekit_api::services::room::RoomClient;
use serde::Serialize;

use crate::config::Config;

/// 在线成员（user_id + 昵称）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresenceMember {
    pub user_id: String,
    pub name: String,
}

/// 把 LIVEKIT_URL 的 ws/wss 转为 RoomService 使用的 http/https。
pub fn service_url(livekit_url: &str) -> String {
    if let Some(rest) = livekit_url.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = livekit_url.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        livekit_url.to_string()
    }
}

pub fn room_client(cfg: &Config) -> RoomClient {
    RoomClient::with_api_key(
        &service_url(&cfg.livekit_url),
        &cfg.api_key,
        &cfg.api_secret,
    )
}

/// 查询指定频道的在线成员；任何失败都降级为对应频道空列表。
pub async fn query_channels(
    cfg: &Config,
    channel_ids: &[String],
    timeout: Duration,
) -> HashMap<String, Vec<PresenceMember>> {
    let mut out: HashMap<String, Vec<PresenceMember>> = channel_ids
        .iter()
        .map(|id| (id.clone(), Vec::new()))
        .collect();
    if channel_ids.is_empty() {
        return out;
    }
    let client = room_client(cfg);
    let future = async {
        let rooms = client.list_rooms(channel_ids.to_vec()).await.ok()?;
        let active: Vec<String> = rooms.into_iter().map(|room| room.name).collect();
        let mut result: HashMap<String, Vec<PresenceMember>> = HashMap::new();
        for room_name in active {
            if let Ok(participants) = client.list_participants(&room_name).await {
                let members = participants
                    .into_iter()
                    .map(|p| PresenceMember {
                        user_id: p.identity,
                        name: p.name,
                    })
                    .collect();
                result.insert(room_name, members);
            }
        }
        Some(result)
    };
    if let Ok(Some(found)) = tokio::time::timeout(timeout, future).await {
        for (room_name, members) in found {
            if out.contains_key(&room_name) {
                out.insert(room_name, members);
            }
        }
    }
    out
}

/// 域详情查询使用的短超时。
pub const PRESENCE_TIMEOUT: Duration = Duration::from_secs(2);

/// 尽力关闭房间（删除频道/域时调用），失败忽略。
pub async fn delete_rooms_best_effort(cfg: &Config, room_names: &[String]) {
    if room_names.is_empty() {
        return;
    }
    let client = room_client(cfg);
    let _ = tokio::time::timeout(PRESENCE_TIMEOUT, async {
        for name in room_names {
            let _ = client.delete_room(name).await;
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg(url: &str) -> Config {
        Config {
            livekit_url: url.to_string(),
            api_key: "k".into(),
            api_secret: "s".into(),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            update_dir: std::env::temp_dir().join("nbspeak-presence-test-updates"),
            data_dir: std::env::temp_dir().join("nbspeak-presence-test-data"),
            stun_urls: Vec::new(),
            stun_bind_addr: None,
        }
    }

    #[test]
    fn ws_and_wss_are_converted_to_http_schemes() {
        assert_eq!(service_url("ws://127.0.0.1:7880"), "http://127.0.0.1:7880");
        assert_eq!(service_url("wss://voice.example.com"), "https://voice.example.com");
    }

    #[tokio::test]
    async fn livekit_unavailable_degrades_to_empty_participants() {
        // 端口 1 上无服务：RoomService 必然失败，结果仍包含每个频道且为空。
        let cfg = test_cfg("ws://127.0.0.1:1");
        let ids = vec!["c1".to_string(), "c2".to_string()];
        let result = query_channels(&cfg, &ids, Duration::from_millis(500)).await;
        assert_eq!(result.len(), 2);
        assert!(result["c1"].is_empty());
        assert!(result["c2"].is_empty());
    }

    #[tokio::test]
    async fn empty_channel_list_returns_empty_map() {
        let cfg = test_cfg("ws://127.0.0.1:1");
        let result = query_channels(&cfg, &[], Duration::from_millis(100)).await;
        assert!(result.is_empty());
    }
}
