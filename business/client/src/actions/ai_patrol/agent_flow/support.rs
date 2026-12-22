//! agent_flow 的共享夹具：假板端 Agent（HTTP + SSE）、事件流常量、开窗指令构造、收消息。
//!
//! 所有用例文件都 `use super::support::*;`，**假 Agent 只维护这一份**。

use super::super::*;
use axum::Router;
use axum::routing::{get, post};
use futures_util::StreamExt as _;
use tokio::net::TcpListener;

pub(super) const TASKS: &str = r#"{"count":1,"ready":1,"tasks":[{"task":"firextinguisher","name":"灭火器检测",
    "labels":[{"id":0,"name":"extinguisher","zh":"灭火器"}],"conf":0.25,"ok":true}]}"#;

pub(super) const STATUS: &str =
    r#"{"running":false,"state":"stopped","default_cam":"dogcam","cams":["dogcam"]}"#;

/// 新板端（能同时识别多个模型）的 status
pub(super) const MULTI_STATUS: &str = r#"{"running":false,"state":"stopped","default_cam":"dogcam",
    "cams":["dogcam"],"multi_model":true,"multi_model_max":3}"#;

/// 两帧同一类别（窗口内只报一次）、一帧低于阈值、一帧遥测（忽略），
/// 最后一帧是板端「数量核对不一致」结论（应转成 ai_alert）
pub(super) const EVENTS: &str = concat!(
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
pub(super) const DETECT_ONLY: &str = concat!(
    "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
    "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
);

/// 假 Agent 收到的调用：`(路径, body)`，body 用来验证计划参数确实透传了
pub(super) type Calls = Arc<Mutex<Vec<(String, Value)>>>;

pub(super) async fn spawn_agent(calls: Calls) -> String {
    spawn_agent_with(calls, EVENTS.to_string(), None, None).await
}

/// 可定制的假 Agent：
///
/// - `events`：SSE 正文；
/// - `delayed`：（多久之后, 又一段 SSE 正文）——用来模拟板端「命中帧落盘后才发
///   `plan_hit`」：现场实测比第一帧检出晚 4~5s；
/// - `on_stop`：`/api/detect/stop` 时要写一个 JPEG 到哪里——模拟板端
///   `_plan_flush` 在停识别时把还在采样中的命中收尾存证。
pub(super) async fn spawn_agent_with(
    calls: Calls,
    events: String,
    delayed: Option<(Duration, String)>,
    on_stop: Option<std::path::PathBuf>,
) -> String {
    spawn_agent_with_status(calls, events, delayed, on_stop, STATUS).await
}

/// 同 [`spawn_agent_with`]，但可以定制 `/api/detect/status`
/// （多模型自检要 `multi_model: true`；老板端没有这个字段）。
pub(super) async fn spawn_agent_with_status(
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
pub(super) type BoardState = Arc<Mutex<(&'static str, bool)>>;

pub(super) async fn spawn_stateful_agent(calls: Calls, state: &'static str, alive: bool) -> String {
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

/// 带可配置 `/api/detect/stop` 延迟的假 Agent：复刻板端停识别收尾（flush 计划 /
/// 等推理进程退出）要 2~3s，用来验「旧窗口收尾期间新窗口已登记」的槽位竞态
/// （2026-12-22 `TK-1222-43`）。
pub(super) async fn spawn_slow_stop_agent(calls: Calls, stop_delay: Duration) -> String {
    let app = Router::new()
        .route("/api/detect/tasks", get(|| async { TASKS }))
        .route("/api/detect/status", get(|| async { STATUS }))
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
            "/api/detect/stop",
            post(
                move |axum::extract::State(calls): axum::extract::State<Calls>,
                      axum::Json(body): axum::Json<Value>| async move {
                    calls.lock().await.push(("stop".to_string(), body));
                    tokio::time::sleep(stop_delay).await;
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/events",
            get(|| async {
                let stream = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
                (
                    [("content-type", "text/event-stream")],
                    axum::body::Body::from_stream(stream),
                )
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

pub(super) fn point() -> AiPoint {
    AiPoint {
        index: 0,
        ordinal: 0,
        scope: AiScope::Point,
        name: "新航点 1".to_string(),
        dwell: 100,
        hint: "灭火器 · 灭火器".to_string(),
        scene: Some("firextinguisher".to_string()),
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: HashMap::new(),
        labels: vec!["extinguisher".to_string()],
        threshold: "置信度 ≥ 0.35".to_string(),
        expect_count: Some(3),
        check_type: "count".to_string(),
        alert_when_missing: false,
        notify_when_count_ok: false,
        cameras: Vec::new(),
    }
}

pub(super) fn start_payload(secs: u64, was_running: bool) -> AiStart {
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
pub(super) fn exist_start_payload() -> AiStart {
    exist_start_payload_secs(1)
}

pub(super) fn exist_start_payload_secs(secs: u64) -> AiStart {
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
pub(super) async fn drain_until_end(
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

/// 造一个临时 `detect_jobs` 根目录（存证图 / 清理用例用）。
pub(super) fn temp_jobs_dir(tag: &str) -> std::path::PathBuf {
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
