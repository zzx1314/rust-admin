//! 航段窗口（`scope=leg`）：起步才开窗、不走航点沉降那一轮往返。

use super::super::*;
use super::support::*;

fn leg() -> AiPoint {
    AiPoint {
        index: 1,
        ordinal: 0,
        scope: AiScope::Leg,
        name: "航段 2→3".to_string(),
        dwell: 0,
        hint: "通道占用".to_string(),
        scene: Some("firextinguisher".to_string()),
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: HashMap::new(),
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

/// 现场回归（2026-12-22 `TK-1222-43` 航段「航段 4→5」/「航段 10→11」）：
/// 起步那一帧刚发出 `ai_point`（`requested` 已置），平台对**已离开的航点窗口**
/// 下发的 `ai_stop`（已离开航点）恰好到达。它只能收航点 scope，不能清掉航段的
/// 「已请求」记录 / 队列 —— 否则下一帧 5009 又发一遍 `ai_point`，平台开两个窗口，
/// 两个窗口并发调板端 `/api/detect/start`，后到的拿「识别已在运行，请先停止」。
#[tokio::test]
async fn platform_point_stop_does_not_clear_the_leg_request() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(8);

    ai.leg_started(&tx, "TK-1", &[leg()]).await;
    let msg = rx.recv().await.expect("应上报 ai_point");
    assert_eq!(msg.payload["scope"], "leg");

    // 老平台不带 scope（只有 reason）/ 新平台带 scope=point：两种都不能清航段的已请求
    ai.stop_from_platform("已离开航点", None, None).await;
    ai.stop_from_platform("已离开航点", Some("point"), None)
        .await;
    assert!(
        ai.requested.lock().await.is_some(),
        "航点窗口的 ai_stop 不能清掉航段的已请求记录"
    );
    ai.leave_point("已离开航点").await;
    assert!(
        ai.requested.lock().await.is_some(),
        "离开航点只收航点窗口，不能清航段的已请求"
    );
    ai.leg_started(&tx, "TK-1", &[leg()]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "同一段不能再发一次 ai_point（会开第二个窗口）"
    );

    // 任务终态才是全停：清掉航段的已请求与队列，重新起步可以再请求
    ai.stop("任务终态").await;
    assert!(ai.requested.lock().await.is_none());
    ai.leg_started(&tx, "TK-1", &[leg()]).await;
    let again = rx.recv().await.expect("任务终态后重新起步应能再请求");
    assert_eq!(again.msg_type, "ai_point");
}

/// 旧窗口收尾时 `stop_detection` 会在板端 `/api/detect/stop` 上等（现场 2~3s），
/// 这期间下一个节点的新窗口已经登记：旧窗口收尾不能把新窗口的槽位清成 `None`
/// （槽位被清后新窗口的 `post_detect` 会把 `superseded` 误判为真、跳过
/// 「已在运行 → stop 再 start」自愈，直接上报启动失败 —— 2026-12-22 `TK-1222-43`）。
#[tokio::test]
async fn a_stale_window_finish_does_not_clear_the_newer_window() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_slow_stop_agent(calls, Duration::from_millis(300)).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, _rx) = mpsc::channel(64);

    // 旧窗口（航点 0）先跑起来
    let mut old = start_payload(30, false);
    old.window_id = "AIW-old".to_string();
    old.scope = AiScope::Point;
    ai.start(&tx, old).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 离开航点：旧窗口收尾（板端 /stop 要 300ms）
    ai.leave_point("已离开航点").await;
    // 收尾期间新的航段窗口登记
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mut new = start_payload(30, false);
    new.window_id = "AIW-new".to_string();
    new.scope = AiScope::Leg;
    new.point_index = 1;
    ai.start(&tx, new).await;

    // 等旧窗口的 stop 回来 + 收尾写完
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        ai.window
            .lock()
            .await
            .as_ref()
            .map(|window| window.id.clone()),
        Some("AIW-new".to_string()),
        "旧窗口收尾不能把期间登记的新窗口槽位清掉"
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

/// 航段存在性识别：画面上方 2/3 的目标不报；画框进入下方 1/3 报一条；
/// 10s 采集间隔内不重复，满 10s 再报（`ai_detect` 带 `boxRatio` 便于排查）。
#[tokio::test]
async fn leg_window_dedupes_far_and_repeated_boxes_but_reports_new_close_targets() {
    let frame = |ts: f64, x1: f64, y1: f64, x2: f64, y2: f64| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "detect", "cam": "dogcam", "task": "firextinguisher",
                "ts": ts, "frame_w": 1000.0, "frame_h": 1000.0,
                "boxes": [{"label": "extinguisher", "zh": "灭火器", "conf": 0.9,
                            "x1": x1, "y1": y1, "x2": x2, "y2": y2}]
            })
        )
    };
    let mut events = String::new();
    events.push_str(&frame(100.0, 100.0, 100.0, 500.0, 400.0)); // 上方 2/3（即使很大）：不报
    events.push_str(&frame(101.0, 100.0, 700.0, 350.0, 950.0)); // 下方 1/3（6.25%）：报
    events.push_str(&frame(106.0, 100.0, 700.0, 350.0, 950.0)); // 10s 间隔内：不重复
    events.push_str(&frame(111.0, 600.0, 650.0, 900.0, 950.0)); // 满 10s：再报

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls.clone(), events, None, None).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-3",
        "action": "start",
        "scope": "leg",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 1,
        "pointName": "航段 2→3",
        "planId": "TK-1",
        "checkType": "exist",
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 2,
        "wasRunning": false,
        "legMinBoxRatio": 0.02,
        "legAlertInterval": 10,
    }))
    .expect("构造航段开窗指令失败");
    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(6)).await;

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(
        detects.len(),
        2,
        "上方 2/3 与间隔内不报，近距目标 + 满 10s 再报各一条: {messages:?}"
    );
    assert_eq!(detects[0]["label"], "extinguisher");
    assert_eq!(detects[1]["label"], "extinguisher");
    let r0 = detects[0]["boxRatio"].as_f64().expect("检出要带框占比");
    let r1 = detects[1]["boxRatio"].as_f64().expect("检出要带框占比");
    assert!((r0 - 0.0625).abs() < 1e-9, "{detects:?}");
    assert!((r1 - 0.09).abs() < 1e-9, "{detects:?}");
    // 板端带计划 + 航段策略参数（scope / legNearZone / legAlertInterval）
    let recorded = calls.lock().await.clone();
    let body = &recorded.iter().find(|(kind, _)| kind == "start").unwrap().1;
    assert_eq!(body["scope"], "leg");
    assert_eq!(body["legNearZone"], "bottom");
    assert!(
        (body["legNearFraction"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9,
        "{body}"
    );
    assert_eq!(body["legAlertInterval"], 10);
    assert_eq!(body["legBoxRatioEnabled"], false);
    assert!((body["legMaxBoxRatio"].as_f64().unwrap() - 1.0).abs() < 1e-9, "{body}");
}

/// 航段配多个「AI 识别」动作 + 新板端（`multi_model=true`）：一次 `start` 把整段的
/// 模型都起起来（同一帧同时识别），每个模型的检出带自己的 `actionIndex`，
/// 窗口收口只报一条 `ai_end`（`models` = 实际跑了几个）。
#[tokio::test]
async fn leg_with_several_ai_actions_runs_them_together_on_a_parallel_board() {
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
    let (tx, mut rx) = mpsc::channel(32);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-1-20",
        "action": "start",
        "scope": "leg",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 1,
        "pointName": "航段 2→3",
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 1,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 2,
        "wasRunning": false,
        "models": [
            {"task": "firextinguisher", "labels": ["extinguisher"], "conf": 0.35,
             "checkType": "count", "expectCount": 1, "actionIndex": 0,
             "legNearZone": "bottom", "legNearFraction": 0.5, "legAlertInterval": 10},
            {"task": "fire", "labels": ["flame"], "conf": 0.4,
             "checkType": "exist", "actionIndex": 1,
             "legNearZone": "left", "legAlertInterval": 30}
        ],
    }))
    .expect("构造航段多模型开窗指令失败");
    assert_eq!(start.model_views().len(), 2, "两个模型各一个视图");
    assert_eq!(start.model_views()[1].leg_near_zone, "left");
    assert_eq!(start.model_views()[1].leg_alert_interval_secs, 30);
    assert!((start.model_views()[0].leg_near_fraction - 0.5).abs() < 1e-9);

    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    // 一次 start 把两个模型都起起来（带计划 + 每个模型自己的航段策略）
    let bodies = calls.lock().await.clone();
    let starts: Vec<Value> = bodies
        .iter()
        .filter(|(kind, _)| kind == "start")
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(starts.len(), 1, "航段并行只起一次: {starts:?}");
    let models = starts[0]["models"].as_array().expect("start 要带 models");
    assert_eq!(models.len(), 2, "{starts:?}");
    assert_eq!(models[0]["task"], "firextinguisher");
    assert_eq!(models[1]["task"], "fire");
    assert_eq!(models[1]["legNearZone"], "left", "{starts:?}");
    assert_eq!(models[0]["legNearFraction"], 0.5, "{starts:?}");
    assert!(
        (models[1]["legNearFraction"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9,
        "{starts:?}"
    );
    assert_eq!(models[1]["legAlertInterval"], 30, "{starts:?}");
    assert_eq!(starts[0]["scope"], "leg");
    assert_eq!(starts[0]["plan_id"], "TK-1", "航段直接带计划开起来");
    assert!(
        !bodies.iter().any(|(kind, _)| kind == "config"),
        "航段不预热 / 不二次 config: {bodies:?}"
    );

    // 两个模型的检出各自带 actionIndex
    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个模型各上报一条检出: {messages:?}");
    let mut actions: Vec<i64> = detects
        .iter()
        .map(|payload| payload["actionIndex"].as_i64().unwrap_or(-1))
        .collect();
    actions.sort_unstable();
    assert_eq!(actions, vec![0, 1], "{detects:?}");

    // 整个窗口只有一条 ai_end，models = 实际跑了 2 个；板端只停一次
    let ends: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(ends.len(), 1, "{messages:?}");
    assert_eq!(ends[0]["models"], 2, "{ends:?}");
    assert_eq!(
        calls
            .lock()
            .await
            .iter()
            .filter(|(kind, _)| kind == "stop")
            .count(),
        1,
        "一个会话只停一次识别"
    );
}

/// 航段配多个「AI 识别」动作 + 老板端（`/api/detect/status` 没有 `multi_model`）：
/// 段级窗口没有可均分的停留时长，只跑第一个模型，并在 `ai_end.models` 里如实回报 1
/// （平台据此不结算没跑的动作 + 写任务时间线）。
#[tokio::test]
async fn old_board_leg_runs_only_the_first_model_and_reports_models_ran() {
    let events = concat!(
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
        "\"boxes\":[{\"label\":\"extinguisher\",\"zh\":\"灭火器\",\"conf\":0.92}]}\n\n",
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"fire\",",
        "\"boxes\":[{\"label\":\"flame\",\"zh\":\"火焰\",\"conf\":0.88}]}\n\n"
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent =
        spawn_agent_with_status(calls.clone(), events.to_string(), None, None, STATUS).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::ZERO);
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(32);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-1-21",
        "action": "start",
        "scope": "leg",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 1,
        "pointName": "航段 2→3",
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 1,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 2,
        "wasRunning": false,
        "models": [
            {"task": "firextinguisher", "labels": ["extinguisher"], "conf": 0.35,
             "checkType": "count", "expectCount": 1, "actionIndex": 0},
            {"task": "fire", "labels": ["flame"], "conf": 0.4,
             "checkType": "exist", "actionIndex": 1}
        ],
    }))
    .expect("构造航段多模型开窗指令失败");

    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    let bodies = calls.lock().await.clone();
    let starts: Vec<Value> = bodies
        .iter()
        .filter(|(kind, _)| kind == "start")
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
    let models = starts[0]["models"].as_array().expect("start 要带 models");
    assert_eq!(models.len(), 1, "老板端航段只跑第一个模型: {starts:?}");
    assert_eq!(models[0]["task"], "firextinguisher");
    assert!(
        !bodies.iter().any(|(kind, _)| kind == "config"),
        "航段不做切片降级（不 config 换模型）: {bodies:?}"
    );

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert!(
        detects
            .iter()
            .all(|payload| payload["actionIndex"].as_i64().unwrap_or(0) == 0),
        "没跑第二个模型，不能有 actionIndex=1 的检出: {detects:?}"
    );
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload)
        .expect("应有 ai_end");
    assert_eq!(
        end["models"], 1,
        "ai_end 要如实回报实际只跑了 1 个模型: {end}"
    );
}

/// 航段数量核对（本地 / 云端模型一样）：窗口收口（`ai_stop` → 停识别）时板端
/// `_plan_flush` 才写 `plan_hit`，这时 SSE 读取循环已经退出 —— 收尾按 `/api/detect/jobs`
/// 的 `result.json` 补发数量告警 + 证据图 + 带框标记视频（`ai_video`）。
/// 漏了这条缝，航段数量核对永远只能在「0 命中」时靠平台 `settle_no_hit` 告警，
/// 有命中 / 一致回执的结论和板端生成的 mp4 都传不上来。
#[tokio::test]
async fn stop_time_plan_result_reports_count_alert_and_marked_video() {
    use axum::Router;
    use axum::routing::{get, post};
    use tokio::net::TcpListener;

    let dir = std::env::temp_dir().join(format!("ai-leg-video-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let video_path = dir.join("leg0-ai-dogcam-000.mp4");
    let mut mp4 = vec![0u8, 0, 0, 0];
    mp4.extend_from_slice(b"ftypisom");
    mp4.resize(4096, 7u8);
    std::fs::write(&video_path, &mp4).unwrap();
    let mtime = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let job = json!({
        "type": "plan_hit",
        "plan_id": "TK-1",
        "point_index": 0,
        "task": "firextinguisher",
        "found": true,
        "found_count": 2,
        "counts": {"extinguisher": 2},
        "expect_count": 3,
        "count_ok": false,
        "count_alert": true,
        "found_cam": "dogcam",
        "found_cam_title": "机器狗前置",
        "evidence": "",
        "evidence_video": video_path.to_string_lossy(),
        "judge_reason": "画面里有 2 个灭火器",
        "_mtime": mtime,
        "_file": "result.json"
    });
    let jobs = json!({"count": 1, "jobs": [job]});
    let app = Router::new()
        .route("/api/detect/tasks", get(|| async { TASKS }))
        .route("/api/detect/status", get(|| async { STATUS }))
        .route(
            "/api/detect/start",
            post(|| async { axum::Json(json!({"ok": true})) }),
        )
        .route(
            "/api/detect/stop",
            post(|| async {
                // 板端停识别时才 `_plan_flush` 写 result.json
                axum::Json(json!({"ok": true}))
            }),
        )
        .route(
            "/api/detect/jobs",
            get(move || async move { axum::Json(jobs.clone()) }),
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
        );
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假 Agent 失败");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let ai = Arc::new(AiPatrol::new(format!("http://127.0.0.1:{port}"), true));
    let (tx, mut rx) = mpsc::channel(64);
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-leg-1",
        "action": "start",
        "scope": "leg",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "pointName": "航段 1→2",
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 3,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 30,
        "wasRunning": false,
    }))
    .expect("构造航段开窗指令失败");
    ai.start(&tx, start).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    ai.stop_from_platform("到达无 AI 动作的航点", Some("leg"), Some("AIW-leg-1"))
        .await;
    let mut messages = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Some(msg)) => {
                let done = msg.msg_type == "ai_video";
                messages.push((msg.msg_type, msg.payload));
                if done {
                    break;
                }
            }
            _ => {
                if messages.iter().any(|(kind, _)| kind == "ai_end")
                    && messages.iter().any(|(kind, _)| kind == "ai_video")
                {
                    break;
                }
            }
        }
    }
    let alert = messages
        .iter()
        .find(|(kind, _)| kind == "ai_alert")
        .map(|(_, payload)| payload.clone())
        .unwrap_or_else(|| panic!("收尾要补发数量告警: {messages:?}"));
    assert_eq!(alert["foundCount"], 2, "{alert}");
    assert_eq!(alert["expectCount"], 3, "{alert}");
    assert_eq!(alert["reason"], "画面里有 2 个灭火器", "{alert}");
    assert_eq!(alert["foundCam"], "dogcam", "{alert}");
    let video = messages
        .iter()
        .find(|(kind, _)| kind == "ai_video")
        .map(|(_, payload)| payload.clone())
        .unwrap_or_else(|| panic!("收尾要补报带框标记视频: {messages:?}"));
    assert_eq!(video["kind"], "alert", "{video}");
    assert_eq!(video["scope"], "leg", "{video}");
    assert_eq!(
        video["evidenceVideo"].as_str().map(str::len),
        Some(mp4.len().div_ceil(3) * 4),
        "{video}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 新流程（长视频）：客户端先报 `ai_video`（state=uploading + uploadId + 大小/时长）让平台
/// 发观看链接，再异步 multipart 上传 mp4 到 `/api/recordings/ingest`（meta.uploadId 一致），
/// 成功后报 `state=ready`（带 recordingId）；不再把 mp4 base64 塞进 WS。
#[tokio::test]
async fn marked_video_is_uploaded_async_and_reports_watch_link_messages() {
    use axum::Router;
    use axum::routing::{get, post};
    use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, FileConfig};
    use tokio::net::TcpListener;

    let dir = std::env::temp_dir().join(format!("ai-leg-upload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let video_path = dir.join("leg0-ai-dogcam-000.mp4");
    let mut mp4 = vec![0u8, 0, 0, 0x18];
    mp4.extend_from_slice(b"ftypmp42");
    mp4.resize(4096, 3u8);
    std::fs::write(&video_path, &mp4).unwrap();
    std::fs::write(
        format!("{}.json", video_path.display()),
        json!({"camera":"dogcam","durationSec":12.5,"pointName":"航段 1→2 · AI标记",
               "startedAt":"2026-12-28 19:00:00","endedAt":"2026-12-28 19:00:13"})
        .to_string(),
    )
    .unwrap();
    let mtime = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let jobs = json!({"count": 1, "jobs": [{
        "type": "plan_hit", "plan_id": "TK-1", "point_index": 0,
        "task": "firextinguisher", "found": true, "found_count": 2,
        "counts": {"extinguisher": 2}, "expect_count": 3,
        "count_ok": false, "count_alert": true,
        "found_cam": "dogcam", "found_cam_title": "机器狗前置",
        "evidence": "", "evidence_video": video_path.to_string_lossy(),
        "_mtime": mtime, "_file": "result.json"
    }]});
    let board = Router::new()
        .route("/api/detect/tasks", get(|| async { TASKS }))
        .route("/api/detect/status", get(|| async { STATUS }))
        .route(
            "/api/detect/start",
            post(|| async { axum::Json(json!({"ok": true})) }),
        )
        .route(
            "/api/detect/stop",
            post(|| async { axum::Json(json!({"ok": true})) }),
        )
        .route(
            "/api/detect/jobs",
            get(move || async move { axum::Json(jobs.clone()) }),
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
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let board_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, board).await;
    });

    // 假平台：登录 + recordings/ingest（记录上传 body 供断言）
    let uploaded_body: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = uploaded_body.clone();
    let platform = Router::new()
        .route(
            "/api/auth/login",
            post(|| async { axum::Json(json!({"code": 10200, "data": {"token": "tok"}})) }),
        )
        .route(
            "/api/recordings/ingest",
            post(move |body: axum::body::Bytes| {
                let captured = captured.clone();
                async move {
                    captured.lock().await.extend_from_slice(&body);
                    axum::Json(json!({
                        "code": 10200,
                        "data": {"created": true, "recording": {"id": 77, "fileSize": 4096}}
                    }))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let platform_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, platform).await;
    });

    let mut config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            device_id: Some("TEST-DEVICE".to_string()),
            ..CliArgs::default()
        },
        None,
    )
    .expect("测试配置");
    config.api_base = Some(format!("http://127.0.0.1:{platform_port}"));

    let ai = Arc::new(
        AiPatrol::with_jobs_dir(format!("http://127.0.0.1:{board_port}"), true, None)
            .with_platform(Arc::new(config)),
    );
    let (tx, mut rx) = mpsc::channel(64);
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-leg-upload",
        "action": "start",
        "scope": "leg",
        "task": "firextinguisher",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "pointName": "航段 1→2",
        "planId": "TK-1",
        "checkType": "count",
        "expectCount": 3,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 30,
        "wasRunning": false,
    }))
    .expect("构造航段开窗指令失败");
    ai.start(&tx, start).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    ai.stop_from_platform("到达无 AI 动作的航点", Some("leg"), Some("AIW-leg-upload"))
        .await;

    let mut videos = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
            && msg.msg_type == "ai_video"
        {
            videos.push(msg.payload);
            if videos.iter().any(|v| v["state"] == "ready") {
                break;
            }
        }
    }
    let pending = videos
        .iter()
        .find(|v| v["state"] == "uploading")
        .unwrap_or_else(|| panic!("应先报 uploading 元数据换观看链接: {videos:?}"));
    let upload_id = pending["uploadId"]
        .as_str()
        .expect("要带 uploadId")
        .to_string();
    assert_eq!(pending["videoSize"], 4096);
    assert_eq!(pending["durationSec"], 12.5);
    assert_eq!(pending["pointName"], "航段 1→2");
    assert!(
        pending.get("evidenceVideo").is_none(),
        "新流程不再塞 base64"
    );
    let ready = videos
        .iter()
        .find(|v| v["state"] == "ready")
        .unwrap_or_else(|| panic!("上传成功后要报 ready + recordingId: {videos:?}"));
    assert_eq!(ready["recordingId"], 77, "{ready}");
    assert_eq!(ready["uploadId"].as_str(), Some(upload_id.as_str()));
    let body = String::from_utf8_lossy(&uploaded_body.lock().await).to_string();
    assert!(
        body.contains("\"uploadId\":\"") && body.contains(&upload_id),
        "ingest 的 meta.uploadId 要和 pending 一致: {body:.300}"
    );
    assert!(
        body.contains("\"scope\":\"ai_mark\""),
        "标记视频按 ai_mark 入库: {body:.300}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
