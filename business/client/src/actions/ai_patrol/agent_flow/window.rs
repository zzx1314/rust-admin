//! 窗口生命周期：`ai_point` 上报模型目录 → 平台下发 `ai_start` → 启停 Agent / 读 SSE →
//! 按阈值去重回传 → 收尾；含手动开窗的热更新与 Agent 不可达时的静默跳过。

use super::super::*;
use super::support::*;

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

/// 云端模型调用失败（额度耗尽 / key 无效 / 断网）：板端 `detect.cloud_error` 必须转成
/// `ai_error` 报给平台（同一窗口同一错误只报一次），不能只在日志里冒充「没找到」。
#[tokio::test]
async fn cloud_error_is_forwarded_to_the_platform_once() {
    const CLOUD_ERROR: &str = concat!(
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
        "\"engine\":\"cloud\",\"cloud_model\":\"deepseek-v4.1-flash-1214\",",
        "\"cloud_error\":\"云端推理 HTTP 403: Free quota exhausted (insufficient_quota)\",",
        "\"boxes\":[]}\n\n",
        "data: {\"type\":\"detect\",\"cam\":\"dogcam\",\"task\":\"firextinguisher\",",
        "\"engine\":\"cloud\",\"cloud_model\":\"deepseek-v4.1-flash-1214\",",
        "\"cloud_error\":\"云端推理 HTTP 403: Free quota exhausted (insufficient_quota)\",",
        "\"boxes\":[]}\n\n",
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls.clone(), CLOUD_ERROR.to_string(), None, None).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-cloud-err",
        "action": "start",
        "task": "firextinguisher",
        "engine": "cloud",
        "model": "deepseek-v4.1-flash-1214",
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 1,
        "wasRunning": false,
        "models": [{
            "task": "firextinguisher",
            "engine": "cloud",
            "model": "deepseek-v4.1-flash-1214",
            "labels": ["extinguisher"],
            "conf": 0.35,
            "actionIndex": 0
        }]
    }))
    .expect("构造云端模型开窗指令");
    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;

    let errors: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_error")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(errors.len(), 1, "同一错误只报一次: {messages:?}");
    assert_eq!(errors[0]["windowId"], "AIW-cloud-err");
    assert_eq!(errors[0]["planId"], "TK-1");
    assert_eq!(errors[0]["actionIndex"], 0);
    assert_eq!(errors[0]["engine"], "cloud");
    assert_eq!(errors[0]["model"], "deepseek-v4.1-flash-1214");
    assert!(
        errors[0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("insufficient_quota"),
        "{errors:?}"
    );
    assert!(
        messages.iter().all(|(kind, _)| kind != "ai_alert"),
        "调用失败不是数量告警: {messages:?}"
    );
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .expect("应上报 ai_end");
    assert_eq!(
        end.1["cloudError"], true,
        "云端调用失败要随 ai_end 告知平台，避免被当成 0 ≠ N: {end:?}"
    );
}

/// 平台选的云端模型（`aiCloudModel` → `ai_start.models[*].model`）必须原样落到板端
/// `/api/detect/start|config` 的载荷里，否则板端永远用默认模型。
#[tokio::test]
async fn cloud_model_reaches_the_board_detect_payload() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls.clone()).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);
    let payload = AiStart::from_value(&json!({
        "windowId": "AIW-cloud-1",
        "action": "start",
        "task": "firextinguisher",
        "engine": "cloud",
        "model": "deepseek-v4.1-flash-1214",
        "labelNotes": {"extinguisher": "红色灭火器，压力表指针在绿区"},
        "taskCode": "TK-1",
        "pointIndex": 0,
        "planId": "TK-1",
        "labels": ["extinguisher"],
        "conf": 0.35,
        "fps": 3,
        "secs": 1,
        "wasRunning": false,
        "models": [{
            "task": "firextinguisher",
            "engine": "cloud",
            "model": "deepseek-v4.1-flash-1214",
            "labelNotes": {"extinguisher": "红色灭火器，压力表指针在绿区"},
            "labels": ["extinguisher"],
            "conf": 0.35,
            "actionIndex": 0
        }]
    }))
    .expect("构造云端模型开窗指令");
    ai.start(&tx, payload).await;
    let _ = drain_until_end(&mut rx, Duration::from_secs(6)).await;

    let calls = calls.lock().await;
    let detect_bodies: Vec<&Value> = calls
        .iter()
        .filter(|(kind, _)| kind == "start" || kind == "config")
        .map(|(_, body)| body)
        .collect();
    assert!(
        !detect_bodies.is_empty(),
        "应调用板端 start/config: {calls:?}"
    );
    for body in detect_bodies {
        assert_eq!(
            body["model"], "deepseek-v4.1-flash-1214",
            "顶层 model: {body}"
        );
        assert_eq!(
            body["models"][0]["model"], "deepseek-v4.1-flash-1214",
            "models[*].model: {body}"
        );
        assert_eq!(
            body["models"][0]["labelNotes"]["extinguisher"], "红色灭火器，压力表指针在绿区",
            "models[*].labelNotes: {body}"
        );
        assert_eq!(
            body["labelNotes"]["extinguisher"], "红色灭火器，压力表指针在绿区",
            "顶层 labelNotes: {body}"
        );
    }
}
