use super::status_frame::TerminalCleanup;
use super::status_frame::handle_status_frame;
use super::status_frame::un_paused_stage;
use super::*;
use crate::actions::ai_patrol::AiPatrol;
use crate::actions::ai_patrol::AiPoint;
use crate::actions::ai_patrol::AiScope;
use crate::actions::lights::PointLights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::task::state::ActiveTask;
use crate::zhpro::status::StatusFrame;
use robodog_device_client::core::config::CliArgs;
use robodog_device_client::core::config::EnvConfig;
use robodog_device_client::core::config::FileConfig;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;

fn test_config() -> Config {
    Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            device_id: Some("TEST-DEVICE".to_string()),
            ..CliArgs::default()
        },
        None,
    )
    .expect("测试配置应能解析")
}

struct Harness {
    out_rx: mpsc::Receiver<WsMessage>,
    out_tx: mpsc::Sender<WsMessage>,
    state: Shared<RobotState>,
    active: Shared<Option<ActiveTask>>,
    monitor: Arc<Mutex<TaskMonitor>>,
    reporter: ProgressReporter,
    ai: Arc<AiPatrol>,
    lights: Arc<PointLights>,
    recorder: Arc<Recorder>,
    speaker: Arc<Speaker>,
    photographer: Arc<Photographer>,
    thermal: Arc<Thermal>,
}

impl Harness {
    fn new(active_task: ActiveTask) -> Self {
        let (out_tx, out_rx) = mpsc::channel(16);
        let mut state = RobotState::new(&test_config());
        state.mode = "robot";
        let state: Shared<RobotState> = Arc::new(Mutex::new(state));
        let active: Shared<Option<ActiveTask>> = Arc::new(Mutex::new(Some(active_task)));
        Self {
            out_rx,
            out_tx,
            state,
            active,
            monitor: Arc::new(Mutex::new(TaskMonitor::default())),
            reporter: ProgressReporter::default(),
            ai: Arc::new(AiPatrol::with_jobs_dir("http://127.0.0.1:1", false, None)),
            lights: Arc::new(PointLights::new("http://127.0.0.1:1", false)),
            recorder: Arc::new(Recorder::new(Arc::new(test_config()), false)),
            speaker: Arc::new(Speaker::new("http://127.0.0.1:1", false)),
            photographer: Arc::new(Photographer::new(Arc::new(test_config()), false)),
            thermal: Arc::new(Thermal::new(&test_config(), false)),
        }
    }

    /// 打开航点灯光（指向一个假 Agent）：用来断言「什么时候开、什么时候关」
    fn with_lights(mut self, agent: String) -> Self {
        self.lights = Arc::new(PointLights::new(agent, true));
        self
    }

    /// 打开航点 / 航段 AI 识别（指向一个假 Agent）：断言什么时候开窗、什么时候收口
    fn with_ai(mut self, agent: String) -> Self {
        self.ai = Arc::new(AiPatrol::with_jobs_dir(agent, true, None));
        self
    }

    /// 打开语音播报（指向一个假 Agent）：用来断言到点播报 / 离开停播的时机
    fn with_speaker(mut self, agent: String) -> Self {
        self.speaker = Arc::new(Speaker::new(agent, true));
        self
    }

    /// 打开航点拍照（指向一个假 Agent）：用来断言到点抓拍的时机
    fn with_photographer(mut self, agent: String) -> Self {
        let mut config = test_config();
        config.ai_agent_url = agent;
        self.photographer = Arc::new(Photographer::new(Arc::new(config), true));
        self
    }

    /// 打开航点红外测温（指向一个假 Agent）：用来断言到点测温的时机
    fn with_thermal(mut self, agent: String) -> Self {
        let mut config = test_config();
        config.ai_agent_url = agent;
        self.thermal = Arc::new(Thermal::new(&config, true));
        self
    }

    /// 打开录像（指向一个假 Agent）：用来断言「什么时候起录、什么时候停」
    fn with_recorder(mut self, agent: String) -> Self {
        let mut config = test_config();
        config.ai_agent_url = agent;
        self.recorder = Arc::new(Recorder::new(Arc::new(config), true));
        self
    }

    async fn feed(&mut self, frame: &StatusFrame) -> Option<TerminalCleanup> {
        handle_status_frame(
            frame,
            &self.out_tx,
            &self.state,
            &self.active,
            &self.monitor,
            &mut self.reporter,
            &self.ai,
            &self.lights,
            &self.recorder,
            &self.speaker,
            &self.photographer,
            &self.thermal,
        )
        .await
    }

    /// 取出所有发往平台的 `task_progress` 载荷（Value，方便按字段断言）
    fn drain_progress(&mut self) -> Vec<serde_json::Value> {
        let mut sent = Vec::new();
        while let Ok(msg) = self.out_rx.try_recv() {
            if msg.msg_type == "task_progress" {
                sent.push(msg.payload);
            }
        }
        sent
    }
}

fn active_task(code: &str, nav_task_id: Option<&str>) -> ActiveTask {
    ActiveTask {
        task_code: code.to_string(),
        task_name: "A区巡检".to_string(),
        nav_task_id: nav_task_id.map(str::to_string),
        ..ActiveTask::default()
    }
}

/// 假 Agent：记录每一次 `/api/lights` 与 `/api/lights/off`
type LightCalls = Arc<Mutex<Vec<String>>>;

async fn spawn_lights_agent(calls: LightCalls) -> String {
    let app = axum::Router::new()
        .route(
            "/api/lights",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<LightCalls>| async move {
                    calls.lock().await.push("on".to_string());
                    axum::Json(json!({"ok": true, "applied": {"fill": true, "led": true}}))
                },
            ),
        )
        .route(
            "/api/lights/off",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<LightCalls>| async move {
                    calls.lock().await.push("off".to_string());
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

/// 假 Agent：记录每一次 `/api/speak`（`say:<内容>`）与 `/api/speak/stop`（`stop`）。
/// 语音播报是串行 await 的，但还是等一拍再断言，避免测试机调度抖动。
type SpeakCalls = Arc<Mutex<Vec<String>>>;

async fn spawn_speak_agent(calls: SpeakCalls) -> String {
    let app = axum::Router::new()
        .route(
            "/api/speak",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<SpeakCalls>,
                 axum::Json(body): axum::Json<serde_json::Value>| async move {
                    calls
                        .lock()
                        .await
                        .push(format!("say:{}", body["text"].as_str().unwrap_or("")));
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/speak/stop",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<SpeakCalls>| async move {
                    calls.lock().await.push("stop".to_string());
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

async fn wait_speak(calls: &SpeakCalls, expected: usize) -> Vec<String> {
    for _ in 0..100 {
        if calls.lock().await.len() >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    calls.lock().await.clone()
}

/// 假 Agent：记录 `/api/record/start|stop` 的调用（`start:<scope>` / `stop`）
type RecordCalls = Arc<Mutex<Vec<String>>>;

async fn spawn_record_agent(calls: RecordCalls) -> String {
    let app = axum::Router::new()
        .route(
            "/api/record/start",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<RecordCalls>,
                 axum::Json(body): axum::Json<serde_json::Value>| async move {
                    calls.lock().await.push(format!(
                        "start:{}",
                        body["scope"].as_str().unwrap_or("point")
                    ));
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/record/stop",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<RecordCalls>| async move {
                    calls.lock().await.push("stop".to_string());
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

async fn wait_records(calls: &RecordCalls, expected: usize) -> Vec<String> {
    for _ in 0..100 {
        if calls.lock().await.len() >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    calls.lock().await.clone()
}

/// 开灯是 `tokio::spawn` 出去的：等它落地再断言，最多等 1s。
/// 假 AI Agent：客户端开窗前会读模型目录与运行态（航段窗口不预热，只要这两份）
async fn spawn_ai_agent() -> String {
    let app = axum::Router::new()
        .route(
            "/api/detect/tasks",
            axum::routing::get(|| async { axum::Json(json!({"tasks": []})) }),
        )
        .route(
            "/api/detect/status",
            axum::routing::get(|| async {
                axum::Json(json!({"running": false, "default_cam": "dogcam"}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 AI Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

async fn wait_lights(calls: &LightCalls, expected: usize) -> Vec<String> {
    for _ in 0..100 {
        if calls.lock().await.len() >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    calls.lock().await.clone()
}

fn frame(current: Value, pending: Value, terminals: Value) -> StatusFrame {
    frame_with_task_state(current, pending, terminals, None)
}

/// `task_state = None` 时按「有 current 就 running、否则 idle」推
fn frame_with_task_state(
    current: Value,
    pending: Value,
    terminals: Value,
    task_state: Option<&str>,
) -> StatusFrame {
    let task_state = task_state.map(str::to_string).unwrap_or_else(|| {
        if current.is_null() {
            "idle".to_string()
        } else {
            "running".to_string()
        }
    });
    StatusFrame::parse(&json!({
        "schema_version": 2,
        "boot_id": "boot-a",
        "snapshot_seq": 1,
        "revision": 1,
        "reason": "heartbeat",
        "robot": {
            "task_state": task_state,
            "loc_state": { "status": 100, "fresh": true }
        },
        "current_task": current,
        "pending_task": pending,
        "recent_terminal_tasks": terminals
    }))
    .expect("5009 v2 帧要能解析")
}

fn task(id: &str, kind: &str, lifecycle: &str, stage: &str) -> Value {
    json!({
        "task_id": id,
        "type": kind,
        "name": "A区巡检",
        "lifecycle": lifecycle,
        "stage": stage,
        "progress": 100.0,
        "last_event": { "seq": 1, "type": stage },
    })
}

/// 带航点下标的 5009 任务帧（航点动作 / 计划灯的到点判定都看 `detail_index`）
fn task_at(id: &str, lifecycle: &str, stage: &str, index: i64) -> Value {
    let mut value = task(id, "patrol", lifecycle, stage);
    value["last_event"]["data"] = json!({ "index": index });
    value
}

/// 刚下发（5000 还没回、没有 nav_task_id）时，上一轮留在
/// `recent_terminal_tasks` 里的终态**不能**算到这条新任务头上。
///
/// 旧逻辑用 `task_type == "patrol"` 兜底，会把平台侧的新任务立刻上报成
/// 「已完成」；服务端 `task_status` 不可回退，之后 runner 报「执行中」也写不进去，
/// 平台就永远停在「已完成」（狗其实才刚要起步）。
#[tokio::test]
async fn stale_terminal_is_not_attributed_to_a_fresh_dispatch() {
    let mut h = Harness::new(active_task("TK-NEW", None));
    let frame = frame(
        Value::Null,
        Value::Null,
        json!([task("robot-old", "patrol", "success", "patrol.completed")]),
    );
    h.feed(&frame).await;

    assert!(
        h.drain_progress().is_empty(),
        "没有绑定 task_id 时不许上报任何进度/终态"
    );
    assert!(
        h.active.lock().await.is_some(),
        "新任务的上下文不能被上一轮的终态清掉"
    );
}

/// 起步卡住时本机补的那对 `5004/5006` 不许被报成「任务已暂停」。
///
/// 2026-12-14 `TK-1208-34` 返程段 11:16:20：看门狗 60s 没动 → 发 5004 → 5009 冒一帧
/// `lifecycle=paused` → 平台事件流变成「进度更新 100% · 任务已暂停」，现场以为是谁
/// 按了暂停；0.5s 后 5006 恢复，又变回「返回起步点」。
#[tokio::test]
async fn the_runner_nudge_is_not_reported_as_a_paused_task() {
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")));
    {
        let mut guard = h.active.lock().await;
        let task = guard.as_mut().expect("有任务上下文");
        task.nav_mode = true;
        task.nav_total = 3;
        task.nav_offset = 2;
        task.nav_return_trip = true;
        // runner 的 `mark_auto_nudge` 写的就是它
        task.nudging_since = Some(std::time::Instant::now());
    }
    let frame = frame(
        task("robot-1", "navigation", "paused", "navigation.paused"),
        Value::Null,
        json!([]),
    );
    h.feed(&frame).await;
    let payload = h
        .drain_progress()
        .pop()
        .expect("暂停帧也要上报（否则平台一直显示执行中）");
    assert_eq!(
        payload["status"], "执行中",
        "自动补的暂停不能报成「已暂停」"
    );
    assert_ne!(payload["message"], "任务已暂停");
    assert_eq!(payload["message"], "返回起步点", "返程段照旧报自己在回起点");
    assert_eq!(
        payload["stage"], "patrol.returning",
        "阶段不能落到 navigation.paused"
    );
    // 非返程段：`*.paused` 一律按「在走」报
    assert_eq!(
        un_paused_stage("navigation.paused"),
        "navigation.navigating"
    );
    assert_eq!(un_paused_stage("patrol.paused"), "patrol.navigating");
}

/// 反向：真正的暂停（人或平台按的）必须照旧报「已暂停」，不能被他人的自动标记盖掉。
#[tokio::test]
async fn a_real_pause_is_still_reported_as_paused() {
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")));
    {
        let mut guard = h.active.lock().await;
        let task = guard.as_mut().expect("有任务上下文");
        task.nav_mode = true;
        task.nav_total = 3;
        task.nav_offset = 2;
    }
    let frame = frame(
        task("robot-1", "navigation", "paused", "navigation.paused"),
        Value::Null,
        json!([]),
    );
    h.feed(&frame).await;
    let payload = h.drain_progress().pop().expect("暂停帧要上报");
    assert_eq!(payload["status"], "已暂停");
    assert_eq!(payload["message"], "任务已暂停");
}

/// 巡检（`TaskMode::Route`）的本体任务号只存在于本地 runner 里；拿到后必须补进
/// `active.nav_task_id`，否则 5009 的跟随整条链路（航点 AI / 航点灯光 / 阶段上报）
/// 都在 `bound_id?` 处静默返回——现场看到的就是「计划勾了自动开灯，到点灯不亮」。
#[tokio::test]
async fn route_task_must_bind_the_runner_task_id_before_5009_is_followed() {
    use crate::task::state::bind_nav_task;

    let mut h = Harness::new(active_task("TK-1", None));
    let frame = frame(
        task("robot-1", "patrol", "running", "patrol.point_arrived"),
        Value::Null,
        json!([]),
    );
    // 没绑定：不跟随（这是为了不把上一轮的终态/进度算到新任务上）
    h.feed(&frame).await;
    assert!(
        h.drain_progress().is_empty(),
        "没绑定本体任务号时不该跟随 5009"
    );

    // 只有「还是这条任务且尚未绑定」才写得进去
    assert!(!bind_nav_task(&h.active, "TK-2", "robot-9").await);
    assert!(bind_nav_task(&h.active, "TK-1", "robot-1").await);
    assert!(
        !bind_nav_task(&h.active, "TK-1", "robot-2").await,
        "已绑定的任务号不能被后来的帧改掉"
    );

    // 绑定之后：到点帧必须能翻译成业务进度（灯光 / AI 挂在这条路径上）
    h.feed(&frame).await;
    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["message"], "已到达航点");
}

/// 断点续跑：本体路径里只有断点之后的航点，`detail_index` 是本轮下标；
/// 上报给平台的 `waypointIndex` 与本地动作表查询必须用**原始**下标。
///
/// 不加偏移的后果：续跑那一轮平台会以为狗站在 P1（AI 窗口开到错的点上）、
/// 本地拍照 / 录像 / 播报 / 灯光全部错位。
#[tokio::test]
async fn resumed_run_reports_the_original_waypoint_index() {
    let mut task = active_task("TK-1", Some("robot-1"));
    // 平台的 `startIndex = 3`：本轮本体路径从原始第 4 个航点（P4）开始
    task.start_index = 3;
    let mut h = Harness::new(task);
    // 本体报「本轮第 2 个点到了」= 原始下标 4（P5）；本轮路径共 7 个点（整条 10 个）
    let mut reported = task_at("robot-1", "running", "patrol.point_arrived", 1);
    reported["last_event"]["data"]["total"] = json!(7);
    h.feed(&frame(reported, Value::Null, json!([]))).await;

    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["waypointIndex"],
        json!(4),
        "对上平台 `routeData.points` 的下标：{}",
        sent[0]
    );
    assert_eq!(sent[0]["pointIndex"], json!(4));
    assert_eq!(
        sent[0]["progress"],
        json!(50),
        "进度要按整条路线算（(4+1)/10），不能拿本体的 1/7=14% 让进度条往回跳：{}",
        sent[0]
    );
    assert_eq!(
        h.active.lock().await.as_ref().map(|task| task.point_index),
        Some(Some(4)),
        "本地动作表（AI / 灯光 / 拍照 / 播报）也按原始下标查"
    );
}

/// 导航模式段首的 `waypointIndex` 必须是「最近到过的航点」，不是「本段要去的那一点」。
///
/// 2026-12-04 `TK-1203-29`：第一段（去 P1 的路上）定位不收敛，客户端每帧都把
/// `nav_offset`（= 目标点 P1，下标 0）当 `waypointIndex` 上报，平台把它记进
/// `tasks.last_waypoint_index`，于是「正在前往 P1 时中断」被算成「已经离开 P1」——
/// 断点 / 自动重试从 P2 开始，P1 一次都没执行（一个航点都没跑，时间线却写着
/// 「从 P2 继续」）。
#[tokio::test]
async fn navigation_leg_start_reports_the_departure_point_not_the_target() {
    // 第一段：一个点都还没到过 → 不带 `waypointIndex`
    let mut task = active_task("TK-1", Some("nav-1"));
    task.nav_mode = true;
    task.nav_offset = 0;
    task.nav_total = 2;
    task.nav_final_segment = false;
    let mut h = Harness::new(task);
    let mut first = nav_frame("nav-1", None);
    // 本段任务自己的百分比（段首刚受理就是 0）
    first["progress"] = json!(0.0);
    h.feed(&frame(first, Value::Null, json!([]))).await;
    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].get("waypointIndex").is_none(),
        "还没到过任何航点时不能说自己在 P1: {}",
        sent[0]
    );
    assert_eq!(
        sent[0]["progress"],
        json!(0),
        "一个点都没跑完，进度不能是 50%: {}",
        sent[0]
    );
    assert_eq!(
        h.active
            .lock()
            .await
            .as_ref()
            .and_then(|task| task.point_index),
        None,
        "定时摘要（5s）也读这个字段，不能记成目标点"
    );

    // 第二段（从 P1 出发去 P2）：上报的是出发的 P1（下标 0），不是目标 P2
    h.active.lock().await.as_mut().unwrap().nav_offset = 1;
    h.feed(&frame(nav_frame("nav-1", None), Value::Null, json!([])))
        .await;
    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["waypointIndex"],
        json!(0),
        "出发点是 P1（下标 0），报成 P2 平台就会跳过 P2: {}",
        sent[0]
    );
    assert_eq!(
        sent[0]["progress"],
        json!(50),
        "P1 跑完了 = 1/2: {}",
        sent[0]
    );
}

/// 导航模式**段首**不能拿本段导航任务的 `progress` 当整条路线的进度。
///
/// 2026-12 现场：起点 → P1 这段路上，平台把整条路线一个点一个点涂成「已完成」
/// （`TaskLiveMap` 的 `doneCount = progress × 航点数`），快走到 P1 时又全部变回
/// 「未完成」。根因是导航模式段首 `detail_index` 还是空、`arrived` 为 `None`，
/// 进度退回了 5009 的 `progress` —— 那是**本段这条独立导航任务**的百分比（分母是
/// 段内目标数），按段内进度把整条路线填满了；到点后 `arrived = Some(0)`、进度按
/// `(0+1)/N` 掉回 1/N，于是又全变回未完成。
#[tokio::test]
async fn navigation_leg_start_does_not_use_the_segment_progress_for_the_route() {
    let mut task = active_task("TK-1", Some("nav-1"));
    task.nav_mode = true;
    task.nav_offset = 0;
    task.nav_total = 10;
    task.nav_final_segment = false;
    let mut h = Harness::new(task);

    // 起点 → P1 途中：本体按本段进度一路上涨（0 → 45 → 90）
    for segment_progress in [0.0, 45.0, 90.0] {
        let mut value = nav_frame("nav-1", None);
        value["progress"] = json!(segment_progress);
        h.feed(&frame(value, Value::Null, json!([]))).await;
        // 内容不变时会被去重（这正是对的：整条路线的进度一个点都没动），
        // 所以只校验真的发出去的那些。
        for sent in h.drain_progress() {
            assert_eq!(
                sent["progress"],
                json!(0),
                "一个点都还没到，进度不能跟着本段进度涨（本体报 {segment_progress}%）: {sent}"
            );
        }
    }

    // 到 P1（段内下标 0 = 路线 P1）：1/10，中间不能出现「整条路线跑完」的 100%
    let mut arrived = nav_frame("nav-1", Some(0));
    arrived["stage"] = json!("navigation.goal_arrived");
    arrived["progress"] = json!(100.0);
    h.feed(&frame(arrived, Value::Null, json!([]))).await;
    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["progress"],
        json!(10),
        "到 P1 = 1/10，本体段内的 100% 不能顶成整条路线完成: {}",
        sent[0]
    );
}

/// 导航模式（`5000 kind=2`）的中间段终态只是「这一段跑完了」：
/// 要上报「执行中」、保留业务上下文、把阶段报成「停在段尾航点」让平台保留 AI 窗口。
/// 当成业务终态会让后面几段根本没人跟（5009 不再跟随），平台也会提前通知「已完成」。
#[tokio::test]
async fn navigation_segment_terminal_keeps_the_task_running() {
    let mut task = active_task("TK-1", Some("nav-1"));
    task.nav_mode = true;
    // 这一段的起点是路线 P3（下标 2），整条路线 5 个点
    task.nav_offset = 2;
    task.nav_total = 5;
    task.nav_final_segment = false;
    let mut h = Harness::new(task);

    // 段内第 1 个目标到达后本段结束（success）= 路线 P3
    let mut nav = task_at("nav-1", "success", "navigation.succeeded", 0);
    nav["type"] = json!("navigation");
    h.feed(&frame(nav, Value::Null, json!([]))).await;

    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["status"], "执行中",
        "中间段终态不是业务终态，不能报已完成: {sent:?}"
    );
    assert_eq!(sent[0]["waypointIndex"], json!(2), "段内 0 + 段起点 2");
    assert_eq!(sent[0]["progress"], json!(60), "(2+1)/5，按整条路线算");
    assert_eq!(
        sent[0]["stage"], "navigation.goal_arrived",
        "平台据此保留 AI 窗口（报 succeeded 会当场关掉，数量结论就没了）"
    );
    let guard = h.active.lock().await;
    let active = guard.as_ref().expect("业务上下文不能清：后面还有几段要跑");
    assert_eq!(active.nav_task_id.as_deref(), Some("nav-1"));
}

/// 中间导航段**被取消 / 失败**不是「这一段跑完了」：低电中断会先 `5002` 停掉当前段，
/// 那一帧 cancelled 终态不能往时间线里写「执行中 · 航段完成」（2026-12-15 `TK-1209-36`：
/// 狗还没到第一个航点，时间线就出现「航段完成」）。真正的结论由 runner 的异常上报负责。
#[tokio::test]
async fn failed_navigation_segment_terminal_is_not_reported_as_completed() {
    let mut task = active_task("TK-1", Some("nav-1"));
    task.nav_mode = true;
    task.nav_offset = 0;
    task.nav_total = 38;
    task.nav_final_segment = false;
    let mut h = Harness::new(task);

    let mut nav = task_at("nav-1", "cancelled", "navigation.cancelled", 0);
    nav["type"] = json!("navigation");
    h.feed(&frame(nav, Value::Null, json!([]))).await;

    let sent = h.drain_progress();
    assert!(
        sent.is_empty(),
        "段失败 / 取消不报进度（让 runner 报「低电中断」结论），更不能写「航段完成」: {sent:?}"
    );
}

/// 最后一段的终态才是业务终态：照常报「已完成」并清掉上下文。
#[tokio::test]
async fn navigation_final_segment_terminal_finishes_the_task() {
    let mut task = active_task("TK-1", Some("nav-9"));
    task.nav_mode = true;
    task.nav_offset = 4;
    task.nav_total = 5;
    task.nav_final_segment = true;
    let mut h = Harness::new(task);

    let mut nav = task_at("nav-9", "success", "navigation.succeeded", 0);
    nav["type"] = json!("navigation");
    h.feed(&frame(nav, Value::Null, json!([]))).await;

    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["status"], "已完成");
    assert_eq!(sent[0]["progress"], json!(100));
    assert!(
        h.active.lock().await.is_none(),
        "最后一段结束后业务上下文要清掉"
    );
}

/// 导航任务刚起步、还没到第一个目标时 `detail` 里没有 `last_arrived_goal`：
/// 「从哪个航点出发」是**段起点**（返程段 = 最后一个航点），不能报成空下标——
/// 否则「离开航点」查不到航段动作表（returnLeg 的 AI / 录像 / 播报 / 灯光全不生效）。
///
/// 但上报的 `waypointIndex`（平台记成「最近到过的航点」，断点续跑据此算）**不能**
/// 跟着段起点：段起点是「要去的那一点」，狗还没到。报成目标点后，「前往 P{n} 途中失败」
/// 会被算成「P{n} 已过」，自动重试 / 断点直接跳到下一个点（2026-12-04 `TK-1203-29`）。
/// 这里出发的是 P3（下标 2）、要去 P4（下标 3）→ 报 2。
#[tokio::test]
async fn navigation_navigating_without_a_goal_uses_the_segment_start_index() {
    let mut active = active_task("TK-1", Some("nav-1"));
    active.nav_mode = true;
    active.nav_offset = 3;
    active.nav_total = 5;
    active.nav_final_segment = false;
    let mut h = Harness::new(active);

    h.feed(&frame(
        task("nav-1", "navigation", "running", "navigation.navigating"),
        Value::Null,
        json!([]),
    ))
    .await;

    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["status"], "执行中");
    assert_eq!(
        sent[0]["waypointIndex"],
        json!(2),
        "最近到过的是 P3（下标 2），P4 还没到: {}",
        sent[0]
    );
    assert_eq!(sent[0]["pointIndex"], json!(2));
    assert_eq!(sent[0]["progress"], json!(60), "走了 3/5 个点");
}

/// `pending_task` 是「已受理、等旧任务停稳 / 释放资源」：必须能跟随、能上报，
/// 否则平台只看到「执行中」，而狗其实还没被驱动（尾巴灯也不是任务色）。
#[tokio::test]
async fn pending_task_is_reported_while_the_body_is_still_busy() {
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")));
    let frame = frame(
        Value::Null,
        task("robot-1", "patrol", "pending", "patrol.preparing"),
        json!([]),
    );
    h.feed(&frame).await;

    let sent = h.drain_progress();
    assert_eq!(sent.len(), 1, "pending 也要上报一次进度: {sent:?}");
    assert_eq!(sent[0]["taskCode"], "TK-1");
    assert_eq!(sent[0]["robotTaskId"], "robot-1");
    assert_eq!(sent[0]["status"], "执行中");
    // 底盘还没动，不能报「已完成」
    assert!(
        h.active.lock().await.is_some(),
        "pending 不是终态，任务上下文必须保留"
    );
}

/// 终态但本体 `task_state` 还不是 idle：必须把「要给它补 5002」这件事交出去，
/// 否则导航能力一直被占着（下一条 5000 回 13897，狗体停在任务/SDK 控制态）。
#[tokio::test]
async fn terminal_with_capability_still_busy_asks_for_cleanup() {
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")));
    let frame = frame_with_task_state(
        task("robot-1", "patrol", "success", "patrol.completed"),
        Value::Null,
        json!([]),
        Some("running"),
    );
    let cleanup = h.feed(&frame).await;
    let cleanup = cleanup.expect("本体没释放导航能力时必须请求收尾");
    assert_eq!(cleanup.task_id, "robot-1");
    assert_eq!(cleanup.task_state, "running");
    // 上报仍然是「已完成」（任务本身成功了），收尾只影响本体状态
    let sent = h.drain_progress();
    assert_eq!(
        sent.last().map(|p| p["status"].clone()),
        Some(json!("已完成"))
    );
}

/// 本体自己已经回到 idle：不要再发 5002（对已结束的任务只会有 13896 噪声）
#[tokio::test]
async fn terminal_with_idle_capability_needs_no_cleanup() {
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")));
    let frame = frame_with_task_state(
        task("robot-1", "patrol", "success", "patrol.completed"),
        Value::Null,
        json!([]),
        Some("idle"),
    );
    assert!(h.feed(&frame).await.is_none(), "idle 时不该再补 5002");
}

/// 终态只清「自己那条」：如果 active 已经换成新任务（旧任务的终态帧晚到），
/// 不能把新任务的上下文清掉。
#[tokio::test]
async fn terminal_of_another_task_does_not_clear_the_current_one() {
    let mut h = Harness::new(active_task("TK-NEW", Some("robot-new")));
    let frame = frame(
        Value::Null,
        Value::Null,
        json!([task("robot-old", "patrol", "success", "patrol.completed")]),
    );
    h.feed(&frame).await;

    assert!(h.drain_progress().is_empty(), "别人的终态不许上报");
    let guard = h.active.lock().await;
    assert_eq!(
        guard.as_ref().map(|task| task.task_code.as_str()),
        Some("TK-NEW"),
        "新任务上下文不能被旧任务的终态清掉"
    );
    // 清理通道没有收尾残留（保证没有「已完成」之类的误报）
    drop(guard);
}

/// 计划级自动开灯：整个任务期间只开一次、航点切换不关，终态才关。
///
/// 现场要求「计划里配了自动开灯，航点上的开灯关灯不生效，以计划为准」——
/// 所以哪怕这个航点的动作写着 `lightLed: false`，也不能把计划灯盖掉。
#[tokio::test]
async fn plan_lights_stay_on_for_the_whole_task() {
    use crate::actions::lights::LightPoint;
    use crate::actions::lights::LightScope;
    use crate::actions::lights::PLAN_LIGHT_INDEX;

    let calls: LightCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_lights_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_lights(agent);
    {
        let mut guard = h.active.lock().await;
        let task = guard.as_mut().unwrap();
        task.plan_lights = Some(LightPoint {
            index: PLAN_LIGHT_INDEX,
            scope: LightScope::Point,
            fill: true,
            led: true,
        });
        // 航点动作里只配了 LED：计划模式下必须被忽略
        task.light_points = vec![LightPoint {
            index: 0,
            scope: LightScope::Point,
            fill: false,
            led: true,
        }];
    }

    // 任务刚起来（还在导航）：计划灯立刻亮，不等第一个航点
    h.feed(&frame(
        task("robot-1", "patrol", "running", "patrol.navigating"),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(wait_lights(&calls, 1).await, vec!["on".to_string()]);

    // 到点 / 离开航点：一站都不许关（5009 每 500ms 一帧也只发一次开灯）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_lights(&calls, 1).await,
        vec!["on".to_string()],
        "计划灯不能在航点切换时关掉"
    );

    // 终态：关灯
    h.feed(&frame(
        task("robot-1", "patrol", "success", "patrol.completed"),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_lights(&calls, 2).await,
        vec!["on".to_string(), "off".to_string()],
        "计划灯只在终态关"
    );
}

/// 没配计划灯（老计划）：还是「到点开、离开关」，航点动作照旧生效。
#[tokio::test]
async fn waypoint_lights_without_plan_still_flip_per_point() {
    use crate::actions::lights::LightPoint;
    use crate::actions::lights::LightScope;

    let calls: LightCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_lights_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_lights(agent);
    h.active.lock().await.as_mut().unwrap().light_points = vec![LightPoint {
        index: 0,
        scope: LightScope::Point,
        fill: true,
        led: false,
    }];

    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(wait_lights(&calls, 1).await, vec!["on".to_string()]);

    // 离开航点：关灯（这条路径不能被计划模式的新增分支带坏）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_lights(&calls, 2).await,
        vec!["on".to_string(), "off".to_string()]
    );
}

/// 航段灯光（行进任务上的「开灯」）：**起步才开（离开起点航点）、走完这一段才关**。
///
/// 2026-11-25 现场（`gh-test`）：P1 的航点动作没配灯、航线 1-2 配了补光灯，
/// 狗到 P1 之后航点任务（AI 识别 / 停留 10 s）还没跑完灯就亮了 —— 亮着的补光灯
/// 会把识别画面与存证图一起污染。航段灯必须等狗真的起步
/// （阶段离开 `patrol.point_*`）才点亮，到点那一刻只记账。
#[tokio::test]
async fn leg_lights_start_when_the_dog_leaves_the_waypoint() {
    use crate::actions::lights::LightPoint;
    use crate::actions::lights::LightScope;

    let calls: LightCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_lights_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_lights(agent);
    // legs[0] 从 P1（下标 0）出发：只有这一段配了灯
    h.active.lock().await.as_mut().unwrap().light_points = vec![LightPoint {
        index: 0,
        scope: LightScope::Leg,
        fill: true,
        led: true,
    }];

    // 到点 + 这个点上的全部作业阶段（5009 每秒重复报）：一帧都不许开灯
    for stage in [
        "patrol.point_arrived",
        "patrol.waiting",
        "patrol.photographing",
        "patrol.point_completed",
    ] {
        h.feed(&frame(
            task_at("robot-1", "running", stage, 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    // 到点帧可能已经把「到点开灯」的 spawn 发出去了：给后台任务一点时间
    // （航段灯这条路径本来就不该发请求，等一下才能证明是「没发」而不是「还没轮到」）
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        calls.lock().await.is_empty(),
        "航点任务还没跑完就开灯了: {:?}",
        calls.lock().await
    );

    // 起步走过这一段：现在才点亮，且一路不许关（5009 每 500ms 一帧）
    for _ in 0..3 {
        h.feed(&frame(
            task_at("robot-1", "running", "patrol.navigating", 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    assert_eq!(
        wait_lights(&calls, 1).await,
        vec!["on".to_string()],
        "起步要开灯、行进途中不能关掉"
    );

    // 走到下一个点（P2 没配灯）：这时候才收灯
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_lights(&calls, 2).await,
        vec!["on".to_string(), "off".to_string()],
        "走完这一段要关灯"
    );
}

/// 一个航点配两个「AI 识别」：到点只请求**第一个**（`actionIndex=0`），带 `aiActions=2`
/// 让平台按动作数平分停留；后续 5009 帧不能把第二个也提前请求出去（板端单模型，
/// 要等第一窗跑完才由 `ai_patrol` 自己推进）。
#[tokio::test]
async fn point_with_two_ai_actions_requests_them_in_order() {
    let agent = spawn_ai_agent().await;
    let mut task = active_task("TK-1", Some("robot-1"));
    let mut trash_bin = test_ai_point(0);
    trash_bin.scene = Some("model_1204_trash_bin".to_string());
    let mut overflow = test_ai_point(0);
    overflow.ordinal = 1;
    overflow.scene = Some("model_1209_trash_overflow".to_string());
    task.ai_points = vec![trash_bin, overflow];
    let mut h = Harness::new(task).with_ai(agent);

    for _ in 0..3 {
        h.feed(&frame(
            task_at("robot-1", "running", "patrol.waiting", 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    let points = drain_ai_points(&mut h);
    assert_eq!(points.len(), 1, "只请求第一个动作: {points:?}");
    assert_eq!(points[0]["actionIndex"], 0);
    assert_eq!(points[0]["aiActions"], 2);
    assert_eq!(points[0]["scene"], "model_1204_trash_bin");
    assert_eq!(points[0]["pointIndex"], 0);

    // 换到下一个点（这个点没有 AI）：窗口收口，队列清掉
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    assert!(drain_ai_points(&mut h).is_empty());
}

/// 航段「AI 识别」跟着起步走：**到点不开**（那时狗还要跑这个点的作业），
/// 起步（离开起点航点）才上报 `ai_point`（scope=leg），同一个航段只报一次。
#[tokio::test]
async fn leg_ai_opens_on_departure_not_on_arrival() {
    let agent = spawn_ai_agent().await;
    let mut task = active_task("TK-1", Some("robot-1"));
    task.ai_legs = vec![AiPoint {
        index: 0,
        ordinal: 0,
        scope: AiScope::Leg,
        name: "航段 1→2".to_string(),
        dwell: 0,
        hint: "通道占用".to_string(),
        scene: Some("fire".to_string()),
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: Default::default(),
        labels: vec!["flame".to_string()],
        threshold: "置信度 ≥ 0.40".to_string(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_when_missing: false,
        notify_when_count_ok: false,
        cameras: Vec::new(),
    }];
    let mut h = Harness::new(task).with_ai(agent);

    // 到点 + 停留：段还没开始，一帧都不许开窗
    for stage in ["patrol.point_arrived", "patrol.waiting"] {
        h.feed(&frame(
            task_at("robot-1", "running", stage, 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    // 到点帧会把「关掉上一个窗口」的调用发出去（本地没有窗口，不会发消息）；
    // 给后台留一点时间，才能证明是「没开」而不是「还没轮到」
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        drain_ai_points(&mut h).is_empty(),
        "到点就开识别会让停留期间白白耗掉窗口"
    );

    // 起步：开窗（带 scope=leg + 起点航点下标），重复帧不重复开
    for _ in 0..3 {
        h.feed(&frame(
            task_at("robot-1", "running", "patrol.navigating", 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    let points = drain_ai_points(&mut h);
    assert_eq!(points.len(), 1, "同一段只能开一次窗: {points:?}");
    assert_eq!(points[0]["scope"], "leg");
    assert_eq!(points[0]["pointIndex"], 0, "航段用起点航点下标");
    assert_eq!(points[0]["pointName"], "航段 1→2");
    assert_eq!(points[0]["scene"], "fire");

    // 到达下一个航点（P2 没配 AI）：不再开新窗
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    assert!(drain_ai_points(&mut h).is_empty());
}

/// 导航模式的点级窗口不能被 `settling` / `succeeded` 关掉，航段窗口要等**起步**才开
///
/// 现场 2026-12-02 `TK-1202-28`：本体到点后连发 `navigation.goal_arrived` →
/// `navigation.settling`（`lifecycle` 还是 running）。`settling` 不在
/// 「还在航点上」的白名单里，点级窗口开了 300ms 就被当成「已离开航点」关掉，
/// 一帧都识别不完；而航段窗口在第一段的 `5000` 一发出就开了（狗还没到 P1），
/// 于是微信群只有「航段 1→2」的检出，航点一条都没有。
#[tokio::test]
async fn navigation_mode_keeps_the_point_window_until_the_next_segment() {
    let agent = spawn_ai_agent().await;
    let mut task = active_task("TK-1", Some("robot-1"));
    task.nav_mode = true;
    task.nav_offset = 0;
    task.nav_total = 2;
    task.nav_final_segment = false;
    task.ai_points = vec![test_ai_point(0), test_ai_point(1)];
    task.ai_legs = vec![test_ai_leg(0)];
    let mut h = Harness::new(task).with_ai(agent);

    // ① 第一段：去 P1 的路上（`detail_index` 还是空）。还没离开任何航点 → 不许开航段窗口
    h.feed(&frame(nav_frame("robot-1", None), Value::Null, json!([])))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        drain_ai_points(&mut h).is_empty(),
        "还没到 P1 就开了航段 1→2 的窗口（以前就是这里把点级检出算到航段上）"
    );

    // ② 到点：开点级窗口
    h.feed(&frame(
        nav_frame_at("robot-1", "navigation.goal_arrived"),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let points = drain_ai_points(&mut h);
    assert_eq!(points.len(), 1, "到点要开点级窗口: {points:?}");
    assert_eq!(points[0]["scope"], "point");
    assert_eq!(points[0]["pointIndex"], 0);

    // ③ 本体到点后连发的收尾 / 段完成帧：狗还站在点上，不能当「已离开」
    for stage in ["navigation.settling", "navigation.succeeded"] {
        h.feed(&frame(
            nav_frame_at("robot-1", stage),
            Value::Null,
            json!([]),
        ))
        .await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(drain_ai_points(&mut h).is_empty(), "{stage} 不该开新窗口");
    }
    // 「窗口还在」的直接证据：再喂一帧到点不会重新开窗（`requested` 还在）。
    // 老逻辑走到这里会**再发一次** `ai_point` —— `settling` 被当成「已离开航点」，
    // 先把点级窗口关了、`requested` 也一起清了。
    h.feed(&frame(
        nav_frame_at("robot-1", "navigation.goal_arrived"),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        drain_ai_points(&mut h).is_empty(),
        "settling / succeeded 把点级窗口关了（重新开窗就是证据）"
    );

    // ④ 段任务收尾：本体还会发一帧 `navigation.navigating`，但狗其实停在点上
    //    （`hold_at_point` 正在睡）→ runner 已把 `holding_point` 置 true。
    //    这时既不能关点窗，也不能开航段窗；上报的阶段要仍是「已到达航点」，
    //    否则平台一看到 `navigation.navigating` 就把窗口收掉。
    h.active.lock().await.as_mut().unwrap().holding_point = true;
    h.feed(&frame(
        nav_frame("robot-1", Some(0)),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let progress = h.drain_progress();
    assert!(
        progress
            .iter()
            .any(|payload| payload["stage"] == "navigation.goal_arrived"),
        "停在航点上时要按「已到达航点」上报，平台才不会关窗: {progress:?}"
    );
    assert!(
        progress
            .iter()
            .any(|payload| payload["message"] == "航点停留"),
        "段尾收尾帧不能写成「前往航点」（狗还在停留）: {progress:?}"
    );
    assert!(
        drain_ai_points(&mut h).is_empty(),
        "停在航点上时收尾帧不能开航段窗口（停留期的检出会被算成航段）"
    );

    // ⑤ 真·第二段起步（`holding_point` 清掉 + `nav_offset = 1`）：
    //    这时才离开 P1 → 开 leg（起点航点下标 0）
    h.active.lock().await.as_mut().unwrap().holding_point = false;
    h.active.lock().await.as_mut().unwrap().nav_offset = 1;
    h.feed(&frame(nav_frame("robot-1", None), Value::Null, json!([])))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let points = drain_ai_points(&mut h);
    assert_eq!(points.len(), 1, "起步要开航段窗口: {points:?}");
    assert_eq!(points[0]["scope"], "leg");
    assert_eq!(points[0]["pointIndex"], 0, "航段用起点航点下标");
}

/// 返程段（回起点）不能报成「停在航点上」
///
/// 2026-12-14 `TK-1208-34` 现场：10:38:30 回到起步点，事件流写「已到达航点 /
/// 到达后收尾中」，10:38:33 又写「前往航点」（进度 100%）；任务详情按
/// `robotStage` 算停留倒计时，于是把**最后一个航点**的 dwell 显示在了「返回起步点」上。
/// 返程目标是起步位姿，不在 `routeData.points` 里，也不跑任何航点作业。
#[tokio::test]
async fn return_trip_is_reported_as_returning_not_a_waypoint_hold() {
    let mut task = active_task("TK-1", Some("robot-1"));
    task.nav_mode = true;
    task.nav_offset = 2;
    task.nav_total = 3;
    task.nav_final_segment = true;
    task.nav_return_trip = true;
    let mut h = Harness::new(task);

    // ① 返程行进：本体报 `navigation.navigating`（`holding_point` 还没置）
    h.feed(&frame(nav_frame("robot-1", None), Value::Null, json!([])))
        .await;
    // ② 返程到点：本体报 `navigation.goal_arrived`，runner 同时把 `holding_point` 置真
    h.active.lock().await.as_mut().unwrap().holding_point = true;
    h.feed(&frame(
        nav_frame_at("robot-1", "navigation.goal_arrived"),
        Value::Null,
        json!([]),
    ))
    .await;
    // ③ 收尾那串 `navigation.navigating`（狗没走）：不能从「已返回」又退回「返回中」
    h.feed(&frame(
        nav_frame("robot-1", Some(0)),
        Value::Null,
        json!([]),
    ))
    .await;

    let progress = h.drain_progress();
    assert!(!progress.is_empty(), "返程也要上报进度");
    let messages: Vec<&str> = progress
        .iter()
        .filter_map(|payload| payload["message"].as_str())
        .collect();
    for payload in &progress {
        assert_eq!(
            payload["stage"], "patrol.returning",
            "返程不能落成点阶段（平台会拿最后一个航点算停留倒计时）: {payload}"
        );
        assert_eq!(payload["progress"], 100, "返程进度保持 100%: {payload}");
    }
    assert!(
        messages.contains(&"返回起步点"),
        "行进中的文案要说明在回起点，不是「前往航点」: {messages:?}"
    );
    assert!(
        messages.contains(&"已返回起步点"),
        "到点后的文案不能还是「已到达航点」: {messages:?}"
    );
    // 收尾那串 `navigation.navigating` 不能把「已返回起步点」又退回「返回起步点」
    if let Some(pos) = messages
        .iter()
        .position(|message| *message == "已返回起步点")
    {
        assert!(
            messages[pos..]
                .iter()
                .all(|message| *message == "已返回起步点"),
            "到达起点后的收尾帧文案不能反复: {messages:?}"
        );
    }
}

/// 导航模式 5009 任务帧：`kind=navigation`，`detail_index` 由 `index` 决定（`None` = 段首）
fn nav_frame(id: &str, index: Option<i64>) -> Value {
    let mut value = task(id, "navigation", "running", "navigation.navigating");
    if let Some(index) = index {
        value["last_event"]["data"] = json!({ "index": index });
    }
    value
}

/// 导航模式 5009 任务帧（指定阶段，带段内下标 0）
fn nav_frame_at(id: &str, stage: &str) -> Value {
    let mut value = task(id, "navigation", "running", stage);
    value["last_event"]["data"] = json!({ "index": 0 });
    value
}

fn test_ai_point(index: i64) -> AiPoint {
    AiPoint {
        index,
        ordinal: 0,
        scope: AiScope::Point,
        name: format!("新航点 {}", index + 1),
        dwell: 10,
        hint: "汽车".to_string(),
        scene: Some("model_1201".to_string()),
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: Default::default(),
        labels: vec!["car".to_string()],
        threshold: "置信度 ≥ 0.60".to_string(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_when_missing: false,
        notify_when_count_ok: false,
        cameras: Vec::new(),
    }
}

fn test_ai_leg(index: i64) -> AiPoint {
    AiPoint {
        index,
        ordinal: 0,
        scope: AiScope::Leg,
        name: "航段 1→2".to_string(),
        dwell: 0,
        hint: "塑料".to_string(),
        scene: Some("plastic".to_string()),
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: Default::default(),
        labels: vec!["plastic_bottle".to_string()],
        threshold: "置信度 ≥ 0.60".to_string(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_when_missing: false,
        notify_when_count_ok: false,
        cameras: Vec::new(),
    }
}

/// 取出所有发往平台的 `ai_point` 载荷
fn drain_ai_points(h: &mut Harness) -> Vec<Value> {
    let mut sent = Vec::new();
    while let Ok(msg) = h.out_rx.try_recv() {
        if msg.msg_type == "ai_point" {
            sent.push(msg.payload);
        }
    }
    sent
}

/// 航点拍照跟着 5009 走：到点抓一张（重复帧不重抓），没配拍照的点不发请求。
#[tokio::test]
async fn waypoint_photo_is_captured_on_arrival_only_once() {
    use crate::actions::photo::{PhotoPlan, PhotoPoint};

    let calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_photo_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_photographer(agent);
    h.photographer
        .start_task(
            "TK-1",
            PhotoPlan {
                points: vec![PhotoPoint {
                    index: 0,
                    name: "P1".to_string(),
                    camera: "dogcam".to_string(),
                    frames: 1,
                }],
            },
        )
        .await;

    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.waiting", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    // 没有拍照动作的点：不发请求
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;

    let calls = wait_photo_calls(&calls, 1).await;
    let captures: Vec<&Value> = calls
        .iter()
        .filter(|call| call["path"] == "photo")
        .collect();
    assert_eq!(captures.len(), 1, "同一个点只抓一次：{calls:?}");
    assert_eq!(captures[0]["body"]["planId"], "TK-1");
    assert_eq!(captures[0]["body"]["pointIndex"], 0);
}

/// 假 Agent：记录每一次 `/api/photo`（`capture:<航点>`）
type PhotoCalls = Arc<Mutex<Vec<Value>>>;

async fn spawn_photo_agent(calls: PhotoCalls) -> String {
    let app = axum::Router::new()
        .route(
            "/api/photo",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<PhotoCalls>,
                 axum::Json(body): axum::Json<serde_json::Value>| async move {
                    let point = body["pointIndex"].as_i64().unwrap_or(-1);
                    calls
                        .lock()
                        .await
                        .push(json!({"path": "photo", "body": body}));
                    axum::Json(json!({"ok": true, "files": [{"name": format!("pt{point}.jpg")}]}))
                },
            ),
        )
        .with_state(calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

async fn wait_photo_calls(calls: &PhotoCalls, expected: usize) -> Vec<Value> {
    for _ in 0..100 {
        if calls.lock().await.len() >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    calls.lock().await.clone()
}

/// 语音播报跟着 5009 走：到点播一次（重复帧不重播），离开航点停循环播报，
/// 终态再兜一次收口。这条链路与灯光 / 录像同源，但时序要求更严（stop 不能抢在
/// start 前面），所以这里用真实 5009 帧驱动一遍。
#[tokio::test]
async fn waypoint_speech_fires_on_arrival_and_stops_on_leave() {
    use crate::actions::speak::{SpeakPlan, SpeakPoint};

    let calls: SpeakCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_speak_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_speaker(agent);
    h.speaker
        .start_task(
            "TK-1",
            SpeakPlan {
                points: vec![SpeakPoint {
                    index: 0,
                    name: "P1".to_string(),
                    text: "前方作业，请勿靠近".to_string(),
                    // 循环播报：离开航点必须发 stop，否则狗走了还在喊
                    seconds: 30,
                }],
                legs: vec![],
            },
        )
        .await;

    // 到点 + 5009 的重复帧：只播一次
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.waiting", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_speak(&calls, 1).await,
        vec!["say:前方作业，请勿靠近".to_string()],
        "同一个航点的重复帧不能重播"
    );

    // 离开航点：循环播报收口
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_speak(&calls, 2).await,
        vec!["say:前方作业，请勿靠近".to_string(), "stop".to_string()],
        "离开航点要停循环播报"
    );
}

/// 共享时间线：两个假 Agent（播报 / 拍照）按真实顺序各记一行，
/// 用来验「停播要排在同步抓图之前」这种跨模块的先后。
type Timeline = Arc<Mutex<Vec<String>>>;

async fn spawn_timeline_speak_agent(timeline: Timeline) -> String {
    let app = axum::Router::new()
        .route(
            "/api/speak",
            axum::routing::post(
                |axum::extract::State(timeline): axum::extract::State<Timeline>,
                 axum::Json(_body): axum::Json<serde_json::Value>| async move {
                    timeline.lock().await.push("speak:say".to_string());
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/speak/stop",
            axum::routing::post(
                |axum::extract::State(timeline): axum::extract::State<Timeline>| async move {
                    timeline.lock().await.push("speak:stop".to_string());
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(timeline);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

/// 假 Agent：`/api/photo` 故意**慢**（真机 ffmpeg 抓图 2~3s），进出各记一行
async fn spawn_slow_photo_agent(timeline: Timeline, delay: Duration) -> String {
    let app = axum::Router::new()
        .route(
            "/api/photo",
            axum::routing::post(
                move |axum::extract::State(timeline): axum::extract::State<Timeline>| async move {
                    timeline.lock().await.push("photo:start".to_string());
                    tokio::time::sleep(delay).await;
                    timeline.lock().await.push("photo:done".to_string());
                    axum::Json(json!({"ok": true, "files": [{"name": "pt1.jpg"}]}))
                },
            ),
        )
        .with_state(timeline);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

/// 航点「红外测温」：到点读一次模组，重复帧不重复读；终态后不再读。
#[tokio::test]
async fn thermal_measure_runs_once_on_arrival_and_not_after_terminal() {
    use crate::actions::thermal::{ThermalPlan, ThermalPoint};

    let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
    let agent = {
        let app = axum::Router::new()
            .route(
                "/api/thermal/measure",
                axum::routing::post(
                    |axum::extract::State(timeline): axum::extract::State<Timeline>,
                     axum::Json(body): axum::Json<Value>| async move {
                        timeline.lock().await.push(format!(
                            "thermal:{}",
                            body.get("pointIndex").and_then(Value::as_i64).unwrap_or(-1)
                        ));
                        axum::Json(json!({
                            "ok": true,
                            "temperature": 71.5,
                            "threshold": 65.0,
                            "over": true,
                            "regionName": "全屏最高温",
                            "message": "航点 P1 红外测温 全屏最高温 71.5℃（阈值 65.0℃）超阈值"
                        }))
                    },
                ),
            )
            .with_state(timeline.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定假 Agent 失败");
        let port = listener.local_addr().expect("取端口失败").port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://127.0.0.1:{port}")
    };
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_thermal(agent);
    h.thermal
        .start_task(
            "TK-1",
            ThermalPlan {
                points: vec![ThermalPoint {
                    index: 0,
                    name: "P1".to_string(),
                    threshold: 65.0,
                    region: None,
                }],
            },
        )
        .await;

    // 5009 到点连发两帧（现场 500ms 一帧）：只测一次
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.waiting", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        timeline.lock().await.clone(),
        ["thermal:0"],
        "同一个航点只测一次"
    );

    // 终态之后迟到的到点帧不许再读模组
    h.feed(&frame(
        task_at("robot-1", "finished", "patrol.point_arrived", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(timeline.lock().await.len(), 1, "收尾后不再测温");
}

/// 假 Agent：`/api/record/stop` 故意**慢**（真机要等 ffmpeg 写完 moov，最长 8s），
/// 进出各记一行
async fn spawn_slow_timeline_record_agent(timeline: Timeline, delay: Duration) -> String {
    let app = axum::Router::new()
        .route(
            "/api/record/start",
            axum::routing::post(
                |axum::extract::State(timeline): axum::extract::State<Timeline>| async move {
                    timeline.lock().await.push("record:start".to_string());
                    axum::Json(json!({"ok": true}))
                },
            ),
        )
        .route(
            "/api/record/stop",
            axum::routing::post(
                move |axum::extract::State(timeline): axum::extract::State<Timeline>| async move {
                    timeline.lock().await.push("record:stop".to_string());
                    tokio::time::sleep(delay).await;
                    timeline.lock().await.push("record:done".to_string());
                    axum::Json(json!({"ok": true, "stopped": 1}))
                },
            ),
        )
        .with_state(timeline);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

/// 与到点同样的毛病在「离开航点」这一侧：点播报的收口排在
/// `recorder.leave_point`（板端 `/api/record/stop` 要等 ffmpeg 收尾）后面，
/// 就是「狗起步走了，点上那几句还在喊」。
#[tokio::test]
async fn leaving_stops_point_speech_before_the_slow_record_flush() {
    use crate::actions::record::{RecordPlan, RecordPoint};
    use crate::actions::speak::{SpeakPlan, SpeakPoint};

    let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
    let speak = spawn_timeline_speak_agent(timeline.clone()).await;
    let record =
        spawn_slow_timeline_record_agent(timeline.clone(), Duration::from_millis(300)).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")))
        .with_speaker(speak)
        .with_recorder(record);
    h.speaker
        .start_task(
            "TK-1",
            SpeakPlan {
                points: vec![SpeakPoint {
                    index: 1,
                    name: "P2".to_string(),
                    text: "前方作业，请勿靠近".to_string(),
                    seconds: 60,
                }],
                legs: vec![],
            },
        )
        .await;
    h.recorder
        .start_task(
            "TK-1",
            RecordPlan {
                points: vec![RecordPoint {
                    index: 1,
                    name: "P2".to_string(),
                    seconds: 15,
                    cameras: vec![],
                }],
                legs: vec![],
            },
        )
        .await;

    // 到点：开播 + 开录
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    // 离开：先停播（毫秒级），再去停录（板端要等 ffmpeg 收尾）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let log = timeline.lock().await.clone();
    assert_eq!(
        log,
        [
            "speak:say",
            "record:start",
            "speak:stop",
            "record:stop",
            "record:done"
        ],
        "停播要排在停录之前（反过来就是狗走了还在喊）"
    );
}

/// 现场回归（2026-11-25 gh-test2 / TK-1125-19，P3）：狗 1:56 停住，播报 2:01 才结束。
/// 日志对得上：`15:33:25.39` 到点 → `[photo] 航点 2/dogcam 抓拍 1 张（2.9s）`
/// → `15:33:28.29` 才 `POST /api/speak/stop`。**停播被同步抓图挡在后面**，
/// 所以到点分支里播报必须排第一（它只是本机一次 HTTP POST）。
#[tokio::test]
async fn speech_stop_goes_out_before_the_slow_photo_capture() {
    use crate::actions::photo::{PhotoPlan, PhotoPoint};
    use crate::actions::speak::{SpeakLeg, SpeakPlan};

    let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
    let speak = spawn_timeline_speak_agent(timeline.clone()).await;
    let photo = spawn_slow_photo_agent(timeline.clone(), Duration::from_millis(300)).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1")))
        .with_speaker(speak)
        .with_photographer(photo);
    h.speaker
        .start_task(
            "TK-1",
            SpeakPlan {
                points: vec![],
                legs: vec![SpeakLeg {
                    index: 1,
                    text: "巡检中，请注意避让".to_string(),
                    seconds: 120,
                }],
            },
        )
        .await;
    h.photographer
        .start_task(
            "TK-1",
            PhotoPlan {
                points: vec![PhotoPoint {
                    index: 2,
                    name: "P3".to_string(),
                    camera: "dogcam".to_string(),
                    frames: 1,
                }],
            },
        )
        .await;

    // 到达 P2（这一段还没开始走：航段播报不播）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    // 起步（离开 P2）：航段播报开始
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    // 到 P3：这一段走完 —— 先停播，再抓图
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 2),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let log = timeline.lock().await.clone();
    assert_eq!(
        log,
        ["speak:say", "speak:stop", "photo:start", "photo:done"],
        "停播必须排在同步抓图之前（反过来就是狗停住了还在喊）"
    );
}

/// 航段播报：**起步行才开播**，**走完整段**才收口（到下一个点 / 终态）。
///
/// 两端都不能搞错：
/// - 到点就开播 = 循环时长先被停留 / AI 识别吃掉，人还没走话已经说完（与航段补光灯同一个问题）；
/// - 2026-11-25 gh-test「lrc」现场：P2→P3 配了「语音播报」，狗一离开 P2
///   就静音——「离开航点」把它当成航点播报收掉了，而离开起点航点正是航段的开始。
#[tokio::test]
async fn leg_speech_starts_on_departure_and_plays_until_the_next_point() {
    use crate::actions::speak::{SpeakLeg, SpeakPlan};

    let calls: SpeakCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_speak_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_speaker(agent);
    h.speaker
        .start_task(
            "TK-1",
            SpeakPlan {
                points: vec![],
                legs: vec![SpeakLeg {
                    index: 1,
                    text: "正在通过仓储区".to_string(),
                    seconds: 60,
                }],
            },
        )
        .await;

    // 到达 P2 = 进入 P2→P3 航段：**到点不播**（航点任务 / 停留还没跑完）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.waiting", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        calls.lock().await.is_empty(),
        "到点不能开播: {:?}",
        calls.lock().await
    );

    // 离开 P2（狗开始走这一段）：航段播报现在开播，而且**不能**停
    for _ in 0..2 {
        h.feed(&frame(
            task_at("robot-1", "running", "patrol.navigating", 1),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    assert_eq!(
        wait_speak(&calls, 1).await,
        vec!["say:正在通过仓储区".to_string()],
        "航段播报要跟着狗走完整段：起步开播、不能一离开起点航点就停"
    );

    // 到达 P3：这一段走完了 → 收口（P3 没配播报，所以只多一条 stop）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 2),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_speak(&calls, 2).await,
        vec!["say:正在通过仓储区".to_string(), "stop".to_string()]
    );

    // 到达 P3 的重复帧、离开 P3：都不再发 stop
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.waiting", 2),
        Value::Null,
        json!([]),
    ))
    .await;
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 2),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(wait_speak(&calls, 2).await.len(), 2, "停止只发一次");
}

/// 航点录像（「录像采集」）的时机：**到点起、离开停**。到点就是该录的时刻
/// （要录下这个点的作业），不去起步；导航途中不能提前起录。
#[tokio::test]
async fn waypoint_recording_starts_on_arrival_and_stops_when_leaving() {
    use crate::actions::record::{RecordPlan, RecordPoint};

    let calls: RecordCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_record_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_recorder(agent);
    h.recorder
        .start_task(
            "TK-1",
            RecordPlan {
                points: vec![RecordPoint {
                    index: 0,
                    name: "P1".to_string(),
                    seconds: 15,
                    cameras: vec![],
                }],
                legs: vec![],
            },
        )
        .await;

    // 前往 P1 的路上：不该录
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 0),
        Value::Null,
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        calls.lock().await.is_empty(),
        "导航途中不该起录: {:?}",
        calls.lock().await
    );

    // 到点：开录（5009 每秒重复报 waiting 也只开一次）
    for stage in ["patrol.point_arrived", "patrol.waiting", "patrol.waiting"] {
        h.feed(&frame(
            task_at("robot-1", "running", stage, 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    assert_eq!(
        wait_records(&calls, 1).await,
        vec!["start:point".to_string()]
    );

    // 离开航点：停掉**航点**录像（录不到下一段路；这一段由航段录像接手）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.navigating", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_records(&calls, 2).await,
        vec!["start:point".to_string(), "stop".to_string()]
    );
}

/// 航段录像（段级）：**到点不开录**（航点作业还没跑完）、**起步才开**、
/// 到下一个航点收；`pending_task`（已受理、底盘未驱动）不算起步。
#[tokio::test]
async fn leg_recording_starts_on_departure_and_stops_at_the_next_point() {
    use crate::actions::record::{RecordLeg, RecordPlan};

    let calls: RecordCalls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_record_agent(calls.clone()).await;
    let mut h = Harness::new(active_task("TK-1", Some("robot-1"))).with_recorder(agent);
    h.recorder
        .start_task(
            "TK-1",
            RecordPlan {
                points: vec![],
                legs: vec![RecordLeg {
                    index: 0,
                    name: "航段 1→2".to_string(),
                    segment_seconds: 120,
                    cameras: vec![],
                }],
            },
        )
        .await;

    // 排队（pending_task，底盘未驱动）：不录
    h.feed(&frame(
        Value::Null,
        task("robot-1", "patrol", "running", "patrol.navigating"),
        json!([]),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        calls.lock().await.is_empty(),
        "排队期间不该起录: {:?}",
        calls.lock().await
    );

    // 到点 + 航点作业阶段：只记「站在哪个航点」，不开录
    for stage in [
        "patrol.point_arrived",
        "patrol.waiting",
        "patrol.point_completed",
    ] {
        h.feed(&frame(
            task_at("robot-1", "running", stage, 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        calls.lock().await.is_empty(),
        "航点作业还没跑完就开录了: {:?}",
        calls.lock().await
    );

    // 起步（离开 P1）：这一段开始录（行进帧每 500ms 一帧，只起一次）
    for _ in 0..2 {
        h.feed(&frame(
            task_at("robot-1", "running", "patrol.navigating", 0),
            Value::Null,
            json!([]),
        ))
        .await;
    }
    assert_eq!(
        wait_records(&calls, 1).await,
        vec!["start:leg".to_string()],
        "起步才开录、而且只开一次"
    );

    // 到达下一个航点：这一段走完 → 收口（不是任务终态才停）
    h.feed(&frame(
        task_at("robot-1", "running", "patrol.point_arrived", 1),
        Value::Null,
        json!([]),
    ))
    .await;
    assert_eq!(
        wait_records(&calls, 2).await,
        vec!["start:leg".to_string(), "stop".to_string()]
    );
}
