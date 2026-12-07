//! 中台会话在**服务重启 / 升级重启**后必须还在（`token_store = "sqlite"`）。
//!
//! 现场反馈：中台每次升级都会把所有人踢回登录页，业务平台重启却不受影响。
//! 根因是中台把会话存在**进程内存**里（`token_store = "memory"`）：
//! `validate_token` 要拿「服务端存的那一份」和请求里的令牌比对，重启后那份没了 →
//! 401 → 前端拿 refresh token 去续期，refresh 同样查不到 → 401 → 强制登出。
//! 业务平台的 JWT 是无状态的（只验签名 + `exp`），所以重启不掉线。
//!
//! 这里用**两个独立的 `AppState`（两条独立数据库连接）模拟「重启前后」**：
//! 第一个登录，第二个（新建连接 + 新建 store）必须能继续校验 access token 并
//! 用它换新 refresh token。内存后端在这个用例里会失败，这是有意的对照。

use std::sync::Arc;

use sea_orm::{ConnectionTrait, Database, DatabaseConnection};
use uuid::Uuid;
use x_rust::app::App;
use x_rust::common::traits::UserRepository;
use x_rust::common::util::md5_encrypt;
use x_rust::config::{AppConfig, DogConfig, ServerConfig, TokenStoreKind};
use x_rust::system::sys_user::domain::CreateUserRequest;

const JWT_SECRET: &str = "test-secret-for-session-restart";
const USERNAME: &str = "restart_user";
const PASSWORD: &str = "password123";

struct TestDb {
    path: std::path::PathBuf,
}

impl TestDb {
    fn new() -> Self {
        Self {
            path: std::env::temp_dir()
                .join(format!("zentai_session_{}.db", Uuid::new_v4().simple())),
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

fn config(token_store: TokenStoreKind) -> AppConfig {
    AppConfig {
        server: ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            static_dir: None,
        },
        redis: None,
        token_store,
        jwt_secret: JWT_SECRET.to_string(),
        database_url: String::new(),
        dog: DogConfig {
            upload_dir: None,
            business_api_url: None,
            business_api_token: None,
            shell_token: None,
            shell_admin_only: None,
            shell_timeout_secs: None,
            shell_max_output_bytes: None,
            release_dir: None,
            release_base_url: None,
        },
    }
}

async fn connect(path: &std::path::Path) -> DatabaseConnection {
    Database::connect(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("connect temp sqlite")
}

/// 「一次进程启动」：新连接 → 跑迁移 → 建 state。
async fn boot(path: &std::path::Path, token_store: TokenStoreKind) -> x_rust::api::AppState {
    let app = App::new(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("boot app");
    app.build_state(&config(token_store))
}

async fn seed_user(path: &std::path::Path) {
    // 先跑迁移建表（`App::new` 会执行 migrations/ 下的全部迁移 + 种子数据）。
    App::new(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("migrate before seeding");

    let conn = connect(path).await;
    let repo = x_rust::system::sys_user::repository::SeaOrmUserRepository::new(Arc::new(conn));
    repo.create(
        &CreateUserRequest {
            username: USERNAME.to_string(),
            phone: None,
            email: None,
            real_name: Some("重启测试".to_string()),
            password: Some(md5_encrypt(PASSWORD)),
            org_id: 1,
            remarks: None,
            card: None,
            sex: None,
            role: None,
        },
        &9001i64,
    )
    .await
    .expect("seed user");
}

/// 把 `auth_token` 表里存的东西读出来（确认会话真的落库了，而不是靠内存残留）。
async fn stored_session_count(path: &std::path::Path) -> i64 {
    let conn = connect(path).await;
    let row = conn
        .query_one(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Sqlite,
            "SELECT COUNT(*) AS n FROM auth_token",
        ))
        .await
        .expect("count auth_token")
        .expect("one row");
    row.try_get::<i64>("", "n").expect("count")
}

#[tokio::test]
async fn sqlite_sessions_survive_a_restart() {
    let db = TestDb::new();
    seed_user(&db.path).await;

    // 第一段进程：登录，拿到 access / refresh。
    let before = boot(&db.path, TokenStoreKind::Sqlite).await;
    let session = before
        .auth_service
        .login(USERNAME, PASSWORD)
        .await
        .expect("login");
    assert_eq!(
        stored_session_count(&db.path).await,
        2,
        "access + refresh 两条都必须落进 auth_token 表"
    );

    // 第二段进程（模拟升级后 systemctl restart）：全新连接、全新 store。
    let after = boot(&db.path, TokenStoreKind::Sqlite).await;

    let user_id = after
        .auth_service
        .validate_token(&session.access_token)
        .await
        .expect("重启后 access token 必须仍然有效，否则每次升级都全员掉线");
    assert_eq!(user_id, 9001);

    // 前端那套「access 快过期 → 用 refresh 静默换新」在重启后同样要能跑通。
    let refreshed = after
        .auth_service
        .refresh_token_with_vo(&session.refresh_token)
        .await
        .expect("重启后 refresh 必须仍然可用");
    assert!(!refreshed.access_token.is_empty());
    assert_ne!(
        refreshed.refresh_token, session.refresh_token,
        "refresh 必须一次性轮换"
    );
}

/// 对照组：进程内存后端重启即失效（线上「每次升级都掉线」就是它）。
///
/// 这个用例不是要「修好」内存后端，而是钉住它的语义，避免有人把
/// `deploy/external-hz/config/zentai.config.toml` 又改回 `memory` 还以为是别的问题。
#[tokio::test]
async fn memory_sessions_are_lost_on_restart() {
    let db = TestDb::new();
    seed_user(&db.path).await;

    let before = boot(&db.path, TokenStoreKind::Memory).await;
    let session = before
        .auth_service
        .login(USERNAME, PASSWORD)
        .await
        .expect("login");

    let after = boot(&db.path, TokenStoreKind::Memory).await;
    assert!(
        after
            .auth_service
            .validate_token(&session.access_token)
            .await
            .is_err(),
        "内存后端的会话本来就活不过重启"
    );
}
