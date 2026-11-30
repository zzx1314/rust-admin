//! SQLite 版令牌存储（`APP_TOKEN_STORE=sqlite`）测试。
//!
//! 它替代的是「进程内存」那种一重启就全员掉线的会话存储，所以除了与内存版
//! 一致的语义（两组令牌互不干扰、登出即失效、TTL 到点失效、并发/多用户隔离），
//! 还要多验证一条最关键的行为：
//!
//!   **换一个新的 store 实例读同一个库 = 服务重启后会话仍在**（不再重新登录）。
//!
//! 建表 SQL 直接引用迁移文件，避免测试里的表结构与线上迁移漂移。

use sea_orm::{ConnectionTrait, Database, DatabaseConnection};
use x_rust::common::traits::TokenStore;
use x_rust::system::auth::sqlite_store::SqliteTokenStore;

const MIGRATION: &str = include_str!("../../../migrations/p_sys/28_create_auth_token.sql");
const TTL: u64 = 3600;

/// 每个测试一个独立的临时库文件（与其它仓储测试保持一致）。
async fn test_conn() -> (DatabaseConnection, std::path::PathBuf) {
    let path =
        std::env::temp_dir().join(format!("auth_token_{}.db", uuid::Uuid::new_v4().simple()));
    let url = format!("sqlite:{}?mode=rwc", path.display());
    let conn = Database::connect(&url).await.expect("connect temp sqlite");
    conn.execute_unprepared(MIGRATION)
        .await
        .expect("run auth_token migration");
    (conn, path)
}

/// 直接看表里剩下的行数，用来断言「写入时顺手清理过期行」。
async fn row_count(conn: &DatabaseConnection) -> i64 {
    conn.query_one(sea_orm::Statement::from_string(
        sea_orm::DbBackend::Sqlite,
        "SELECT COUNT(*) AS n FROM auth_token",
    ))
    .await
    .unwrap()
    .unwrap()
    .try_get::<i64>("", "n")
    .unwrap()
}

#[tokio::test]
async fn sessions_survive_a_store_restart() {
    let (conn, path) = test_conn().await;

    let store = SqliteTokenStore::new(std::sync::Arc::new(conn.clone()));
    store.set_token("1", "access-a", TTL).await.unwrap();
    store
        .set_refresh_token("1", "refresh-a", TTL)
        .await
        .unwrap();
    drop(store);

    // 模拟「服务重启」：同一个库，全新的 store 实例（内存版就是在这里丢数据）。
    let restarted = SqliteTokenStore::new(std::sync::Arc::new(conn.clone()));
    assert_eq!(
        restarted.get_token("1").await.unwrap().as_deref(),
        Some("access-a"),
        "重启后 access token 必须还在，否则每次升级都全员掉线"
    );
    assert_eq!(
        restarted.get_refresh_token("1").await.unwrap().as_deref(),
        Some("refresh-a"),
        "refresh token 也要留着，前端才能在 access 过期后静默续期"
    );

    conn.close().await.ok();
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn stores_and_returns_access_token() {
    let (conn, path) = test_conn().await;
    let store = SqliteTokenStore::new(std::sync::Arc::new(conn.clone()));

    store.set_token("1", "access-a", TTL).await.unwrap();
    assert_eq!(
        store.get_token("1").await.unwrap().as_deref(),
        Some("access-a")
    );

    // 再次登录覆盖旧值（单会话顶号），不会残留两份。
    store.set_token("1", "access-b", TTL).await.unwrap();
    assert_eq!(
        store.get_token("1").await.unwrap().as_deref(),
        Some("access-b")
    );

    // 多用户互不影响。
    store.set_token("2", "access-c", TTL).await.unwrap();
    assert_eq!(
        store.get_token("2").await.unwrap().as_deref(),
        Some("access-c")
    );
    assert_eq!(
        store.get_token("1").await.unwrap().as_deref(),
        Some("access-b")
    );

    conn.close().await.ok();
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn access_and_refresh_tokens_do_not_collide() {
    let (conn, path) = test_conn().await;
    let store = SqliteTokenStore::new(std::sync::Arc::new(conn.clone()));

    store.set_token("1", "access", TTL).await.unwrap();
    store.set_refresh_token("1", "refresh", TTL).await.unwrap();

    assert_eq!(
        store.get_token("1").await.unwrap().as_deref(),
        Some("access")
    );
    assert_eq!(
        store.get_refresh_token("1").await.unwrap().as_deref(),
        Some("refresh")
    );

    // 只删 access 不影响 refresh（键名隔离）。
    store.delete_token("1").await.unwrap();
    assert!(store.get_token("1").await.unwrap().is_none());
    assert_eq!(
        store.get_refresh_token("1").await.unwrap().as_deref(),
        Some("refresh")
    );

    // 登出后两边都取不到。
    store.delete_refresh_token("1").await.unwrap();
    assert!(store.get_refresh_token("1").await.unwrap().is_none());

    conn.close().await.ok();
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn expired_token_is_treated_as_missing() {
    let (conn, path) = test_conn().await;
    let store = SqliteTokenStore::new(std::sync::Arc::new(conn.clone()));

    // ttl = 0 → 到期时间就是现在，读出来即已过期。
    store.set_token("1", "short-lived", 0).await.unwrap();
    assert!(
        store.get_token("1").await.unwrap().is_none(),
        "TTL 到点后必须当作不存在"
    );

    conn.close().await.ok();
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn writes_purge_expired_rows() {
    // 长期运行的服务不能让过期会话无限堆积：写入时顺手清理。
    let (conn, path) = test_conn().await;
    let store = SqliteTokenStore::new(std::sync::Arc::new(conn.clone()));

    for user in 0..50 {
        store
            .set_token(&user.to_string(), "expired", 0)
            .await
            .unwrap();
    }
    store.set_token("keep", "alive", TTL).await.unwrap();

    assert_eq!(
        store.get_token("keep").await.unwrap().as_deref(),
        Some("alive")
    );
    assert_eq!(
        row_count(&conn).await,
        1,
        "过期行必须被清掉，只留下刚写入的那一条"
    );

    conn.close().await.ok();
    std::fs::remove_file(path).ok();
}
