//! 计划级定位容错（`locateRetries` / `locateTimeoutSecs`）的回归测试。
//!
//! 现场背景：长直道 / 广场 / 走廊这类**周围特征重复**的路段上，SLAM 跑着跑着就漂了；
//! 在那种路段**起步**也会定位不收敛（现场看到的是「定位连接超时」）。以前只有客户端
//! 硬编码的「2 次 × 60s」，失败就只能人工点「从断点继续」，无人值守的定时巡检直接停在半路。
//!
//! 这里钉住四件事：
//! 1. 两个配置能落库、能下发（`task_dispatch` 带 `locateTimeoutSecs` / `locateRetries`）；
//! 2. 定位类异常按预算**自动从断点重新派单**（载荷带 `startIndex`）；
//! 3. 同一轮失败的两条「异常」上报只消耗一次预算；
//! 4. 非定位类失败不自动重派（不能把「终点进不去」当成定位问题反复跑整条路线）。
//!
//! `ROBODOG_LOCATE_RETRY_DELAY_SECS=1` 把 20s 的等待压到 1s，避免为了验一条链路干等。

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
const TASK_CODE: &str = "TK-LOCATE-1";
const ROUTE_CODE: &str = "RT-LOCATE-1";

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
        "robodog-ops-locate-test-{}-{}",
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

async fn report(ws: &mut DeviceWs, payload: Value) {
    ws.send(Message::Text(
        json!({ "msgType": "task_progress", "payload": payload }).to_string(),
    ))
    .await
    .expect("发送进度帧失败");
    next_msg_type(ws, "task_progress_ack").await;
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

async fn insert_real_map(pool: &sqlx::SqlitePool) -> String {
    let map_id = "TEST-MAP@v1.0";
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, status, map_width, map_height, file_path, source, created_at)
         VALUES (?1, 1, 'TEST-MAP', 'v1.0', 'test_map', 'ROS map_server', '-14.85, -13.45, 0.0',
            '0.05 m/px', '已发布', 1088, 940, 'maps/test-model.zip', 'backend', '2026-11-01 00:00:00')",
    )
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap();
    map_id.to_string()
}

async fn insert_route(pool: &sqlx::SqlitePool, map_id: &str) -> i64 {
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        // 异常策略用默认的「终止任务」：本文件验的是**定位**预算（`locate_retries`），
        // 航点级「跳过继续 / 重试」会另起一次重派，把这里的断言搅混。
        "points": [
            {"name": "P1", "x": -10.0, "y": -10.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []},
            {"name": "P3", "x": 0.0, "y": 0.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []},
            {"name": "P4", "x": 5.0, "y": 5.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []}
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, '定位容错路线', 1, '已发布', 'v1.0', '往返', 1.2, ?2, 4, 14.1,
            12, 0, ?3, '2026-11-01 00:00:00', '2026-11-01 00:00:00', 1)",
    )
    .bind(ROUTE_CODE)
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64, retries: i64, timeout: i64) -> i64 {
    let device_pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(pool)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            locate_retries, locate_timeout_secs, created_at, updated_at)
         VALUES (?1, '定位容错', '定时巡检', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
            '待执行', 0, '已发布', ?4, ?5, ?6, ?6)
         RETURNING id",
    )
    .bind(TASK_CODE)
    .bind(device_pk)
    .bind(route_id)
    .bind(retries)
    .bind(timeout)
    .bind(&stamp)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn task_row(state: &AppState) -> (String, i64, Option<i64>) {
    sqlx::query_as(
        "SELECT task_status, locate_retry_count, resume_index FROM tasks WHERE task_code = ?1",
    )
    .bind(TASK_CODE)
    .fetch_one(&state.db)
    .await
    .expect("任务应存在")
}

#[tokio::test]
async fn localization_failure_redispatches_from_the_breakpoint() {
    // 20s 的等待在测试里压到 1s（见 `retry_delay`）
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id, 1, 90).await;

    // ① 下发：两个旋钮进载荷（客户端据此调单次定位超时）
    let (status, _) = dispatch_task(port, &token, id).await;
    assert_eq!(status, 200, "首次下发应该成功");
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert_eq!(
        frame["payload"]["locateTimeoutSecs"],
        json!(90),
        "单次定位超时要下发：{frame}"
    );
    assert_eq!(frame["payload"]["locateRetries"], json!(1));

    // ② 跑到 P2（下标 1）后定位失效 → 断点 P2，预算消耗 1 次并触发自动重派
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "已到达航点",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "定位失效：5009 定位状态 122（定位丢失）",
            "failureKind": "localization",
        }),
    )
    .await;
    let (task_status, retry_count, resume_index) = task_row(&state).await;
    assert_eq!(task_status, "异常");
    assert_eq!(retry_count, 1, "定位失败应消耗一次重试预算");
    assert_eq!(resume_index, Some(1), "断点记在 P2（0 基下标 1）");

    // 两条「异常」上报（5009 pump + 客户端收尾）只算一次
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "定位失效：执行失败",
            "failureKind": "localization",
        }),
    )
    .await;
    assert_eq!(
        task_row(&state).await.1,
        1,
        "同一轮的第二条异常上报不能再吃一次预算"
    );

    // ③ 延迟后自动从断点重派：载荷带 startIndex = 1
    let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("定位失效后应自动重新下发");
    assert_eq!(frame["payload"]["startIndex"], json!(1), "{frame}");
    let (task_status, retry_count, _) = task_row(&state).await;
    assert_eq!(task_status, "执行中", "自动重派后回到执行中");
    assert_eq!(retry_count, 1, "重派不额外消耗预算（预算在失败时记）");

    // 时间线里要能看到「自动重试」，现场不用猜为什么狗又跑起来了
    let note: Option<String> = sqlx::query_scalar(
        "SELECT description FROM task_events
          WHERE task_id = ?1 AND title LIKE '%自动重试%' ORDER BY id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .unwrap();
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("P2") && text.contains("1/1")),
        "自动重试事件要写明从哪继续、第几次：{note:?}"
    );

    // ④ 非定位类失败不重派：终点进不去不能当成定位问题反复跑整条路线
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 60,
            "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.navigating",
            "message": "前往航点",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 60,
            "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.navigating",
            "message": "终点进不去：本体连续 3 次报规划失败（code=13377）",
        }),
    )
    .await;
    assert_eq!(task_row(&state).await.0, "异常");
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "非定位类失败不能自动重新下发"
    );
}

/// 计划接口：默认值与范围校验（现场把 0/10 搞反或填 999，不能静默夹边界）
#[tokio::test]
async fn plan_locate_options_default_and_validate() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login(port).await;
    let client = reqwest::Client::new();

    // 越界 → 400
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks"))
        .bearer_auth(&token)
        .json(&json!({
            "taskName": "定位重试越界",
            "locateRetries": 99,
            "locateTimeoutSecs": 60,
        }))
        .send()
        .await
        .expect("建计划请求失败");
    assert_eq!(response.status().as_u16(), 400);
    let body: Value = response.json().await.unwrap();
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("重试"),
        "{body}"
    );

    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks"))
        .bearer_auth(&token)
        .json(&json!({
            "taskName": "定位超时越界",
            "locateRetries": 1,
            "locateTimeoutSecs": 5,
        }))
        .send()
        .await
        .expect("建计划请求失败");
    assert_eq!(response.status().as_u16(), 400);

    // 不传 = 新计划默认「重试 1 次 / 单次 60s」；用草稿避免建完立即下发
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks"))
        .bearer_auth(&token)
        .json(&json!({
            "taskName": "定位容错默认值",
            "publishStatus": "草稿",
        }))
        .send()
        .await
        .expect("建计划请求失败");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["data"]["locateRetries"], json!(1));
    assert_eq!(body["data"]["locateTimeoutSecs"], json!(60));
    assert_eq!(body["data"]["locateRetryCount"], json!(0));
}
