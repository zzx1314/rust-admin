//! 「一台设备同一时刻只允许一条任务」的回归测试。
//!
//! 现场背景（2026-12-04）：巡检还在跑（或人点了「暂停」之后一直挂着），运维在计划列表
//! 点了另一条计划的「开始执行」。平台把第二条也推了下去，客户端只有一个执行上下文，
//! 只能拒单（`本体正在执行上一轮任务`），**平台侧两条都显示「执行中」**，过一会儿
//! 看门狗再各自判一次异常——现场看到的只是「点了没反应 / 时间线莫名其妙两条异常」。
//!
//! 所以下发门禁收在 `dispatch::device_busy_task` 一处，四条路全部过它：
//! 1. 人工「开始执行 / 重新下发」（`POST /tasks/{id}/dispatch`）→ 400，文案写清谁占着；
//! 2. 建计划即下发（`create_task_core`）→ 不推，保持待执行 + 时间线写原因；
//! 3. 到点自动下发（`schedule::sweep`）→ 窗口内继续等，写 `schedule_wait`；
//! 4. 设备上线补发（`gateway::dispatch_pending_tasks`）→ 已有任务时不补。
//!
//! 两条口径别改坏：
//! - `已暂停` 也算占用（本体对暂停中的任务不回 `5003`，导航能力还占着）；
//! - **同一条**任务重新下发（重新下发 / 从断点继续）不受自己阻挡。

use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::domain::models::TaskRequest;
use robodog_ops_server::{core::db, device::gateway, device::schedule, handlers, support::seed};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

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
        "robodog-ops-device-busy-{}-{}",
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
    // 种子里的演示任务全部收尾：不这么做，设备注册 / 心跳的「待执行补发」和
    // `schedule::sweep` 会顺手把别的演示计划推出去，断言就不稳了。
    sqlx::query("UPDATE tasks SET task_status = '已完成' WHERE task_status = '待执行'")
        .execute(&pool)
        .await
        .expect("演示任务清零失败");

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

/// 等指定类型的帧；`None` 表示超时（用来断言「不该下发」）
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

async fn device_pk(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("演示设备应在台账里")
}

/// 直接插一条任务：不经建任务接口，方便造「另一条正在跑 / 暂停着」的状态。
///
/// `publish_status` 默认 `草稿`——这些用例只验人工下发与「已被占用」这两种状态，
/// 不想让注册补发 / 到点扫描顺手把它们推出去（草稿不参与任何自动下发）。
async fn insert_task(state: &AppState, code: &str, name: &str, status: &str) -> i64 {
    let pk = device_pk(state).await;
    let park: i64 = sqlx::query_scalar("SELECT park_id FROM devices WHERE id = ?1")
        .bind(pk)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            created_at, updated_at)
         VALUES (?1, ?2, '定时巡检', '临时下发', '常规', ?3, ?4, NULL, NULL, NULL, ?5, 0,
            '草稿', ?6, ?6)
         RETURNING id",
    )
    .bind(code)
    .bind(name)
    .bind(pk)
    .bind(park)
    .bind(status)
    .bind(&stamp)
    .fetch_one(&state.db)
    .await
    .expect("插入任务失败")
}

/// 直接插一条「到点该跑」的周期任务（已发布、窗口覆盖当前时刻）
async fn insert_periodic_due(state: &AppState, code: &str, name: &str) -> i64 {
    let pk = device_pk(state).await;
    let park: i64 = sqlx::query_scalar("SELECT park_id FROM devices WHERE id = ?1")
        .bind(pk)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    let start = (chrono::Local::now() - chrono::Duration::minutes(5))
        .format("%H:%M")
        .to_string();
    let end = (chrono::Local::now() + chrono::Duration::minutes(30))
        .format("%H:%M")
        .to_string();
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            created_at, updated_at)
         VALUES (?1, ?2, '定时巡检', '周期任务', '常规', ?3, ?4, NULL, ?5, ?6, '待执行', 0,
            '已发布', ?7, ?7)
         RETURNING id",
    )
    .bind(code)
    .bind(name)
    .bind(pk)
    .bind(park)
    .bind(start)
    .bind(end)
    .bind(&stamp)
    .fetch_one(&state.db)
    .await
    .expect("插入周期任务失败")
}

async fn task_status(state: &AppState, id: i64) -> String {
    sqlx::query_scalar("SELECT task_status FROM tasks WHERE id = ?1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .expect("任务应存在")
}

/// 设备按真实协议上报一帧进度：用来把「本体任务号」写进平台台账
/// （`tasks.robot_task_id` = 5009 `current.id`，取消时要原样带给客户端）
async fn report(ws: &mut DeviceWs, payload: Value) {
    ws.send(Message::Text(
        json!({ "msgType": "task_progress", "payload": payload }).to_string(),
    ))
    .await
    .expect("发送进度帧失败");
    next_msg(ws, "task_progress_ack", Duration::from_secs(5))
        .await
        .expect("进度上报没有 ack");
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

/// 人工「开始执行」：设备上已有一条「执行中」的任务 → 400，文案点名那条任务，
/// 设备侧一帧 `task_dispatch` 都收不到。
#[tokio::test]
async fn manual_dispatch_is_refused_while_the_device_runs_another_task() {
    let (state, _db) = test_state().await;
    let running = insert_task(&state, "TK-BUSY-1", "A区巡检", "执行中").await;
    let queued = insert_task(&state, "TK-BUSY-2", "B区巡检", "待执行").await;

    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;

    let (status, body) = dispatch_task(port, &token, queued).await;
    assert_eq!(status, 400, "设备被占用时必须拒单：{body}");
    let message = body["msg"].as_str().unwrap_or_default().to_string();
    assert!(
        message.contains("TK-BUSY-1"),
        "要点名占着的那条任务：{message}"
    );
    assert!(
        message.contains("A区巡检"),
        "要点名占着的那条计划：{message}"
    );
    assert!(message.contains("执行中"), "要写清那条的状态：{message}");
    assert!(message.contains("只允许执行一条任务"), "{message}");
    assert!(message.contains("13897"), "要说明硬发下去的后果：{message}");

    assert_eq!(
        task_status(&state, queued).await,
        "待执行",
        "拒单后任务保持待执行，等上一条结束"
    );
    assert_eq!(
        task_status(&state, running).await,
        "执行中",
        "在跑的那条不能被改动"
    );

    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_millis(600))
            .await
            .is_none(),
        "拒单时一帧 task_dispatch 都不能推给设备"
    );
}

/// 「已暂停」也算占用：本体对暂停中的任务不回 `5003`，导航能力还挂在它身上。
#[tokio::test]
async fn paused_task_also_blocks_a_new_dispatch() {
    let (state, _db) = test_state().await;
    insert_task(&state, "TK-BUSY-PAUSED", "广场巡检", "已暂停").await;
    let queued = insert_task(&state, "TK-BUSY-3", "垃圾溢出巡检", "待执行").await;

    let port = spawn_server(state.clone()).await;
    let _ws = register_device(port).await;
    let token = login(port).await;

    let (status, body) = dispatch_task(port, &token, queued).await;
    assert_eq!(status, 400, "暂停中的任务也占着导航能力：{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(message.contains("已暂停"), "{message}");
    assert!(message.contains("TK-BUSY-PAUSED"), "{message}");
    assert_eq!(task_status(&state, queued).await, "待执行");
}

/// 别的任务已经收尾 / 只是待执行时照常可以下发。
#[tokio::test]
async fn a_finished_task_does_not_block_the_device() {
    let (state, _db) = test_state().await;
    insert_task(&state, "TK-BUSY-DONE", "上一轮巡检", "已完成").await;
    insert_task(&state, "TK-BUSY-IDLE", "排队中的巡检", "待执行").await;
    let target = insert_task(&state, "TK-BUSY-4", "新巡检", "待执行").await;

    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;

    let (status, body) = dispatch_task(port, &token, target).await;
    assert_eq!(status, 200, "设备空闲时必须能下发：{body}");
    assert_eq!(task_status(&state, target).await, "执行中");

    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert_eq!(
        frame["payload"]["taskCode"], "TK-BUSY-4",
        "推下去的必须是这条新任务"
    );
}

/// 同一条任务重新下发（现场「重新下发 / 从断点继续」）不能被自己挡住。
#[tokio::test]
async fn re_dispatching_the_same_task_is_allowed() {
    let (state, _db) = test_state().await;
    let running = insert_task(&state, "TK-BUSY-SELF", "断点续跑巡检", "执行中").await;

    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;

    let (status, body) = dispatch_task(port, &token, running).await;
    assert_eq!(status, 200, "重新下发同一条计划不该被自己拦住：{body}");
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert_eq!(frame["payload"]["taskCode"], "TK-BUSY-SELF");
    assert_eq!(task_status(&state, running).await, "执行中");
}

/// 到点自动下发：设备上还有别的任务时保持待执行，时间线写清原因，窗口内继续等。
#[tokio::test]
async fn schedule_waits_while_the_device_is_busy() {
    let (state, _db) = test_state().await;
    insert_task(&state, "TK-BUSY-RUN", "正在跑的巡检", "执行中").await;
    let due = insert_periodic_due(&state, "TK-BUSY-SCHED", "到点巡检").await;

    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;

    let report = schedule::sweep(&state).await.expect("扫描失败");
    assert_eq!(report.dispatched, 0, "被占用的设备不能再收第二条任务");

    assert_eq!(
        task_status(&state, due).await,
        "待执行",
        "保持待执行，等上一条结束"
    );
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT description FROM task_events
          WHERE task_id = ?1 AND event_type = 'schedule_wait' ORDER BY id DESC LIMIT 1",
    )
    .bind(due)
    .fetch_optional(&state.db)
    .await
    .unwrap();
    let reason = reason.expect("到点发不出去要留一条等待事件");
    assert!(
        reason.contains("只允许执行一条任务"),
        "事件要写明是设备被占用，实际：{reason}"
    );
    assert!(reason.contains("TK-BUSY-RUN"), "要点名占着的那条：{reason}");

    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_millis(600))
            .await
            .is_none(),
        "被占用的设备一帧都不该收到"
    );
}

/// 建计划即下发：设备被占用时不推、也不让建计划失败，任务留在待执行 + 时间线留痕；
/// 上一条收尾后设备心跳会让它自动补发。
#[tokio::test]
async fn creating_an_immediate_plan_while_busy_keeps_it_pending() {
    let (state, _db) = test_state().await;
    insert_task(&state, "TK-BUSY-RUN2", "正在跑的巡检", "执行中").await;

    let pk = device_pk(&state).await;
    let park: i64 = sqlx::query_scalar("SELECT park_id FROM devices WHERE id = ?1")
        .bind(pk)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let task = handlers::tasks::create_task_core(
        &state,
        TaskRequest {
            task_code: Some("TK-BUSY-NEW".to_string()),
            task_name: "建计划即下发".to_string(),
            task_type: Some("定时巡检".to_string()),
            execute_mode: Some("临时下发".to_string()),
            end_task: None,
            light_night_only: None,
            light_fill: None,
            light_led: None,
            light_night_start: None,
            light_night_end: None,
            locate_retries: None,
            locate_timeout_secs: None,
            level: Some("常规".to_string()),
            device_id: Some(pk),
            park_id: Some(park),
            zone_id: None,
            route_id: Some(None),
            plan_start: None,
            plan_end: None,
            schedule_days: None,
            publish_status: Some("已发布".to_string()),
            task_status: None,
            progress: None,
            dispatch_policy: None,
            description: None,
        },
        None,
    )
    .await
    .expect("建计划本身不能失败（现场常常先建计划、等上一轮结束再跑）");

    assert_eq!(
        task.task_status, "待执行",
        "设备被占用时保持待执行，不能记成执行中"
    );
    let title: Option<String> = sqlx::query_scalar(
        "SELECT title FROM task_events
          WHERE task_id = ?1 AND event_type = 'dispatch' ORDER BY id DESC LIMIT 1",
    )
    .bind(task.id)
    .fetch_optional(&state.db)
    .await
    .unwrap();
    let title = title.expect("要留一条「暂不下发」事件，否则任务像凭空躺着");
    assert!(title.contains("设备正在执行另一条任务"), "{title}");
}

/// 两个人同一瞬间点「开始执行」：只有一条能真的置成执行中，另一条按「设备被占用」拒。
///
/// 光靠下发前的 SELECT 门禁挡不住这个竞争（两边都读到空），所以 `push_task_dispatch`
/// 把「置执行态」和「设备上没有别的任务」写成**一条** `UPDATE ... WHERE NOT EXISTS`。
#[tokio::test]
async fn two_simultaneous_dispatches_only_one_wins() {
    let (state, _db) = test_state().await;
    let first = insert_task(&state, "TK-RACE-1", "并发巡检一", "待执行").await;
    let second = insert_task(&state, "TK-RACE-2", "并发巡检二", "待执行").await;

    let port = spawn_server(state.clone()).await;
    let _ws = register_device(port).await;
    let token = login(port).await;

    let (left, right) = tokio::join!(
        dispatch_task(port, &token, first),
        dispatch_task(port, &token, second),
    );
    let codes = [left.0, right.0];
    assert_eq!(
        codes.iter().filter(|code| **code == 200).count(),
        1,
        "只能有一条下发成功：{codes:?}"
    );
    assert_eq!(
        codes.iter().filter(|code| **code == 400).count(),
        1,
        "另一条必须被拒：{codes:?}"
    );
    let running: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM tasks t JOIN devices d ON d.id = t.device_id
          WHERE d.device_id = ?1 AND t.task_status = '执行中'",
    )
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(running, 1, "设备上只能有一条执行中的任务");
}

/// 取消要把**本体任务号**一起带给客户端。
///
/// 2026-12-08 `TK-1208-34` 现场：任务停在 `paused`，平台点「异常」推下去的 cancel 只有
/// `taskCode`（客户端 `handlers/control.rs` 的取消只经 `local_runner`）。而被下发门禁拒掉
/// 的那一轮**根本不会建 runner**，客户端手上一个本体任务号都没有 —— 那发取消只能落到
/// 空处：本体上的任务一直占着导航能力，之后每次下发都被拒成「本体正在执行上一轮任务」，
/// 狗一厘米都不动（时间线里那一串「已下发 → 本体正在执行上一轮任务」就是这个循环）。
///
/// 所以 `task_control` 必须带上平台台账里的 `tasks.robot_task_id`（客户端上报 5009 时写进去的
/// 那条），有了它客户端才能在没有执行上下文时直接 `5002` 把那條残留任务收掉。
#[tokio::test]
async fn cancel_carries_the_body_task_id_so_a_stale_task_can_be_cleared() {
    let (state, _db) = test_state().await;
    let id = insert_task(&state, "TK-BUSY-TID", "广场巡检", "已暂停").await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login(port).await;

    // 客户端跑过这条计划，上报了本体任务号（5009 `current.id`）
    report(
        &mut ws,
        json!({
            "taskCode": "TK-BUSY-TID", "status": "执行中", "progress": 40,
            "robotTaskId": "body-task-c0d62915",
        }),
    )
    .await;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT robot_task_id FROM tasks WHERE id = ?1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .expect("查任务失败");
    assert_eq!(
        stored.as_deref(),
        Some("body-task-c0d62915"),
        "平台台账要记住本体任务号，否则取消时没有任何东西可以发给客户端"
    );

    let response = reqwest::Client::new()
        .put(format!("http://127.0.0.1:{port}/api/tasks/{id}/status"))
        .bearer_auth(&token)
        .json(&json!({"taskStatus": "异常", "progress": 40}))
        .send()
        .await
        .expect("改状态请求失败");
    assert_eq!(response.status().as_u16(), 200);

    let cancel = next_msg(&mut ws, "task_control", Duration::from_secs(5))
        .await
        .expect("改异常没有推取消：本体上的暂停任务会一直挂着，后续下发全被拒");
    assert_eq!(cancel["payload"]["action"], "cancel");
    assert_eq!(cancel["payload"]["taskCode"], "TK-BUSY-TID");
    assert_eq!(
        cancel["payload"]["robotTaskId"], "body-task-c0d62915",
        "取消必须带本体任务号（客户端没有执行上下文时唯一的收尾手段）：{cancel}"
    );
}

/// `ctrl_source=3` 常常**就是我们自己那条任务造成的**（本体接手导航能力后必报 3，
/// 任务暂停 / 段与段之间也常停在这里）。设备上还有一条执行中的计划时，到点等待 /
/// 人工下发的文案必须说「设备被占用」，不能写成「控制权不在平台，去关遥控器」。
///
/// 现场（2026-12-10 09:30，`TK-1209-36`）：`TK-1208-34` 正在跑（`ctrl_source=3`），
/// 同一时刻到点的另一条计划被记成「控制权不在平台（1315 ctrl_source=3）…关闭遥控器
/// 电源 / 退出第三方 App」，现场按那条指引去查遥控器，真实原因只是这台设备上还有一条
/// 执行中的任务。占用门禁（`device_busy_block_reason`）本来就该说这件事。
#[tokio::test]
async fn our_own_running_task_is_not_reported_as_a_control_takeover() {
    let (state, _db) = test_state().await;
    let pk = device_pk(&state).await;
    // 真实（非 sim）设备才会走 ctrl_source 门禁；`3` 是本体在跑我们自己的导航任务
    sqlx::query(
        "UPDATE devices SET run_mode = 'real', ctrl_source = 3, body_online = 1,
            estop_software = 0, sdk_node_available = 1
         WHERE id = ?1",
    )
    .bind(pk)
    .execute(&state.db)
    .await
    .expect("设备置为真实模式失败");

    insert_task(&state, "TK-BUSY-OWN", "正在跑的巡检", "执行中").await;
    let due = insert_periodic_due(&state, "TK-BUSY-OWN-SCHED", "到点巡检").await;
    let queued = insert_task(&state, "TK-BUSY-OWN-Q", "排队巡检", "待执行").await;

    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;

    // ① 到点扫描：写「设备被占用」，不能写「控制权不在平台」
    let report = schedule::sweep(&state).await.expect("扫描失败");
    assert_eq!(report.dispatched, 0, "设备在跑任务时不能再推第二条");
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT description FROM task_events
          WHERE task_id = ?1 AND event_type = 'schedule_wait' ORDER BY id DESC LIMIT 1",
    )
    .bind(due)
    .fetch_optional(&state.db)
    .await
    .unwrap();
    let reason = reason.expect("到点发不出去要留一条等待事件");
    assert!(
        reason.contains("只允许执行一条任务"),
        "要写明设备被占用，实际：{reason}"
    );
    assert!(
        reason.contains("TK-BUSY-OWN"),
        "要点名占着的那条任务，实际：{reason}"
    );
    assert!(
        !reason.contains("控制权不在平台"),
        "ctrl_source=3 是我们自己那条任务造成的，不能写成抢权（会让人去关遥控器），\
         实际：{reason}"
    );

    // ② 人工「开始执行」另一条：同样按「设备被占用」拒，而不是「控制权不在平台」
    let token = login(port).await;
    let (status, body) = dispatch_task(port, &token, queued).await;
    assert_eq!(status, 400, "设备被占用时必须拒单：{body}");
    let message = body["msg"].as_str().unwrap_or_default().to_string();
    assert!(
        message.contains("只允许执行一条任务") && message.contains("TK-BUSY-OWN"),
        "拒单要点名占着的那条任务，实际：{message}"
    );
    assert!(
        !message.contains("控制权不在平台"),
        "不能把「我们自己那条任务在跑」报成控制权被抢，实际：{message}"
    );
    assert_eq!(task_status(&state, queued).await, "待执行");

    assert!(
        next_msg(&mut ws, "task_dispatch", Duration::from_millis(600))
            .await
            .is_none(),
        "被占用的设备一帧都不该收到"
    );
}

/// 真被别人抢了（设备上没有任何任务，ctrl_source 仍是 3）时照旧拦下来，
/// 文案保留「控制权不在平台」与处置办法——别把上面那条让位写成「永远不拦」。
#[tokio::test]
async fn an_idle_device_with_a_foreign_control_source_is_still_blocked() {
    let (state, _db) = test_state().await;
    let pk = device_pk(&state).await;
    sqlx::query(
        "UPDATE devices SET run_mode = 'real', ctrl_source = 3, body_online = 1,
            estop_software = 0, sdk_node_available = 1
         WHERE id = ?1",
    )
    .bind(pk)
    .execute(&state.db)
    .await
    .expect("设备置为真实模式失败");
    let queued = insert_task(&state, "TK-BUSY-FOREIGN", "排队巡检", "待执行").await;

    let port = spawn_server(state.clone()).await;
    let _ws = register_device(port).await;
    let token = login(port).await;

    let (status, body) = dispatch_task(port, &token, queued).await;
    assert_eq!(status, 400, "控制权被抢占时必须拒单：{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(message.contains("控制权不在平台"), "{message}");
    assert!(message.contains("ctrl_source=3"), "{message}");
    assert_eq!(task_status(&state, queued).await, "待执行");
}
