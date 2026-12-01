//! 「计划要用的地图不在狗体上」的下发门禁。
//!
//! 现场背景（2026-12-02）：平台把计划推给设备，客户端拿 4013 列表核对后回一条
//! 「地图不在本体上」，任务在平台侧只表现为「已下发 → 异常」，看不出是地图没同步。
//! 现在平台下发前先看设备心跳带来的本体地图目录快照（`devices.body_maps`）：
//!
//! 1. 快照里有这张图的目录 → 正常下发；
//! 2. 快照里没有 → 人工下发 400 + 可照着做的提示，任务**保持待执行**（不会被翻成
//!    「执行中」再等看门狗判异常），到点自动下发只在时间线上留一行「到点未下发 · 原因」；
//! 3. 快照过期 / 老客户端没上报 / 本体正载着这张图 → 当「不知道」，保持升级前行为，
//!    由客户端自己的 4013 核对兜底。

use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::{core::db, device::gateway, support::seed};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-002";
const TASK_CODE: &str = "TK-BODYMAP-1";
/// 测试地图的业务 ID（`source_ref` 缺失时合成目录名 = `TEST-MAP_v1.0`）
const MAP_ID: &str = "TEST-MAP@v1.0";
/// 本体目录名（真实建图会话名，与业务 ID 完全不同）
const MAP_DIR: &str = "2026_12_02_10_30_00";

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDb {
    dir: PathBuf,
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn test_state() -> (AppState, TempDb) {
    let dir = std::env::temp_dir().join(format!(
        "robodog-body-map-gate-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    let temp = TempDb { dir: dir.clone() };

    let config = Arc::new(Config {
        port: 0,
        database_path: dir.join("test.db"),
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
        service_token: Some("test-service-token".to_string()),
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

    // 演示设备直接当成「可下发」状态：园区已绑 + sim 模式（跳过本体就绪门禁）
    sqlx::query(
        "UPDATE devices SET park_id = COALESCE(park_id, 1), run_mode = 'sim',
            body_online = 1, estop_software = 0, sdk_node_available = 1, ctrl_source = 0
         WHERE device_id = ?1",
    )
    .bind(DEVICE_CODE)
    .execute(&pool)
    .await
    .expect("设备置为可下发失败");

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
    (state, temp)
}

async fn spawn_server(state: AppState) -> u16 {
    let router = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定随机端口失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("测试服务运行失败");
    });
    port
}

type DeviceWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn register_device(port: u16) -> DeviceWs {
    let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws/device"))
        .await
        .expect("设备连不上网关");
    ws.send(Message::Text(
        json!({
            "msgType": "register",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "deviceId": DEVICE_CODE,
                "secret": null,
                "model": "X30-Pro",
                "firmware": "test-fw",
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送注册帧失败");
    next_msg_type(&mut ws, "register_ack").await;
    ws
}

async fn next_msg(ws: &mut DeviceWs, msg_type: &str, wait: Duration) -> Option<Value> {
    tokio::time::timeout(wait, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).expect("消息不是合法 JSON");
                    if value["msgType"] == msg_type {
                        return value;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => panic!("{msg_type} 连接异常: {error}"),
                None => panic!("{msg_type} 连接已关闭"),
            }
        }
    })
    .await
    .ok()
}

async fn next_msg_type(ws: &mut DeviceWs, msg_type: &str) -> Value {
    next_msg(ws, msg_type, Duration::from_secs(5))
        .await
        .unwrap_or_else(|| panic!("{msg_type} 在 5s 内没有收到"))
}

/// 插入一张「真实 ROS 地图」基线（带 `source_ref` = 本体目录名），返回地图 ID
async fn insert_real_map(pool: &sqlx::SqlitePool) -> String {
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, status, map_width, map_height, file_path, source_ref, source,
            created_at)
         VALUES (?1, 1, 'TEST-MAP', 'v1.0', 'test_map', 'ROS map_server',
            '-14.85, -13.45, 0.0', '0.05 m/px', '已发布', 1088, 940, 'maps/test-model.zip',
            ?2, 'backend', '2026-12-01 00:00:00')",
    )
    .bind(MAP_ID)
    .bind(format!("/ota/alg_data/map/history_map/{MAP_DIR}"))
    .execute(pool)
    .await
    .unwrap();
    MAP_ID.to_string()
}

/// 2 个航点的可下发路线（全部落在图内）
async fn insert_route(pool: &sqlx::SqlitePool, map_id: &str) -> i64 {
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            {"name": "P1", "x": -10.0, "y": -10.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []}
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES ('RT-BODYMAP-1', '地图门禁路线', 1, '已发布', 'v1.0', '往返', 1.2, ?1, 2, 7.1,
            6, 0, ?2, '2026-12-01 00:00:00', '2026-12-01 00:00:00', 1)",
    )
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64) -> i64 {
    let device_pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(pool)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            created_at, updated_at)
         VALUES (?1, '地图门禁', '临时任务', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
            '待执行', 0, '已发布', ?4, ?4)
         RETURNING id",
    )
    .bind(TASK_CODE)
    .bind(device_pk)
    .bind(route_id)
    .bind(&stamp)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 设备心跳带来的本体地图快照（平台侧落库的样子）
async fn set_body_maps(pool: &sqlx::SqlitePool, maps: &[&str], reported_secs_ago: i64) {
    let at = (chrono::Local::now() - chrono::Duration::seconds(reported_secs_ago))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    sqlx::query("UPDATE devices SET body_maps = ?1, body_maps_at = ?2 WHERE device_id = ?3")
        .bind(serde_json::to_string(maps).expect("快照序列化失败"))
        .bind(at)
        .bind(DEVICE_CODE)
        .execute(pool)
        .await
        .expect("写入本体地图快照失败");
}

async fn login(port: u16) -> String {
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/auth/login"))
        .json(&json!({"username": "admin", "password": "admin123"}))
        .send()
        .await
        .expect("登录请求失败");
    let body: Value = response.json().await.expect("登录响应不是 JSON");
    body["data"]["token"]
        .as_str()
        .expect("登录响应缺少 token")
        .to_string()
}

async fn dispatch_task(port: u16, token: &str, id: i64) -> (u16, Value) {
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(token)
        .send()
        .await
        .expect("下发请求失败");
    let status = response.status().as_u16();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn task_status(state: &AppState) -> String {
    sqlx::query_scalar("SELECT task_status FROM tasks WHERE task_code = ?1")
        .bind(TASK_CODE)
        .fetch_one(&state.db)
        .await
        .expect("任务应存在")
}

/// 准备好「设备在线 + 有地图和路线/任务」的现场，返回 (port, token, task_id)
async fn setup(state: &AppState) -> (u16, String, i64) {
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    // 注册帧之后保持连接：设备在线才允许下发
    tokio::spawn(async move { while let Some(Ok(_)) = ws.next().await {} });
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let task_id = insert_task(&state.db, route_id).await;
    (port, token, task_id)
}

/// 本体上没有这张图 → 明确提示 + 任务保持待执行（不会被翻成「执行中」等看门狗）
#[tokio::test]
async fn dispatch_is_blocked_when_the_map_is_missing_on_the_body() {
    let (state, _db) = test_state().await;
    set_body_maps(&state.db, &["2026_11_01_08_00_00"], 5).await;
    let (port, token, task_id) = setup(&state).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 400, "地图不在狗体上必须拒绝下发：{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(
        message.contains(MAP_DIR),
        "提示里要写清要找的本体目录（{MAP_DIR}）：{message}"
    );
    assert!(
        message.contains("2026_11_01_08_00_00"),
        "提示里要列出本体现有目录，现场才知道差哪张：{message}"
    );
    assert!(
        message.contains("同步地图"),
        "提示要告诉现场怎么把图弄上去：{message}"
    );
    assert_eq!(
        task_status(&state).await,
        "待执行",
        "被拦下的任务必须留在待执行（不能假装已下发）"
    );
}

/// 本体目录名对上（source_ref = 建图会话名，不是业务 ID）→ 正常下发
#[tokio::test]
async fn dispatch_passes_when_the_body_reports_the_map_dir() {
    let (state, _db) = test_state().await;
    set_body_maps(&state.db, &[MAP_DIR, "2026_11_01_08_00_00"], 5).await;
    let (port, token, task_id) = setup(&state).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "本体上有这张图就应该下发：{body}");
    assert_eq!(task_status(&state).await, "执行中");
}

/// 旧快照（超过 `BODY_MAP_FRESH_SECS`）不当证据：不拦，交客户端 4013 核对兜底
#[tokio::test]
async fn stale_map_report_does_not_block_dispatch() {
    let (state, _db) = test_state().await;
    // 15 分钟是 `dispatch::BODY_MAP_FRESH_SECS`，这里给 1 小时
    set_body_maps(&state.db, &["2026_11_01_08_00_00"], 3600).await;
    let (port, token, task_id) = setup(&state).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "过期快照不能拿来拦任务：{body}");
}

/// 老客户端 / 从未上报过本体地图列表 → 两列都是 NULL，行为与升级前完全一致
#[tokio::test]
async fn old_client_without_a_map_list_is_not_blocked() {
    let (state, _db) = test_state().await;
    let (port, token, task_id) = setup(&state).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "没上报过列表就当不知道，不拦：{body}");
}

/// 本体此刻正载着这张图（`active_map_id`）→ 即使快照还没刷新也放行
#[tokio::test]
async fn body_already_loaded_with_the_map_is_not_blocked() {
    let (state, _db) = test_state().await;
    set_body_maps(&state.db, &["2026_11_01_08_00_00"], 5).await;
    sqlx::query("UPDATE devices SET active_map_id = ?1 WHERE device_id = ?2")
        .bind(MAP_ID)
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写入当前地图失败");
    let (port, token, task_id) = setup(&state).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "本体正载着这张图就不能拦：{body}");
}

/// 心跳 `maps` 字段是客户端 → 平台的那条链路：上报后立刻按它判断
#[tokio::test]
async fn heartbeat_carries_the_body_map_list() {
    let (state, _db) = test_state().await;
    let (port, token, task_id) = setup(&state).await;
    let mut ws = register_device(port).await;

    // ① 本体上只有另一张图 → 下发被拦
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "payload": { "maps": ["2026_11_01_08_00_00"] },
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    next_msg_type(&mut ws, "heartbeat_ack").await;
    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 400, "心跳说本体没这张图就要拦：{body}");

    // ② 心跳改口说有了（例如刚在遥控器上建完图）→ 放行
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "payload": { "maps": [MAP_DIR] },
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    next_msg_type(&mut ws, "heartbeat_ack").await;
    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "本体现在有这张图，应该放行：{body}");
}
