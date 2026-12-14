//! 起一个假板端 Agent（HTTP + SSE），把「客户端代调」整条链路跑一遍：
//! `ai_point` 上报 → `ai_start` → 启停 Agent → 收 SSE → 按阈值去重回传 → 收尾。

use super::*;
use axum::Router;
use axum::routing::{get, post};
use futures_util::StreamExt as _;
use tokio::net::TcpListener;

const TASKS: &str = r#"{"count":1,"ready":1,"tasks":[{"task":"firextinguisher","name":"灭火器检测",
    "labels":[{"id":0,"name":"extinguisher","zh":"灭火器"}],"conf":0.25,"ok":true}]}"#;

const STATUS: &str =
    r#"{"running":false,"state":"stopped","default_cam":"dogcam","cams":["dogcam"]}"#;

/// 新板端（能同时识别多个模型）的 status
const MULTI_STATUS: &str = r#"{"running":false,"state":"stopped","default_cam":"dogcam",
    "cams":["dogcam"],"multi_model":true,"multi_model_max":3}"#;

/// 两帧同一类别（窗口内只报一次）、一帧低于阈值、一帧遥测（忽略），
/// 最后一帧是板端「数量核对不一致」结论（应转成 ai_alert）
const EVENTS: &str = concat!(
    "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
    "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
    "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
    "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.95}]}\n\n",
    "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
    "\"boxes\":[{\"label\":\"smoke\",\"zh\":\"烟雾\",\"conf\":0.10}]}\n\n",
    "data: {\"type\":\"telemetry\",\"battery\":80}\n\n",
    "data: {\"type\":\"plan_hit\",\"plan_id\":\"TK-1\",\"point_index\":0,\"found\":true,",
    "\"found_count\":2,\"expect_count\":3,\"count_ok\":false,\"count_alert\":true,",
    "\"evidence\":\"/root/backpack_dashboard/backend/detect_jobs/TK-1/pt0/dogcam_1.jpg\"}\n\n",
);

/// 只有检出、没有 `plan_hit` 的事件流：模拟「命中帧还在采样、还没落盘」的那几秒
const DETECT_ONLY: &str = concat!(
    "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
    "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
);

/// 假 Agent 收到的调用：`(路径, body)`，body 用来验证计划参数确实透传了
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

async fn spawn_agent(calls: Calls) -> String {
    spawn_agent_with(calls, EVENTS.to_string(), None, None).await
}

/// 可定制的假 Agent：
///
/// - `events`：SSE 正文；
/// - `delayed`：（多久之后, 又一段 SSE 正文）——用来模拟板端「命中帧落盘后才发
///   `plan_hit`」：现场实测比第一帧检出晚 4~5s；
/// - `on_stop`：`/api/detect/stop` 时要写一个 JPEG 到哪里——模拟板端
///   `_plan_flush` 在停识别时把还在采样中的命中收尾存证。
async fn spawn_agent_with(
    calls: Calls,
    events: String,
    delayed: Option<(Duration, String)>,
    on_stop: Option<std::path::PathBuf>,
) -> String {
    spawn_agent_with_status(calls, events, delayed, on_stop, STATUS).await
}

/// 同 [`spawn_agent_with`]，但可以定制 `/api/detect/status`
/// （多模型自检要 `multi_model: true`；老板端没有这个字段）。
async fn spawn_agent_with_status(
    calls: Calls,
    events: String,
    delayed: Option<(Duration, String)>,
    on_stop: Option<std::path::PathBuf>,
    status: &'static str,
) -> String {
    let app = Router::new()
        .route("/api/detect/tasks", get(|| async { TASKS }))
        .route("/api/detect/status", get(move || async move { status }))
        .route(
            "/api/detect/start",
            post(
                |axum::extract::State(calls): axum::extract::State<Calls>,
                 axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("start".to_string(), body));
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/detect/config",
            post(
                |axum::extract::State(calls): axum::extract::State<Calls>,
                 axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("config".to_string(), body));
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/detect/plan/clear",
            post(
                |axum::extract::State(calls): axum::extract::State<Calls>,
                 axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("plan/clear".to_string(), body));
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/detect/stop",
            post(
                move |axum::extract::State(calls): axum::extract::State<Calls>,
                      axum::Json(body): axum::Json<Value>| {
                    let on_stop = on_stop.clone();
                    async move {
                        calls.lock().await.push(("stop".to_string(), body));
                        // 板端停识别时会 `_plan_flush`：命中帧在这一刻才落盘
                        if let Some(path) = on_stop {
                            if let Some(parent) = path.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let _ = std::fs::write(path, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
                        }
                        axum::Json(json!({"ok": true}))
                    }
                },
            ),
        )
        .route(
            "/api/events",
            get(move || {
                let events = events.clone();
                let delayed = delayed.clone();
                async move {
                    // 真机 SSE 是长连接：推完事件挂着不断开，收尾只能靠窗口到期/打断
                    let head = futures_util::stream::once(async move {
                        Ok::<_, std::io::Error>(events.into_bytes())
                    });
                    let tail = match delayed {
                        Some((after, body)) => futures_util::stream::once(async move {
                            tokio::time::sleep(after).await;
                            Ok::<_, std::io::Error>(body.into_bytes())
                        })
                        .boxed(),
                        None => futures_util::stream::empty().boxed(),
                    };
                    let stream = head.chain(tail).chain(futures_util::stream::pending());
                    (
                        [("content-type", "text/event-stream")],
                        axum::body::Body::from_stream(stream),
                    )
                }
            }),
        )
        .with_state(calls);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

/// 带启停状态机的假 Agent，复刻板端 `detect.py` 的两个**不同判据**：
/// `status.running` 要求 `state == "running"` **且推理进程活着**，而
/// `/api/detect/start` 只看 `state`。两边打架就是 2026-12-03 09:49 现场的死结
/// （status 说没在跑、`start` 却回「识别已在运行」）。
///
/// - `state`：`"running"` / `"stopped"`（`start` / `config` 的判据）；
/// - `alive`：推理进程活着吗（`status.running` 的额外条件）。
type BoardState = Arc<Mutex<(&'static str, bool)>>;

async fn spawn_stateful_agent(calls: Calls, state: &'static str, alive: bool) -> String {
    use axum::http::StatusCode;

    let board: BoardState = Arc::new(Mutex::new((state, alive)));
    let app = Router::new()
        .route("/api/detect/tasks", get(|| async { TASKS }))
        .route(
            "/api/detect/status",
            get({
                let board = board.clone();
                move || {
                    let board = board.clone();
                    async move {
                        let (state, alive) = *board.lock().await;
                        axum::Json(json!({
                            "running": state == "running" && alive,
                            "state": state,
                            "proc_alive": alive,
                            "cams": ["dogcam"],
                            "default_cam": "dogcam",
                        }))
                    }
                }
            }),
        )
        .route(
            "/api/detect/start",
            post(
                |axum::extract::State((calls, board)): axum::extract::State<(
                    Calls,
                    BoardState,
                )>,
                 axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("start".to_string(), body));
                    let mut board = board.lock().await;
                    if board.0 == "running" || board.0 == "starting" {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({"ok": false, "error": "识别已在运行，请先停止"})),
                        );
                    }
                    *board = ("running", true);
                    (StatusCode::OK, axum::Json(json!({"ok": true})))
                },
            ),
        )
        .route(
            "/api/detect/config",
            post(
                |axum::extract::State((calls, board)): axum::extract::State<(
                    Calls,
                    BoardState,
                )>,
                 axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("config".to_string(), body));
                    let (state, alive) = *board.lock().await;
                    if state != "running" || !alive {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(
                                json!({"ok": false, "error": "识别未运行，请先点「开始识别」"}),
                            ),
                        );
                    }
                    (StatusCode::OK, axum::Json(json!({"ok": true})))
                },
            ),
        )
        .route(
            "/api/detect/stop",
            post(
                |axum::extract::State((calls, board)): axum::extract::State<(
                    Calls,
                    BoardState,
                )>,
                 axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("stop".to_string(), body));
                    *board.lock().await = ("stopped", false);
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/detect/plan/clear",
            post(|axum::Json(body): axum::Json<Value>| async move {
                axum::Json(json!({"ok": true, "cleared": body}))
            }),
        )
        .route(
            "/api/events",
            get(|| async {
                let head = futures_util::stream::once(async move {
                    Ok::<_, std::io::Error>(EVENTS.to_string().into_bytes())
                });
                let stream = head.chain(futures_util::stream::pending());
                (
                    [("content-type", "text/event-stream")],
                    axum::body::Body::from_stream(stream),
                )
            }),
        )
        .with_state((calls, board));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

fn point() -> AiPoint {
    AiPoint {
        index: 0,
        ordinal: 0,
        scope: AiScope::Point,
        name: "新航点 1".to_string(),
        dwell: 100,
        hint: "灭火器 · 灭火器".to_string(),
        scene: Some("firextinguisher".to_string()),
        labels: vec!["extinguisher".to_string()],
        threshold: "置信度 ≥ 0.35".to_string(),
        expect_count: Some(3),
        check_type: "count".to_string(),
        alert_when_missing: false,
        notify_when_count_ok: false,
        cameras: Vec::new(),
    }
}

fn start_payload(secs: u64, was_running: bool) -> AiStart {
    AiStart::from_value(&json!({
        "windowId": "AIW-1-0-1",
        "action": if was_running { "config" } else { "start" },
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 3,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "cam": "dogcam",
        "fps": 3,
        "secs": secs,
        "wasRunning": was_running,
    }))
    .expect("构造开窗指令失败")
}

/// 存在性任务（`exist`，没有 `expectCount`）的开窗指令：
/// 「存在就告警」这类航点同样要带证据图，与数量任务走同一条 `ai_detect`。
fn exist_start_payload() -> AiStart {
    exist_start_payload_secs(1)
}

fn exist_start_payload_secs(secs: u64) -> AiStart {
    AiStart::from_value(&json!({
        "windowId": "AIW-1-0-2",
        "action": "start",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "checkType": "exist",
        "labels": ["extinguisher"],
        "conf": 0.35,
        "cam": "dogcam",
        "fps": 3,
        "secs": secs,
        "wasRunning": false,
    }))
    .expect("构造开窗指令失败")
}

/// 收消息直到收到 `ai_end`（或超时），返回期间收到的 (msgType, payload)
async fn drain_until_end(
    rx: &mut mpsc::Receiver<WsMessage>,
    timeout: Duration,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            panic!("等 ai_end 超时，已收到: {out:?}");
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(msg)) => {
                let end = msg.msg_type == "ai_end";
                out.push((msg.msg_type, msg.payload));
                if end {
                    return out;
                }
            }
            Ok(None) => return out,
            Err(_) => panic!("等 ai_end 超时，已收到: {out:?}"),
        }
    }
}

/// 到点不是马上开始计数：`patrol.point_arrived` 之后本体还要原地转身对准 heading
/// （现场实测 2~3s），那几秒画面在转。板端可以先预热（`/api/detect/start`），
/// 但**计划登记 + 读 SSE**要等 `patrol.waiting`（`mark_settled`）。
#[tokio::test]
async fn window_waits_for_the_body_to_settle_before_counting() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::from_millis(300));
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(3, false)).await;
    // 预热已经打下去（模型 / 抓帧 / 画框与转身重叠），但计划还没登记
    let kinds = || {
        let calls = calls.clone();
        async move {
            calls
                .lock()
                .await
                .iter()
                .map(|(kind, _)| kind.clone())
                .collect::<Vec<String>>()
        }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && kinds().await.is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(kinds().await, ["start"], "到点先预热，不带计划");

    // 转身还没结束：既不能登记计划，也不能把检出报出去
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(kinds().await, ["start"], "停稳前不该登记航点计划");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .is_err(),
        "停稳前不该上报检出 / 收尾"
    );

    // 停稳了（`patrol.waiting`）：注册计划 + 开始收事件
    ai.mark_settled("TK-1", 0).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    assert!(
        messages.iter().any(|(kind, _)| kind == "ai_detect"),
        "停稳后要正常上报检出: {messages:?}"
    );
    let registered = calls
        .lock()
        .await
        .iter()
        .find(|(kind, _)| kind == "config")
        .map(|(_, body)| body.clone())
        .expect("停稳后要用 /api/detect/config 登记计划");
    assert_eq!(registered["plan_id"], "TK-1");
    assert_eq!(registered["point_index"], 0);
}

/// 老本体 / `dwell=0` 的航点可能压根不报 `patrol.waiting`：兜底 grace 到期要按
/// **老行为**开始计数（先预热、再登记计划、再收事件），不能让识别整条消失。
#[tokio::test]
async fn settle_grace_falls_back_to_the_old_behaviour() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::from_millis(120));
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(3, false)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    assert!(messages.iter().any(|(kind, _)| kind == "ai_detect"));
    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["start", "config", "stop"],
        "预热 → 停稳（兜底）后登记计划 → 收尾停识别"
    );
}

#[tokio::test]
async fn point_arrived_reports_agent_catalog_to_platform() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(8);

    ai.point_arrived(&tx, "TK-1", &[point()]).await;
    let msg = rx.recv().await.expect("应上报 ai_point");
    assert_eq!(msg.msg_type, "ai_point");
    assert_eq!(msg.payload["taskCode"], "TK-1");
    assert_eq!(msg.payload["pointIndex"], 0);
    assert_eq!(msg.payload["scene"], "firextinguisher");
    assert_eq!(msg.payload["labels"], json!(["extinguisher"]));
    assert_eq!(msg.payload["threshold"], "置信度 ≥ 0.35");
    assert_eq!(msg.payload["expectCount"], 3, "检查目标数量要一起报给平台");
    assert_eq!(msg.payload["checkType"], "count", "任务类型要一起报给平台");
    assert_eq!(msg.payload["agentRunning"], false);
    assert_eq!(msg.payload["agentCam"], "dogcam");
    // 路线动作没配 `aiCamera`：不带字段（平台也就不下发 `cams`，板端用它自己那几路）
    assert_eq!(msg.payload["aiCamera"], Value::Null);
    assert_eq!(msg.payload["aiCameras"], json!([]));
    assert_eq!(
        msg.payload["tasks"]["tasks"][0]["task"], "firextinguisher",
        "必须把板端模型目录原样带上去，否则服务端算不出场景"
    );

    // 同一个点的后续帧（5009 每 500ms 一帧）不能反复上报
    ai.point_arrived(&tx, "TK-1", &[point()]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "同一个点只能请求一次"
    );
}

/// 路线动作配了 `aiCameras`（背包相机，多选）→ 随 `ai_point` 报给平台，
/// 平台再把它当成 `ai_start.cams` 下发回来（挡住机器狗前置的现场靠它换路）。
#[tokio::test]
async fn point_reports_the_configured_ai_camera() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(8);

    let mut configured = point();
    configured.cameras = vec!["cam1".to_string(), "cam3".to_string()];
    ai.point_arrived(&tx, "TK-1", &[configured]).await;
    let msg = rx.recv().await.expect("应上报 ai_point");
    assert_eq!(msg.payload["aiCameras"], json!(["cam1", "cam3"]));
    // 老平台只认单路：首位也要按老字段带一份
    assert_eq!(msg.payload["aiCamera"], "cam1");
}

/// 平台下发 `ai_start` 时**没带** `cam` → 包里不出现 `cams`：板端保持它当前那一路。
///
/// 以前客户端把缺省值补成 `dogcam`，每次开窗都会把操作员在「实时视频」里手动切到
/// 背包相机的选择改回机器狗前置（前置被挡住时 AI 只剩黑画面）；带了相机才覆盖。
#[tokio::test]
async fn ai_start_without_a_camera_leaves_the_board_on_its_own_stream() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    let mut unspecified = exist_start_payload_secs(1);
    unspecified.cams = Vec::new();
    ai.start(&tx, unspecified).await;
    let _ = drain_until_end(&mut rx, Duration::from_secs(5)).await;

    let bodies = calls.lock().await.clone();
    assert!(!bodies.is_empty(), "应至少调用一次 /api/detect/*");
    for (kind, body) in &bodies {
        assert!(
            body.get("cams").is_none(),
            "{kind} 没配相机就不该下发 cams（板端用它自己那一路）: {body}"
        );
    }

    // 配了相机：两段都原样带上，板端热切换 / 起流到那一路
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);
    let mut configured = exist_start_payload_secs(1);
    configured.cams = vec!["cam0".to_string(), "cam1".to_string()];
    ai.start(&tx, configured).await;
    let _ = drain_until_end(&mut rx, Duration::from_secs(5)).await;

    let bodies = calls.lock().await.clone();
    let started = bodies
        .iter()
        .find(|(kind, _)| kind == "start")
        .map(|(_, body)| body.clone())
        .expect("应调用 /api/detect/start");
    assert_eq!(started["cams"], json!(["cam0", "cam1"]), "{started}");
    if let Some((_, registered)) = bodies.iter().find(|(kind, _)| kind == "config") {
        assert_eq!(registered["cams"], json!(["cam0", "cam1"]), "{registered}");
    }
}

/// 一个航点多个「AI 识别」动作各配自己的相机（右前 / 右后）：板端载荷里
/// `models[*].cams` 各带各的，顶层 `cams` 仍是主动作（老板端 / 老板端照旧）。
#[tokio::test]
async fn ai_models_carry_their_own_cameras() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    let mut payload = exist_start_payload_secs(1);
    payload.cams = vec!["dogcam".to_string()];
    payload.models = vec![
        AiModel {
            action_index: 0,
            task: "model_a".to_string(),
            labels: vec!["extinguisher".to_string()],
            conf: 0.3,
            check_type: "exist".to_string(),
            expect_count: None,
            alert_when_missing: false,
            notify_when_count_ok: false,
            cams: vec!["cam1".to_string()],
        },
        AiModel {
            action_index: 1,
            task: "model_b".to_string(),
            labels: vec!["smoke".to_string()],
            conf: 0.3,
            check_type: "exist".to_string(),
            expect_count: None,
            alert_when_missing: false,
            notify_when_count_ok: false,
            cams: vec!["cam2".to_string()],
        },
    ];
    ai.start(&tx, payload).await;
    let _ = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    let bodies = calls.lock().await.clone();
    assert!(!bodies.is_empty(), "应至少调用一次 /api/detect/*");
    // 降级路径的预热只起第一个模型（`start.task`，不带队计划），不带 `models[*].cams`；
    // 真正分模型带相机的是登记计划 / 并行那几条 `config`。
    let mut saw_a = false;
    let mut saw_b = false;
    for (kind, body) in &bodies {
        // `/api/detect/stop` 只有空对象，不带 models
        let Some(models) = body.get("models").and_then(Value::as_array) else {
            continue;
        };
        for model in models {
            let task = model.get("task").and_then(Value::as_str).unwrap_or_default();
            match task {
                "model_a" => {
                    assert_eq!(model.get("cams"), Some(&json!(["cam1"])), "{kind}: {body}");
                    saw_a = true;
                }
                "model_b" => {
                    assert_eq!(model.get("cams"), Some(&json!(["cam2"])), "{kind}: {body}");
                    saw_b = true;
                }
                _ => {}
            }
        }
        // 顶层 `cams` 在并行 / 预热里是主动作那份；降级切片里是该片模型自己的
        // （一片只跑一个模型）。两种都不能丢 / 不能被别的模型改掉。
        assert!(
            matches!(body.get("cams"), Some(value) if value == &json!(["dogcam"])
                || value == &json!(["cam1"]) || value == &json!(["cam2"])),
            "{kind}: {body}"
        );
    }
    assert!(saw_a && saw_b, "两个模型都应带自己的 cams: {bodies:?}");
}

#[tokio::test]
async fn window_starts_agent_streams_hits_and_stops_it() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(1, false)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 1, "同一类别只回传一次: {messages:?}");
    assert_eq!(detects[0]["label"], "extinguisher");
    assert_eq!(detects[0]["windowId"], "AIW-1-0-1");
    assert_eq!(detects[0]["planId"], "TK-1", "检出也要带计划 id");
    assert!((detects[0]["conf"].as_f64().unwrap() - 0.92).abs() < 1e-6);

    // 数量核对不一致：板端 plan_hit → 客户端转发 ai_alert（含计划/数量/证据）
    let alerts: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_alert")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(alerts.len(), 1, "数量不一致必须上报一条告警: {messages:?}");
    assert_eq!(alerts[0]["windowId"], "AIW-1-0-1");
    assert_eq!(alerts[0]["planId"], "TK-1");
    assert_eq!(alerts[0]["expectCount"], 3);
    assert_eq!(alerts[0]["foundCount"], 2);
    assert!(
        alerts[0]["evidence"]
            .as_str()
            .unwrap_or_default()
            .ends_with(".jpg"),
        "{}:{}",
        alerts[0],
        "告警要带上板端证据图路径"
    );

    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload)
        .expect("窗口结束必须回报 ai_end");
    assert_eq!(end["hits"], 1);
    assert!(
        end["reason"].as_str().unwrap_or_default().contains("到期"),
        "{end}"
    );
    assert_eq!(end["expired"], true, "正常到期要标 expired=true: {end}");

    // 窗口结束后要把 Agent 停掉（否则 NPU 一直占着）。顺序：
    // `start`（到点预热，**不带计划**）→ `config`（停稳后登记计划）→ `stop`。
    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(kinds, ["start", "config", "stop"]);

    // 预热那一步不能带计划：转身期的命中不能进数量核对 / 不能写存证
    let started = calls
        .lock()
        .await
        .iter()
        .find(|(kind, _)| kind == "start")
        .map(|(_, body)| body.clone())
        .expect("应调用 /api/detect/start");
    assert!(
        started.get("plan_id").is_none(),
        "预热阶段不能带 plan_id: {started}"
    );

    // 计划参数（计划 id / 航点下标 / 检查目标数量）在停稳后那份 config 里透传给板端
    let registered = calls
        .lock()
        .await
        .iter()
        .find(|(kind, _)| kind == "config")
        .map(|(_, body)| body.clone())
        .expect("停稳后应调用 /api/detect/config");
    assert_eq!(registered["plan_id"], "TK-1");
    assert_eq!(registered["point_index"], 0);
    assert_eq!(registered["expect_count"], 3);
    assert!(!ai.status_active().await, "窗口结束后不该还挂着窗口");
}

/// 数量核对**一致** + 动作勾了「一致也通知」：板端 `plan_hit.count_ok=true` →
/// 客户端转一条 `ai_count`（平台只推企业微信群，不落告警/工单）。
#[tokio::test]
async fn matched_count_is_reported_as_a_notification_only() {
    const MATCHED: &str = concat!(
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
        "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
        "data: {\"type\":\"plan_hit\",\"plan_id\":\"TK-1\",\"point_index\":0,\"found\":true,",
        "\"found_count\":3,\"expect_count\":3,\"count_ok\":true,\"count_alert\":false,",
        "\"evidence\":\"/root/backpack_dashboard/backend/detect_jobs/TK-1/pt0/dogcam_1.jpg\"}\n\n",
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls.clone(), MATCHED.to_string(), None, None).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    let mut start = start_payload(1, false);
    start.notify_when_count_ok = true;
    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;

    let counted: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_count")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(counted.len(), 1, "数量一致要上报一条通知: {messages:?}");
    assert_eq!(counted[0]["windowId"], "AIW-1-0-1");
    assert_eq!(counted[0]["planId"], "TK-1");
    assert_eq!(counted[0]["expectCount"], 3);
    assert_eq!(counted[0]["foundCount"], 3);
    assert!(
        counted[0]["evidence"]
            .as_str()
            .unwrap_or_default()
            .ends_with(".jpg"),
        "通知也要带证据图路径: {}",
        counted[0]
    );
    assert!(
        messages.iter().all(|(kind, _)| kind != "ai_alert"),
        "一致不能走告警那条路（告警会建工单）: {messages:?}"
    );
}

/// 检出告警要证据图：板端命中帧落在 `detect_jobs/<计划>/pt<航点>/`，
/// 客户端自己扫目录取出最新一张，随 `ai_detect` 上报路径 + base64。
///
/// 用**存在性任务**（`checkType=exist`）跑：现场「灭火器在不在」这类航点就是它，
/// 与数量任务共用同一条 `ai_detect`，图不能只挂在数量告警上。
#[tokio::test]
async fn hit_alert_carries_the_board_evidence_frame() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-hit-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let frame = point_dir.join("dogcam_1.jpg");
    let bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    std::fs::write(&frame, bytes).expect("写命中帧失败");

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    // 存在性任务（checkType=exist）也要图：现场配的灭火器巡检就是这一类
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 1, "{messages:?}");
    let evidence = detects[0]["evidence"].as_str().unwrap_or_default();
    assert!(
        evidence.ends_with("TK-1/pt0/dogcam_1.jpg"),
        "检出要带命中帧路径: {}",
        detects[0]
    );
    let encoded = detects[0]["evidenceImage"]
        .as_str()
        .expect("检出要带证据图字节");
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("证据图应是合法 base64");
    assert_eq!(decoded, bytes, "发出去的必须是命中帧原图字节");
}

/// 一个航点同时检出两类目标：板端按类别各写一张（`plan_hit.evidence_by_label`），
/// 客户端让每条 `ai_detect` 带自己那一类的图，而不是两条告警共用整帧那张。
///
/// 2026-11-30 现场 AL-1673 / AL-1674：同一航点「检出 car」和「检出 trash_bin」
/// 两条企业微信消息内容不一样，图却是同一张（整帧图只有一类的框）。
#[tokio::test]
async fn each_detect_uses_its_own_label_evidence_frame() {
    let root = temp_jobs_dir("labels");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_20261130_093637.jpg");
    let car = labels_dir.join("car_20261130_093637.jpg");
    let trash = labels_dir.join("trash_bin_20261130_093637.jpg");
    let car_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x11];
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x12];

    // 板端的真实顺序：命中帧先落盘，`plan_hit` 随后才发。先写盘会让客户端在
    // 「检出那一刻扫盘」就拿到图，测不到「挂起 → 按类别补图」这条主路径。
    let writer = (overall.clone(), car.clone(), trash.clone());
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = std::fs::write(&writer.0, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
        let _ = std::fs::write(&writer.1, car_bytes);
        let _ = std::fs::write(&writer.2, trash_bytes);
    });

    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("car", 0.81),
        detect_event("trash_bin", 0.69),
    );
    let hit = format!(
        "data: {}\n\n",
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 2,
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
            "evidence_by_label": {
                "car": car.to_string_lossy().to_string(),
                "trash_bin": trash.to_string_lossy().to_string(),
            },
        })
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(400), hit)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个类别各报一条检出: {messages:?}");
    let find = |label: &str| {
        detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"))
    };
    let car_payload = find("car");
    let trash_payload = find("trash_bin");
    assert_eq!(
        car_payload["evidence"].as_str().unwrap_or_default(),
        car.to_string_lossy(),
        "car 要带自己那张图: {car_payload}"
    );
    assert_eq!(
        trash_payload["evidence"].as_str().unwrap_or_default(),
        trash.to_string_lossy(),
        "trash_bin 要带自己那张图: {trash_payload}"
    );
    use base64::Engine as _;
    let decode = |payload: &Value| {
        let encoded = payload["evidenceImage"]
            .as_str()
            .unwrap_or_else(|| panic!("检出要带证据图字节: {payload}"));
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("证据图应是合法 base64")
    };
    assert_eq!(decode(car_payload), car_bytes, "car 的图不能是别的类别那张");
    assert_eq!(decode(trash_payload), trash_bytes);
}

/// 航段窗口里第二类命中：板端 `_plan_write` **一个窗口只写一次**整帧图（`plan_hit`
/// 的 `counts` 只有第一类），航段窗口却能开几十分钟——后面那类（垃圾桶）是在窗口
/// 中间才落自己的 `labels/trash_bin_*.jpg`，随后每帧 `detect` 事件带着
/// `evidence_by_label` 下发（`detect.py` 的 `plan["evidence_paths"]`）。
///
/// 2026-12-03 现场 AL-1715 / AL-1716（导航模式 航段 1→2）：先检出
/// `fire_extinguisher`（0.81），3s 后检出 `trash_bin`（0.79），两条企业微信的图一样。
#[tokio::test]
async fn later_label_in_a_leg_window_uses_its_own_frame() {
    let root = temp_jobs_dir("labels-leg");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_20261203_110125.jpg");
    let trash = labels_dir.join("trash_bin_20261203_110131.jpg");
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x13];
    std::fs::write(&overall, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写整帧图失败");
    std::fs::write(&trash, trash_bytes).expect("写垃圾桶证据图失败");

    // 第一段：灭火器检出 + 板端结论（整帧图上只有灭火器的框，`counts` 也只记它）
    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("fire_extinguisher", 0.81),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 1,
            "counts": {"fire_extinguisher": 1},
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
        }),
    );
    // 第二段：几十秒后另一类命中，这一帧的 detect 事件带上按类别存的图
    let tail = format!(
        "data: {}\n\n",
        json!({
            "type": "detect",
            "cam": "cam3",
            "cam_title": "左后",
            "task": "firextinguisher",
            "boxes": [{"label": "trash_bin", "zh": "垃圾桶", "conf": 0.79}],
            "evidence_by_label": {"trash_bin": trash.to_string_lossy().to_string()},
        })
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(400), tail)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(2)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(6)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个类别各报一条检出: {messages:?}");
    let find = |label: &str| {
        detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"))
    };
    assert_eq!(
        find("fire_extinguisher")["evidence"]
            .as_str()
            .unwrap_or_default(),
        overall.to_string_lossy(),
        "灭火器带整帧图（那张图上就是它的框）: {messages:?}"
    );
    let trash_payload = find("trash_bin");
    assert_eq!(
        trash_payload["evidence"].as_str().unwrap_or_default(),
        trash.to_string_lossy(),
        "垃圾桶要带自己那张图，不能是灭火器那张: {trash_payload}"
    );
    // 告警里要能看出是哪一路相机识别的（现场按它去回看那一路画面）
    assert_eq!(trash_payload["cam"], "cam3", "{trash_payload}");
    assert_eq!(trash_payload["camTitle"], "左后", "{trash_payload}");
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trash_payload["evidenceImage"].as_str().expect("要带图字节"))
        .expect("证据图应是合法 base64");
    assert_eq!(decoded, trash_bytes, "发出去的必须是垃圾桶那张原图");
}

/// 老板端（没有按类别存证）：航段窗口里第二类命中**不能**拿第一类的整帧图顶替。
///
/// 那张图上画的是另一个类别、甚至可能是几十秒前另一个地方的画面——比「没图」更
/// 误导人（看告警的人会以为垃圾桶就在那儿）。宁可只发卡片，等升级板端。
#[tokio::test]
async fn later_label_without_its_own_frame_is_not_given_the_first_one() {
    let root = temp_jobs_dir("labels-leg-old-board");
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_20261203_110125.jpg");
    std::fs::write(&overall, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写整帧图失败");

    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("fire_extinguisher", 0.81),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 1,
            "counts": {"fire_extinguisher": 1},
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
        }),
    );
    let tail = format!("data: {}\n\n", detect_event("trash_bin", 0.79));
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(400), tail)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(2)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(6)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个类别各报一条检出: {messages:?}");
    let fire = detects
        .iter()
        .find(|payload| payload["label"] == "fire_extinguisher")
        .expect("缺灭火器检出");
    assert!(
        fire["evidenceImage"].as_str().is_some(),
        "灭火器该带整帧图: {fire}"
    );
    let trash = detects
        .iter()
        .find(|payload| payload["label"] == "trash_bin")
        .unwrap_or_else(|| panic!("缺垃圾桶检出: {messages:?}"));
    assert!(
        trash["evidenceImage"].as_str().is_none(),
        "垃圾桶没有自己的图就只发卡片，不能拿灭火器那张: {trash}"
    );
}

/// 卡片已经发出去（当时没有图），后来才拿到这一类自己的图：**当场**补一条 `ai_evidence`，
/// 不等窗口收尾。
///
/// 为什么：航段窗口能开几十分钟，等到收尾才补图，群里就是「信息 …（几十秒）… 图片」；
/// 连发两条检出时还会变成「信息、信息、图片、图片」（2026-12-03 现场 AL-1717 / AL-1718，
/// 航段 2→3：卡片 11:03:25、图 11:03:43）。
#[tokio::test]
async fn late_label_frame_is_pushed_as_soon_as_it_lands() {
    let root = temp_jobs_dir("labels-late-push");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let own = labels_dir.join("extinguisher_20261203_110325.jpg");
    let bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x21];
    std::fs::write(&own, bytes).expect("写按类别证据图失败");

    // 第一段：检出 + `plan_hit`，但整帧图读不到 → 卡片先发（没图），记事为「缺图」
    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("extinguisher", 0.92),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 1,
            "counts": {"extinguisher": 1},
            "count_alert": false,
            "evidence": "/nonexistent/board/detect_jobs/TK-1/pt0/dogcam_1.jpg",
        }),
    );
    // 第二段：窗口中间板端才把这一类自己的图写下来（挂在 detect 事件上）
    let tail = format!(
        "data: {}\n\n",
        json!({
            "type": "detect",
            "cam": "dogcam",
            "task": "firextinguisher",
            "boxes": [{"label": "extinguisher", "zh": "灭火器", "conf": 0.92}],
            "evidence_by_label": {"extinguisher": own.to_string_lossy().to_string()},
        })
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(300), tail)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(5)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(15)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 1, "只报一条检出: {messages:?}");
    assert!(
        detects[0]["evidenceImage"].as_str().is_none(),
        "这张卡片发的时候确实没有图: {}",
        detects[0]
    );
    let evidence: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_evidence")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(evidence.len(), 1, "图到了要单独补一条: {messages:?}");
    assert_eq!(
        evidence[0]["label"], "extinguisher",
        "补图要带类别（平台据此挂到对应那条告警）: {}",
        evidence[0]
    );
    let end = messages
        .iter()
        .position(|(kind, _)| kind == "ai_end")
        .expect("缺 ai_end");
    let pushed = messages
        .iter()
        .position(|(kind, _)| kind == "ai_evidence")
        .expect("缺 ai_evidence");
    assert!(
        pushed < end,
        "补图要在窗口内发出去（不能等收尾）: {messages:?}"
    );
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(evidence[0]["evidenceImage"].as_str().expect("要带图字节"))
        .expect("证据图应是合法 base64");
    assert_eq!(decoded, bytes, "补出去的必须是这一类自己的图");
}

/// 老板端（没有 `plan_hit.evidence_by_label`）：退回整帧图，不能因为升级客户端就丢图。
#[tokio::test]
async fn old_board_without_label_evidence_falls_back_to_the_frame() {
    let root = temp_jobs_dir("labels-old");
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_1.jpg");
    let bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    std::fs::write(&overall, bytes).expect("写整帧图失败");

    let events = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\n",
        detect_event("car", 0.81),
        detect_event("trash_bin", 0.69),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 2,
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
        }),
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, events, None, None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "{messages:?}");
    for payload in &detects {
        assert!(
            payload["evidence"]
                .as_str()
                .unwrap_or_default()
                .ends_with("TK-1/pt0/dogcam_1.jpg"),
            "老板端也要带整帧图: {payload}"
        );
    }
}

/// 板端到窗口收尾才落盘（`plan_hit` 赶不上读事件流）：`finish` 按类别扫
/// `pt<n>/labels/` 补图，两条告警各带各的，而不是共用整帧那张。
#[tokio::test]
async fn late_evidence_is_filled_per_label_when_the_window_closes() {
    let root = temp_jobs_dir("labels-late");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let car_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x11];
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x12];
    // 板端到窗口收尾才 `_plan_flush` 落盘：窗口开起来时一张图都还没有，
    // 等一下再写（写早了会在「检出那一刻扫盘」就被拿到，测不到收尾补图那条路）。
    let writer = (
        point_dir.join("dogcam_1.jpg"),
        labels_dir.join("car_20261130_093637.jpg"),
        labels_dir.join("trash_bin_20261130_093637.jpg"),
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = std::fs::write(&writer.0, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
        let _ = std::fs::write(&writer.1, car_bytes);
        let _ = std::fs::write(&writer.2, trash_bytes);
    });

    // 只有检出、没有 plan_hit：挂起的命中只能等窗口收尾时扫盘补图
    let events = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("car", 0.81),
        detect_event("trash_bin", 0.69),
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, events, None, None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(15)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "{messages:?}");
    use base64::Engine as _;
    let decode = |label: &str| {
        let payload = detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"));
        let encoded = payload["evidenceImage"]
            .as_str()
            .unwrap_or_else(|| panic!("收尾补图要带字节: {payload}"));
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("证据图应是合法 base64")
    };
    assert_eq!(decode("car"), car_bytes, "car 要用自己那张图: {messages:?}");
    assert_eq!(decode("trash_bin"), trash_bytes);
}

/// 一帧检出的 SSE 事件（假 Agent 的事件流片段）
fn detect_event(label: &str, conf: f64) -> Value {
    json!({
        "type": "detect",
        "cam": "cam3",
        "cam_title": "左后",
        "task": "firextinguisher",
        "boxes": [{"label": label, "zh": label, "conf": conf}],
    })
}

/// 板端命中帧比 SSE `detect` 晚落盘（现场实测作业收尾时才写）：客户端要等它一会儿，
/// 而不是「那一刻没文件就不带图」。
#[tokio::test]
async fn evidence_frame_that_lands_late_is_still_picked_up() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-late-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    // 后台 600ms 后才写命中帧：早于/晚于第一个重试都要能等到
    let late = point_dir.join("dogcam_20261118_174010.jpg");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        std::fs::write(&late, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写命中帧失败");
    });

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detect = messages
        .iter()
        .find(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .expect("应上报检出");
    assert!(
        detect["evidenceImage"].as_str().is_some(),
        "晚落盘的命中帧也要带上: {detect}"
    );
}

/// 现场事故回归（2026-11-18 18:54，任务 TK-1112-11 航点 1「新航点 2」）：
/// 板端 `_plan_frame` 要连采 3 帧命中才 `_plan_write` 落盘，现场那次命中帧比第一帧
/// 检出晚 **4.6s**；客户端以前命中后只等 2.4s 就上报，群里那条「检出 Broken trash can」
/// 只有卡片、没有图。现在命中先挂起、等 `plan_hit` 带 `evidence` 来（图在它之前已写好）
/// 再上报，晚几秒也能带上图。
#[tokio::test]
async fn evidence_landing_seconds_late_still_rides_with_the_alert() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-plan-hit-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let frame = point_dir.join("dogcam_20261118_185453.jpg");
    // 板端先写图（18:54:53.7）再发 `plan_hit`（带 evidence）；这里 4s 落盘、4.2s 才来事件
    let writer = frame.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        std::fs::write(&writer, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写命中帧失败");
    });
    let delayed = format!(
        concat!(
            "data: {{\"type\":\"plan_hit\",\"plan_id\":\"TK-1\",\"point_index\":0,",
            "\"found\":true,\"found_count\":1,\"count_alert\":false,",
            "\"evidence\":\"{}\"}}\n\n"
        ),
        frame.display()
    );

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(
        calls,
        DETECT_ONLY.to_string(),
        Some((Duration::from_secs(4), delayed)),
        None,
    )
    .await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    let started = tokio::time::Instant::now();
    ai.start(&tx, exist_start_payload_secs(30)).await;

    let mut detects = Vec::new();
    while detects.is_empty() {
        let msg = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("等检出超时")
            .expect("通道关闭");
        if msg.msg_type == "ai_detect" {
            detects.push(msg.payload);
        }
    }
    let waited = started.elapsed();
    ai.stop("测试结束").await;
    let _ = std::fs::remove_dir_all(&root);

    assert!(
        waited >= Duration::from_secs(3),
        "要等到板端落盘才上报（旧实现 2.4s 就放弃带图了）: {waited:?}"
    );
    assert!(
        detects[0]["evidenceImage"].as_str().is_some(),
        "晚几秒落盘的命中帧也要跟着告警发出去: {}",
        detects[0]
    );
    assert!(
        detects[0]["evidence"]
            .as_str()
            .unwrap_or_default()
            .ends_with("pt0/dogcam_20261118_185453.jpg"),
        "证据路径要用板端 `plan_hit.evidence`: {}",
        detects[0]
    );
}

/// 窗口结束前板端还在采样（没等到 `plan_hit`）：停识别会让板端 `_plan_flush`
/// 把采样中的命中画框存证，客户端要**先停再扫**，把图带上再发告警。
#[tokio::test]
async fn evidence_written_on_plan_flush_is_picked_up_at_window_end() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-flush-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let frame = root
        .join("TK-1")
        .join("pt0")
        .join("dogcam_20261118_185500.jpg");

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    // 停识别时才写图（=板端 `_plan_flush`），此前目录里什么都没有
    let agent = spawn_agent_with(calls, DETECT_ONLY.to_string(), None, Some(frame.clone())).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(
        detects.len(),
        1,
        "挂起的检出不能丢（也不能重复发）: {messages:?}"
    );
    assert!(
        detects[0]["evidenceImage"].as_str().is_some(),
        "停识别后补扫到的命中帧要跟着告警发: {}",
        detects[0]
    );
    // 顺序：先停 Agent（板端才会 flush），再发检出，最后 ai_end
    let kinds: Vec<&str> = messages.iter().map(|(kind, _)| kind.as_str()).collect();
    let detect_at = kinds.iter().position(|kind| *kind == "ai_detect").unwrap();
    let end_at = kinds.iter().position(|kind| *kind == "ai_end").unwrap();
    assert!(detect_at < end_at, "检出要赶在 ai_end 之前上报: {kinds:?}");
}

/// 现场事故回归（2026-11-18 19:35，任务 TK-1112-11 航点 1「新航点 2」检出
/// `Trash over flow` 0.29）：板端整个窗口只命中 **1 帧**，采样（连采 3 帧命中）
/// 一直没跑完，`plan_hit` 要到窗口收尾 `_plan_flush` 才发。客户端 8s 兜底先把
/// 卡片发了（没图），停识别扫到图后**单独补一条 `ai_evidence`**——平台只补一张
/// 图，不重发卡片（群里不会出现两条告警）。
#[tokio::test]
async fn card_sent_without_image_is_followed_by_ai_evidence() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-follow-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    // 目录先建好，图要等停识别（板端 `_plan_flush`）时才写
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let frame = point_dir.join("dogcam_20261118_193557.jpg");

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, DETECT_ONLY.to_string(), None, Some(frame.clone())).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(60)).await;

    // ① 等 8s 兜底：卡片先发出去，这时还没有图
    let detect = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match rx.recv().await {
                Some(msg) if msg.msg_type == "ai_detect" => return msg.payload,
                Some(_) => continue,
                None => panic!("通道关闭"),
            }
        }
    })
    .await
    .expect("等兜底上报告警超时");
    assert!(
        detect["evidenceImage"].as_str().is_none(),
        "兜底那条本来就没有图: {detect}"
    );

    // ② 窗口收尾：停识别 → 板端 flush 写出图 → 补 ai_evidence
    ai.stop("测试结束").await;
    let rest = drain_until_end(&mut rx, Duration::from_secs(8)).await;
    let _ = std::fs::remove_dir_all(&root);

    let evidence: Vec<&Value> = rest
        .iter()
        .filter(|(kind, _)| kind == "ai_evidence")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(evidence.len(), 1, "补发一条图就够: {rest:?}");
    assert!(
        evidence[0]["evidenceImage"].as_str().is_some(),
        "补发必须带图字节: {}",
        evidence[0]
    );
    assert_eq!(evidence[0]["windowId"], "AIW-1-0-2");
    assert_eq!(evidence[0]["planId"], "TK-1");
    // 带上是哪一类的：一个窗口里两类告警都先发卡片时，平台靠它把图挂到对应那条
    assert_eq!(
        evidence[0]["label"], "extinguisher",
        "补图要带类别: {}",
        evidence[0]
    );
    assert!(
        !rest.iter().any(|(kind, _)| kind == "ai_detect"),
        "补图不能重复发卡片: {rest:?}"
    );
}

#[tokio::test]
async fn running_agent_is_hot_updated_and_left_alone() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(1, true)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    assert!(messages.iter().any(|(kind, _)| kind == "ai_detect"));

    // 操作员手动开着识别：只热更新（预热改写参数 → 停稳后带上计划），窗口结束不停人家的会话
    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["config", "config", "plan/clear"],
        "识别留着时必须把计划摘掉，否则后续命中会继续写这个航点的存证"
    );
    let registered = calls
        .lock()
        .await
        .iter()
        .filter(|(kind, _)| kind == "config")
        .map(|(_, body)| body.clone())
        .find(|body| body.get("plan_id").is_some())
        .expect("停稳后应带计划热更新一次");
    assert_eq!(registered["plan_id"], "TK-1");
    assert_eq!(registered["expect_count"], 3);
}

#[tokio::test]
async fn unreachable_agent_is_skipped_without_noise() {
    let ai = Arc::new(AiPatrol::new("http://127.0.0.1:9", true));
    let (tx, mut rx) = mpsc::channel(4);
    ai.point_arrived(&tx, "TK-1", &[point()]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "连不上 Agent 时不该往平台发消息（只在本地打 WARN）"
    );
}

/// 平台把证据图推进企业微信群 → 删掉板端这一轮的存证（画框 JPG + `result.json`）。
///
/// 只删「这个计划的这个航点」：同一计划别的航点还在跑；整个计划目录空了才顺手删掉。
#[tokio::test]
async fn ai_cleanup_removes_the_point_dir_after_the_image_is_pushed() {
    let root = temp_jobs_dir("cleanup");
    let pt0 = root.join("TK-1").join("pt0");
    let pt1 = root.join("TK-1").join("pt1");
    for dir in [&pt0, &pt1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    let ai = AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    );

    ai.cleanup_evidence("TK-1", 0, "单测").await;
    assert!(!pt0.exists(), "命中的那个航点存证要删干净");
    assert!(pt1.exists(), "同一计划的其它航点不能动");
    assert!(root.join("TK-1").exists(), "计划目录还有 pt1，不能删");

    ai.cleanup_evidence("TK-1", 1, "单测").await;
    assert!(!pt1.exists());
    assert!(
        !root.join("TK-1").exists(),
        "计划目录空了就一起删，别在 detect_jobs 下留空壳"
    );
    assert!(root.exists(), "存证根本身不能动");

    let _ = std::fs::remove_dir_all(&root);
}

/// 窗口还开着时不能当场删：板端可能还在写图，客户端收尾还要扫目录补图（`ai_evidence`）。
/// 先记账，收尾（[`AiPatrol::finish`]）后再删。
#[tokio::test]
async fn ai_cleanup_while_the_window_is_open_is_deferred() {
    let root = temp_jobs_dir("cleanup-defer");
    let pt0 = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&pt0).unwrap();
    std::fs::write(pt0.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
    let ai = AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    );
    *ai.window.lock().await = Some(Window {
        id: "AIW-1".to_string(),
        task_code: "TK-1".to_string(),
        plan_id: "TK-1".to_string(),
        point_index: 0,
        scope: AiScope::Point,
        cancel: Arc::new(Notify::new()),
        cancelled: Arc::new(AtomicBool::new(false)),
    });

    ai.cleanup_evidence("TK-1", 0, "单测").await;
    assert!(pt0.exists(), "窗口还开着就不能删（板端可能还在写图）");
    assert_eq!(
        ai.pending_cleanup.lock().await.clone(),
        vec![("TK-1".to_string(), 0)],
        "要记账，等收尾再删"
    );

    // 不是当前窗口的航点就可以当场删
    let pt2 = root.join("TK-1").join("pt2");
    std::fs::create_dir_all(&pt2).unwrap();
    ai.cleanup_evidence("TK-1", 2, "单测").await;
    assert!(!pt2.exists());

    let _ = std::fs::remove_dir_all(&root);
}

/// 删目录不可逆：平台下发的 `planId` 只认安全字符，路径穿越一律拒绝
#[test]
fn evidence_paths_refuse_unsafe_plan_ids() {
    let root = "/root/detect_jobs";
    assert_eq!(
        point_dir(root, "TK-1112-11", 3),
        Some(std::path::PathBuf::from("/root/detect_jobs/TK-1112-11/pt3"))
    );
    assert!(
        point_dir(root, "巡检计划-1", 0).is_some(),
        "汉字任务号要能用"
    );
    for bad in ["", "  ", "../etc", "a/b", "a\\b", "TK-1/../..", "TK:1"] {
        assert!(point_dir(root, bad, 0).is_none(), "{bad:?} 不能被拼进路径");
    }
    assert!(point_dir(root, "TK-1", -1).is_none(), "航点下标不能是负数");
}

/// 任务跑完：整个计划目录都删，包括**从没推过图**的航点（数量任务的检出不建单、
/// 一个都没命中的航点只留 `result.json`）—— 它们永远等不到 `ai_cleanup`。
#[tokio::test]
async fn finish_plan_removes_the_whole_plan_dir() {
    let root = temp_jobs_dir("plan-end");
    let pt0 = root.join("TK-1").join("pt0");
    let pt1 = root.join("TK-1").join("pt1");
    let other = root.join("TK-2").join("pt0");
    for dir in [&pt0, &pt1, &other] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    std::fs::write(pt0.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    ));

    ai.finish_plan("TK-1", "单测").await;
    assert!(!root.join("TK-1").exists(), "整个计划目录要删干净");
    assert!(other.exists(), "别的计划不能动");
    assert!(root.exists(), "存证根本身不能动");
    assert!(
        ai.ending_plans.lock().await.is_empty(),
        "删完要把待清理标记摘掉"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 窗口还在收尾（停识别 → 板端 flush 落盘 → 扫盘补图）时不能当场删：
/// 那几张图还要读出来推群。先记账，等窗口跑完再删。
#[tokio::test]
async fn finish_plan_while_the_window_is_open_defers_to_the_reaper() {
    let root = temp_jobs_dir("plan-defer");
    let pt0 = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&pt0).unwrap();
    std::fs::write(pt0.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    *ai.window.lock().await = Some(Window {
        id: "AIW-1".to_string(),
        task_code: "TK-1".to_string(),
        plan_id: "TK-1".to_string(),
        point_index: 0,
        scope: AiScope::Point,
        cancel: Arc::new(Notify::new()),
        cancelled: Arc::new(AtomicBool::new(false)),
    });

    ai.finish_plan("TK-1", "单测").await;
    assert!(pt0.exists(), "窗口还开着就不能删（图还没推出去）");
    assert_eq!(
        ai.ending_plans.lock().await.clone(),
        vec!["TK-1".to_string()],
        "要记账，等收尾再删"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 启动兜底：只清「早就该删」的残留，正在跑的 / 刚建的不能动
#[tokio::test]
async fn sweep_removes_only_stale_plan_dirs() {
    let root = temp_jobs_dir("sweep");
    let stale = root.join("TK-OLD").join("pt0");
    let fresh = root.join("TK-NEW").join("pt0");
    for dir in [&stale, &fresh] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    let ai = AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    );

    assert_eq!(
        ai.sweep_plans_older_than(Duration::from_secs(3600)).await,
        0
    );
    assert!(stale.exists() && fresh.exists(), "刚写下的存证不能被当残留");

    assert_eq!(ai.sweep_plans_older_than(Duration::ZERO).await, 2);
    assert!(!stale.exists() && !fresh.exists());
    assert!(root.exists(), "存证根本身不能动");

    let _ = std::fs::remove_dir_all(&root);
}

/// 排查用开关：`[ai] keep_evidence` 打开后，三条清理路径（推完图 `ai_cleanup`、
/// 任务终态删计划、启动兜底）**一条都不许**动板端存证——现场就是靠这些图判断
/// 「AI 当时到底拍到了什么 / 判断错在哪」。
#[tokio::test]
async fn keep_evidence_skips_every_cleanup_path() {
    let root = temp_jobs_dir("keep-evidence");
    let pt0 = root.join("TK-1").join("pt0");
    let pt1 = root.join("TK-1").join("pt1");
    for dir in [&pt0, &pt1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    let ai = Arc::new(
        AiPatrol::with_jobs_dir(
            "http://127.0.0.1:9",
            true,
            Some(root.to_string_lossy().to_string()),
        )
        .with_keep_evidence(true),
    );

    // ① 平台推完证据图（`ai_cleanup`）
    ai.cleanup_evidence("TK-1", 0, "单测").await;
    assert!(pt0.exists(), "开了保留，推完图也不能删");

    // ② 任务终态 / 取消
    ai.finish_plan("TK-1", "单测").await;
    assert!(pt1.exists(), "开了保留，任务结束也不能删整个计划目录");

    // ③ 启动兜底（`age` 给 0 平时会把 detect_jobs 清空）
    assert_eq!(ai.sweep_plans_older_than(Duration::ZERO).await, 0);
    assert!(pt0.exists() && pt1.exists(), "开了保留，启动兜底也不能删");

    let _ = std::fs::remove_dir_all(&root);
}

fn temp_jobs_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "robodog-jobs-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn leg() -> AiPoint {
    AiPoint {
        index: 1,
        ordinal: 0,
        scope: AiScope::Leg,
        name: "航段 2→3".to_string(),
        dwell: 0,
        hint: "通道占用".to_string(),
        scene: Some("firextinguisher".to_string()),
        labels: vec!["extinguisher".to_string()],
        threshold: "置信度 ≥ 0.35".to_string(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_when_missing: false,
        notify_when_count_ok: false,
        cameras: Vec::new(),
    }
}

/// 起步上报 `ai_point`：`scope=leg` + **起点航点下标**（平台靠它查 `legs[]`），
/// 且同一个航段的后续帧（5009 每 500ms 一帧）只报一次。
#[tokio::test]
async fn leg_started_reports_the_leg_scope_once() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(8);

    ai.leg_started(&tx, "TK-1", &[leg()]).await;
    let msg = rx.recv().await.expect("应上报 ai_point");
    assert_eq!(msg.msg_type, "ai_point");
    assert_eq!(msg.payload["scope"], "leg");
    assert_eq!(msg.payload["pointIndex"], 1, "航段用起点航点下标");
    assert_eq!(msg.payload["pointName"], "航段 2→3");
    assert_eq!(msg.payload["dwell"], 0, "航段没有停留时长");

    ai.leg_started(&tx, "TK-1", &[leg()]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "同一段只能请求一次"
    );
}

/// 航段窗口：**直接带计划开识别**（不预热、不等本体停稳），收尾照旧停识别。
///
/// 航点那套两段式（`start` 预热 → `config` 登记计划）在航段上是有害的：
/// 起步时狗已经在走，再等一次「停稳」只会把整段前半截的帧全丢掉。
#[tokio::test]
async fn leg_window_starts_with_the_plan_without_the_settle_round_trip() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    let mut start = start_payload(1, false);
    start.scope = AiScope::Leg;
    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    assert!(messages.iter().any(|(kind, _)| kind == "ai_end"));

    let recorded = calls.lock().await.clone();
    let kinds: Vec<&str> = recorded.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        ["start", "stop"],
        "航段：一次 start（带计划）→ 收尾 stop，不预热 / 不二次 config"
    );
    let body = &recorded[0].1;
    assert_eq!(body["plan_id"], "TK-1", "计划必须随第一次调用就下发");
    assert_eq!(body["point_index"], 0);
    assert_eq!(body["check_type"], "count");
}

/// 现场事故回归（2026-12-03 09:49，`TK-1202-28` 航点「新航点 2」）：
///
///     AI 识别窗口结束：启动失败: 识别已在运行，请先停止（上报 0 类目标，客户端回报 0）
///
/// 板端的上一次 `stop` 还没收完尾（或推理进程自己崩了），状态停在
/// `state == "running"` 而进程已经没了：`/api/detect/status` 报 `running=false`
/// （平台据此算出 `action = start`），`/api/detect/start` 却回「识别已在运行」。
/// 客户端必须自己把板端那半个会话停掉重开，而不是把这个航点的 AI 整个丢掉。
#[tokio::test]
async fn board_state_says_running_while_the_process_is_gone_is_recovered() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    // 现场现场：state=running（start 会拒绝），但推理进程已经没了（status.running=false）
    let agent = spawn_stateful_agent(calls.clone(), "running", false).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(1, false)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["start", "stop", "start", "config", "stop"],
        "start 被拒 → 停掉残留 → 重开 → 停稳后登记计划 → 收尾停识别"
    );
    assert!(
        messages
            .iter()
            .any(|(kind, payload)| kind == "ai_detect" && payload["label"] == "extinguisher"),
        "补救回来的窗口要能正常上报检出: {messages:?}"
    );
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload.clone())
        .expect("要收尾");
    assert!(
        !end["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("启动失败"),
        "窗口不能因为板端状态不一致就判启动失败: {end}"
    );
}

/// 反向：平台按 `ai_point.agentRunning=true` 下发了 `config`（复用已开的识别），
/// 但那一眼之后操作员把识别停了 —— 热更新回「识别未运行」，要改走 `start` 重开，
/// 而不是让这个航点的识别窗口空着。
#[tokio::test]
async fn config_on_a_stopped_board_falls_back_to_start() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_stateful_agent(calls.clone(), "stopped", false).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(1, true)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["config", "start", "config"],
        "热更新被拒 → 改走 start → 停稳后登记计划；`wasRunning=true` 时收尾不停识别"
    );
    assert!(
        messages.iter().any(|(kind, _)| kind == "ai_detect"),
        "补救回来的窗口要能正常上报检出: {messages:?}"
    );
}

/// 一个航点配两个「AI 识别」：板端单模型，所以**一窗跑完再开下一窗**。
///
/// `ai_point` 带 `actionIndex` / `aiActions`（平台据此挑路线里的第几个动作、
/// 并把这一个点的停留时长平分给各动作）；第一窗正常到期后客户端自动请求第二个，
/// 两个都跑完就不再有请求。
#[tokio::test]
async fn point_with_several_ai_actions_runs_them_one_after_another() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    let mut trash_bin = point();
    trash_bin.scene = Some("model_1204_trash_bin".to_string());
    let mut overflow = point();
    overflow.ordinal = 1;
    overflow.scene = Some("model_1209_trash_overflow".to_string());
    overflow.labels = vec!["overflow".to_string()];
    overflow.check_type = "exist".to_string();
    let actions = vec![trash_bin, overflow];

    ai.point_arrived(&tx, "TK-1", &actions).await;
    let first = rx.recv().await.expect("应上报第一个 AI 动作");
    assert_eq!(first.msg_type, "ai_point");
    assert_eq!(first.payload["actionIndex"], 0);
    assert_eq!(first.payload["aiActions"], 2);
    assert_eq!(first.payload["scene"], "model_1204_trash_bin");

    // 到点后的后续帧（`patrol.waiting` 每秒好几帧）不能把第一个动作重报一遍
    ai.point_arrived(&tx, "TK-1", &actions).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "同一个点的同一动作只请求一次"
    );

    // 第一个窗口跑完（1s）→ 客户端紧接着请求第二个动作
    ai.start(&tx, start_payload(1, false)).await;
    let _ = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let second = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("第一窗收尾后要接着请求第二个 AI 动作")
        .expect("通道不该关闭");
    assert_eq!(second.msg_type, "ai_point");
    assert_eq!(second.payload["actionIndex"], 1);
    assert_eq!(second.payload["aiActions"], 2);
    assert_eq!(second.payload["pointIndex"], 0);
    assert_eq!(second.payload["scene"], "model_1209_trash_overflow");
    assert_eq!(second.payload["checkType"], "exist");

    // 第二个窗口跑完：这个点已经没有动作了，不许再请求
    ai.start(&tx, start_payload(1, false)).await;
    let _ = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "两个动作都跑完，不该再请求"
    );
}

/// 离开航点 / 平台叫停时**不能**再开下一个动作的窗：队列在 `leave_point` 里清掉，
/// 第一个窗口被提前打断（`expired=false`）也不推进。
#[tokio::test]
async fn leaving_the_point_does_not_start_the_next_ai_action() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    let mut first = point();
    first.scene = Some("model_1204_trash_bin".to_string());
    let mut second = point();
    second.ordinal = 1;
    second.scene = Some("model_1209_trash_overflow".to_string());
    ai.point_arrived(&tx, "TK-1", &[first, second]).await;
    assert_eq!(
        rx.recv().await.expect("应上报第一个动作").payload["actionIndex"],
        0
    );

    ai.start(&tx, start_payload(30, false)).await;
    // 狗走到了下一个点：窗口被提前收掉
    tokio::time::sleep(Duration::from_millis(100)).await;
    ai.leave_point("已离开航点").await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .expect("应上报 ai_end");
    assert_eq!(end.1["expired"], false, "被提前打断不算「看满」");

    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "离开航点后不许再请求下一个动作"
    );
}

/// 多模型（板端同时识别）：一个 `ai_start` 带 `models[]`，板端一次起两个推理进程，
/// 每个模型的检出按 `actionIndex` 回传，窗口结束只报一条 `ai_end`。
///
/// 现场（2026-12-10 RT-036）：一个航点先配「垃圾桶数量」，后来又加「垃圾溢出」。
/// 以前平台/客户端都只取第一个动作，第二个模型从来没跑过。
#[tokio::test]
async fn several_models_are_started_together_and_hits_keep_their_action() {
    const MULTI_TASKS: &str = r#"{"count":2,"ready":2,"multi_model":true,"tasks":[
        {"task":"firextinguisher","name":"灭火器","labels":[{"id":0,"name":"extinguisher","zh":"灭火器"}],"conf":0.25,"ok":true},
        {"task":"fire","name":"烟火","labels":[{"id":0,"name":"flame","zh":"火焰"}],"conf":0.3,"ok":true}]}"#;
    // 两条流的内容会同时广播给两个订阅者：各自按 `task` 过滤
    let events = concat!(
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
        "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"fire\",",
        "\"boxes\":[{\"label\":\"flame\",\"zh\":\"火焰\",\"conf\":0.88}]}\n\n"
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent =
        spawn_agent_with_status(calls.clone(), events.to_string(), None, None, MULTI_STATUS).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::ZERO);
    let ai = Arc::new(patrol);
    // 假 Agent 的模型目录换成两个模型（客户端据此解析 labels/conf）
    let _ = &MULTI_TASKS;
    let (tx, mut rx) = mpsc::channel(32);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-9",
        "action": "start",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "pointName": "新航点 1",
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 1,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 3,
        "wasRunning": false,
        "models": [
            {"task": "firextinguisher", "labels": ["extinguisher"], "conf": 0.35,
             "checkType": "count", "expectCount": 1, "actionIndex": 0},
            {"task": "fire", "labels": ["flame"], "conf": 0.4,
             "checkType": "exist", "actionIndex": 1}
        ],
    }))
    .expect("构造多模型开窗指令失败");
    assert_eq!(start.model_views().len(), 2, "两个模型各一个视图");
    assert_eq!(start.model_views()[1].action_index, 1);

    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    // 1) 一次 start 就把两个模型都起起来（不是一窗一个模型）
    let bodies = calls.lock().await.clone();
    let started = bodies
        .iter()
        .find(|(kind, _)| kind == "start")
        .map(|(_, body)| body.clone())
        .expect("应调用 /api/detect/start");
    let models = started["models"].as_array().expect("start 要带 models");
    assert_eq!(models.len(), 2, "{started}");
    assert_eq!(models[0]["task"], "firextinguisher");
    assert_eq!(models[0]["checkType"], "count");
    assert_eq!(models[1]["task"], "fire");
    assert_eq!(models[1]["checkType"], "exist");
    assert_eq!(
        calls
            .lock()
            .await
            .iter()
            .filter(|(k, _)| k == "start")
            .count(),
        1,
        "两个模型必须一次起好（否则第二个会等第一个跑完）"
    );
    // 计划也带上了每个模型的检查数量（板端各自建一份计划）
    let planned = bodies
        .iter()
        .find(|(kind, _)| kind == "config")
        .map(|(_, body)| body.clone())
        .expect("停稳后应登记计划");
    assert_eq!(planned["plan_id"], "TK-1");
    assert_eq!(planned["models"][1]["expectCount"], Value::Null);

    // 2) 两个模型的检出各自带 actionIndex，互不串台
    let detects: Vec<Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload.clone())
        .collect();
    assert_eq!(detects.len(), 2, "两个模型各上报一条检出: {detects:?}");
    let by_action: HashMap<i64, &Value> = detects
        .iter()
        .map(|payload| (payload["actionIndex"].as_i64().unwrap_or(-1), payload))
        .collect();
    assert_eq!(
        by_action.get(&0).map(|p| p["label"].as_str()),
        Some(Some("extinguisher")),
        "{detects:?}"
    );
    assert_eq!(
        by_action.get(&1).map(|p| p["label"].as_str()),
        Some(Some("flame")),
        "{detects:?}"
    );

    // 3) 整个窗口只有一条 ai_end（平台据此逐个动作结算）
    assert_eq!(
        messages.iter().filter(|(kind, _)| kind == "ai_end").count(),
        1,
        "{messages:?}"
    );
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload)
        .unwrap();
    assert_eq!(end["hits"], 2);
    assert_eq!(end["models"], 2, "{end}");
    // 4) 板端只停一次识别
    assert_eq!(
        calls
            .lock()
            .await
            .iter()
            .filter(|(k, _)| k == "stop")
            .count(),
        1,
        "一个会话只停一次"
    );
}

/// 多模型**并行**识别：一个航点的整帧存证全落在同一个 `pt<n>/`，每个模型只能拿
/// **自己那份**。
///
/// 2026-12-14 现场 AL-2426 / AL-2427（航点 P2「新航点 3」，灭火器 + 垃圾桶两个模型
/// 同时跑）：整帧图当时还没带模型前缀，客户端扫点目录取最新一张，`garbage_bin` 那条
/// 告警配的是灭火器那张图（两张图看着一样，正文却是两个类别）。
#[tokio::test]
async fn parallel_models_never_borrow_each_others_whole_frame() {
    let root = temp_jobs_dir("parallel-frame");
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let fire = point_dir.join("model_a__dogcam_20261214_162618.jpg");
    let trash = point_dir.join("model_b__dogcam_20261214_162620.jpg");
    let fire_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x41];
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x42];
    std::fs::write(&fire, fire_bytes).expect("写灭火器整帧图失败");
    // 后写的更新：不带前缀过滤的话两个窗口都会挑到它（真实现场就是这个顺序）
    std::fs::write(&trash, trash_bytes).expect("写垃圾桶整帧图失败");

    let events = concat!(
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"model_a\",",
        "\"boxes\":[{\"label\":\"fire_extinguisher\",\"zh\":\"灭火器\",\"conf\":0.9}]}\n\n",
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"model_b\",",
        "\"boxes\":[{\"label\":\"garbage_bin\",\"zh\":\"垃圾桶\",\"conf\":0.8}]}\n\n"
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent =
        spawn_agent_with_status(calls, events.to_string(), None, None, MULTI_STATUS).await;
    let mut patrol = AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    );
    patrol.set_settle_grace(Duration::ZERO);
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(32);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-11",
        "action": "start",
        "task": "model_a",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "checkType": "exist",
        "labels": ["fire_extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 2,
        "wasRunning": false,
        "models": [
            {"task": "model_a", "labels": ["fire_extinguisher"], "conf": 0.35,
             "checkType": "exist", "actionIndex": 0},
            {"task": "model_b", "labels": ["garbage_bin"], "conf": 0.35,
             "checkType": "exist", "actionIndex": 1}
        ],
    }))
    .expect("构造多模型开窗指令失败");
    assert!(start.model_views().len() == 2);

    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个模型各一条检出: {messages:?}");
    let find = |label: &str| {
        detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"))
    };
    use base64::Engine as _;
    let decode = |payload: &Value| {
        base64::engine::general_purpose::STANDARD
            .decode(payload["evidenceImage"].as_str().expect("要带图字节"))
            .expect("证据图应是合法 base64")
    };
    assert_eq!(
        find("fire_extinguisher")["evidence"].as_str().unwrap_or_default(),
        fire.to_string_lossy(),
        "灭火器要带自己那张"
    );
    assert_eq!(decode(find("fire_extinguisher")), fire_bytes);
    assert_eq!(
        find("garbage_bin")["evidence"].as_str().unwrap_or_default(),
        trash.to_string_lossy(),
        "垃圾桶不能拿灭火器那张"
    );
    assert_eq!(decode(find("garbage_bin")), trash_bytes);
}

/// 板端不支持同时识别（老板端没有 `multi_model`）：同一个窗口里**按切片依次跑**，
/// 每个切片用的是自己的模型（`models` 只有一项），停留时长不变。
#[tokio::test]
async fn old_board_runs_the_models_one_after_another_in_one_window() {
    const SINGLE_STATUS: &str = r#"{"running":false,"state":"stopped","default_cam":"dogcam",
        "cams":["dogcam"]}"#;
    let events = concat!(
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
        "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"fire\",",
        "\"boxes\":[{\"label\":\"flame\",\"zh\":\"火焰\",\"conf\":0.88}]}\n\n"
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent =
        spawn_agent_with_status(calls.clone(), events.to_string(), None, None, SINGLE_STATUS).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::ZERO);
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(32);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-10",
        "action": "start",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 1,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 4,
        "wasRunning": false,
        "models": [
            {"task": "firextinguisher", "conf": 0.35, "checkType": "count",
             "expectCount": 1, "actionIndex": 0},
            {"task": "fire", "conf": 0.4, "checkType": "exist", "actionIndex": 1}
        ],
    }))
    .expect("构造多模型开窗指令失败");

    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(10)).await;

    // 预热只起第一个模型；第二个模型靠 config 热切换，一次只跑一个
    let bodies = calls.lock().await.clone();
    let starts: Vec<Value> = bodies
        .iter()
        .filter(|(kind, _)| kind == "start")
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(starts.len(), 1, "预热只起一个模型: {starts:?}");
    assert_eq!(
        starts[0]["models"].as_array().map(|items| items.len()),
        Some(1),
        "老板端一次只起一个模型: {starts:?}"
    );
    let switches: Vec<Value> = bodies
        .iter()
        .filter(|(kind, _)| kind == "config")
        .map(|(_, body)| body.clone())
        .collect();
    assert!(
        switches
            .iter()
            .any(|body| body["models"][0]["task"] == "fire"),
        "第二个模型要走 config 切过去: {switches:?}"
    );
    // 两个模型的检出都上报了，各自带 actionIndex
    let actions: Vec<i64> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload["actionIndex"].as_i64().unwrap_or(-1))
        .collect();
    assert!(actions.contains(&0) || actions.contains(&1), "{actions:?}");
    assert_eq!(
        messages.iter().filter(|(kind, _)| kind == "ai_end").count(),
        1,
        "整个窗口只有一条 ai_end（平台据此逐个动作结算）"
    );
}

/// 停窗必须**一次唤醒所有模型**：`Notify::notify_one` 只会叫醒多模型窗口里的一个
/// 消费者，另一个要干等到窗口到期 —— 期间还会把「离开航点之后」的画面算进这个点的
/// 检出（现场就是一条「该报的没报、不该报的报了」）。
#[tokio::test]
async fn stopping_the_window_wakes_every_model_at_once() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with_status(calls, String::new(), None, None, MULTI_STATUS).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::ZERO);
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(32);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-11",
        "action": "start",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "checkType": "exist",
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 30,
        "wasRunning": false,
        "models": [
            {"task": "firextinguisher", "conf": 0.35, "checkType": "exist", "actionIndex": 0},
            {"task": "fire", "conf": 0.4, "checkType": "exist", "actionIndex": 1}
        ],
    }))
    .expect("构造多模型开窗指令失败");
    ai.start(&tx, start).await;
    // 两个消费者都已经挂在 SSE 上：离开航点
    tokio::time::sleep(Duration::from_millis(200)).await;
    ai.leave_point("已离开航点").await;
    // 窗口 30s：没有全唤醒的话这里会等到超时
    let messages = drain_until_end(&mut rx, Duration::from_secs(3)).await;
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload)
        .expect("应该收到 ai_end");
    assert_eq!(end["expired"], false, "被提前打断不算看满");
}
