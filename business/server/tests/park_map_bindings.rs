//! 园区**绑定多张地图**（迁移 042 `park_map_bindings`）。
//!
//! 现场需求（2026-11-29）：园区页只有一个「地图基线绑定」下拉，选中第二张就把第一张换掉，
//! 而一个园区实际有多个区域 / 多张图。现在：
//! - `parks.map_version_id` 仍是**默认图**（路线没指定地图时兜底），
//! - `park_map_bindings` 记「这个园区绑了哪些图」（可多张、可共用别园区的图），
//! - `GET /parks/{id}/maps` 返回归属本园区的 ∪ 绑定的 ∪ 默认的那张。
//!
//! 这里锁住四条：
//! 1. 一次能绑多张，默认（基线）仍然只有一个；
//! 2. 绑第二张**不会**替换掉第一张；
//! 3. 未发布的图不能新绑（中台状态是唯一口径）；
//! 4. 请求不带 `mapVersionIds` 时不动已有绑定（老前端 / 脚本照样能改园区其它字段）。

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::{core::db, device::gateway, support::seed};
use serde_json::{Value, json};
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
        "robodog-park-maps-{}-{}",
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
    let body = json_body(response).await;
    body["data"]["token"]
        .as_str()
        .expect("登录响应缺少 token")
        .to_string()
}

async fn insert_map(state: &AppState, id: &str, status: &str, park_id: Option<i64>) {
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, floors, road_count, no_go_count, status, map_hash, map_width,
            map_height, created_at, source, file_path, published_at)
         VALUES (?1, ?2, ?3, 'v1.0', 'f', 'crs', '-10.0, -10.0, 0.0', '0.05 m/px', '1F',
            0, 0, ?4, 'hash', 1088, 940, '2026-11-29 09:00:00', 'backend',
            'maps/test.zip', '2026-11-29 10:00:00')",
    )
    .bind(id)
    .bind(park_id)
    .bind(id)
    .bind(status)
    .execute(&state.db)
    .await
    .expect("插入地图失败");
}

/// 园区表单提交（只带关心的字段，其余保持默认）
async fn put_park(app: axum::Router, token: &str, park_id: i64, body: Value) -> Value {
    let response = app
        .oneshot(
            Request::put(format!("/api/parks/{park_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let value = json_body(response).await;
    assert_eq!(status, StatusCode::OK, "改园区应成功: {value}");
    value["data"].clone()
}

async fn park_maps(app: axum::Router, token: &str, park_id: i64) -> Vec<String> {
    let response = app
        .oneshot(
            Request::get(format!("/api/parks/{park_id}/maps"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "园区地图接口不该失败");
    json_body(response).await["data"]
        .as_array()
        .expect("应返回数组")
        .iter()
        .map(|item| item["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// 一个园区绑多张图：默认图只有一个，绑第二张不会把第一张挤掉。
#[tokio::test]
async fn a_park_can_bind_several_maps_and_keeps_its_default() {
    let (state, _db) = test_state().await;
    insert_map(&state, "MAP-A@v1.0", "已发布", None).await;
    insert_map(&state, "MAP-B@v1.0", "已发布", None).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    // 第一次：只绑 A 并设为基线
    let park = put_park(
        app.clone(),
        &token,
        1,
        json!({ "parkName": "广汇二期-完整", "mapVersionId": "MAP-A@v1.0" }),
    )
    .await;
    assert_eq!(park["mapVersionId"].as_str(), Some("MAP-A@v1.0"));
    assert_eq!(
        park["mapVersionIds"],
        json!(["MAP-A@v1.0"]),
        "默认图也要算一条绑定"
    );

    // 第二次：A 保持基线，再加绑 B —— 以前这里会把 A 替换掉
    let park = put_park(
        app.clone(),
        &token,
        1,
        json!({
            "parkName": "广汇二期-完整",
            "mapVersionId": "MAP-A@v1.0",
            "mapVersionIds": ["MAP-A@v1.0", "MAP-B@v1.0"]
        }),
    )
    .await;
    assert_eq!(
        park["mapVersionId"].as_str(),
        Some("MAP-A@v1.0"),
        "默认图不变"
    );
    assert_eq!(park["mapVersionIds"], json!(["MAP-A@v1.0", "MAP-B@v1.0"]));

    // 园区地图接口要同时给出两张（路线编辑的候选就靠它）
    let ids = park_maps(app.clone(), &token, 1).await;
    assert!(ids.contains(&"MAP-A@v1.0".to_string()), "{ids:?}");
    assert!(ids.contains(&"MAP-B@v1.0".to_string()), "{ids:?}");

    // 只改别的字段（不带 mapVersionIds）时绑定保持原样
    let park = put_park(app.clone(), &token, 1, json!({ "parkName": "改个名字" })).await;
    assert_eq!(park["mapVersionIds"], json!(["MAP-A@v1.0", "MAP-B@v1.0"]));

    // 切默认图：默认变了，绑定集合不变
    let park = put_park(
        app.clone(),
        &token,
        1,
        json!({
            "parkName": "改个名字",
            "mapVersionId": "MAP-B@v1.0",
            "mapVersionIds": ["MAP-A@v1.0", "MAP-B@v1.0"]
        }),
    )
    .await;
    assert_eq!(park["mapVersionId"].as_str(), Some("MAP-B@v1.0"));
    assert_eq!(
        park["mapVersionIds"],
        json!(["MAP-B@v1.0", "MAP-A@v1.0"]),
        "默认图排在最前"
    );
}

/// 未发布的图不能新绑（中台状态是唯一口径）；已经绑着的那张即使后来归档也不卡编辑。
#[tokio::test]
async fn binding_an_unpublished_map_is_rejected() {
    let (state, _db) = test_state().await;
    insert_map(&state, "MAP-OK@v1.0", "已发布", None).await;
    insert_map(&state, "MAP-DRAFT@v1.0", "部分标定", None).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    let response = app
        .clone()
        .oneshot(
            Request::put("/api/parks/1")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "parkName": "园区",
                        "mapVersionId": "MAP-OK@v1.0",
                        "mapVersionIds": ["MAP-OK@v1.0", "MAP-DRAFT@v1.0"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("已发布"),
        "错误要说清「先在中台发布」: {body}"
    );

    // 已绑定的那张后来被中台归档：再存园区不能因此被拒
    insert_map(&state, "MAP-MINE@v1.0", "已发布", None).await;
    put_park(
        app.clone(),
        &token,
        1,
        json!({ "parkName": "园区", "mapVersionId": "MAP-MINE@v1.0" }),
    )
    .await;
    sqlx::query("UPDATE map_versions SET status = '已归档' WHERE id = 'MAP-MINE@v1.0'")
        .execute(&state.db)
        .await
        .unwrap();
    let park = put_park(app, &token, 1, json!({ "parkName": "园区改名" })).await;
    assert_eq!(park["mapVersionIds"], json!(["MAP-MINE@v1.0"]));
}
