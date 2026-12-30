//! 集中式权限模型：当前角色 owner/member，权限点可扩展。

use crate::db::Db;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Member => "member",
        }
    }

    pub fn from_db(value: &str) -> Option<Role> {
        match value {
            "owner" => Some(Role::Owner),
            "member" => Some(Role::Member),
            _ => None,
        }
    }

    pub fn is_owner(self) -> bool {
        matches!(self, Role::Owner)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Permission {
    ViewDomain,
    JoinVoice,
    ManageChannels,
    ManageDomain,
    ManageInvite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionSet(u8);

impl PermissionSet {
    pub fn contains(self, permission: Permission) -> bool {
        let bit = match permission {
            Permission::ViewDomain => 1 << 0,
            Permission::JoinVoice => 1 << 1,
            Permission::ManageChannels => 1 << 2,
            Permission::ManageDomain => 1 << 3,
            Permission::ManageInvite => 1 << 4,
        };
        self.0 & bit != 0
    }
}

/// 当前角色权限映射（后续新增角色/频道覆盖在此扩展）。
pub fn permissions_for(role: Role) -> PermissionSet {
    let bits = match role {
        Role::Member => (1 << 0) | (1 << 1),
        Role::Owner => (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4),
    };
    PermissionSet(bits)
}

/// 普通成员可自助退出域；域主不可退出自己的域。
pub fn can_leave_domain(role: Role) -> bool {
    role == Role::Member
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainAccess {
    pub domain_id: String,
    pub role: Role,
    pub permissions: PermissionSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthzError {
    /// 目标域/频道不存在。
    NotFound,
    /// 未加入域或缺少所需权限。
    Forbidden,
    Internal,
}

/// 查询用户在域中的角色。
pub async fn member_role(
    db: &Db,
    user_id: &str,
    domain_id: &str,
) -> Result<Option<Role>, AuthzError> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT role FROM domain_members WHERE domain_id = ? AND user_id = ?")
            .bind(domain_id)
            .bind(user_id)
            .fetch_optional(db.pool())
            .await
            .map_err(|_| AuthzError::Internal)?;
    match row {
        Some((role,)) => Role::from_db(&role).map(Some).ok_or(AuthzError::Internal),
        None => Ok(None),
    }
}

async fn domain_exists(db: &Db, domain_id: &str) -> Result<bool, AuthzError> {
    let row: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM domains WHERE domain_id = ?")
        .bind(domain_id)
        .fetch_optional(db.pool())
        .await
        .map_err(|_| AuthzError::Internal)?;
    Ok(row.is_some())
}

/// 统一域权限校验入口：所有域/频道/令牌操作都经此授权。
pub async fn require_domain_permission(
    db: &Db,
    user_id: &str,
    domain_id: &str,
    permission: Permission,
) -> Result<DomainAccess, AuthzError> {
    let role = match member_role(db, user_id, domain_id).await? {
        Some(role) => role,
        None => {
            if domain_exists(db, domain_id).await? {
                return Err(AuthzError::Forbidden);
            }
            return Err(AuthzError::NotFound);
        }
    };
    let permissions = permissions_for(role);
    if !permissions.contains(permission) {
        return Err(AuthzError::Forbidden);
    }
    Ok(DomainAccess {
        domain_id: domain_id.to_string(),
        role,
        permissions,
    })
}

/// 通过频道 ID 查询所属域；频道不存在返回 NotFound。
pub async fn domain_for_channel(
    db: &Db,
    channel_id: &str,
) -> Result<String, AuthzError> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT domain_id FROM voice_channels WHERE channel_id = ?")
            .bind(channel_id)
            .fetch_optional(db.pool())
            .await
            .map_err(|_| AuthzError::Internal)?;
    row.map(|(domain_id,)| domain_id).ok_or(AuthzError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    #[test]
    fn role_permission_matrix() {
        let member = permissions_for(Role::Member);
        assert!(member.contains(Permission::ViewDomain));
        assert!(member.contains(Permission::JoinVoice));
        assert!(!member.contains(Permission::ManageChannels));
        assert!(!member.contains(Permission::ManageDomain));
        assert!(!member.contains(Permission::ManageInvite));

        let owner = permissions_for(Role::Owner);
        for p in [
            Permission::ViewDomain,
            Permission::JoinVoice,
            Permission::ManageChannels,
            Permission::ManageDomain,
            Permission::ManageInvite,
        ] {
            assert!(owner.contains(p), "owner 应有 {p:?}");
        }
    }

    #[test]
    fn leave_only_allowed_for_members() {
        assert!(can_leave_domain(Role::Member));
        assert!(!can_leave_domain(Role::Owner));
    }

    async fn seed_domain(db: &Db, domain_id: &str) {
        sqlx::query(
            "INSERT INTO domains (domain_id, name, invite_code, created_at, updated_at) VALUES (?, '域', ?, 1, 1)",
        )
        .bind(domain_id)
        .bind(format!("invite-{domain_id}"))
        .execute(db.pool())
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn permission_query_handles_member_owner_and_non_member() {
        let db = temp_db("perm").await;
        seed_domain(&db, "d1").await;
        sqlx::query(
            "INSERT INTO users (user_id, nickname, created_at, updated_at) VALUES ('owner','o',1,1),('member','m',1,1),('outsider','x',1,1)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO domain_members (domain_id, user_id, role, joined_at) VALUES ('d1','owner','owner',1),('d1','member','member',1)",
        )
        .execute(db.pool())
        .await
        .unwrap();

        let access = require_domain_permission(&db, "member", "d1", Permission::ViewDomain)
            .await
            .unwrap();
        assert_eq!(access.role, Role::Member);
        assert!(require_domain_permission(&db, "member", "d1", Permission::JoinVoice).await.is_ok());
        assert_eq!(
            require_domain_permission(&db, "member", "d1", Permission::ManageChannels).await,
            Err(AuthzError::Forbidden)
        );
        assert_eq!(
            require_domain_permission(&db, "owner", "d1", Permission::ManageInvite).await.unwrap().role,
            Role::Owner
        );
        assert_eq!(
            require_domain_permission(&db, "outsider", "d1", Permission::ViewDomain).await,
            Err(AuthzError::Forbidden)
        );
        assert_eq!(
            require_domain_permission(&db, "outsider", "no-such", Permission::ViewDomain).await,
            Err(AuthzError::NotFound)
        );
    }
}
