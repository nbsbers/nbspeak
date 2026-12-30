//! 房间快照与纯函数形式的事件归并。
//!
//! 会话层把 LiveKit 房间事件映射为 [`RoomEvent`]，每次事件后用 [`apply_event`]
//! 重建权威状态 [`RoomState`]，再从状态重建 [`RoomSnapshot`] 推给 UI。
//! 这样成员增删、改名、静音、说话高亮、重连刷新都走同一条路径，
//! 最终快照总是与最新房间状态一致。

use std::collections::{BTreeMap, BTreeSet};

/// 连接状态（UI 展示用）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionState {
    #[default]
    Connected,
    /// 连接中断，正在重连（保留界面，标记“重连中”）。
    Reconnecting,
}

/// 一个成员的呈现信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// 房间内唯一标识。
    pub identity: String,
    /// 显示名（昵称）。
    pub name: String,
    /// 是否本机成员（UI 显示“我”标识）。
    pub is_local: bool,
    /// 麦克风静音标记。
    pub muted: bool,
    /// 是否在说话高亮集合中。
    pub speaking: bool,
}

/// 本机连接质量（映射 LiveKit `ConnectionQuality`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionQuality {
    #[default]
    Unknown,
    Excellent,
    Good,
    Poor,
    Lost,
}

/// 本机电平表的默认/最低值（dBFS，表示静音或无输入）。
pub const DEFAULT_METER_DB: f32 = -120.0;

/// 推送给 UI 的房间快照。列表包含本机“我”与全部远端成员；
/// 本机在前，远端按 identity 排序（确定性，便于测试）。
#[derive(Debug, Clone)]
pub struct RoomSnapshot {
    pub room: String,
    pub connection: ConnectionState,
    pub connection_quality: ConnectionQuality,
    pub members: Vec<Member>,
    /// 本机当前电平（dBFS，-120 表示静音/无输入）。
    pub meter_db: f32,
}

// 手动实现 PartialEq/Eq：电平用位模式比较，既避免 f32 无法 derive Eq，
// 又保持 NaN 等特殊值的自反性（同一状态生成的快照总是相等）。
impl PartialEq for RoomSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.room == other.room
            && self.connection == other.connection
            && self.connection_quality == other.connection_quality
            && self.members == other.members
            && self.meter_db.to_bits() == other.meter_db.to_bits()
    }
}

impl Eq for RoomSnapshot {}

/// 房间权威状态（会话线程持有，事件驱动更新）。
#[derive(Debug, Clone)]
pub struct RoomState {
    room: String,
    connection: ConnectionState,
    connection_quality: ConnectionQuality,
    /// 本机成员：identity、显示名、本机麦克风静音状态。
    local: Option<LocalParticipant>,
    /// 远端成员：identity → (显示名, 麦克风静音状态)。
    remote: BTreeMap<String, RemoteParticipant>,
    /// 最近一次报告的活跃说话人 identity 集合。
    speakers: BTreeSet<String>,
    /// 本机当前电平（dBFS）。
    meter_db: f32,
}

impl Default for RoomState {
    fn default() -> Self {
        empty_state(String::new())
    }
}

#[derive(Debug, Clone)]
struct LocalParticipant {
    identity: String,
    name: String,
    muted: bool,
}

#[derive(Debug, Clone)]
struct RemoteParticipant {
    name: String,
    muted: bool,
}

/// 与 LiveKit 无关的房间事件（会话层从 SDK 事件映射而来）。
#[derive(Debug, Clone)]
pub enum RoomEvent {
    /// 本机进入房间（连接成功后首先触发）。
    LocalEntered { identity: String, name: String },
    /// 远端成员加入。
    ParticipantConnected { identity: String, name: String },
    /// 远端成员离开。
    ParticipantDisconnected { identity: String },
    /// 远端成员改名。
    ParticipantNameChanged { identity: String, name: String },
    /// 成员（本机或远端）轨道静音。
    TrackMuted { identity: String },
    /// 成员（本机或远端）轨道取消静音。
    TrackUnmuted { identity: String },
    /// 活跃说话人集合变化（完整替换）。
    ActiveSpeakersChanged { identities: BTreeSet<String> },
    /// 本机连接质量变化。
    ConnectionQualityChanged { quality: ConnectionQuality },
    /// 连接中断，开始重连。
    Reconnecting,
    /// 重连成功：携带最新远端成员名单（会话层重新读取房间状态）。
    Reconnected {
        remote: Vec<RemoteMemberState>,
    },
}

/// 重连成功时的远端成员状态。
#[derive(Debug, Clone)]
pub struct RemoteMemberState {
    pub identity: String,
    pub name: String,
    pub muted: bool,
}

/// 应用事件，返回新状态（纯函数：不改既有状态之外的东西）。
pub fn apply_event(state: &RoomState, event: &RoomEvent) -> RoomState {
    let mut next = state.clone();
    match event {
        RoomEvent::LocalEntered { identity, name } => {
            next.local = Some(LocalParticipant {
                identity: identity.clone(),
                name: name.clone(),
                muted: false,
            });
        }
        RoomEvent::ParticipantConnected { identity, name } => {
            next.remote.insert(
                identity.clone(),
                RemoteParticipant {
                    name: name.clone(),
                    muted: false,
                },
            );
        }
        RoomEvent::ParticipantDisconnected { identity } => {
            next.remote.remove(identity);
            next.speakers.remove(identity);
        }
        RoomEvent::ParticipantNameChanged { identity, name } => {
            if next.local.as_ref().is_some_and(|p| p.identity == *identity) {
                if let Some(p) = next.local.as_mut() {
                    p.name = name.clone();
                }
            } else if let Some(p) = next.remote.get_mut(identity) {
                p.name = name.clone();
            }
        }
        RoomEvent::TrackMuted { identity } => {
            if next.local.as_ref().is_some_and(|p| p.identity == *identity) {
                if let Some(p) = next.local.as_mut() {
                    p.muted = true;
                }
            } else if let Some(p) = next.remote.get_mut(identity) {
                p.muted = true;
            }
        }
        RoomEvent::TrackUnmuted { identity } => {
            if next.local.as_ref().is_some_and(|p| p.identity == *identity) {
                if let Some(p) = next.local.as_mut() {
                    p.muted = false;
                }
            } else if let Some(p) = next.remote.get_mut(identity) {
                p.muted = false;
            }
        }
        RoomEvent::ActiveSpeakersChanged { identities } => {
            next.speakers = identities.clone();
        }
        RoomEvent::ConnectionQualityChanged { quality } => {
            next.connection_quality = *quality;
        }
        RoomEvent::Reconnecting => {
            next.connection = ConnectionState::Reconnecting;
        }
        RoomEvent::Reconnected { remote } => {
            next.connection = ConnectionState::Connected;
            // 按最新房间状态刷新远端名单（含静音状态）
            next.remote = remote
                .iter()
                .map(|m| {
                    (
                        m.identity.clone(),
                        RemoteParticipant {
                            name: m.name.clone(),
                            muted: m.muted,
                        },
                    )
                })
                .collect();
        }
    }
    next
}

/// 创建空的房间状态。
pub fn empty_state(room: impl Into<String>) -> RoomState {
    RoomState {
        room: room.into(),
        connection: ConnectionState::Connected,
        connection_quality: ConnectionQuality::Unknown,
        local: None,
        remote: BTreeMap::new(),
        speakers: BTreeSet::new(),
        meter_db: DEFAULT_METER_DB,
    }
}

/// 从权威状态重建 UI 快照。
pub fn snapshot(state: &RoomState) -> RoomSnapshot {
    let members = state.members();
    RoomSnapshot {
        room: state.room.clone(),
        connection: state.connection.clone(),
        connection_quality: state.connection_quality,
        members,
        meter_db: state.meter_db,
    }
}

impl RoomState {
    pub fn room(&self) -> &str {
        &self.room
    }

    pub fn connection(&self) -> &ConnectionState {
        &self.connection
    }

    /// 本机 identity（存在时）。
    pub fn local_identity(&self) -> Option<&str> {
        self.local.as_ref().map(|p| p.identity.as_str())
    }

    /// 本机当前电平（dBFS）。
    pub fn meter_db(&self) -> f32 {
        self.meter_db
    }

    pub fn connection_quality(&self) -> ConnectionQuality {
        self.connection_quality
    }

    /// 返回更新了本机连接质量的新状态。
    pub fn with_connection_quality(mut self, quality: ConnectionQuality) -> Self {
        self.connection_quality = quality;
        self
    }

    /// 返回更新了本机电平的新状态（纯函数，不修改原状态）。
    pub fn with_meter_db(mut self, meter_db: f32) -> Self {
        self.meter_db = meter_db;
        self
    }

    /// 全部成员（本机在前，远端按 identity 排序）；speaking 取说话人集合与成员的交集。
    fn members(&self) -> Vec<Member> {
        let mut members = Vec::new();
        if let Some(local) = &self.local {
            members.push(Member {
                identity: local.identity.clone(),
                name: local.name.clone(),
                is_local: true,
                muted: local.muted,
                speaking: self.speakers.contains(&local.identity),
            });
        }
        for (identity, remote) in &self.remote {
            members.push(Member {
                identity: identity.clone(),
                name: remote.name.clone(),
                is_local: false,
                muted: remote.muted,
                speaking: self.speakers.contains(identity),
            });
        }
        members
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> RoomState {
        let s = empty_state("开黑一队");
        apply_event(
            &s,
            &RoomEvent::LocalEntered {
                identity: "local-1".into(),
                name: "小明".into(),
            },
        )
    }

    #[test]
    fn local_member_appears_with_me_flag() {
        let snap = snapshot(&state());
        assert_eq!(snap.room, "开黑一队");
        assert_eq!(snap.members.len(), 1);
        assert!(snap.members[0].is_local);
        assert_eq!(snap.members[0].name, "小明");
        assert!(!snap.members[0].muted);
    }

    #[test]
    fn participant_connected_appears_in_list() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let snap = snapshot(&s2);
        assert_eq!(snap.members.len(), 2);
        assert!(snap.members[0].is_local, "本机在前");
        let aqiang = &snap.members[1];
        assert_eq!(aqiang.name, "阿强");
        assert!(!aqiang.is_local);
        assert!(!aqiang.muted);
        assert!(!aqiang.speaking);
    }

    #[test]
    fn participant_disconnected_is_removed() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let s3 = apply_event(
            &s2,
            &RoomEvent::ParticipantDisconnected {
                identity: "remote-1".into(),
            },
        );
        let snap = snapshot(&s3);
        assert_eq!(snap.members.len(), 1);
        assert!(snap.members[0].is_local, "离开后只剩本机，其他成员保持不变");
    }

    #[test]
    fn rename_is_reflected() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let s3 = apply_event(
            &s2,
            &RoomEvent::ParticipantNameChanged {
                identity: "remote-1".into(),
                name: "强哥".into(),
            },
        );
        let snap = snapshot(&s3);
        assert_eq!(snap.members[1].name, "强哥");
    }

    #[test]
    fn remote_mute_syncs() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let s3 = apply_event(
            &s2,
            &RoomEvent::TrackMuted {
                identity: "remote-1".into(),
            },
        );
        assert!(snapshot(&s3).members[1].muted);
        let s4 = apply_event(
            &s3,
            &RoomEvent::TrackUnmuted {
                identity: "remote-1".into(),
            },
        );
        assert!(!snapshot(&s4).members[1].muted);
    }

    #[test]
    fn local_mute_syncs() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::TrackMuted {
                identity: "local-1".into(),
            },
        );
        let snap = snapshot(&s2);
        assert!(snap.members[0].muted, "本机静音标记必须同步");
        let s3 = apply_event(
            &s2,
            &RoomEvent::TrackUnmuted {
                identity: "local-1".into(),
            },
        );
        assert!(!snapshot(&s3).members[0].muted);
    }

    #[test]
    fn speaker_highlight_and_clear() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let s3 = apply_event(
            &s2,
            &RoomEvent::ActiveSpeakersChanged {
                identities: BTreeSet::from(["remote-1".to_string()]),
            },
        );
        let snap = snapshot(&s3);
        assert!(snap.members[1].speaking, "说话成员高亮");
        assert!(!snap.members[0].speaking);
        // 停止说话 → 取消高亮
        let s4 = apply_event(
            &s3,
            &RoomEvent::ActiveSpeakersChanged {
                identities: BTreeSet::new(),
            },
        );
        assert!(!snapshot(&s4).members[1].speaking);
        // 离开 → 高亮自动取消（交集不再包含已离开成员）
        let s5 = apply_event(
            &s3,
            &RoomEvent::ParticipantDisconnected {
                identity: "remote-1".into(),
            },
        );
        let snap5 = snapshot(&s5);
        assert_eq!(snap5.members.len(), 1);
    }

    #[test]
    fn reconnecting_keeps_list_and_marks_state() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let s3 = apply_event(&s2, &RoomEvent::Reconnecting);
        let snap = snapshot(&s3);
        assert_eq!(snap.connection, ConnectionState::Reconnecting);
        assert_eq!(snap.members.len(), 2, "重连中保留界面与成员列表");
    }

    #[test]
    fn reconnected_rebuilds_from_latest_roster() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        let s3 = apply_event(&s2, &RoomEvent::Reconnecting);
        // 重连成功：远端名单已变化（阿强改名强哥，且新增小美；旧数据整体替换）
        let s4 = apply_event(
            &s3,
            &RoomEvent::Reconnected {
                remote: vec![
                    RemoteMemberState {
                        identity: "remote-1".into(),
                        name: "强哥".into(),
                        muted: true,
                    },
                    RemoteMemberState {
                        identity: "remote-2".into(),
                        name: "小美".into(),
                        muted: false,
                    },
                ],
            },
        );
        let snap = snapshot(&s4);
        assert_eq!(snap.connection, ConnectionState::Connected);
        assert_eq!(snap.members.len(), 3, "本机 + 2 远端");
        assert_eq!(snap.members[1].name, "强哥");
        assert!(snap.members[1].muted, "重连刷新必须携带最新静音状态");
        assert_eq!(snap.members[2].name, "小美");
    }

    #[test]
    fn local_speaking_uses_livekit_active_speakers_set() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ActiveSpeakersChanged {
                identities: BTreeSet::from(["local-1".to_string()]),
            },
        );
        assert!(snapshot(&s2).members[0].speaking, "本机说话高亮来自 LiveKit 活跃说话人集合");
        let s3 = apply_event(
            &s2,
            &RoomEvent::ActiveSpeakersChanged {
                identities: BTreeSet::new(),
            },
        );
        assert!(!snapshot(&s3).members[0].speaking);
    }

    #[test]
    fn connection_quality_roundtrips_and_defaults_unknown() {
        let s = state();
        assert_eq!(snapshot(&s).connection_quality, ConnectionQuality::Unknown);
        for q in [
            ConnectionQuality::Excellent,
            ConnectionQuality::Good,
            ConnectionQuality::Poor,
            ConnectionQuality::Lost,
            ConnectionQuality::Unknown,
        ] {
            let s2 = apply_event(&s, &RoomEvent::ConnectionQualityChanged { quality: q });
            assert_eq!(snapshot(&s2).connection_quality, q);
            assert_eq!(s2.connection_quality(), q);
        }
    }

    #[test]
    fn local_rename_updates_local_member_name() {
        let s2 = apply_event(
            &state(),
            &RoomEvent::ParticipantNameChanged {
                identity: "local-1".into(),
                name: "新名".into(),
            },
        );
        assert_eq!(snapshot(&s2).members[0].name, "新名");
    }

    #[test]
    fn events_apply_purely() {
        let base = state();
        let _ = apply_event(
            &base,
            &RoomEvent::ParticipantConnected {
                identity: "remote-1".into(),
                name: "阿强".into(),
            },
        );
        // 原状态不被修改
        assert_eq!(snapshot(&base).members.len(), 1, "apply_event 必须是纯函数");
    }
}
