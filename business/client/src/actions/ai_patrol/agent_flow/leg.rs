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
