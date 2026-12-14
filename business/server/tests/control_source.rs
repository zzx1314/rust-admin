//! 控制权被遥控器抢占（`1315 ctrl_source = 3`）的留痕回归测试。
//!
//! 现场问题：运维在业务控制台看到设备「在线待命、电量正常」，摇杆推不动、任务也下发不了，
//! 但因为本体控制权在硬件遥控器手里，平台只能干等——没有任何提示说明「谁把控制权拿走了」。
//!
//! 现在心跳里 `ctrlSource` 由 1/2 变成 3 时：
//! 1. 落一条「未处理 / 警告」告警（业务控制台轮询后弹窗提示）；
//! 2. 事件流记一条 `device_event`；
//! 3. 持续为 3 不重复写告警（遥控器时断时续不刷屏）；
//! 4. 控制权回到 APP / SDK 时自动把告警结掉。

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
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
use tower::ServiceExt;

const DEVICE_CODE: &str = "RD-002";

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
        "robodog-ops-ctrl-source-test-{}-{}",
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
    let router: Router = build_router(state);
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

async fn next_msg(ws: &mut DeviceWs, msg_type: &str) -> Value {
    let deadline = Duration::from_secs(5);
    tokio::time::timeout(deadline, async {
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
    .unwrap_or_else(|_| panic!("{msg_type} 在 {deadline:?} 内没有收到"))
}

async fn register_device(port: u16, device_id: &str) -> DeviceWs {
    let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws/device"))
        .await
        .expect("设备连不上网关");
    ws.send(Message::Text(
        json!({
            "msgType": "register",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "deviceId": device_id,
                "secret": null,
                "model": "X30-Pro",
                "firmware": "test-fw",
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送注册帧失败");
    let ack = next_msg(&mut ws, "register_ack").await;
    assert_eq!(ack["payload"]["success"], true, "注册应成功: {ack}");
    ws
}

/// 上报一帧心跳（`ctrlSource` 为 1315 `ctrl_source`）
async fn heartbeat(ws: &mut DeviceWs, ctrl_source: i64) {
    heartbeat_with_payload(
        ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": ctrl_source,
            "robotMode": "remote",
            "motionStatus": "stand",
        }),
    )
    .await;
}

/// 上报一帧自定义载荷的心跳（测试健康字段 / 本体掉线用）
async fn heartbeat_with_payload(ws: &mut DeviceWs, payload: Value) {
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "ts": "2026-01-01 00:00:00",
            "payload": payload,
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    // 心跳回执在处理完之后才发，等到它就能保证库已写完
    next_msg(ws, "heartbeat_ack").await;
}

async fn ctrl_source_of(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT ctrl_source FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

/// 服务端对「控制权确实像被抢占」的结论（`devices.ctrl_preempt`）。
async fn ctrl_preempt_of(state: &AppState) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT ctrl_preempt FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
        != 0
}

/// 该设备的控制源抢占告警（`ctrl_source=3`，去重键 `ctrl:<设备>`）：返回 (总数, 未处理数)
async fn preempt_alerts(state: &AppState) -> (i64, i64) {
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM alerts WHERE dedup_key = ?1
           AND device_id = (SELECT id FROM devices WHERE device_id = ?2)",
    )
    .bind(format!("ctrl:{DEVICE_CODE}"))
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM alerts WHERE dedup_key = ?1 AND status = '未处理'
           AND device_id = (SELECT id FROM devices WHERE device_id = ?2)",
    )
    .bind(format!("ctrl:{DEVICE_CODE}"))
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    (total, pending)
}

async fn control_events(state: &AppState) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_events
           WHERE title IN ('控制权被本体内部任务占用', '控制权已收回')
           AND device_id = (SELECT id FROM devices WHERE device_id = ?1)",
    )
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn remote_takeover_raises_alert_once_and_resolves_when_released() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    // 基线：控制权在 APP，不该有任何抢占告警
    heartbeat(&mut ws, 1).await;
    assert_eq!(ctrl_source_of(&state).await, 1);
    assert_eq!(preempt_alerts(&state).await, (0, 0), "常规控制不应告警");

    // 遥控器抢走控制权 → 一条未处理告警
    heartbeat(&mut ws, 3).await;
    assert_eq!(ctrl_source_of(&state).await, 3);
    assert_eq!(
        preempt_alerts(&state).await,
        (1, 1),
        "抢占应落一条未处理告警"
    );

    let (level, content): (String, String) = sqlx::query_as(
        "SELECT level, content FROM alerts WHERE alert_code LIKE 'AL-CTRL-%'
           AND device_id = (SELECT id FROM devices WHERE device_id = ?1)",
    )
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(level, "警告");
    assert!(
        content.contains("ctrl_source=3") && content.contains(DEVICE_CODE),
        "告警文案要写清设备与被抢占原因: {content}"
    );

    // 持续为 3 不再重复告警（心跳 1Hz，不能刷屏）
    heartbeat(&mut ws, 3).await;
    heartbeat(&mut ws, 3).await;
    assert_eq!(
        preempt_alerts(&state).await,
        (1, 1),
        "同一个抢占过程只保留一条未处理告警"
    );

    // 控制权回到 SDK → 告警自动结掉
    heartbeat(&mut ws, 2).await;
    assert_eq!(ctrl_source_of(&state).await, 2);
    assert_eq!(
        preempt_alerts(&state).await,
        (1, 0),
        "控制权收回后告警应自动置为已处理"
    );
    let handled: Option<String> =
        sqlx::query_scalar("SELECT handled_at FROM alerts WHERE alert_code LIKE 'AL-CTRL-%'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert!(handled.is_some(), "自动结案要写 handled_at");

    // 事件流留痕：1→3、3→2 两次变化
    assert_eq!(control_events(&state).await, 2);
}

#[tokio::test]
async fn flapping_remote_takeover_records_each_transition() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    // 3 → 1 → 3：第一次抢占在 3→1 时已结案，第二次抢占是新的一条
    heartbeat(&mut ws, 3).await;
    heartbeat(&mut ws, 1).await;
    heartbeat(&mut ws, 3).await;
    assert_eq!(
        preempt_alerts(&state).await,
        (2, 1),
        "每次抢占各自一条，只有最新未处理"
    );
    assert_eq!(control_events(&state).await, 3, "三次变化都进事件流");
}

/// 我们自己的任务在跑时，本体报 `ctrl_source = 3` 是正常现象（导航能力在本体手里），
/// 不能弹「控制权不在平台」告警——否则每下发一次任务就吓运维一次。
#[tokio::test]
async fn running_task_suppresses_preempt_alert() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    let pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里");
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, device_id, task_status, progress,
            created_at, updated_at)
         VALUES ('TK-RUN-1', '任务执行中', ?1, '执行中', 10, '2026-11-13 00:00:00',
            '2026-11-13 00:00:00')",
    )
    .bind(pk)
    .execute(&state.db)
    .await
    .expect("插入执行中任务");

    heartbeat(&mut ws, 3).await;
    assert_eq!(
        preempt_alerts(&state).await,
        (0, 0),
        "任务执行期间的 ctrl_source=3 不应落告警"
    );

    // 任务收尾后本体还报 3：那才是真抢占，要告警
    sqlx::query("UPDATE tasks SET task_status = '异常' WHERE task_code = 'TK-RUN-1'")
        .execute(&state.db)
        .await
        .unwrap();
    heartbeat(&mut ws, 1).await;
    heartbeat(&mut ws, 3).await;
    assert_eq!(
        preempt_alerts(&state).await,
        (1, 1),
        "任务结束后的 3 仍要告警"
    );
}

/// 本体近期回过 `13897 capability busy` 时，告警必须指向「本体自己占着导航能力」，
/// 而不是让运维去关一个本来就关着的遥控器。
#[tokio::test]
async fn capability_busy_refines_preempt_alert() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    // 上一次下发失败的航点事件（就是现场那条 13897 capability busy）
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('progress', '航点 新航点 2 执行失败',
                 '5001 响应失败: code=13897 resource conflict (capability busy)',
                 (SELECT id FROM devices WHERE device_id = ?1), NULL, ?2)",
    )
    .bind(DEVICE_CODE)
    .bind(db::now())
    .execute(&state.db)
    .await
    .expect("插入航点失败事件");

    heartbeat(&mut ws, 3).await;

    let content: String =
        sqlx::query_scalar("SELECT content FROM alerts WHERE alert_code LIKE 'AL-CTRL-%'")
            .fetch_one(&state.db)
            .await
            .expect("应有抢占告警");
    assert!(
        content.contains("13897") && content.contains("残留任务"),
        "有 capability busy 证据时要点明是本体内残留任务: {content}"
    );
    assert!(
        !content.contains("被硬件遥控器"),
        "不能断言就是遥控器: {content}"
    );
}

/// 本体掉线（`bodyOnline=false`）时，1315 派生的健康字段必须置空，
/// 否则客户端重连后页面还拿着上一次的 `sdk_node=0` / `estop=1` 拦遥控与任务。
#[tokio::test]
async fn body_offline_clears_stale_health_fields() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": 3,
            "robotMode": "remote",
            "motionStatus": "lie_down",
            "estopSoftware": true,
            "sdkNodeAvailable": false,
        }),
    )
    .await;

    // 链路断了：客户端把健康字段清空，平台不能继续沿用旧值
    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": false,
            "mode": "robot",
            "robotMode": "remote",
        }),
    )
    .await;

    let (sdk, estop, motion): (Option<i64>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT sdk_node_available, estop_software, motion_status FROM devices WHERE device_id = ?1",
    )
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .expect("设备应在台账里");
    assert_eq!(sdk, None, "本体掉线后 sdk_node 应回到未知");
    assert_eq!(estop, None, "本体掉线后 estop 应回到未知");
    assert_eq!(motion, None, "本体掉线后运动状态应回到未知");
    assert_eq!(ctrl_source_of(&state).await, 0, "本体掉线后控制源回到未知");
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

/// 设备收到的 `command`（服务端把 `remote_command` 归一到 `command`）
async fn next_command(ws: &mut DeviceWs) -> Value {
    let deadline = Duration::from_secs(5);
    tokio::time::timeout(deadline, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).expect("消息不是合法 JSON");
                    if value["msgType"] == "command" {
                        return value["payload"].clone();
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => panic!("设备连接异常: {error}"),
                None => panic!("设备连接已关闭"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{deadline:?} 内没有收到 command"))
}

async fn device_pk(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

/// 强制接管是「一键」的，但要能说清到底成没成：
///
/// 1. 本体还在走（`motion_status=walk`）时先补急停，避免抢控制权的瞬间狗继续跑；
/// 2. 等客户端回报 `1204` 的真实结果，把 `bodyControl` 带回中台
///    （而不是只回一个 `wsDelivered=true`，让运维自己猜为什么摇杆不动）。
#[tokio::test]
async fn forced_takeover_stops_first_and_reports_body_control() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": 3,
            "robotMode": "remote",
            "motionStatus": "walk",
            "estopSoftware": false,
            "sdkNodeAvailable": true,
        }),
    )
    .await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let id = device_pk(&state).await;
    let request = Request::post(format!("/api/devices/{id}/teleop/take"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(r#"{"force":true}"#))
        .unwrap();
    // 接管接口要等设备回执，先把请求丢到后台再扮演设备
    let pending = tokio::spawn(async move { app.oneshot(request).await.unwrap() });

    let stop = next_command(&mut ws).await;
    assert_eq!(stop["command"], "急停", "本体在走时应先补急停: {stop}");
    assert_eq!(stop["params"]["action"], "emergency_stop");

    let takeover = next_command(&mut ws).await;
    assert_eq!(takeover["command"], "远程接管", "{takeover}");
    assert_eq!(takeover["params"]["force"], true);
    let request_id = takeover["params"]["requestId"]
        .as_str()
        .expect("远程接管必须带 requestId（平台据此等 1204 结果）")
        .to_string();

    ws.send(Message::Text(
        json!({
            "msgType": "command_result",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "requestId": request_id,
                "command": "远程接管",
                "ok": true,
                "message": "已完全接管（控制权 + 通用模式）",
                "data": {
                    "forced": true,
                    "bodyControl": { "ok": true, "status": 0, "message": "ok", "owner": 17 },
                },
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送回执失败");

    let response = pending.await.expect("接管请求任务失败");
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["data"]["forced"], true);
    assert_eq!(body["data"]["stoppedFirst"], true);
    assert_eq!(body["data"]["bodyControl"]["ok"], true);
    assert_eq!(body["data"]["bodyControl"]["owner"], 17);
    assert_eq!(body["data"]["bodyControl"]["status"], 0);
    assert_eq!(
        body["data"]["bodyControl"]["message"],
        "已完全接管（控制权 + 通用模式）"
    );

    // 事件流要能看出「先急停再接管」，现场复盘才有据可查
    let titles: Vec<String> = sqlx::query_scalar(
        "SELECT title FROM task_events WHERE device_id = ?1 AND event_type = 'teleop'
          ORDER BY id",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert_eq!(
        titles.first().map(String::as_str),
        Some("强制接管前自动急停"),
        "{titles:?}"
    );
}

/// 本体拒绝交出控制权时，回执里的 `bodyControl.ok=false` 与 owner 要带回中台，
/// 并留一条事件——否则页面只能显示「已强制接管」，运维以为能遥控了。
#[tokio::test]
async fn forced_takeover_surfaces_a_rejected_body_control() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": 3,
            "robotMode": "remote",
            "motionStatus": "stand_up",
            "estopSoftware": false,
            "sdkNodeAvailable": true,
        }),
    )
    .await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let id = device_pk(&state).await;
    let request = Request::post(format!("/api/devices/{id}/teleop/take"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(r#"{"force":true}"#))
        .unwrap();
    let pending = tokio::spawn(async move { app.oneshot(request).await.unwrap() });

    let takeover = next_command(&mut ws).await;
    assert_eq!(takeover["command"], "远程接管", "{takeover}");
    assert!(
        takeover["params"]["requestId"].as_str().is_some(),
        "远程接管必须带 requestId"
    );
    let request_id = takeover["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_string();

    ws.send(Message::Text(
        json!({
            "msgType": "command_result",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "requestId": request_id,
                "command": "远程接管",
                "ok": false,
                "message": "本体拒绝交出 RoamerX 控制权（status_code=3：capability busy）",
                "data": {
                    "forced": true,
                    "bodyControl": { "ok": false, "status": 3, "message": "capability busy", "owner": 18 },
                },
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送回执失败");

    let response = pending.await.expect("接管请求任务失败");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "接管记录仍要建立（便于重试）"
    );
    let body = json_body(response).await;
    assert_eq!(body["data"]["stoppedFirst"], false, "站着的时候不自动急停");
    assert_eq!(body["data"]["bodyControl"]["ok"], false);
    assert_eq!(body["data"]["bodyControl"]["owner"], 18);
    assert!(
        body["data"]["bodyControl"]["message"]
            .as_str()
            .unwrap()
            .contains("capability busy")
    );

    let event: Option<String> = sqlx::query_scalar(
        "SELECT description FROM task_events
          WHERE device_id = ?1 AND title = '远程接管未取得本体控制权' ORDER BY id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .unwrap();
    let event = event.expect("拒绝接管要在事件流留痕");
    assert!(event.contains("owner=18"), "{event}");
    assert!(event.contains("robot-launch restart dog_task"), "{event}");
}

/// 「重启算法服务」= 强制接管也拿不回控制权时的最后一步：
/// 平台下发后**等设备的真实回执**（客户端在 .1 上 ssh 执行固定命令），
/// 而不是像普通指令只回「已下发」。
#[tokio::test]
async fn restart_body_service_waits_for_the_device_result() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": 3,
            "robotMode": "remote",
            "motionStatus": "stand_up",
            "sdkNodeAvailable": true,
        }),
    )
    .await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let id = device_pk(&state).await;
    let request = Request::post(format!("/api/devices/{id}/command"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(
            r#"{"command":"重启算法服务","params":{"force":false}}"#,
        ))
        .unwrap();
    let pending = tokio::spawn(async move { app.oneshot(request).await.unwrap() });

    let command = next_command(&mut ws).await;
    assert_eq!(command["command"], "重启算法服务", "{command}");
    // `push_command` 把附加参数再包一层：`payload.params.params`
    let request_id = command["params"]["params"]["requestId"]
        .as_str()
        .unwrap_or_else(|| panic!("重启指令必须带 requestId（平台据此等 ssh 结果）: {command}"))
        .to_string();

    ws.send(Message::Text(
        json!({
            "msgType": "command_result",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "requestId": request_id,
                "command": "重启算法服务",
                "ok": true,
                "message": "已在 firefly@192.168.234.1 执行 `robot-launch restart dog_task`",
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送回执失败");

    let response = pending.await.expect("重启请求任务失败");
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["data"]["wsDelivered"], true);
    assert_eq!(body["data"]["bodyRestart"]["ok"], true);
    assert!(
        body["data"]["bodyRestart"]["message"]
            .as_str()
            .unwrap()
            .contains("robot-launch restart dog_task")
    );
}

/// 有任务在跑时默认拒绝（重启会打断本轮巡检），必须带 `force` 二次确认。
#[tokio::test]
async fn restart_body_service_needs_force_while_a_task_runs() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    heartbeat(&mut ws, 1).await;

    let id = device_pk(&state).await;
    sqlx::query("UPDATE devices SET status = '执行任务' WHERE id = ?1")
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();

    let app = build_router(state.clone());
    let token = login(&app).await;

    let denied = app
        .clone()
        .oneshot(
            Request::post(format!("/api/devices/{id}/command"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(
                    r#"{"command":"重启算法服务","params":{"force":false}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::BAD_REQUEST, "有任务时应拒绝");
    let body = json_body(denied).await;
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("force"),
        "{body}"
    );

    // 设备客户端不在线时，即使 force 也不能假装「已下发」
    let (offline_state, _offline_db) = test_state().await;
    let offline_id = device_pk(&offline_state).await;
    let offline_app = build_router(offline_state.clone());
    let offline_token = login(&offline_app).await;
    let offline = offline_app
        .oneshot(
            Request::post(format!("/api/devices/{offline_id}/command"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {offline_token}"))
                .body(Body::from(
                    r#"{"command":"重启算法服务","params":{"force":true}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(offline.status(), StatusCode::BAD_REQUEST);
    let body = json_body(offline).await;
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("未连接"),
        "{body}"
    );
}

async fn ctrl_owner_of(state: &AppState) -> Option<i64> {
    sqlx::query_scalar("SELECT ctrl_owner FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

/// RoamerX owner 告警（`dedup_key = ctrl:<设备>:owner`）：返回 (总数, 未处理数)
async fn owner_alerts(state: &AppState) -> (i64, i64) {
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM alerts WHERE dedup_key = ?1
           AND device_id = (SELECT id FROM devices WHERE device_id = ?2)",
    )
    .bind(format!("ctrl:{DEVICE_CODE}:owner"))
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM alerts WHERE dedup_key = ?1 AND status = '未处理'
           AND device_id = (SELECT id FROM devices WHERE device_id = ?2)",
    )
    .bind(format!("ctrl:{DEVICE_CODE}:owner"))
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    (total, pending)
}

/// 2026-12 现场：本体跑我们自己的导航任务时 `ctrl_source` 本来就是 3，任务结束 /
/// 返回起点后它还要过一阵才把导航能力交回来。这段宽限里不能弹「控制权不在平台」
/// （以前 `source == 3` 每帧都判，任务刚跑完就闪一次，看着像被遥控器抢了）。
#[tokio::test]
async fn ctrl_source_three_right_after_the_task_ends_waits_for_the_release_grace() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    let pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里");
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, device_id, task_status, progress,
            created_at, updated_at)
         VALUES ('TK-RUN-2', '任务执行中', ?1, '执行中', 10, '2026-12-05 00:00:00',
            '2026-12-05 00:00:00')",
    )
    .bind(pk)
    .execute(&state.db)
    .await
    .expect("插入执行中任务");

    // 任务期间：3 是本体自己拿着导航能力，不告警
    heartbeat(&mut ws, 3).await;
    assert_eq!(preempt_alerts(&state).await, (0, 0));
    assert!(!ctrl_preempt_of(&state).await, "任务期间的 3 不是抢占");

    // 任务刚结束（返回起点 / 正常完成）后心跳仍是 3：宽限窗口内不落告警
    sqlx::query(
        "UPDATE tasks SET task_status = '已完成', updated_at = datetime('now', 'localtime')
          WHERE task_code = 'TK-RUN-2'",
    )
    .execute(&state.db)
    .await
    .unwrap();
    heartbeat(&mut ws, 3).await;
    assert_eq!(
        preempt_alerts(&state).await,
        (0, 0),
        "任务刚结束的 3 是本体还没释放控制源，不能当成遥控器抢占"
    );
    assert!(!ctrl_preempt_of(&state).await);

    // 宽限里再报一帧：仍然不报
    heartbeat(&mut ws, 3).await;
    assert_eq!(preempt_alerts(&state).await, (0, 0));
}

/// 任务结束很久之后还是 3：这才是真抢占（边沿判据漏掉的那一次要补上）。
///
/// 历史口径：本体跑我们自己的导航任务时 `ctrl_source` 本来就是 3。以前只有
/// 「变成 3」才判抢占，这一种「一直是 3 / 任务结束后还是 3」永远弹不出来
/// （控制台看着「在线待命」，摇杆却不动）。
#[tokio::test]
async fn ctrl_source_still_three_after_the_grace_still_alerts() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    let pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里");
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, device_id, task_status, progress,
            created_at, updated_at)
         VALUES ('TK-RUN-2', '任务已结束', ?1, '已暂停', 10,
            datetime('now', 'localtime', '-10 minutes'),
            datetime('now', 'localtime', '-10 minutes'))",
    )
    .bind(pk)
    .execute(&state.db)
    .await
    .expect("插入已结束任务");

    heartbeat(&mut ws, 3).await;
    assert_eq!(
        preempt_alerts(&state).await,
        (1, 1),
        "任务结束 10 分钟仍报 3 = 真抢占，边沿判据漏掉的那一次要补上"
    );
    assert!(ctrl_preempt_of(&state).await, "服务端结论要置成抢占");

    // 下一帧还是 3：只保留一条未处理，不刷屏
    heartbeat(&mut ws, 3).await;
    assert_eq!(preempt_alerts(&state).await, (1, 1));

    // 控制源回到 1：自动结案，结论清零
    heartbeat(&mut ws, 1).await;
    assert_eq!(preempt_alerts(&state).await, (1, 0));
    assert!(!ctrl_preempt_of(&state).await);
}

/// `1205` / `1523` 的 owner 变成别的 client_id：即使 `ctrl_source` 还是 1（官方 App），
/// 也要能弹出「控制权被其他客户端接管」；而且**任务执行期间也要弹**——那才是真抢占。
#[tokio::test]
async fn external_roamerx_owner_alerts_even_during_a_task() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    let pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里");
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, device_id, task_status, progress,
            created_at, updated_at)
         VALUES ('TK-RUN-3', '任务执行中', ?1, '执行中', 10, '2026-12-05 00:00:00',
            '2026-12-05 00:00:00')",
    )
    .bind(pk)
    .execute(&state.db)
    .await
    .expect("插入执行中任务");

    // 我们的任务在跑（ctrl_source=3 正常），同时 1205 说 owner 是 client_id=18：
    // 这不是「本体自己占着导航能力」，是别人把 RoamerX 控制权拿走了
    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": 3,
            "controlOwner": 18,
            "robotMode": "remote",
            "motionStatus": "walk",
        }),
    )
    .await;
    assert_eq!(ctrl_owner_of(&state).await, Some(18));
    assert_eq!(preempt_alerts(&state).await, (0, 0), "任务期间的 3 仍不误报");
    assert_eq!(
        owner_alerts(&state).await,
        (1, 1),
        "RoamerX owner 被别人拿走，任务执行期间也要弹"
    );
    let content: String =
        sqlx::query_scalar("SELECT content FROM alerts WHERE dedup_key = ?1")
            .bind(format!("ctrl:{DEVICE_CODE}:owner"))
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert!(
        content.contains("client_id=18") && content.contains(DEVICE_CODE),
        "要写清是谁抢走的: {content}"
    );

    // 我们重新发 1204 抢回来（客户端上报 controlOwner=0）→ 告警自动结案
    heartbeat_with_payload(
        &mut ws,
        json!({
            "battery": 80,
            "bodyOnline": true,
            "mode": "robot",
            "ctrlSource": 3,
            "controlOwner": 0,
            "robotMode": "remote",
            "motionStatus": "walk",
        }),
    )
    .await;
    assert_eq!(ctrl_owner_of(&state).await, None);
    assert_eq!(
        owner_alerts(&state).await,
        (1, 0),
        "控制权回到本端后告警要自动置为已处理"
    );
}

/// 本体掉线时 `ctrl_owner` 也要清空，否则页面一直挂着「被其他客户端接管」。
#[tokio::test]
async fn body_offline_clears_the_external_owner() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    heartbeat_with_payload(
        &mut ws,
        json!({ "battery": 80, "bodyOnline": true, "mode": "robot", "controlOwner": 18 }),
    )
    .await;
    assert_eq!(ctrl_owner_of(&state).await, Some(18));

    heartbeat_with_payload(
        &mut ws,
        json!({ "battery": 80, "bodyOnline": false, "mode": "robot" }),
    )
    .await;
    assert_eq!(ctrl_owner_of(&state).await, None);
    assert_eq!(owner_alerts(&state).await, (1, 0), "掉线后不该继续挂着接管告警");
}
