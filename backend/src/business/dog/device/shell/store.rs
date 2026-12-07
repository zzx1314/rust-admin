//! 远程终端执行台账（`dog_shell_exec`）。
//!
//! 内存里的实时输出（[`super::hub`]）只活几分钟，命令结束后页面回放、事后追查
//! 「谁在这台机器上跑了什么」都靠这张表。输出**截断后**落库（默认 64 KiB，
//! 尾部保留）：终端可能刷出几百 MB 日志，整段塞进 SQLite 既拖慢页面也没意义。

use crate::common::error::AppError;
use crate::common::util::format_datetime;
use chrono::{Duration, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, Statement, Value,
};
use std::sync::Arc;

/// 落库输出上限：够看清报错，又不会把库撑大。
pub const DB_OUTPUT_LIMIT: usize = 64 * 1024;
/// 历史保留天数（每次下发新命令顺手清一次）。
pub const KEEP_DAYS: i64 = 30;

/// 一条执行记录（列表 / 回放只需要这些字段）。
#[derive(Debug, Clone, FromQueryResult)]
pub struct ShellExecRecord {
    pub exec_id: String,
    pub device_code: String,
    pub username: String,
    pub command: String,
    pub cwd: Option<String>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub output_text: Option<String>,
    pub output_bytes: i64,
    pub truncated: i64,
    pub duration_ms: Option<i64>,
    pub error: Option<String>,
    pub create_time: String,
    pub update_time: Option<String>,
}

/// 命令结束时的结论字段（参数多，打包成结构体，避免调用点漏项）。
pub struct FinishShellExec<'a> {
    pub status: &'a str,
    pub exit_code: Option<i32>,
    pub output: &'a str,
    pub output_bytes: i64,
    pub truncated: bool,
    pub duration_ms: Option<i64>,
    pub error: Option<&'a str>,
}

/// 新命令的落库字段。
pub struct NewShellExec<'a> {
    pub exec_id: &'a str,
    pub device_code: &'a str,
    pub user_id: i64,
    pub username: &'a str,
    pub command: &'a str,
    pub cwd: Option<&'a str>,
}

#[derive(Clone)]
pub struct ShellStore {
    conn: Arc<DatabaseConnection>,
}

impl ShellStore {
    pub fn new(conn: Arc<DatabaseConnection>) -> Self {
        Self { conn }
    }

    pub async fn insert(&self, record: NewShellExec<'_>) -> Result<(), AppError> {
        let now = format_datetime(Utc::now());
        self.conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO dog_shell_exec \
                 (exec_id, device_code, user_id, username, command, cwd, status, \
                  output_bytes, truncated, create_time, is_deleted) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', 0, 0, ?7, 0)",
                vec![
                    Value::from(record.exec_id.trim()),
                    Value::from(record.device_code.trim()),
                    Value::from(record.user_id),
                    Value::from(record.username.trim()),
                    Value::from(record.command),
                    record.cwd.map(|cwd| Value::from(cwd.trim())).unwrap_or(Value::String(None)),
                    Value::from(now),
                ],
            ))
            .await
            .map_err(AppError::DatabaseError)?;
        Ok(())
    }

    /// 命令结束（成功 / 失败 / 超时 / 取消 / 断线）写结论。
    pub async fn finish(
        &self,
        exec_id: &str,
        finish: FinishShellExec<'_>,
    ) -> Result<(), AppError> {
        self.conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE dog_shell_exec SET status = ?1, exit_code = ?2, output_text = ?3, \
                 output_bytes = ?4, truncated = ?5, duration_ms = ?6, error = ?7, \
                 update_time = ?8 WHERE exec_id = ?9 AND is_deleted = 0",
                vec![
                    Value::from(finish.status),
                    finish.exit_code.map(Value::from).unwrap_or(Value::String(None)),
                    Value::from(finish.output),
                    Value::from(finish.output_bytes),
                    Value::from(i64::from(finish.truncated)),
                    finish
                        .duration_ms
                        .map(Value::from)
                        .unwrap_or(Value::String(None)),
                    finish.error.map(Value::from).unwrap_or(Value::String(None)),
                    Value::from(format_datetime(Utc::now())),
                    Value::from(exec_id.trim()),
                ],
            ))
            .await
            .map_err(AppError::DatabaseError)?;
        Ok(())
    }

    pub async fn find(&self, exec_id: &str) -> Result<Option<ShellExecRecord>, AppError> {
        ShellExecRecord::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT exec_id, device_code, username, command, cwd, status, exit_code, \
             output_text, output_bytes, truncated, duration_ms, error, create_time, update_time \
             FROM dog_shell_exec WHERE is_deleted = 0 AND exec_id = ?1 LIMIT 1",
            vec![Value::from(exec_id.trim())],
        ))
        .one(self.conn.as_ref())
        .await
        .map_err(AppError::DatabaseError)
    }

    /// 某台设备最近的执行记录（设备页「远程终端」历史列表）。
    pub async fn recent(
        &self,
        device_code: &str,
        limit: u32,
    ) -> Result<Vec<ShellExecRecord>, AppError> {
        ShellExecRecord::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT exec_id, device_code, username, command, cwd, status, exit_code, \
             output_text, output_bytes, truncated, duration_ms, error, create_time, update_time \
             FROM dog_shell_exec WHERE is_deleted = 0 AND device_code = ?1 \
             ORDER BY id DESC LIMIT ?2",
            vec![Value::from(device_code.trim()), Value::from(limit)],
        ))
        .all(self.conn.as_ref())
        .await
        .map_err(AppError::DatabaseError)
    }

    /// 设备编号是否在中台台账里（终端代理握手时校验，防止连上来一个陌生编号）。
    pub async fn device_exists(&self, device_code: &str) -> Result<bool, AppError> {
        let row = self
            .conn
            .query_one(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT 1 FROM dog_device WHERE is_deleted = 0 AND device_id = ?1 LIMIT 1",
                vec![Value::from(device_code.trim())],
            ))
            .await
            .map_err(AppError::DatabaseError)?;
        Ok(row.is_some())
    }

    /// 清理超过保留期的记录（每次下发新命令顺手跑一次，不单独起定时任务）。
    pub async fn sweep_expired(&self) -> Result<u64, AppError> {
        let cutoff = format_datetime(Utc::now() - Duration::days(KEEP_DAYS));
        let result = self
            .conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM dog_shell_exec WHERE create_time < ?1",
                vec![Value::from(cutoff)],
            ))
            .await
            .map_err(AppError::DatabaseError)?;
        Ok(result.rows_affected())
    }
}

/// 从数据库记录还原「回放」用的输出（页面对已结束的命令走这条路）。
pub fn replay_text(record: &ShellExecRecord) -> String {
    record.output_text.clone().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{Database, DatabaseConnection};

    async fn store() -> ShellStore {
        let conn: DatabaseConnection = Database::connect("sqlite::memory:").await.unwrap();
        conn.execute(Statement::from_string(
            DbBackend::Sqlite,
            "CREATE TABLE dog_shell_exec (
                id INTEGER PRIMARY KEY, exec_id TEXT NOT NULL, device_code TEXT NOT NULL,
                user_id INTEGER NOT NULL, username TEXT NOT NULL, command TEXT NOT NULL,
                cwd TEXT, status TEXT NOT NULL, exit_code INTEGER, output_text TEXT,
                output_bytes INTEGER NOT NULL DEFAULT 0, truncated INTEGER NOT NULL DEFAULT 0,
                duration_ms INTEGER, error TEXT, create_time TEXT NOT NULL, update_time TEXT,
                is_deleted INTEGER NOT NULL DEFAULT 0)".to_string(),
        ))
        .await
        .unwrap();
        conn.execute(Statement::from_string(
            DbBackend::Sqlite,
            "CREATE TABLE dog_device (id INTEGER PRIMARY KEY, device_id TEXT NOT NULL, is_deleted INTEGER NOT NULL DEFAULT 0)".to_string(),
        ))
        .await
        .unwrap();
        ShellStore::new(Arc::new(conn))
    }

    #[tokio::test]
    async fn insert_finish_and_read_back() {
        let store = store().await;
        store
            .insert(NewShellExec {
                exec_id: "e1",
                device_code: "RD-100",
                user_id: 1,
                username: "admin",
                command: "uptime",
                cwd: Some("/root"),
            })
            .await
            .unwrap();

        let running = store.find("e1").await.unwrap().expect("row");
        assert_eq!(running.status, "running");

        store
            .finish(
                "e1",
                FinishShellExec {
                    status: "succeeded",
                    exit_code: Some(0),
                    output: "up 1 day\n",
                    output_bytes: 10,
                    truncated: false,
                    duration_ms: Some(12),
                    error: None,
                },
            )
            .await
            .unwrap();
        let done = store.find("e1").await.unwrap().expect("row");
        assert_eq!(done.status, "succeeded");
        assert_eq!(done.exit_code, Some(0));
        assert_eq!(replay_text(&done), "up 1 day\n");
        assert_eq!(done.username, "admin");

        let recent = store.recent("RD-100", 10).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert!(!store.device_exists("RD-100").await.unwrap());
    }

    #[tokio::test]
    async fn sweep_drops_old_rows_only() {
        let store = store().await;
        store
            .insert(NewShellExec {
                exec_id: "old",
                device_code: "RD-100",
                user_id: 1,
                username: "admin",
                command: "uptime",
                cwd: None,
            })
            .await
            .unwrap();
        // 手工把时间改成 40 天前
        store
            .conn
            .execute(Statement::from_string(
                DbBackend::Sqlite,
                "UPDATE dog_shell_exec SET create_time = '2020-01-01 00:00:00'",
            ))
            .await
            .unwrap();
        assert_eq!(store.sweep_expired().await.unwrap(), 1);
        assert!(store.find("old").await.unwrap().is_none());
    }
}
