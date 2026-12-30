//! 域、邀请码与语音频道的业务逻辑（全部经集中权限层授权）。

use serde::Serialize;

use crate::config::Config;
use crate::db::{Db, now_unix};
use crate::identity::{generate_invite_code, new_user_id, validate_channel_name, validate_domain_name};
use crate::permissions::{
    AuthzError, Permission, Role, can_leave_domain, domain_for_channel, member_role,
    require_domain_permission,
};
use crate::presence::{self, PRESENCE_TIMEOUT, PresenceMember};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomainSummary {
    pub domain_id: String,
    pub name: String,
    pub role: String,
    pub is_owner: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreatedDomain {
    pub domain_id: String,
    pub name: String,
    pub role: String,
    pub is_owner: bool,
    pub invite_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelInfo {
    pub channel_id: String,
    pub name: String,
    pub position: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelDetail {
    pub channel_id: String,
    pub name: String,
    pub position: i64,
    pub participants: Vec<PresenceMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomainDetail {
    pub domain_id: String,
    pub name: String,
    pub role: String,
    pub is_owner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
    pub channels: Vec<ChannelDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    BadRequest(String),
    NotFound,
    Forbidden,
    Conflict(String),
    Internal,
}

impl From<AuthzError> for DomainError {
    fn from(value: AuthzError) -> Self {
        match value {
            AuthzError::NotFound => DomainError::NotFound,
            AuthzError::Forbidden => DomainError::Forbidden,
            AuthzError::Internal => DomainError::Internal,
        }
    }
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.to_string().contains("UNIQUE constraint failed")
}

fn summary(domain_id: String, name: String, role: Role) -> DomainSummary {
    DomainSummary {
        domain_id,
        name,
        role: role.as_str().to_string(),
        is_owner: role.is_owner(),
    }
}

pub async fn list_domains(db: &Db, user_id: &str) -> Result<Vec<DomainSummary>, DomainError> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT d.domain_id, d.name, dm.role \
         FROM domain_members dm JOIN domains d ON d.domain_id = dm.domain_id \
         WHERE dm.user_id = ? ORDER BY dm.joined_at ASC, d.domain_id ASC",
    )
    .bind(user_id)
    .fetch_all(db.pool())
    .await
    .map_err(|_| DomainError::Internal)?;
    Ok(rows
        .into_iter()
        .filter_map(|(domain_id, name, role)| {
            Role::from_db(&role).map(|role| summary(domain_id, name, role))
        })
        .collect())
}

pub async fn create_domain(
    db: &Db,
    user_id: &str,
    raw_name: &str,
) -> Result<CreatedDomain, DomainError> {
    let name = validate_domain_name(raw_name).map_err(DomainError::BadRequest)?;
    let domain_id = new_user_id();
    let now = now_unix();
    for _ in 0..8 {
        let invite_code = generate_invite_code();
        let mut tx = db.pool().begin().await.map_err(|_| DomainError::Internal)?;
        let inserted = sqlx::query(
            "INSERT INTO domains (domain_id, name, invite_code, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&domain_id)
        .bind(&name)
        .bind(&invite_code)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await;
        match inserted {
            Ok(_) => {
                sqlx::query(
                    "INSERT INTO domain_members (domain_id, user_id, role, joined_at) VALUES (?, ?, 'owner', ?)",
                )
                .bind(&domain_id)
                .bind(user_id)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(|_| DomainError::Internal)?;
                tx.commit().await.map_err(|_| DomainError::Internal)?;
                return Ok(CreatedDomain {
                    domain_id,
                    name,
                    role: "owner".to_string(),
                    is_owner: true,
                    invite_code,
                });
            }
            Err(err) if is_unique_violation(&err) => {
                let _ = tx.rollback().await;
                continue;
            }
            Err(_) => return Err(DomainError::Internal),
        }
    }
    Err(DomainError::Internal)
}

pub async fn join_domain(
    db: &Db,
    user_id: &str,
    raw_invite: &str,
) -> Result<DomainSummary, DomainError> {
    let invite = raw_invite.trim();
    if invite.is_empty() {
        return Err(DomainError::BadRequest("邀请码不能为空".to_string()));
    }
    let domain: Option<(String, String)> =
        sqlx::query_as("SELECT domain_id, name FROM domains WHERE invite_code = ?")
            .bind(invite)
            .fetch_optional(db.pool())
            .await
            .map_err(|_| DomainError::Internal)?;
    let Some((domain_id, name)) = domain else {
        return Err(DomainError::NotFound);
    };
    let now = now_unix();
    sqlx::query(
        "INSERT OR IGNORE INTO domain_members (domain_id, user_id, role, joined_at) VALUES (?, ?, 'member', ?)",
    )
    .bind(&domain_id)
    .bind(user_id)
    .bind(now)
    .execute(db.pool())
    .await
    .map_err(|_| DomainError::Internal)?;
    let role = member_role(db, user_id, &domain_id)
        .await?
        .ok_or(DomainError::Internal)?;
    Ok(summary(domain_id, name, role))
}

pub async fn domain_detail(
    db: &Db,
    cfg: &Config,
    user_id: &str,
    domain_id: &str,
) -> Result<DomainDetail, DomainError> {
    let access =
        require_domain_permission(db, user_id, domain_id, Permission::ViewDomain).await?;
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT name, invite_code FROM domains WHERE domain_id = ?")
            .bind(domain_id)
            .fetch_optional(db.pool())
            .await
            .map_err(|_| DomainError::Internal)?;
    let Some((name, invite_code)) = row else {
        return Err(DomainError::NotFound);
    };
    let channels: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT channel_id, name, position FROM voice_channels WHERE domain_id = ? ORDER BY position ASC, channel_id ASC",
    )
    .bind(domain_id)
    .fetch_all(db.pool())
    .await
    .map_err(|_| DomainError::Internal)?;
    let ids: Vec<String> = channels.iter().map(|(id, _, _)| id.clone()).collect();
    let mut presence_map = presence::query_channels(cfg, &ids, PRESENCE_TIMEOUT).await;
    let channels = channels
        .into_iter()
        .map(|(channel_id, name, position)| {
            let participants = presence_map.remove(&channel_id).unwrap_or_default();
            ChannelDetail {
                channel_id,
                name,
                position,
                participants,
            }
        })
        .collect();
    let is_owner = access.role.is_owner();
    Ok(DomainDetail {
        domain_id: domain_id.to_string(),
        name,
        role: access.role.as_str().to_string(),
        is_owner,
        invite_code: if is_owner { Some(invite_code) } else { None },
        channels,
    })
}

pub async fn rename_domain(
    db: &Db,
    user_id: &str,
    domain_id: &str,
    raw_name: &str,
) -> Result<DomainSummary, DomainError> {
    let access =
        require_domain_permission(db, user_id, domain_id, Permission::ManageDomain).await?;
    let name = validate_domain_name(raw_name).map_err(DomainError::BadRequest)?;
    let now = now_unix();
    let result = sqlx::query("UPDATE domains SET name = ?, updated_at = ? WHERE domain_id = ?")
        .bind(&name)
        .bind(now)
        .bind(domain_id)
        .execute(db.pool())
        .await
        .map_err(|_| DomainError::Internal)?;
    if result.rows_affected() == 0 {
        return Err(DomainError::NotFound);
    }
    Ok(summary(domain_id.to_string(), name, access.role))
}

pub async fn rotate_invite(
    db: &Db,
    user_id: &str,
    domain_id: &str,
) -> Result<String, DomainError> {
    require_domain_permission(db, user_id, domain_id, Permission::ManageInvite).await?;
    let now = now_unix();
    for _ in 0..8 {
        let code = generate_invite_code();
        let result =
            sqlx::query("UPDATE domains SET invite_code = ?, updated_at = ? WHERE domain_id = ?")
                .bind(&code)
                .bind(now)
                .bind(domain_id)
                .execute(db.pool())
                .await;
        match result {
            Ok(done) if done.rows_affected() > 0 => return Ok(code),
            Ok(_) => return Err(DomainError::NotFound),
            Err(err) if is_unique_violation(&err) => continue,
            Err(_) => return Err(DomainError::Internal),
        }
    }
    Err(DomainError::Internal)
}

pub async fn delete_domain(
    db: &Db,
    cfg: &Config,
    user_id: &str,
    domain_id: &str,
) -> Result<(), DomainError> {
    require_domain_permission(db, user_id, domain_id, Permission::ManageDomain).await?;
    let channel_ids: Vec<(String,)> =
        sqlx::query_as("SELECT channel_id FROM voice_channels WHERE domain_id = ?")
            .bind(domain_id)
            .fetch_all(db.pool())
            .await
            .map_err(|_| DomainError::Internal)?;
    let result = sqlx::query("DELETE FROM domains WHERE domain_id = ?")
        .bind(domain_id)
        .execute(db.pool())
        .await
        .map_err(|_| DomainError::Internal)?;
    if result.rows_affected() == 0 {
        return Err(DomainError::NotFound);
    }
    let rooms: Vec<String> = channel_ids.into_iter().map(|(id,)| id).collect();
    presence::delete_rooms_best_effort(cfg, &rooms).await;
    Ok(())
}

pub async fn leave_domain(db: &Db, user_id: &str, domain_id: &str) -> Result<(), DomainError> {
    let role = match member_role(db, user_id, domain_id).await? {
        Some(role) => role,
        None => {
            let exists: Option<(i64,)> =
                sqlx::query_as("SELECT 1 FROM domains WHERE domain_id = ?")
                    .bind(domain_id)
                    .fetch_optional(db.pool())
                    .await
                    .map_err(|_| DomainError::Internal)?;
            return Err(if exists.is_some() {
                DomainError::Forbidden
            } else {
                DomainError::NotFound
            });
        }
    };
    if !can_leave_domain(role) {
        return Err(DomainError::BadRequest("域主不能退出自己的域".to_string()));
    }
    sqlx::query("DELETE FROM domain_members WHERE domain_id = ? AND user_id = ?")
        .bind(domain_id)
        .bind(user_id)
        .execute(db.pool())
        .await
        .map_err(|_| DomainError::Internal)?;
    Ok(())
}

pub async fn create_channel(
    db: &Db,
    user_id: &str,
    domain_id: &str,
    raw_name: &str,
) -> Result<ChannelInfo, DomainError> {
    require_domain_permission(db, user_id, domain_id, Permission::ManageChannels).await?;
    let name = validate_channel_name(raw_name).map_err(DomainError::BadRequest)?;
    let channel_id = new_user_id();
    let now = now_unix();
    let mut tx = db.pool().begin().await.map_err(|_| DomainError::Internal)?;
    let (position,): (i64,) =
        sqlx::query_as("SELECT COALESCE(MAX(position), -1) + 1 FROM voice_channels WHERE domain_id = ?")
            .bind(domain_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| DomainError::Internal)?;
    let inserted = sqlx::query(
        "INSERT INTO voice_channels (channel_id, domain_id, name, position, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&channel_id)
    .bind(domain_id)
    .bind(&name)
    .bind(position)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {
            tx.commit().await.map_err(|_| DomainError::Internal)?;
            Ok(ChannelInfo {
                channel_id,
                name,
                position,
            })
        }
        Err(err) if is_unique_violation(&err) => {
            let _ = tx.rollback().await;
            Err(DomainError::Conflict("频道名已存在".to_string()))
        }
        Err(_) => Err(DomainError::Internal),
    }
}

pub async fn rename_channel(
    db: &Db,
    user_id: &str,
    channel_id: &str,
    raw_name: &str,
) -> Result<ChannelInfo, DomainError> {
    let domain_id = domain_for_channel(db, channel_id).await?;
    require_domain_permission(db, user_id, &domain_id, Permission::ManageChannels).await?;
    let name = validate_channel_name(raw_name).map_err(DomainError::BadRequest)?;
    let now = now_unix();
    let result = sqlx::query(
        "UPDATE voice_channels SET name = ?, updated_at = ? WHERE channel_id = ?",
    )
    .bind(&name)
    .bind(now)
    .bind(channel_id)
    .execute(db.pool())
    .await;
    match result {
        Ok(done) if done.rows_affected() > 0 => {}
        Ok(_) => return Err(DomainError::NotFound),
        Err(err) if is_unique_violation(&err) => {
            return Err(DomainError::Conflict("频道名已存在".to_string()));
        }
        Err(_) => return Err(DomainError::Internal),
    }
    let (position,): (i64,) =
        sqlx::query_as("SELECT position FROM voice_channels WHERE channel_id = ?")
            .bind(channel_id)
            .fetch_one(db.pool())
            .await
            .map_err(|_| DomainError::Internal)?;
    Ok(ChannelInfo {
        channel_id: channel_id.to_string(),
        name,
        position,
    })
}

pub async fn delete_channel(
    db: &Db,
    cfg: &Config,
    user_id: &str,
    channel_id: &str,
) -> Result<(), DomainError> {
    let domain_id = domain_for_channel(db, channel_id).await?;
    require_domain_permission(db, user_id, &domain_id, Permission::ManageChannels).await?;
    let result = sqlx::query("DELETE FROM voice_channels WHERE channel_id = ?")
        .bind(channel_id)
        .execute(db.pool())
        .await
        .map_err(|_| DomainError::Internal)?;
    if result.rows_affected() == 0 {
        return Err(DomainError::NotFound);
    }
    presence::delete_rooms_best_effort(cfg, &[channel_id.to_string()]).await;
    Ok(())
}
