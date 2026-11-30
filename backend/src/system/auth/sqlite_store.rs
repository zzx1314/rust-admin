//! SQLite 版令牌存储：会话写进中台自己的库，**进程重启 / 升级重启都不掉线**，
//! 又不需要 Redis。
//!
//! 三种 [`TokenStore`] 后端的取舍：
//!
//! | | Redis | SQLite（本模块） | 内存 |
//! | --- | --- | --- | --- |
//! | 依赖 | 需要 redis-server | 用现成的 `data/users.db` | 无 |
//! | 进程重启 | 会话保留 | **会话保留** | 所有人重新登录 |
//! | 多实例 | 共享会话 | 共享（同一个库文件） | 各自独立 |
//!
//! 生产（`deploy/external-hz`）原来是 `token_store = "memory"`：这台机器不装
//! Redis，代价是**每次升级重启都把所有人踢回登录页**（`validate_token` 查不到
//! 上一进程存下的 access token → 401 → 前端 refresh 也查不到 refresh token →
//! 401 → 强制登出）。业务平台之所以重启不掉线，是因为它的 JWT **无状态**
//! （只验签名 + `exp`，密钥在 `robodog.env` 里），服务端根本不存会话。
//!
//! 本模块选了「持久化而不是无状态」，好处是保留原有语义：单会话顶号、登出走
//! `delete_token` 立刻失效、refresh 一次性轮换、改密码后能强制下线——这些都靠
//! 「服务端存的那一份」说话，改成纯无状态就全没了。
//!
//! 表结构见 `migrations/p_sys/28_create_auth_token.sql`；键名与 Redis / 内存版
//! 完全一致（`auth:token:<uid>` / `auth:refresh:<uid>`），三种后端可以随时切换
//! （切换后旧会话失效一次，属于预期）。

use std::sync::Arc;

use chrono::Utc;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, Value};

use crate::common::error::AppError;
use crate::common::traits::{DynFuture, TokenStore};

/// 存 access / refresh 两组令牌的表（迁移 28 创建）。
const TOKEN_TABLE: &str = "auth_token";

/// SQLite 版 [`TokenStore`]。
///
/// `DatabaseConnection` 内部是连接池的 `Arc`，克隆很便宜，所以这里直接持有
/// `Arc`，和仓储层共享同一个池，不会额外开连接。
pub struct SqliteTokenStore {
    conn: Arc<DatabaseConnection>,
}

impl SqliteTokenStore {
    pub fn new(conn: Arc<DatabaseConnection>) -> Self {
        Self { conn }
    }

    async fn set(&self, key: String, token: String, ttl_secs: u64) -> Result<(), AppError> {
        let now = Utc::now().timestamp();
        // TTL 到点即失效，与 Redis 的 `SET ... EX` / 内存版的 `expires_at` 一致。
        let expires_at = now.saturating_add(ttl_secs as i64);

        // 顺手清掉过期行：长期运行 + 每天登录几十次，不清会只增不减。
        self.conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "DELETE FROM {TOKEN_TABLE} WHERE expires_at IS NOT NULL AND expires_at <= ?"
                ),
                [Value::from(now)],
            ))
            .await?;

        // 同一用户再次登录 = 覆盖旧令牌（单会话顶号），因此用 upsert。
        self.conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "INSERT INTO {TOKEN_TABLE} (key, value, expires_at) VALUES (?, ?, ?) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
                     expires_at = excluded.expires_at"
                ),
                [
                    Value::from(key),
                    Value::from(token),
                    Value::from(expires_at),
                ],
            ))
            .await?;

        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<String>, AppError> {
        let now = Utc::now().timestamp();
        let row = self
            .conn
            .query_one(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "SELECT value FROM {TOKEN_TABLE} \
                     WHERE key = ? AND (expires_at IS NULL OR expires_at > ?)"
                ),
                [Value::from(key), Value::from(now)],
            ))
            .await?;

        match row {
            Some(row) => Ok(Some(row.try_get::<String>("", "value")?)),
            None => Ok(None),
        }
    }

    async fn delete(&self, key: String) -> Result<(), AppError> {
        self.conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!("DELETE FROM {TOKEN_TABLE} WHERE key = ?"),
                [Value::from(key)],
            ))
            .await?;
        Ok(())
    }
}

impl TokenStore for SqliteTokenStore {
    fn set_token(
        &self,
        user_id: &str,
        token: &str,
        ttl_secs: u64,
    ) -> DynFuture<Result<(), AppError>> {
        let (conn, key, token) = (self.conn.clone(), access_key(user_id), token.to_string());
        Box::pin(async move { SqliteTokenStore::new(conn).set(key, token, ttl_secs).await })
    }

    fn get_token(&self, user_id: &str) -> DynFuture<Result<Option<String>, AppError>> {
        let (conn, key) = (self.conn.clone(), access_key(user_id));
        Box::pin(async move { SqliteTokenStore::new(conn).get(&key).await })
    }

    fn delete_token(&self, user_id: &str) -> DynFuture<Result<(), AppError>> {
        let (conn, key) = (self.conn.clone(), access_key(user_id));
        Box::pin(async move { SqliteTokenStore::new(conn).delete(key).await })
    }

    fn set_refresh_token(
        &self,
        user_id: &str,
        token: &str,
        ttl_secs: u64,
    ) -> DynFuture<Result<(), AppError>> {
        let (conn, key, token) = (self.conn.clone(), refresh_key(user_id), token.to_string());
        Box::pin(async move { SqliteTokenStore::new(conn).set(key, token, ttl_secs).await })
    }

    fn get_refresh_token(&self, user_id: &str) -> DynFuture<Result<Option<String>, AppError>> {
        let (conn, key) = (self.conn.clone(), refresh_key(user_id));
        Box::pin(async move { SqliteTokenStore::new(conn).get(&key).await })
    }

    fn delete_refresh_token(&self, user_id: &str) -> DynFuture<Result<(), AppError>> {
        let (conn, key) = (self.conn.clone(), refresh_key(user_id));
        Box::pin(async move { SqliteTokenStore::new(conn).delete(key).await })
    }
}

/// 与 Redis / 内存版保持完全一致的键名，便于三种实现互相切换。
fn access_key(user_id: &str) -> String {
    format!("auth:token:{}", user_id)
}

fn refresh_key(user_id: &str) -> String {
    format!("auth:refresh:{}", user_id)
}
