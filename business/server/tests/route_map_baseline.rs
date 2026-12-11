//! 路线「地图基线」的生命周期：**草稿可换（先清空）、发布即冻结**。
//!
//! 背景：航点存的是「那张地图的米制坐标」（`RouteData.points[].x/y` + 该版本的
//! resolution / origin / 尺寸，见 `domain::coords::frame_for_map`），换基线等于换坐标系，
//! 旧航点会整体错位；已发布的路线还要为历史任务 / 录像 / 照片保留它当时跑的那张图。
//!
//! 这里锁住四条：
//! 1. 草稿带旧航点换图 → 400，文案要求先清空；
//! 2. 草稿清空后换图 → 成功，`pointCount` 归零、`mapVersionId` 换成新图；
//! 3. 已发布换图 → 400（哪怕航点已清空）；
//! 4. 已发布的**自动保存**（`mapVersionId` 不变）照旧能过 —— 否则编辑器一保存就 400。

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
        "robodog-route-baseline-{}-{}",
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

async fn insert_map(state: &AppState, id: &str, park_id: i64) {
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, floors, road_count, no_go_count, status, map_hash, map_width,
            map_height, created_at, source, file_path, published_at)
         VALUES (?1, ?2, ?3, 'v1.0', 'f', 'crs', '-10.0, -10.0, 0.0', '0.05 m/px', '1F',
            0, 0, '已发布', 'hash', 1088, 940, '2026-12-10 09:00:00', 'backend',
            'maps/test.zip', '2026-12-10 10:00:00')",
    )
    .bind(id)
    .bind(park_id)
    .bind(id)
    .execute(&state.db)
    .await
    .expect("插入地图失败");
}

fn route_data(points: bool) -> Value {
    let list = if points {
        json!([
            {"name": "P1", "x": 1.0, "y": 1.0, "dwell": 60, "actions": []},
            {"name": "P2", "x": 4.0, "y": 1.0, "dwell": 60, "actions": []}
        ])
    } else {
        json!([])
    };
    json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "闭环",
        "points": list,
        "legs": if points { json!([{"speed": 1.2, "actions": []}]) } else { json!([]) },
        "returnLeg": {"speed": 1.5, "actions": []}
    })
}

async fn create_route(app: axum::Router, token: &str, body: Value) -> Value {
    let response = app
        .oneshot(
            Request::post("/api/routes")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let value = json_body(response).await;
    assert_eq!(status, StatusCode::OK, "建路线应成功: {value}");
    value["data"].clone()
}

async fn put_route(app: axum::Router, token: &str, id: i64, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::put(format!("/api/routes/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// 草稿：带旧航点换图会被拦；清空航点后换图成功。
#[tokio::test]
async fn a_draft_route_switches_its_baseline_only_after_the_waypoints_are_cleared() {
    let (state, _db) = test_state().await;
    insert_map(&state, "MAP-A@v1.0", 1).await;
    insert_map(&state, "MAP-B@v1.0", 1).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    let route = create_route(
        app.clone(),
        &token,
        json!({
            "routeName": "草稿换图",
            "parkId": 1,
            "status": "草稿",
            "mapVersionId": "MAP-A@v1.0",
            "routeData": route_data(true)
        }),
    )
    .await;
    let id = route["id"].as_i64().expect("路线应该有 id");
    assert_eq!(route["mapVersionId"].as_str(), Some("MAP-A@v1.0"));
    assert_eq!(route["pointCount"].as_i64(), Some(2));

    // ① 带着旧航点换图：必须拦下来（否则航点坐标静默错位）
    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "草稿换图",
            "parkId": 1,
            "mapVersionId": "MAP-B@v1.0",
            "routeData": route_data(true)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(message.contains("清空"), "文案要说清怎么处理: {body}");

    // ② 清空航点后再换：成功，引用换成新图、航点数归零
    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "草稿换图",
            "parkId": 1,
            "mapVersionId": "MAP-B@v1.0",
            "routeData": route_data(false)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["mapVersionId"].as_str(), Some("MAP-B@v1.0"));
    assert_eq!(body["data"]["pointCount"].as_i64(), Some(0));
}

/// 已发布：换图一律拒绝（哪怕已清空），但同一个基线的自动保存照常能过。
#[tokio::test]
async fn a_published_route_keeps_its_baseline_frozen() {
    let (state, _db) = test_state().await;
    insert_map(&state, "MAP-A@v1.0", 1).await;
    insert_map(&state, "MAP-B@v1.0", 1).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    let route = create_route(
        app.clone(),
        &token,
        json!({
            "routeName": "已发布不换图",
            "parkId": 1,
            "status": "已发布",
            "mapVersionId": "MAP-A@v1.0",
            "routeData": route_data(true)
        }),
    )
    .await;
    let id = route["id"].as_i64().expect("路线应该有 id");

    // ① 编辑器每次自动保存都会带同一个 `mapVersionId`：这条老路不能因为上了门禁就 400
    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "已发布不换图（改名）",
            "parkId": 1,
            "mapVersionId": "MAP-A@v1.0",
            "routeData": route_data(true)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同基线保存不该被拦: {body}");

    // ② 换图：400，文案点名「已发布」并给出下一步
    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "已发布不换图",
            "parkId": 1,
            "mapVersionId": "MAP-B@v1.0",
            "routeData": route_data(false)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(message.contains("已发布"), "文案要点名当前状态: {body}");
    assert!(message.contains("草稿"), "文案要给出下一步: {body}");

    // 显式解绑（`mapVersionId: ""`）也算换基线，已发布同样拦
    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "已发布不换图",
            "parkId": 1,
            "mapVersionId": "",
            "routeData": route_data(false)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "解绑也要拦: {body}");

    // ③ 先把状态撤回草稿（同基线保存），之后换图才放行
    let (status, _) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "已发布不换图",
            "parkId": 1,
            "status": "草稿",
            "mapVersionId": "MAP-A@v1.0",
            "routeData": route_data(false)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "已发布不换图",
            "parkId": 1,
            "status": "草稿",
            "mapVersionId": "MAP-B@v1.0",
            "routeData": route_data(false)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["mapVersionId"].as_str(), Some("MAP-B@v1.0"));
}

/// 航段 / 返航段上还挂着任务（没有航点？老数据 / 脚本）也算「旧地图上的东西」，一起拦。
#[tokio::test]
async fn leftover_leg_actions_block_the_switch_even_without_waypoints() {
    let (state, _db) = test_state().await;
    insert_map(&state, "MAP-A@v1.0", 1).await;
    insert_map(&state, "MAP-B@v1.0", 1).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    let route = create_route(
        app.clone(),
        &token,
        json!({
            "routeName": "段任务没清",
            "parkId": 1,
            "status": "草稿",
            "mapVersionId": "MAP-A@v1.0",
            "routeData": route_data(false)
        }),
    )
    .await;
    let id = route["id"].as_i64().expect("路线应该有 id");

    let leftover = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "闭环",
        "points": [],
        "legs": [],
        "returnLeg": {"speed": 1.5, "actions": [{"type": "录像采集", "recordSeconds": 300}]}
    });
    let (status, body) = put_route(
        app.clone(),
        &token,
        id,
        json!({
            "routeName": "段任务没清",
            "parkId": 1,
            "mapVersionId": "MAP-B@v1.0",
            "routeData": leftover
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}
