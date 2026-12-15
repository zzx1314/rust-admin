//! 到点沉降：`patrol.point_arrived` 之后等本体转身结束（`patrol.waiting`）才开始计数；
//! 老本体不报 `waiting` 时按 grace 兜底走老行为。

use super::super::*;
use super::support::*;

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
