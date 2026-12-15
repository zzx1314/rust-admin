//! 航点「异常策略」（`routeData.points[].onFail`）的回归测试。
//!
//! 现场背景：本体在某个航点上失败（规划不出轨迹 `13377` / 到点作业失败 / 卡住超时）时，
//! 以前整条巡检就停在半路——后面几个点其实完全没问题。策略挂**航点**上：
//!
//! - `跳过继续`：从下一个航点接着跑；
//! - `重试 N 次`：从这个航点（断点）重跑，最多 N 次，用完按「终止任务」处理；
//! - `终止任务`（缺省 / 历史数据）：任务保持「异常」等人工，与升级前一致。
//!
//! 这里钉住五件事：
//! 1. 三种策略各按各的来（重派载荷带 `startIndex`，与人工「从断点继续」同一条路径）；
//! 2. 重试用完后**不再重派**，只在时间线里留一行说明；
//! 3. 「跳过」会真的往后走（不会因为同一轮的第二条异常上报又算回原处）；
//! 4. 低电 / 急停这类失败**不套**策略（重派只会再烧一遍电）；
//! 5. `waypoint_round_start` 每次下发都写成载荷里的 startIndex。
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

const DEVICE_CODE: &str = "RD-003";
const TASK_CODE: &str = "TK-WAYPOINT-1";
const ROUTE_CODE: &str = "RT-WAYPOINT-1";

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
        "robodog-ops-waypoint-test-{}-{}",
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

async fn dispatch_task(port: u16, token: &str, id: i64) -> u16 {
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(token)
        .send()
        .await
        .expect("下发请求失败");
    response.status().as_u16()
}

async fn insert_real_map(pool: &sqlx::SqlitePool) -> String {
    let map_id = "TEST-MAP@v1.0";
    // 每个测试文件用独立库，这里防重
    let _ = sqlx::query("DELETE FROM map_versions WHERE id = ?1")
        .bind(map_id)
        .execute(pool)
        .await;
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

/// 五个航点，策略各不相同：
/// P1 终止 / P2 跳过 / P3 重试 2 次 / P4 终止 / P5 跳过
async fn insert_route(pool: &sqlx::SqlitePool, map_id: &str) -> i64 {
    let point = |name: &str, x: f64, y: f64, on_fail: &str| {
        json!({"name": name, "x": x, "y": y, "dwell": 0, "heading": 0, "onFail": on_fail,
               "actions": []})
    };
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            point("P1", -10.0, -10.0, "终止任务"),
            point("P2", -5.0, -5.0, "跳过继续"),
            point("P3", 0.0, 0.0, "重试 2 次"),
            point("P4", 5.0, 5.0, "终止任务"),
            point("P5", 8.0, 8.0, "跳过继续"),
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, '异常策略路线', 1, '已发布', 'v1.0', '往返', 1.2, ?2, 5, 18.0,
            18, 0, ?3, '2026-11-01 00:00:00', '2026-11-01 00:00:00', 1)",
    )
    .bind(ROUTE_CODE)
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

/// 六个航点，只有 P4（下标 3，段尾作业点）是「跳过继续」：
/// 用来复现「导航模式一段多个目标、在去 P4 的路上失败」时一定要跳掉 **P4**，
/// 而不是拿上一个到过的点（P3）的策略。
async fn insert_route_p4_skip(pool: &sqlx::SqlitePool, map_id: &str) -> i64 {
    let point = |name: &str, x: f64, y: f64, on_fail: &str| {
        json!({"name": name, "x": x, "y": y, "dwell": 0, "heading": 0, "onFail": on_fail,
               "actions": []})
    };
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            point("P1", -10.0, -10.0, "终止任务"),
            point("P2", -5.0, -5.0, "终止任务"),
            point("P3", 0.0, 0.0, "终止任务"),
            point("P4", 5.0, 5.0, "跳过继续"),
            point("P5", 8.0, 8.0, "终止任务"),
            point("P6", 12.0, 12.0, "终止任务"),
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, 'P4 跳过路线', 1, '已发布', 'v1.0', '往返', 1.2, ?2, 6, 18.0,
            18, 0, ?3, '2026-11-01 00:00:00', '2026-11-01 00:00:00', 1)",
    )
    .bind(ROUTE_CODE)
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64) -> i64 {    let device_pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(pool)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            created_at, updated_at)
         VALUES (?1, '异常策略', '定时巡检', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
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

/// (task_status, resume_index, waypoint_round_start, waypoint_retry_point,
///  waypoint_retry_count, skipped_waypoints, skipped_waypoint_indexes)
async fn task_row(
    state: &AppState,
) -> (String, Option<i64>, i64, Option<i64>, i64, i64, Option<String>) {
    sqlx::query_as(
        "SELECT task_status, resume_index, waypoint_round_start, waypoint_retry_point,
                waypoint_retry_count, skipped_waypoints, skipped_waypoint_indexes
           FROM tasks WHERE task_code = ?1",
    )
    .bind(TASK_CODE)
    .fetch_one(&state.db)
    .await
    .expect("任务应存在")
}

async fn latest_event_title(state: &AppState, task_id: i64, pattern: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT description FROM task_events
          WHERE task_id = ?1 AND title LIKE ?2 ORDER BY id DESC LIMIT 1",
    )
    .bind(task_id)
    .bind(pattern)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
}

#[tokio::test]
async fn skip_moves_on_and_retry_stops_after_its_budget() {
    // 20s 的等待在测试里压到 1s（见 `gateway::tasks::retry_delay`）
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    // ① 首次下发：从起点跑，本轮起点 = 0
    assert_eq!(dispatch_task(port, &token, id).await, 200);
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert!(
        frame["payload"].get("startIndex").is_none(),
        "从起点跑时不下发 startIndex：{frame}"
    );
    assert_eq!(task_row(&state).await.2, 0, "本轮起点 = 0");

    // ② 到 P2（下标 1）后异常：P2 的策略是「跳过继续」→ 从 P3（下标 2）重派
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "巡检任务失败: 到点拍照失败（path=/x map=/y）",
        }),
    )
    .await;
    let (status, resume, round_start, _, retry_count, skipped, skipped_idx) =
        task_row(&state).await;
    assert_eq!(status, "异常");
    assert_eq!(resume, Some(2), "跳过 P2 后断点落在 P3（0 基下标 2）");
    assert_eq!(round_start, 2, "本轮起点跟着前进，否则跳过会原地打转");
    assert_eq!(retry_count, 0, "「跳过」不消耗重试次数");
    assert_eq!(
        skipped, 1,
        "跳过要记账：卡片 / 列表靠它显示「跳过 N 个航点」"
    );
    assert_eq!(
        skipped_idx.as_deref(),
        Some("1"),
        "还要记下跳掉的是哪个点（0 基：P2 = 1），地图 / 详情靠它标出来"
    );

    let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("跳过之后应自动重新下发");
    assert_eq!(frame["payload"]["startIndex"], json!(2), "{frame}");
    assert_eq!(
        frame["payload"]["routeData"]["points"][0]["name"],
        json!("P1"),
        "载荷仍带整条路线（startIndex 决定从哪开始）：{frame}"
    );
    let note = latest_event_title(&state, id, "%已跳过%").await;
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("第 2 个航点") && text.contains("P3")),
        "时间线要写清跳过了哪个点、从哪继续：{note:?}"
    );

    // ③ 到 P3（下标 2）后异常：P3 是「重试 2 次」→ 同一个点重派两次
    for attempt in 1..=2 {
        report(
            &mut ws,
            json!({
                "taskCode": TASK_CODE, "status": "执行中", "progress": 50,
                "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.point_completed",
                "message": "航点作业完成",
            }),
        )
        .await;
        report(
            &mut ws,
            json!({
                "taskCode": TASK_CODE, "status": "异常", "progress": 50,
                "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.point_completed",
                "message": "终点（第 3 个航点）进不去：本体连续 3 次报规划失败（code=13377）",
            }),
        )
        .await;
        let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("第 {attempt} 次重试应自动重新下发"));
        assert_eq!(
            frame["payload"]["startIndex"],
            json!(2),
            "第 {attempt} 次重试要从同一个点（P3）重跑：{frame}"
        );
        let (status, resume, _, retry_point, retry_count, _, _) = task_row(&state).await;
        assert_eq!(status, "执行中");
        assert_eq!(resume, Some(2));
        assert_eq!(retry_point, Some(2));
        assert_eq!(retry_count, attempt, "重试次数要累计");
    }

    // ④ 第三次失败：预算（2 次）已经用完，不再重派，只在时间线说明
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 50,
            "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 50,
            "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.point_completed",
            "message": "终点（第 3 个航点）进不去：本体连续 3 次报规划失败（code=13377）",
        }),
    )
    .await;
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "重试预算用完后不能再自动重派"
    );
    assert_eq!(task_row(&state).await.0, "异常");
    let note = latest_event_title(&state, id, "%重试已用完%").await;
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("13377") || text.contains("2 次")),
        "时间线要说明为什么不再重跑：{note:?}"
    );

    // ⑤ 「终止任务」的点不再重派（P4，下标 3）
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 70,
            "pointIndex": 4, "waypointIndex": 3, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 70,
            "pointIndex": 4, "waypointIndex": 3, "stage": "patrol.point_completed",
            "message": "巡检任务失败: 到点作业失败",
        }),
    )
    .await;
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "「终止任务」的航点不能自己重跑"
    );
    assert_eq!(task_row(&state).await.0, "异常");
}

/// 最后一个航点配「跳过继续」也没法跳（后面没有点）+ 低电 / 急停不套策略。
#[tokio::test]
async fn last_waypoint_and_untouchable_failures_are_not_redispatched() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;
    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // 最后一个航点（P5，下标 4）失败：P5 是「跳过继续」，但后面没有航点了
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 80,
            "pointIndex": 5, "waypointIndex": 4, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 80,
            "pointIndex": 5, "waypointIndex": 4, "stage": "patrol.point_completed",
            "message": "巡检任务失败: 到点作业失败",
        }),
    )
    .await;
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "最后一个航点没有可跳过的下一个点"
    );
    assert_eq!(task_row(&state).await.0, "异常");
    assert!(
        latest_event_title(&state, id, "%无法跳过%").await.is_some(),
        "要说明「没有后续航点可继续」"
    );

    // 低电：即使那个点配了「跳过继续」，也不能自己重派
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 80,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 80,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "巡检任务拒绝下发: 电量 12% 低于阈值 20%",
        }),
    )
    .await;
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "低电失败重派只会把电池再耗一遍"
    );
    assert_eq!(task_row(&state).await.0, "异常");
}

/// 只跑「前往 P1 的路上」就失败的路线：P1 跳过继续 / P2 终止任务。
async fn insert_two_point_route(pool: &sqlx::SqlitePool, map_id: &str) -> i64 {
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "闭环",
        "points": [
            {"name": "P1", "x": -10.0, "y": -10.0, "dwell": 5, "heading": 0,
             "onFail": "跳过继续", "actions": []},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 0, "heading": 0,
             "onFail": "终止任务", "actions": []},
        ],
        "legs": [{"mode": "沿道路", "speed": 1.0, "avoid": "标准", "actions": []}],
        "returnLeg": {"actions": [], "speed": 1.5}
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, '前往首个航点失败', 1, '已发布', 'v1.0', '闭环', 1.0, ?2, 2, 30.0,
            40, 0, ?3, '2026-11-29 00:00:00', '2026-11-29 00:00:00', 1)",
    )
    .bind(ROUTE_CODE)
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn last_waypoint(state: &AppState) -> Option<i64> {
    sqlx::query_scalar("SELECT last_waypoint_index FROM tasks WHERE task_code = ?1")
        .bind(TASK_CODE)
        .fetch_one(&state.db)
        .await
        .expect("任务应存在")
}

/// 「前往第一个航点的路上」失败也要套异常策略（现场 2026-11-29 `TK-1129-23`）。
///
/// 5009 这条失败帧的 `point=None`（`detail_index` 缺失）→ 客户端不上报 `waypointIndex`；
/// 而下发时 `last_waypoint_index` 被清成 NULL → 平台算出 `resume_index = NULL`，
/// 以前一律当「返程失败」直接返回，配置的「跳过继续」永远不生效：
/// 现场表现为狗在去 P1 的路上报 `navigation aborted`，任务停在异常、后面的点全不跑。
///
/// 断点落在**本轮起点**（`waypoint_round_start`）：这一轮一个点都没走到，失败的点就是它。
#[tokio::test]
async fn failure_while_heading_to_the_first_waypoint_still_honours_the_policy() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_two_point_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert!(
        frame["payload"].get("startIndex").is_none(),
        "从起点跑时不下发 startIndex：{frame}"
    );
    assert_eq!(task_row(&state).await.2, 0, "本轮起点 = 0");
    assert!(last_waypoint(&state).await.is_none(), "下发时清掉上一轮到点");

    // 前往 P1 的途中（5009 只有 stage，没有 point）
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 0,
            "stage": "patrol.navigating", "message": "前往航点",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 0,
            "stage": "patrol.retrying",
            "message": "[step AwaitArrival] navigation aborted: robot reported Failed",
        }),
    )
    .await;

    let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("P1 配了「跳过继续」，失败后应自动从 P2 重派");
    assert_eq!(
        frame["payload"]["startIndex"],
        json!(1),
        "跳过 P1，从 P2（下标 1）继续：{frame}"
    );
    let (status, resume, round_start, _, retry_count, _, _) = task_row(&state).await;
    assert_eq!(status, "执行中");
    assert_eq!(resume, Some(1));
    assert_eq!(round_start, 1, "本轮起点跟着前进，否则跳过会原地打转");
    assert_eq!(retry_count, 0);
    let note = latest_event_title(&state, id, "%已跳过%").await;
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("第 1 个航点") && text.contains("P2")),
        "时间线要写清跳过的是「去 P1 的路上」失败的那个点：{note:?}"
    );
}

/// 「一直 13897、客户端重试预算用完」不是航点作业失败，**不许跳点**。
///
/// 以前这条文案只写「本体上仍有未结束的任务，请先取消或重启本体」，`is_untouchable_failure`
/// 一个词都不命中 → 平台当成那个航点的作业失败 → 套 `跳过继续` → 带 `startIndex` 重派：
/// 狗还在停车点，整点作业就被跳掉了。
///
/// 现场 2026-12-04 10:48 `TK-1203-29`：狗还在停车点（就是 P1，带 AI 识别 / 播报 /
/// 测温）时 `5000` 回了 `13897 resource conflict (capability busy)`（上一轮没释放导航
/// 能力），客户端重试 6×5s 后报「航点 新航点 2 执行失败: … 13897 …」。平台把它当
/// 「第 1 个航点作业失败」→ 套 P1 的「跳过继续」→ 20s 后带 `startIndex=1` 重派：
/// 整点作业被静默跳过，时间线上却写着「第 1 个航点异常」（它一次都没开始过）。
#[tokio::test]
async fn capability_busy_before_moving_never_skips_the_first_waypoint() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_two_point_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // 客户端段内重试预算用完后的原文（老客户端只有这两句，没有 BUSY_MARKER）
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 0,
            "stage": "navigation.navigating",
            "message": "航点 P1 执行失败: 导航任务失败: 5001 响应失败: code=13897 \
                        resource conflict (capability busy)（本体上仍有未结束的任务，\
                        请先取消或重启本体）（导航模式 5000 kind=2，第 1/2 点起 1 个目标）",
        }),
    )
    .await;

    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "能力忙不是这个航点的错：不许按「跳过继续」重派（那会把 P1 整点作业跳掉）"
    );
    let (status, resume, round_start, _, retry_count, _, _) = task_row(&state).await;
    assert_eq!(status, "异常", "留给现场/下一轮处理，不能被平台自己跑起来");
    assert_eq!(resume, None, "断点不能被改写成「从 P2 继续」");
    assert_eq!(round_start, 0, "本轮起点还是 P1");
    assert_eq!(retry_count, 0);
    assert!(
        latest_event_title(&state, id, "%已跳过%").await.is_none(),
        "时间线里不能出现「已跳过」"
    );
}

/// 真的在返程失败（所有航点都到过）时**不能**按策略重跑：那等于白跑一整轮。
#[tokio::test]
async fn return_trip_failure_does_not_rerun_the_route() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_two_point_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;
    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // 两个点都到过了
    for index in 0..2 {
        report(
            &mut ws,
            json!({
                "taskCode": TASK_CODE, "status": "执行中", "progress": 50,
                "pointIndex": index + 1, "waypointIndex": index,
                "stage": "patrol.point_completed", "message": "航点作业完成",
            }),
        )
        .await;
    }
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 90,
            "stage": "patrol.returning",
            "message": "返航失败: 本体报 13377 无有效绕障轨迹",
        }),
    )
    .await;
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "返程失败重跑整条路线只会再烧一遍电"
    );
    assert_eq!(task_row(&state).await.0, "异常");
}

/// 人工「暂停」期间的异常**不许**自动重派（2026-12-02 `TK-1127-21`）。
///
/// 现场：16:05:45 巡检员点「暂停」，本体也确实停在 `navigation.paused`（5009 一路报
/// 「任务已暂停」），但客户端仍按墙钟走导航段预算，16:08:22 发 `5002`、16:08:45 上报
/// 「导航任务超时」；平台把它当成一次普通失败，按 P1 的「跳过继续」20 s 后重新派单
/// （16:09:05），狗在暂停期间又跑了起来，最后只能人工「取消」。
///
/// 暂停是人工意图：从「已暂停」跳过来的异常只落库 + 在时间线留痕，不自动重派。
/// （新版客户端也修了根因——暂停时长不再计入预算，见
/// `client/src/zhpro/route.rs::PauseClock`；但现场还有没升级的客户端。）
#[tokio::test]
async fn manual_pause_is_never_auto_redispatched() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 7,
            "pointIndex": 0, "waypointIndex": 0, "stage": "navigation.navigating",
            "message": "前往航点",
        }),
    )
    .await;

    // ① 人工暂停：状态落库 + 控制指令下发到设备
    let client = reqwest::Client::new();
    let response = client
        .put(format!("http://127.0.0.1:{port}/api/tasks/{id}/status"))
        .bearer_auth(&token)
        .json(&json!({"taskStatus": "已暂停", "progress": 7}))
        .send()
        .await
        .expect("暂停请求失败");
    assert_eq!(response.status().as_u16(), 200, "暂停应该成功");
    let control = next_msg_type(&mut ws, "task_control").await;
    assert_eq!(
        control["payload"]["action"],
        json!("pause"),
        "暂停要真的通知客户端去驱动本体：{control}"
    );

    // ② 暂停期间报上来的异常（老客户端：暂停也不冻结段预算）
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 7,
            "pointIndex": 0, "waypointIndex": 1, "stage": "navigation.navigating",
            "message": "导航任务超时（本轮 13 个目标，超时预算 180s）",
        }),
    )
    .await;
    assert_eq!(
        task_row(&state).await.0,
        "异常",
        "异常照样落库（现场要看得见），但不再自动重派"
    );

    // ③ 重试延迟 1 s + 观察窗口：若被自动重派，这里会收到 task_dispatch
    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
            .await
            .is_none(),
        "人工暂停期间的任务不许自动重派（历史口径：人工处置不能被自动逻辑盖掉）"
    );
    assert_eq!(task_row(&state).await.0, "异常", "状态保持异常等人工处理");
    let note = latest_event_title(&state, id, "%暂停期间的异常%").await;
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("不自动重派")),
        "时间线要写清「暂停期间的异常不自动重派」：{note:?}"
    );
}

/// 「跳过继续」要能看见：跳过的点数**活到任务完成**，并写一行「已完成（跳过 N 个航点）」。
///
/// 现场 2026-12-04：按「跳过继续」跳掉一个航点后狗从下一个点接着跑，跑完平台写
/// 「已完成」——卡片 / 列表全是绿的，那个点的 AI / 播报 / 测温 / 拍照根本没做，
/// 现场只能点进执行记录一行行翻才发现。所以：
/// ① 跳过时记账（`skipped_waypoints`）；
/// ② 已完成**不清零**（清掉就又把这件事藏起来了），并在时间线补一行说明；
/// ③ 人工重新下发 = 新一轮，清零。
#[tokio::test]
async fn skipped_waypoints_stay_visible_after_completion_and_reset_next_round() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // 到 P2（下标 1）后异常：策略是「跳过继续」→ 记 1 个、从 P3 重派
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "航点 P2 进不去：本体已经停在原地 180s 没动，期间连续 12 次报规划失败",
        }),
    )
    .await;
    next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("跳过之后应自动重新下发");
    assert_eq!(task_row(&state).await.5, 1, "跳过要记账");

    // 跑完：状态是「已完成」，但「跳过了 1 个点」必须还看得见
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "已完成", "progress": 100,
            "pointIndex": 5, "waypointIndex": 4, "stage": "patrol.finished",
            "message": "巡检完成",
        }),
    )
    .await;
    let (status, _, _, _, _, skipped, skipped_idx) = task_row(&state).await;
    assert_eq!(status, "已完成");
    assert_eq!(skipped, 1, "「已完成」不许清零：这一轮确实有 1 个点没做");
    assert_eq!(skipped_idx.as_deref(), Some("1"), "完成了也要留得住是哪个点");
    let note = latest_event_title(&state, id, "%已完成（跳过%").await;
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("第 2 个航点")
            && text.contains("AI 识别")
            && text.contains("补跑")),
        "时间线要写清「跑完了但有作业没做」以及怎么补：{note:?}"
    );

    // 控制台把卡片拖回「待执行」= 重跑整轮：计数归零，别把上一轮的跳过带到下一次
    // （「已完成」的任务不允许 `POST /dispatch`，页面上的重跑入口就是这一条）。
    let response = reqwest::Client::new()
        .put(format!("http://127.0.0.1:{port}/api/tasks/{id}/status"))
        .bearer_auth(&token)
        .json(&json!({ "taskStatus": "待执行" }))
        .send()
        .await
        .expect("状态请求失败");
    let code = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(code, 200, "拖回待执行失败: {body}");
    assert_eq!(
        task_row(&state).await.5,
        0,
        "新一轮不该带着上一轮的跳过计数"
    );
}

/// 导航模式一段多个目标：到过 P3、在去 P4 的路上失败 → 必须跳掉 **P4**。
///
/// 现场 2026-12-09 `TK-1209-36`：客户端一次性报的终态异常**不带 `stage` / `waypointIndex`**
/// （`report_abnormal` 里那两个字段就是 `None`），而 5009 驱动的「最近到过的航点」还是 P3
/// （下标 2）——平台光靠它只能算出「重跑 P3」，于是套用了 P3 的 `onFail`（默认终止），
/// 现场配在 P4 上的「跳过继续」一次都没生效，任务停在异常、后面的点全不跑。
///
/// 修法：客户端终态上报带 `failedIndex`（失败的是哪个点，0 基），平台优先用它算断点。
#[tokio::test]
async fn failure_on_a_later_goal_of_a_segment_skips_that_goal() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route_p4_skip(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // ① 到过 P3（下标 2）：5009 驱动的「已到达航点」，平台据此把 last_waypoint_index 记成 2
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 50,
            "pointIndex": 3, "waypointIndex": 2, "stage": "navigation.goal_arrived",
            "message": "已到达航点",
        }),
    )
    .await;

    // ② 客户端终态异常（与 `report_abnormal` 一致：没有 stage / waypointIndex），
    //    但明确带 `failedIndex = 3`（P4）——段里第 3 点起 2 个目标，卡在第 4 个点
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 100,
            "failedIndex": 3,
            "message": "航点 P4「新航点 39」执行失败: 导航任务失败: 导航失败: \
                        [step AwaitArrival] navigation aborted: robot reported Failed\
                        （map=2026_11_27_09_54_17 目标 2 个，第 3 点起）\
                        （导航模式 5000 kind=2，第 3/6 点起 2 个目标）（0）",
        }),
    )
    .await;

    let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("P4 配了「跳过继续」，失败后应自动从 P5（下标 4）重派");
    assert_eq!(
        frame["payload"]["startIndex"],
        json!(4),
        "跳过的是 P4（下标 3），从 P5 继续：{frame}"
    );
    let (status, resume, round_start, _, retry_count, skipped, skipped_idx) =
        task_row(&state).await;
    assert_eq!(status, "执行中");
    assert_eq!(resume, Some(4), "断点落在 P5（0 基下标 4）");
    assert_eq!(round_start, 4, "本轮起点跟着前进，否则跳过会原地打转");
    assert_eq!(retry_count, 0);
    assert_eq!(skipped, 1, "跳过的作业要记账");
    assert_eq!(
        skipped_idx.as_deref(),
        Some("3"),
        "记住跳掉的是 P4（0 基下标 3），不是 last_waypoint_index 的 P3"
    );
    let note = latest_event_title(&state, id, "%已跳过%").await;
    assert!(
        note.as_deref()
            .is_some_and(|text| text.contains("第 4 个航点") && text.contains("P5")),
        "时间线要写清跳过的是 P4、从 P5 继续：{note:?}"
    );
}

/// 异常终态不能报成 100%：老客户端 `report_abnormal` 写死 100，4/6 个点没走完时
/// 页面进度条 / 实时地图把没到的航点也画成已完成（2026-12-15 `TK-1208-34`）。
#[tokio::test]
async fn abnormal_report_with_100_progress_keeps_the_unreached_points_unfinished() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route_p4_skip(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // 到过 P3（下标 2），在去 P4 的路上失败；老客户端固定报 progress=100
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 50,
            "pointIndex": 3, "waypointIndex": 2, "stage": "navigation.goal_arrived",
            "message": "已到达航点",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 100,
            "failedIndex": 3, "totalPoints": 6,
            "message": "航点 P4「新航点」执行失败: 导航任务失败",
        }),
    )
    .await;

    let progress: i64 = sqlx::query_scalar("SELECT progress FROM tasks WHERE id = ?1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .expect("任务应存在");
    assert_eq!(
        progress, 50,
        "4/6 个点没走完时不能显示 100%（3 个已到点 = 50%）；否则地图把 P4-P6 全画绿"
    );
    let title: String = sqlx::query_scalar(
        "SELECT title FROM task_events
          WHERE task_id = ?1 AND event_type = 'progress' ORDER BY id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_one(&state.db)
    .await
    .expect("应写一条进度事件");
    assert!(
        title.contains("3/6（50%）"),
        "进度事件标题也要按已完成点数写，不能是 0/6（100%）: {title}"
    );
}

/// 越界的 `failedIndex` 不采信：退回「waypointIndex + stage」的老口径。
#[tokio::test]
async fn out_of_range_failed_index_falls_back_to_the_old_rule() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    assert_eq!(dispatch_task(port, &token, id).await, 200);
    next_msg_type(&mut ws, "task_dispatch").await;

    // 到过 P3，但上报的失败点远超航点数（路线被改短 / 客户端算错）：不能拿来跳点
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 50,
            "pointIndex": 3, "waypointIndex": 2, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 50,
            "failedIndex": 99,
            "waypointIndex": 2, "stage": "patrol.point_completed",
            "message": "巡检任务失败: 到点拍照失败（path=/x map=/y）",
        }),
    )
    .await;
    // P3（下标 2）是「重试 2 次」：退回老口径 → 从 P3 重跑（startIndex=2）
    let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("越界的失败点不采信，按老口径重派");
    assert_eq!(frame["payload"]["startIndex"], json!(2), "{frame}");
}
