//! 计划管理的排序口径：**按修改时间（`tasks.updated_at`）倒序**，不是按创建时间。
//!
//! 现场诉求（2026-12）：计划列表里刚改过的计划要排在最前面。以前按 `created_at`
//! 排序，改动一条老计划（改时间窗 / 发布 / 改名）它还是沉在列表底部，得往下翻很久。
//! 另外「执行中」的计划会被进度上报不停刷新 `updated_at`，正好也是运维最关心的那几条。

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::{core::db, device::gateway, support::seed};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDb {
    dir: PathBuf,
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_db() -> TempDb {
    let dir = std::env::temp_dir().join(format!(
        "robodog-task-order-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    TempDb { dir }
}

async fn test_state() -> (AppState, TempDb) {
    let db_dir = temp_db();
    let dir = db_dir.dir.clone();
    let config = Arc::new(Config {
        port: 0,
        database_path: db_dir.dir.join("test.db"),
        jwt_secret: "test-secret-at-least-32-bytes-long!!".to_string(),
        jwt_ttl_hours: 1,
        https_port: 0,
        tls_cert: None,
        tls_key: None,
        web_dist: dir.join("web-dist"),
        backend_db_path: dir.join("backend.db"),
        zentai_base_url: None,
        zentai_username: None,
        zentai_password: None,
        ingest_dir: dir.join("map_ingest"),
        recording_dir: dir.join("recordings"),
        photo_dir: dir.join("photos"),
        recording_keep_days: 30,
        photo_keep_days: 90,
        service_token: None,
        zentai_ws_url: None,
        device_timeout_secs: 90,
        task_timeout_secs: 120,
        task_stuck_secs: 600,
        backpack_base_url: None,
        backpack_webrtc_url: None,
        backpack_browser_url: None,
        mediamtx_url: None,
        backpack_tunnel_device: None,
        backpack_devices: Vec::new(),
        point_ai: "auto".to_string(),
        ai_window_max_secs: 300,
        public_url: None,
        wecom_enabled: false,
        wecom_webhook: None,
        wecom_min_level: "警告".to_string(),
        wecom_mention_all: false,
    });

    let pool = db::connect(&config).await.expect("连接测试库失败");
    db::migrate(&pool).await.expect("迁移失败");
    seed::seed(&pool).await.expect("播种失败");

    let state = AppState {
        db: pool,
        notifier: robodog_ops_server::alert::notify::Notifier::disabled(),
        config,
        device_connections: gateway::new_device_connections(),
        command_results: gateway::new_command_result_waiters(),
        video_hub: Default::default(),
        agent_tunnel: Default::default(),
        phone_audio: Default::default(),
        ai_patrol: Default::default(),
        caches: Default::default(),
    };
    (state, db_dir)
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("读取响应体失败");
    serde_json::from_slice(&bytes).expect("响应不是合法 JSON")
}

async fn login(app: &axum::Router) -> String {
    let request = Request::post("/api/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"username":"admin","password":"admin123"}"#))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "默认账号应能登录");
    json_body(response).await["data"]["token"]
        .as_str()
        .expect("登录响应缺少 token")
        .to_string()
}

/// 直接插一行任务：只看排序，不关心下发链路。
async fn insert_task(state: &AppState, code: &str, name: &str, created_at: &str, updated_at: &str) {
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, task_status, created_at, updated_at)
         VALUES (?1, ?2, '待执行', ?3, ?4)",
    )
    .bind(code)
    .bind(name)
    .bind(created_at)
    .bind(updated_at)
    .execute(&state.db)
    .await
    .expect("插入任务失败");
}

#[tokio::test]
async fn tasks_are_listed_by_updated_at_desc() {
    let (state, _db) = test_state().await;
    // 老计划（创建最早）刚被改过 → 必须排第一
    insert_task(
        &state,
        "TK-ORDER-1",
        "最早建、最近改",
        "2026-12-01 08:00:00",
        "2026-12-03 20:00:00",
    )
    .await;
    // 最新建的计划，但一直没动过
    insert_task(
        &state,
        "TK-ORDER-2",
        "最新建、没改过",
        "2026-12-03 09:00:00",
        "2026-12-03 09:00:00",
    )
    .await;
    // 中间那条
    insert_task(
        &state,
        "TK-ORDER-3",
        "中间",
        "2026-12-02 10:00:00",
        "2026-12-02 11:00:00",
    )
    .await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let response = app
        .oneshot(
            Request::get("/api/tasks")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    let ordered: Vec<String> = body["data"]
        .as_array()
        .expect("data 应为数组")
        .iter()
        .filter_map(|item| item["taskCode"].as_str().map(str::to_string))
        .filter(|code| code.starts_with("TK-ORDER-"))
        .collect();
    assert_eq!(
        ordered,
        vec!["TK-ORDER-1", "TK-ORDER-2", "TK-ORDER-3"],
        "计划应按下发/修改时间倒序，刚改过的那条排最前"
    );
}
