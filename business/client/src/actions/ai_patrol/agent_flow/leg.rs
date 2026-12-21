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
    // 板端带计划 + 航段策略参数（scope / legAlertInterval）
    let recorded = calls.lock().await.clone();
    let body = &recorded.iter().find(|(kind, _)| kind == "start").unwrap().1;
    assert_eq!(body["scope"], "leg");
    assert_eq!(body["legAlertInterval"], 10);
}
