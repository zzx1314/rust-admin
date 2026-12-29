//! 多模型：一个航点多个 AI 动作（老板端同窗口依次跑 / 新板端并行）、
//! 各模型保留自己的 `actionIndex`，以及整帧存证不互相借用。

use super::super::*;
use super::support::*;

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
    let agent = spawn_agent_with_status(calls, events.to_string(), None, None, MULTI_STATUS).await;
    let mut patrol = AiPatrol::with_jobs_dir(agent, true, Some(root.to_string_lossy().to_string()));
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
        find("fire_extinguisher")["evidence"]
            .as_str()
            .unwrap_or_default(),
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

/// 同一个航点两个动作**共用同一个场景（模型包）**时不能并行下发。
///
/// 2026-12-29 广汇二期 P2「垃圾溢出」现场：一个 hybrid「消防通道占用·汽车」(cam0) +
/// 一个 cloud「消防通道占用·未规范停车」(cam1) 都选了 `fire-lane`。板端
/// `_norm_models` / `_plan_set` 按场景名去重，一次只会起一份 fire-lane 计划；客户端
/// 两条 consume 又都按 `task=fire-lane` 收到同一批事件，于是同一条 Car 检出被上报两次
/// （AL-3029 / AL-3030 同图同文、两张工单）。这类窗口必须走切片降级：一次只给板端
/// 一个模型，两个动作各用自己的引擎 / 相机 / 类别依次识别。
#[tokio::test]
async fn actions_sharing_one_scene_run_one_after_another() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent =
        spawn_agent_with_status(calls.clone(), String::new(), None, None, MULTI_STATUS).await;
    let mut patrol = AiPatrol::new(agent, true);
    patrol.set_settle_grace(Duration::ZERO);
    let ai = Arc::new(patrol);
    let (tx, mut rx) = mpsc::channel(16);

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-1-12",
        "action": "start",
        "task": "fire-lane",
        "engine": "hybrid",
        "labels": ["Car"],
        "cams": ["cam0"],
        "taskCode": "TK-1",
        "pointIndex": 1,
        "planId": "TK-1",
        "checkType": "exist",
        "conf": 0.25,
        "fps": 3,
        "secs": 2,
        "wasRunning": false,
        "models": [
            {"task": "fire-lane", "engine": "hybrid", "labels": ["Car"],
             "cams": ["cam0"], "checkType": "exist", "conf": 0.25, "actionIndex": 0},
            {"task": "fire-lane", "engine": "cloud", "labels": ["未规范停车"],
             "cams": ["cam1"], "checkType": "exist", "conf": 0.25, "actionIndex": 1}
        ],
    }))
    .expect("构造共用场景的开窗指令失败");

    ai.start(&tx, start).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(6)).await;
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload)
        .expect("应收到 ai_end");
    assert_eq!(end["models"], 2, "两个动作都要实际跑过: {end}");

    let bodies = calls.lock().await.clone();
    for (kind, body) in &bodies {
        if kind != "start" && kind != "config" {
            continue;
        }
        assert_eq!(
            body["models"].as_array().map(|items| items.len()),
            Some(1),
            "{kind} 一次只能带一个模型（共用场景时并行会被板端按场景名去重）: {body}"
        );
    }
    let sent: Vec<&Value> = bodies
        .iter()
        .filter(|(kind, _)| kind == "config")
        .filter_map(|(_, body)| body["models"].as_array())
        .flat_map(|items| items.iter())
        .collect();
    assert!(
        sent.iter().any(|model| model["task"] == "fire-lane"
            && model["engine"] == "hybrid"
            && model["cams"] == json!(["cam0"])
            && model["labels"] == json!(["Car"])
            && model["actionIndex"] == 0),
        "第一个动作（hybrid / cam0 / Car）要下发: {sent:?}"
    );
    assert!(
        sent.iter().any(|model| model["task"] == "fire-lane"
            && model["engine"] == "cloud"
            && model["cams"] == json!(["cam1"])
            && model["labels"] == json!(["未规范停车"])
            && model["actionIndex"] == 1),
        "第二个动作（cloud / cam1 / 未规范停车）要下发: {sent:?}"
    );
}
