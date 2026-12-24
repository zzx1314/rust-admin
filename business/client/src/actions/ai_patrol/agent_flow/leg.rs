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
    assert_eq!(body["legAlertInterval"], 10);
}
