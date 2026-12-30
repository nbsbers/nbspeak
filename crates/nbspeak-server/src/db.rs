//! SQLite 连接池与迁移。

use std::path::Path;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

/// 数据目录中的数据库文件名。
pub const DB_FILE_NAME: &str = "nbspeak.db";

#[derive(Clone, Debug)]
pub struct Db {
    pool: SqlitePool,
}

impl Db {
    /// 打开/创建 SQLite 数据库并执行嵌入的迁移。
    pub async fn connect(data_dir: &Path) -> Result<Db, String> {
        tokio::fs::create_dir_all(data_dir)
            .await
            .map_err(|e| format!("无法创建数据目录 {}：{e}", data_dir.display()))?;
        let path = data_dir.join(DB_FILE_NAME);
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(|e| format!("无法打开数据库 {}：{e}", path.display()))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| format!("数据库迁移失败：{e}"))?;
        Ok(Db { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

/// 当前 Unix 时间戳（秒）。
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
pub mod test_support {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// 每个测试独立的临时数据目录（不共享 sqlite::memory:）。
    pub fn temp_data_dir(tag: &str) -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "nbspeak-server-{tag}-{}-{n}",
            std::process::id()
        ))
    }

    pub async fn temp_db(tag: &str) -> Db {
        let dir = temp_data_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        Db::connect(&dir).await.expect("初始化临时数据库")
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    #[tokio::test]
    async fn restart_reuses_same_database_file() {
        let dir = temp_data_dir("restart");
        let _ = std::fs::remove_dir_all(&dir);
        {
            let db = Db::connect(&dir).await.expect("首次打开");
            sqlx::query("INSERT INTO users (user_id, nickname, created_at, updated_at) VALUES ('u1','小明',1,1)")
                .execute(db.pool())
                .await
                .unwrap();
        }
        let db = Db::connect(&dir).await.expect("重启打开");
        let nickname: String = sqlx::query_scalar("SELECT nickname FROM users WHERE user_id='u1'")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(nickname, "小明", "重启后数据应保留");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn foreign_keys_are_enabled() {
        let db = temp_db("fk").await;
        let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(enabled, 1, "外键约束必须启用");
        let result = sqlx::query(
            "INSERT INTO domain_members (domain_id, user_id, role, joined_at) VALUES ('no-such-domain','u1','member',1)",
        )
        .execute(db.pool())
        .await;
        assert!(result.is_err(), "违反外键的写入必须失败");
    }

    #[tokio::test]
    async fn corrupt_database_fails_with_clear_error() {
        let dir = temp_data_dir("corrupt");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(DB_FILE_NAME), b"this is not a sqlite database").unwrap();
        let err = Db::connect(&dir).await.expect_err("损坏数据库必须报错");
        assert!(
            err.contains("数据库") || err.contains("迁移"),
            "错误应说明数据库失败：{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unusable_data_dir_fails_with_clear_error() {
        let base = temp_data_dir("unusable");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.parent().unwrap()).ok();
        std::fs::write(&base, b"file blocks directory").unwrap();
        let nested = base.join("data");
        let err = Db::connect(&nested).await.expect_err("不可用目录必须报错");
        assert!(err.contains("数据目录"), "错误应说明数据目录：{err}");
        let _ = std::fs::remove_file(&base);
    }
}
