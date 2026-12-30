//! 相机：`aiCameras` → `ai_point` → `ai_start.cams`，以及每个模型自己的 `models[*].cams`。

use super::super::*;
use super::support::*;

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
            engine: "local".to_string(),
            cloud_model: None,
            label_notes: HashMap::new(),
            labels: vec!["extinguisher".to_string()],
            conf: 0.3,
            check_type: "exist".to_string(),
            expect_count: None,
            alert_when_missing: false,
            notify_when_count_ok: false,
            cams: vec!["cam1".to_string()],
            leg_box_ratio_enabled: None,
            leg_min_box_ratio: None,
            leg_max_box_ratio: None,
            leg_near_zone: None,
            leg_near_fraction: None,
            leg_alert_interval_secs: None,
        },
        AiModel {
            action_index: 1,
            task: "model_b".to_string(),
            engine: "local".to_string(),
            cloud_model: None,
            label_notes: HashMap::new(),
            labels: vec!["smoke".to_string()],
            conf: 0.3,
            check_type: "exist".to_string(),
            expect_count: None,
            alert_when_missing: false,
            notify_when_count_ok: false,
            cams: vec!["cam2".to_string()],
            leg_box_ratio_enabled: None,
            leg_min_box_ratio: None,
            leg_max_box_ratio: None,
            leg_near_zone: None,
            leg_near_fraction: None,
            leg_alert_interval_secs: None,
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
            let task = model
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or_default();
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
