//! 航点 AI 识别「客户端代调」模式的集成测试。
//!
//! 正式环境的业务平台在公网、背包 Agent 只在内网，服务端直连必然超时；设备客户端
//! 与 Agent 同机（`127.0.0.1:8000`），所以由它本地启停 Agent、把检出回传。这条链路上
//! 服务端只做两件事：用**同一套规则**算好参数下发 `ai_start`，以及把回传的检出落库。
//!
//! 这里用真实 TCP + WebSocket 扮演设备客户端，锁住四件容易回归的事：
//! 1. `ai_point` → `ai_start`：场景/类别/阈值/窗口秒数解析正确（`scene` 精确命中优先，
//!    **配了但板端没有的模型包直接跳过 + 写任务时间线**；只有压根没配 `scene` 的老数据
//!    才用 `param` 关键词兜底），窗口秒数按 `dwell` 收敛到 [10, 30]；
//! 2. `ai_detect` → `alerts` + `task_events`：低于阈值不写，同一类别只写一次；
//! 3. `ai_end` → 窗口态清空 + 任务事件留痕；
//! 4. 任务终态 → 服务端主动下发 `ai_stop`（否则板端 NPU 会一直占着）；
//! 5. `point_ai = server` 时不接管客户端上报（避免与直连模式重复开窗、重复告警）。

mod common;

use common::*;

use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// 板端 `GET /api/detect/tasks` 的最小快照（客户端会把它原样带上来说给服务端）
const TASKS: &str = r#"{
  "models_dir": "/models",
  "count": 2,
  "ready": 2,
  "note": "测试用",
  "tasks": [
    {"task": "fire", "name": "烟火检测", "desc": "火焰与烟雾", "nc": 2,
     "labels": [{"id": 0, "name": "smoke", "zh": "烟雾"}, {"id": 1, "name": "flame", "zh": "火焰"}],
     "conf": 0.4, "alarm": ["flame"], "target": "dogcam", "model_size": 1024, "ok": true, "issues": []},
    {"task": "firextinguisher", "name": "灭火器检测", "desc": "灭火器", "nc": 1,
     "labels": [{"id": 0, "name": "extinguisher", "zh": "灭火器"}],
     "conf": 0.25, "alarm": [], "target": "dogcam", "model_size": 1024, "ok": true, "issues": []}
  ]
}"#;

async fn test_state(point_ai: &str) -> (AppState, TempDb) {
    let (state, db, _rx) = test_state_with_wecom(point_ai, false).await;
    (state, db)
}

/// 同上，但可选打开企业微信推送（`true` 时返回入队接收端，只观察消息形状，不碰外网）。
async fn test_state_with_wecom(
    point_ai: &str,
    wecom: bool,
) -> (
    AppState,
    TempDb,
    Option<tokio::sync::mpsc::Receiver<robodog_ops_server::alert::notify::Notice>>,
) {
    let db = temp_db("ai-client");
    let mut config = test_config(&db.dir);
    config.point_ai = point_ai.to_string();
    // 正式环境形态：服务端连不到板端，只能靠客户端代调
    config.backpack_browser_url = Some("http://192.168.41.246:8000".to_string());
    if wecom {
        config.wecom_enabled = true;
        config.wecom_webhook = Some(WECOM_WEBHOOK.to_string());
        let (notifier, rx) = robodog_ops_server::alert::notify::Notifier::channel(&config, None);
        let (state, db) = boot_with_notifier(config, db, notifier).await;
        (state, db, rx)
    } else {
        let (state, db) = boot(config, db).await;
        (state, db, None)
    }
}

/// 假企业微信群机器人：数一下收到几条消息，`fail_image` 时图片那条回 `93000`。
async fn spawn_fake_wecom(fail_image: bool) -> (u16, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let router = axum::Router::new().route(
        "/send",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::Relaxed);
                if body["msgtype"] == "image" && fail_image {
                    axum::Json(json!({"errcode": 93000, "errmsg": "invalid image"}))
                } else {
                    axum::Json(json!({"errcode": 0, "errmsg": "ok"}))
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定假企微失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move { axum::serve(listener, router).await.expect("假企微运行失败") });

    (port, hits)
}

/// webhook 指向本机假企微，并**真的启动消费端**：只有推送真的成功才会有 `ai_cleanup`。
async fn state_with_live_wecom(point_ai: &str, webhook: String) -> (AppState, TempDb) {
    let db = temp_db("ai-client-live");
    let mut config = test_config(&db.dir);
    config.point_ai = point_ai.to_string();
    config.backpack_browser_url = Some("http://192.168.41.246:8000".to_string());
    config.wecom_enabled = true;
    config.wecom_webhook = Some(webhook);
    let (notifier, rx) = robodog_ops_server::alert::notify::Notifier::channel(&config, None);
    let (state, db) = boot_with_notifier(config, db, notifier).await;
    robodog_ops_server::alert::notify::spawn(state.notify(), rx.expect("开了企微就该有消费端"));
    (state, db)
}

async fn register_device(port: u16) -> (DeviceWs, String) {
    let device_code = "RD-AI-1";
    (
        common::register_device(port, device_code).await,
        device_code.to_string(),
    )
}

/// 断言在这段时间里**没有**收到指定类型的消息
async fn assert_no_msg(ws: &mut DeviceWs, msg_type: &str, within: Duration) {
    let result = tokio::time::timeout(within, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                    if value["msgType"] == msg_type {
                        return value;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Value::Null,
            }
        }
    })
    .await;
    if let Ok(value) = result
        && !value.is_null()
    {
        panic!("不该收到 {msg_type}: {value}");
    }
}

/// 插一条「首点带 AI 识别动作」的路线 + 一条引用它的任务
///
/// `check_type` = 任务类型（`exist` / `count`，`None` = 老数据靠 expectCount 推断）；
/// `expect_count` = 动作里的「检查目标数量」（数量任务必填）。
async fn seed_ai_route(
    state: &AppState,
    scene: Option<&str>,
    labels: &[&str],
    check_type: Option<&str>,
    expect_count: Option<i64>,
) -> String {
    let device: (i64, Option<i64>) = sqlx::query_as("SELECT id, park_id FROM devices LIMIT 1")
        .fetch_one(&state.db)
        .await
        .expect("播种数据里应至少有一台设备");
    let action = json!({
        "type": "AI 识别",
        "param": "灭火器 · 灭火器",
        "scene": scene,
        "labels": labels,
        "trigger": "到达即执行",
        "threshold": "置信度 ≥ 0.35",
        "retry": 1,
        // 任务类型 + 检查数量：路线编辑器写进动作，服务端解析后随 ai_start 下发
        "checkType": check_type,
        "expectCount": expect_count,
    });
    let route_data = json!({
        "schemaVersion": 3,
        "loop": "闭环",
        "coordFrame": "map",
        "points": [{
            "name": "新航点 1",
            "x": 10.8,
            "y": -0.6,
            "dwell": 100,
            "heading": 90,
            "radius": 0.4,
            "must": false,
            // 「终止任务」：这里上报「异常」只是在模拟取消，别让航点策略自己重派
            "onFail": "终止任务",
            "actions": [action]
        }],
        "legs": []
    });
    let timestamp = "2026-11-16 10:00:00";
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, loop_mode, default_speed,
            route_data, point_count, created_at, updated_at)
         VALUES ('RT-AI-C', '客户端代调测试路线', ?1, '已发布', '闭环', 1.2, ?2, 1, ?3, ?3)",
    )
    .bind(device.1)
    .bind(route_data.to_string())
    .bind(timestamp)
    .execute(&state.db)
    .await
    .expect("插入路线失败");
    let route_id: i64 = sqlx::query_scalar("SELECT id FROM routes WHERE route_code = 'RT-AI-C'")
        .fetch_one(&state.db)
        .await
        .expect("读路线 id 失败");

    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, task_type, device_id, park_id, route_id,
            task_status, progress, created_at, updated_at)
         VALUES ('TK-AI-C', '客户端代调测试任务', '定时巡检', ?1, ?2, ?3, '执行中', 0, ?4, ?4)",
    )
    .bind(device.0)
    .bind(device.1)
    .bind(route_id)
    .bind(timestamp)
    .execute(&state.db)
    .await
    .expect("插入任务失败");
    "TK-AI-C".to_string()
}

/// 给已播种的路线动作补一个相机字段（`aiCameras` 多选）：模拟「编辑器里给这个航点
/// 选了一路 / 几路背包相机」。老字段 `aiCamera` 保留写入（首位），验证多选优先。
async fn set_route_ai_cameras(state: &AppState, task_code: &str, cameras: &[&str]) {
    let route_data: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(task_code)
    .fetch_one(&state.db)
    .await
    .expect("查路线失败");
    let mut data: Value = serde_json::from_str(&route_data).expect("route_data 非法");
    data["points"][0]["actions"][0]["aiCameras"] = json!(cameras);
    if let Some(first) = cameras.first() {
        data["points"][0]["actions"][0]["aiCamera"] = json!(first);
    }
    sqlx::query(
        "UPDATE routes SET route_data = ?1
         WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)",
    )
    .bind(data.to_string())
    .bind(task_code)
    .execute(&state.db)
    .await
    .expect("更新路线失败");
}

/// 给第 `index` 个动作单独配识别相机（一个航点两个 AI 动作各看各的路）。
async fn set_action_ai_cameras(state: &AppState, task_code: &str, index: usize, cameras: &[&str]) {
    let route_data: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(task_code)
    .fetch_one(&state.db)
    .await
    .expect("查路线失败");
    let mut data: Value = serde_json::from_str(&route_data).expect("route_data 非法");
    data["points"][0]["actions"][index]["aiCameras"] = json!(cameras);
    if let Some(first) = cameras.first() {
        data["points"][0]["actions"][index]["aiCamera"] = json!(first);
    }
    sqlx::query(
        "UPDATE routes SET route_data = ?1
         WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)",
    )
    .bind(data.to_string())
    .bind(task_code)
    .execute(&state.db)
    .await
    .expect("更新路线失败");
}

/// 客户端上报的「到点开窗」请求（含板端模型目录，服务端据此解析场景）
fn ai_point(task_code: &str, agent_running: bool) -> Value {
    ai_point_with_dwell(task_code, 100, agent_running)
}

/// 同上，但指定航点停留时长：窗口时长 = `dwell + 8`，「看够了没有」的判据 = `dwell.max(4)`。
fn ai_point_with_dwell(task_code: &str, dwell: i64, agent_running: bool) -> Value {
    json!({
        "msgType": "ai_point",
        "ts": "2026-11-16 10:00:01",
        "payload": {
            "taskCode": task_code,
            "pointIndex": 0,
            "pointName": "新航点 1",
            "dwell": dwell,
            "hint": "灭火器 · 灭火器",
            "scene": "firextinguisher",
            "labels": ["extinguisher"],
            "threshold": "置信度 ≥ 0.35",
            "tasks": serde_json::from_str::<Value>(TASKS).unwrap(),
            "agentRunning": agent_running,
            "agentCam": "dogcam"
        }
    })
}

fn detect(window_id: &str, label: &str, conf: f64) -> Value {
    json!({
        "msgType": "ai_detect",
        "ts": "2026-11-16 10:00:02",
        "payload": { "windowId": window_id, "task": "firextinguisher", "label": label, "conf": conf }
    })
}

/// 最小 JPEG（只看文件头 `FF D8 FF`）：md5 = cbde0fdf7fab6fefd9fe12fec4967cf9
const JPEG_BASE64: &str = "/9j/4AAQSkZJRgAB";
const JPEG_MD5: &str = "cbde0fdf7fab6fefd9fe12fec4967cf9";

/// 带证据图的检出（客户端扫板端存证目录后随 `ai_detect` 带上）
fn detect_with_evidence(window_id: &str, label: &str, conf: f64) -> Value {
    json!({
        "msgType": "ai_detect",
        "ts": "2026-11-16 10:00:02",
        "payload": {
            "windowId": window_id,
            "task": "firextinguisher",
            "label": label,
            "conf": conf,
            "evidence": "/root/261113/backpack_dashboard/backend/detect_jobs/TK-AI-C/pt0/dogcam_1.jpg",
            "evidenceImage": JPEG_BASE64,
        }
    })
}

/// 补发命中帧（客户端在窗口收尾、板端 `_plan_flush` 写出图之后才报的那条）
fn late_evidence(window_id: &str) -> Value {
    json!({
        "msgType": "ai_evidence",
        "ts": "2026-11-18 19:35:58",
        "payload": {
            "windowId": window_id,
            "taskCode": "TK-AI-C",
            "planId": "TK-AI-C",
            "pointIndex": 0,
            "evidence": "/root/261113/backpack_dashboard/backend/detect_jobs/TK-AI-C/pt0/dogcam_20261118_193557.jpg",
            "evidenceImage": JPEG_BASE64,
        }
    })
}

/// 同上，但指明这张图是哪一类的（新版客户端都带 `label`）。
fn late_evidence_for_label(window_id: &str, label: &str) -> Value {
    let mut payload = late_evidence(window_id);
    payload["payload"]["label"] = json!(label);
    payload
}

/// 只数 AI 识别写出来的告警（播种数据里还有一批别的告警）
async fn alert_count(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM alerts WHERE content LIKE 'AI 识别%'")
        .fetch_one(&state.db)
        .await
        .expect("查告警失败")
}

async fn alert_contents(state: &AppState) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM alerts WHERE content LIKE 'AI 识别%' ORDER BY id")
        .fetch_all(&state.db)
        .await
        .expect("查告警失败")
}

/// 当前所有 AI 告警的去重键（`ai:...`）：多模型时靠它核对「哪个动作的结论」。
async fn alert_keys(state: &AppState) -> Vec<String> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT dedup_key FROM alerts WHERE content LIKE 'AI 识别%' ORDER BY id",
    )
    .fetch_all(&state.db)
    .await
    .expect("查告警失败")
    .into_iter()
    .flatten()
    .collect()
}

async fn event_descriptions(state: &AppState) -> Vec<String> {
    sqlx::query_scalar("SELECT description FROM task_events WHERE event_type = 'ai' ORDER BY id")
        .fetch_all(&state.db)
        .await
        .expect("查任务事件失败")
}

/// AI 事件标题（`AI 识别 · 航点「…」`）：文案里不该出现 0 基航点下标。
async fn event_titles(state: &AppState) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM task_events WHERE event_type = 'ai' ORDER BY id")
        .fetch_all(&state.db)
        .await
        .expect("查任务事件失败")
}

/// 航点动作配了 `aiCameras`（背包相机，多选）→ 随 `ai_start` 下发 `cams`（+ 老字段首路）。
///
/// 现场背景（2026-12-01）：机器狗前置被挡住后 AI 只剩黑画面，而平台以前只会下发
/// 板端的 `default_cam`（= `dogcam`），路线里怎么配都没用 —— 挡住前置就等于 AI 全废。
#[tokio::test]
async fn point_ai_camera_switches_the_ai_to_the_backpack_lens() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    set_route_ai_cameras(&state, &task_code, &["cam1"]).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 板端没在识别：start 里就带上动作配的那一路
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["action"], "start", "{start}");
    assert_eq!(
        start["payload"]["cams"],
        json!(["cam1"]),
        "动作配了 aiCameras 就必须下发它（不是板端 default_cam）: {start}"
    );
    assert_eq!(start["payload"]["cam"], "cam1", "{start}");

    // 板端已经在识别（操作员手动开的）：action=config 热切换，照样带 cams
    ws.send(Message::Text(ai_point(&task_code, true).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let config = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(config["payload"]["action"], "config", "{config}");
    assert_eq!(config["payload"]["cams"], json!(["cam1"]), "{config}");
    assert_eq!(config["payload"]["cam"], "cam1", "{config}");
}

/// 多选：动作配了 `cam0` + `cam2` → 两路都随 `ai_start.cams` 下发，板端同时识别。
#[tokio::test]
async fn multiple_ai_cameras_are_dispatched_together() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    set_route_ai_cameras(&state, &task_code, &["cam0", "cam2"]).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(
        start["payload"]["cams"],
        json!(["cam0", "cam2"]),
        "两路都要下发（板端在 NPU 上分时轮询）: {start}"
    );
    assert_eq!(
        start["payload"]["cam"], "cam0",
        "老客户端只认单路：给首路，不能丢: {start}"
    );
}

/// 客户端上报 `ai_point` → 服务端按同一套规则解析并下发 `ai_start`，
/// 检出落库（阈值 + 类别去重），`ai_end` 清空窗口态。
#[tokio::test]
async fn client_relayed_point_ai_starts_window_and_records_hits() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 1) 到点开窗：场景按编辑器选的模型包精确命中，dwell=100 → 窗口被夹到 30s
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    assert_eq!(
        start["action"], "start",
        "板端没在识别时应该 start: {start}"
    );
    assert_eq!(start["task"], "firextinguisher");
    assert_eq!(start["labels"], json!(["extinguisher"]));
    assert!(
        (start["conf"].as_f64().unwrap() - 0.35).abs() < 1e-6,
        "{start}"
    );
    assert_eq!(
        start["cams"],
        Value::Null,
        "路线动作没配相机就不该下发 cams（板端用它自己那几路）: {start}"
    );
    assert_eq!(start["cam"], Value::Null, "{start}");
    assert_eq!(start["fps"], 3);
    assert_eq!(
        start["secs"], 108,
        "dwell=100 就该识别 108s（以前被截断成 30s）: {start}"
    );
    assert_eq!(start["wasRunning"], false);
    // 采集总开关（中台 `media_capture_enabled`）随 ai_start 下发：
    // 取不到配置 / 老中台时默认「关」，板端只写告警证据图，不攒训练数据。
    assert_eq!(start["captureEnabled"], false, "{start}");
    let window_id = start["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 2) 检出：同一类别只写一条告警（客户端已去重，服务端再兜一层）
    //    带上是哪一路拍的（`cam` / `camTitle`）：告警正文要写「摄像头 左后(cam3)」
    let mut hit = detect(&window_id, "extinguisher", 0.92);
    hit["payload"]["cam"] = json!("cam3");
    hit["payload"]["camTitle"] = json!("左后");
    ws.send(Message::Text(hit.to_string()))
        .await
        .expect("发送检出失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.95).to_string(),
    ))
    .await
    .expect("发送重复检出失败");
    // 低于阈值（0.35）：不写告警
    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.10).to_string(),
    ))
    .await
    .expect("发送低分检出失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "同一类别只该有一条告警: {contents:?}");
    assert!(
        contents[0].contains("检出 extinguisher") && !contents[0].contains("置信度"),
        "告警内容要带任务/航点/类别，但不写置信度（文字是首帧分值，证据图是采样后那一帧）: {}",
        contents[0]
    );
    assert!(
        contents[0].contains("摄像头 左后(cam3)"),
        "告警要写清是哪一路相机识别的（现场多路，按它去回看）: {}",
        contents[0]
    );
    assert_eq!(alert_count(&state).await, 1);

    // 窗口态：`/api/backpack/ai-window` 的数据源
    let status = state.ai_patrol.status().await;
    assert_eq!(status["active"], true, "{status}");
    assert_eq!(status["source"], "client", "{status}");
    assert_eq!(status["pointIndex"], 0);
    assert_eq!(status["scene"], "firextinguisher");

    // 3) 窗口结束：客户端回报后窗口态清空，任务事件留痕
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:00:40",
            "payload": { "windowId": window_id, "reason": "窗口到期（30s）", "hits": 1 }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        state.ai_patrol.status().await["active"],
        false,
        "ai_end 之后窗口态必须清空"
    );
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("窗口结束")),
        "任务时间线应有窗口结束记录: {events:?}"
    );
}

/// 路线里配的模型包被删 / 改名后：**不换模型跑**，在任务时间线里说清楚。
///
/// 现场背景（2026-12 广汇园区二期 v1.1-东区 P3 / P8）：板端把 `model_1207_*` 删了，
/// 平台仍照旧开窗，并且因为 `scene` 匹配不上而退回关键词匹配 —— 跑起来的是**另一个**
/// 模型，而告警正文里的「场景」写的还是被删掉的那个，任务照旧全绿，谁也不知道
/// 这个航点到底识别了什么。现在：不下发 `ai_start`，写一条 `task_events` 点名那个模型包。
#[tokio::test]
async fn missing_scene_is_reported_instead_of_running_another_model() {
    let (state, _temp) = test_state("client").await;
    // 路线里存的是一个已经不在板端目录里的模型包（`TASKS` 只有 fire / firextinguisher）
    let task_code = seed_ai_route(
        &state,
        Some("model_1207_trash_overflow"),
        &["overflow"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, true).to_string()))
        .await
        .expect("发送 ai_point 失败");
    // 关键词「灭火器」能命中 firextinguisher，以前就是它悄悄替上去了
    assert_no_msg(&mut ws, "ai_start", Duration::from_secs(2)).await;

    let events = event_descriptions(&state).await;
    assert!(
        events
            .iter()
            .any(|text| text.contains("model_1207_trash_overflow") && text.contains("板端不存在")),
        "任务时间线要写清是哪个模型包不存在: {events:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// 任务终态时必须由服务端主动下发 `ai_stop`：客户端窗口自己到期会停 Agent，
/// 但「任务被取消/提前结束」只有平台知道，不发就会一直占着 NPU。
#[tokio::test]
async fn terminal_task_sends_ai_stop_to_device() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-16 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "已完成",
                "progress": 100,
                "pointIndex": 0,
                "stage": "patrol.completed",
                "totalPoints": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送终态失败");

    let stop = next_msg_type(&mut ws, "ai_stop").await;
    assert!(
        stop["payload"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("终态"),
        "ai_stop 要带原因: {stop}"
    );
    // 终态也是「先等客户端说完」：窗口标记收尾中，`ai_end` 到了才真正摘掉
    assert_eq!(
        state.ai_patrol.status().await["closing"]
            .as_str()
            .map(|s| s.contains("终态")),
        Some(true),
        "终态关窗也要进宽限期"
    );
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:05",
            "payload": { "windowId": window_id, "reason": "任务结束", "hits": 0, "expired": false }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state.ai_patrol.status().await["active"], false);
}

/// 同一节点的重复 `ai_point`（现场：平台给「已离开的航点窗口」下发的 `ai_stop` 与
/// 客户端航段起步赛跑，客户端 120ms 内发了两条 `ai_point`）：只开一个窗口、只发
/// 一条 `ai_start`，不能把前一个窗口顶掉再开第二个 —— 两个窗口并发调板端
/// `/api/detect/start`，后到的必吃「识别已在运行，请先停止」，整段 AI 丢失
/// （2026-12-22 `TK-1222-43`）。`ai_stop` 也要带上被关窗口的 `scope` / `windowId`，
/// 客户端据此只收那一个窗口。
#[tokio::test]
async fn duplicate_ai_point_for_the_same_node_opens_one_window() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 120ms 后再来一条一模一样的请求
    tokio::time::sleep(Duration::from_millis(120)).await;
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    assert_no_msg(&mut ws, "ai_start", Duration::from_millis(400)).await;
    assert_eq!(
        state.ai_patrol.status().await["windowId"].as_str(),
        Some(window_id.as_str()),
        "重复的 ai_point 不能把窗口顶替掉"
    );

    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-16 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "已完成",
                "progress": 100,
                "pointIndex": 0,
                "stage": "patrol.completed",
                "totalPoints": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送终态失败");
    let stop = next_msg_type(&mut ws, "ai_stop").await;
    assert_eq!(
        stop["payload"]["scope"], "point",
        "ai_stop 要带被关窗口的 scope: {stop}"
    );
    assert_eq!(
        stop["payload"]["windowId"],
        window_id.as_str(),
        "ai_stop 要带被关窗口的 windowId: {stop}"
    );
}

/// 狗开始走向下一个点（`stage` 不再是 `patrol.point_*`）时必须立刻关窗：
/// 长停留窗口不再靠「30 s 截断」防误报，改成靠阶段收口，这条是它的回归保护。
#[tokio::test]
async fn leaving_the_point_closes_window_immediately() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();

    // 还剩 100 多秒窗口，但狗已经走了：立刻停
    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-16 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "执行中",
                "progress": 50,
                "pointIndex": 0,
                "stage": "patrol.navigating",
                "totalPoints": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送导航阶段失败");

    let stop = next_msg_type(&mut ws, "ai_stop").await;
    assert!(
        stop["payload"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("离开"),
        "ai_stop 要说明是离开航点: {stop}"
    );
    // 窗口已经被平台「下班」了（不再识别），但还留一段宽限期等客户端把本点的结论说完：
    // 这几秒里到的 `ai_detect` / `ai_alert` / `ai_end` 必须还能归到它身上，
    // 否则就会出现 2026-11-20 13:38 那种「板端 found=1、平台记成 0」的假结论。
    let status = state.ai_patrol.status().await;
    assert_eq!(
        status["closing"].as_str().map(|s| s.contains("离开")),
        Some(true),
        "窗口要标成收尾中（{window_id}）: {status}"
    );
    // 客户端回报结束之后窗口才真正摘掉
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:05",
            "payload": {
                "windowId": window_id,
                "reason": "已离开航点",
                "hits": 0,
                "expired": false
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        state.ai_patrol.status().await["active"],
        false,
        "客户端回报结束后窗口必须清空（{window_id}）"
    );
}

/// `point_ai = server`（服务端与板端同网段）时不接管客户端上报：
/// 否则两条链路会各开一次窗口、各写一条告警。
#[tokio::test]
async fn server_mode_ignores_client_point_request() {
    let (state, _temp) = test_state("server").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    assert_no_msg(&mut ws, "ai_start", Duration::from_millis(600)).await;
    assert_eq!(state.ai_patrol.status().await["active"], false);
}

/// `auto` + 没配 `ROBODOG_BACKPACK_URL`（正式环境形态）→ 客户端代调
#[tokio::test]
async fn auto_mode_without_base_url_delegates_to_client() {
    let (state, _temp) = test_state("auto").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["task"], "firextinguisher", "{start}");
    state.ai_patrol.stop("用例结束").await;
}

/// 客户端掉线时窗口不能被永久占住（否则下次到点会被判成「这个点已在识别」而跳过）
#[tokio::test]
async fn window_is_cleared_when_client_never_reports_end() {
    let (state, _temp) = test_state("client").await;
    // 这个点 dwell=0 → 窗口 12s，看门狗在 22s 后清窗口；测试里不想等那么久，
    // 直接验证「没有 ai_end 时窗口仍在」+「stop 能清掉」这条兜底路径。
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(state.ai_patrol.status().await["active"], true);
    state.ai_patrol.stop("用例结束").await;
    assert_eq!(state.ai_patrol.status().await["active"], false);
}

/// 数量核对：动作里配了「检查目标数量」→ 服务端解析并随 `ai_start` 下发 `planId` +
/// `expectCount`；客户端转发板端的 `ai_alert` 后落一条告警（同一窗口只一条），
/// 任务时间线同步留痕。
#[tokio::test]
async fn count_mismatch_alert_is_recorded_once() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(3),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 1) 开窗：检查目标数量与计划 id 一起下发（板端据此建存证目录 + 核对数量）
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    assert_eq!(start["planId"], task_code.as_str(), "{start}");
    assert_eq!(start["pointIndex"], 0);
    assert_eq!(start["expectCount"], 3, "检查目标数量要下发给板端: {start}");
    let window_id = start["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 2) 板端判定数量不一致 → 客户端转发 ai_alert
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-16 10:00:02",
            "payload": {
                "windowId": window_id,
                "taskCode": task_code,
                "planId": task_code,
                "pointIndex": 0,
                "expectCount": 3,
                "foundCount": 2,
                "foundCam": "cam1",
                "foundCamTitle": "右前",
                "evidence": "/root/backpack_dashboard/backend/detect_jobs/TK-AI-C/pt0/dogcam_1.jpg"
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_alert 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "数量不一致要落一条告警: {contents:?}");
    assert!(
        contents[0].contains("数量核对不一致")
            && contents[0].contains("检查 3 个")
            && contents[0].contains("实际检出 2 个"),
        "告警内容要能看出检查数量与实际检出: {}",
        contents[0]
    );
    assert!(
        contents[0].contains("dogcam_1.jpg"),
        "证据图路径要带上，便于回溯: {}",
        contents[0]
    );
    assert!(
        contents[0].contains("摄像头 右前(cam1)"),
        "数量结论也要写清是哪一路拍到的（`plan_hit.found_cam`）: {}",
        contents[0]
    );
    // 文案里带 **1 基的 P 编号**（与路线编辑器同一口径），但**不能**写 0 基下标。
    // 航点名是操作员自己填的、删点后不会重编号，只写名字对不上「狗站在第几个点」
    // （现场 `TK-1203-29` 三个点里两个都叫「新航点 3」）。
    assert!(
        contents[0].contains("航点 P1「新航点 1」") && !contents[0].contains("航点 0"),
        "告警文案带 P 编号（`航点 P1「新航点 1」`），不带 0 基下标: {}",
        contents[0]
    );

    // 3) 同一窗口重复上报：不重复落告警
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-16 10:00:03",
            "payload": { "windowId": window_id, "expectCount": 3, "foundCount": 1 }
        })
        .to_string(),
    ))
    .await
    .expect("发送重复 ai_alert 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        alert_contents(&state).await.len(),
        1,
        "同一个窗口只该有一条数量告警"
    );

    // 任务时间线也要有这条结论
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("数量核对不一致")),
        "任务时间线应记录数量不一致: {events:?}"
    );
    // 时间线标题同理：带 1 基 P 编号，不写 0 基下标
    let titles = event_titles(&state).await;
    assert!(
        titles
            .iter()
            .any(|text| text == "AI 识别 · 航点 P1「新航点 1」"),
        "事件标题带 P 编号: {titles:?}"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 数量核对**一致** + 动作勾了 `notifyWhenCountOk`：客户端转发的 `ai_count` 只推
/// 一条企业微信回执，**不落告警、不建工单**（正常结论不该进处置列表）。
#[tokio::test]
async fn matched_count_notifies_wecom_without_alert_or_work_order() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企微就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(3),
    )
    .await;
    enable_notify_when_count_ok(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 1) 开窗：开关随 `ai_start` 下发给客户端（它据此把 `plan_hit.count_ok` 转成 ai_count）
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    assert_eq!(
        start["notifyWhenCountOk"], true,
        "「数量一致也通知」要下发给客户端: {start}"
    );
    let window_id = start["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 2) 板端判定数量一致 → 客户端转发 ai_count
    ws.send(Message::Text(ai_count(&window_id, &task_code).to_string()))
        .await
        .expect("发送 ai_count 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let notice = rx.try_recv().expect("数量一致要推一条企业微信回执");
    assert_eq!(
        notice.ref_type, "count",
        "推送记录里要能认出这是数量核对回执"
    );
    assert!(
        notice.title.contains("数量核对一致"),
        "标题要说清是一致: {}",
        notice.title
    );
    assert!(
        notice.fields.iter().any(|(name, value)| *name == "核对"
            && value.contains("检查 3 个")
            && value.contains("实际检出 3 个")),
        "卡片要带核对结论: {:?}",
        notice.fields
    );

    // 3) 不落告警、不建工单（这正是它不能走 `alert_created` 的原因）
    let contents = alert_contents(&state).await;
    assert!(contents.is_empty(), "数量一致不能落告警: {contents:?}");
    let orders: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_orders")
        .fetch_one(&state.db)
        .await
        .expect("查工单失败");
    assert_eq!(orders, 0, "数量一致不能建工单");

    // 4) 任务时间线留痕（现场回看时能看到「这轮核对上了」）
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("数量核对一致")),
        "任务时间线应记录数量一致: {events:?}"
    );

    // 5) 同一窗口重复上报只推一条（1 分钟去重窗）
    ws.send(Message::Text(ai_count(&window_id, &task_code).to_string()))
        .await
        .expect("发送重复 ai_count 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rx.try_recv().is_err(), "同一个窗口的数量一致回执只该有一条");

    state.ai_patrol.stop("用例结束").await;
}

/// 没勾「数量一致也通知」时，`ai_count` 一律忽略（默认行为不变：只报不一致）。
#[tokio::test]
async fn matched_count_stays_quiet_without_the_waypoint_switch() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企微就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(3),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(
        start["payload"]["notifyWhenCountOk"], false,
        "默认不下发「一致也通知」: {start}"
    );
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();
    ws.send(Message::Text(ai_count(&window_id, &task_code).to_string()))
        .await
        .expect("发送 ai_count 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(rx.try_recv().is_err(), "没开开关就不该发群消息");
    assert!(
        alert_contents(&state).await.is_empty(),
        "数量一致本来就不是告警"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 数量核对任务（`checkType=count`）只推「数量不一致」那一条。
///
/// 检出（`ai_detect`）是过程数据：一个航点检出 3 类目标就落 3 条告警 / 3 张工单 /
/// 3 条群消息，真正要处置的「检查 3 个、实际检出 2 个」反而被淹掉。所以数量任务的检出
/// 只进任务时间线留痕，**不落告警、不建工单、不推企业微信**。
#[tokio::test]
async fn count_task_detections_stay_out_of_alerts_and_wecom() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(2),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 1) 检出（带证据图也一样）：不落告警、不推群
    ws.send(Message::Text(
        detect_with_evidence(&window_id, "extinguisher", 0.91).to_string(),
    ))
    .await
    .expect("发送检出失败");
    assert!(
        tokio::time::timeout(Duration::from_millis(800), rx.recv())
            .await
            .is_err(),
        "数量任务的检出不该推企业微信"
    );
    assert_eq!(
        alert_count(&state).await,
        0,
        "数量任务的检出不该落告警（也就不会建工单）: {:?}",
        alert_contents(&state).await
    );
    // 但任务时间线仍要留痕：现场还得能追溯「这一轮到底认出了什么」
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("检出 extinguisher")),
        "检出要留在任务时间线里: {events:?}"
    );

    // 2) 板端判定数量不一致 → 这一条才是要处置的告警（照旧推群）
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-16 10:00:02",
            "payload": {
                "windowId": window_id,
                "taskCode": task_code,
                "planId": task_code,
                "pointIndex": 0,
                "expectCount": 2,
                "foundCount": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_alert 失败");
    let notice = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等数量告警入队超时")
        .expect("推送通道提前关闭");
    assert!(
        notice
            .body
            .as_deref()
            .unwrap_or_default()
            .contains("数量核对不一致"),
        "群里只该有数量不一致这一条: {notice:?}"
    );
    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "整个窗口只该有一条告警: {contents:?}");
    assert!(contents[0].contains("实际检出 1 个"), "{}", contents[0]);

    state.ai_patrol.stop("用例结束").await;
}

/// 数量任务：窗口正常到期却一个目标都没找到 = 数量不一致（0 ≠ N），
/// 也要落数量告警；存在性任务同等情形只算「没找到」，不告警。
#[tokio::test]
async fn count_task_reports_mismatch_when_window_expires_without_hits() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(2),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();
    assert_eq!(start["payload"]["checkType"], "count", "{start}");
    assert_eq!(start["payload"]["expectCount"], 2, "{start}");

    // 窗口到期、一条检出都没有
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 0,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(
        contents.len(),
        1,
        "数量任务未命中要落数量告警: {contents:?}"
    );
    assert!(
        contents[0].contains("数量核对不一致")
            && contents[0].contains("检查 2 个")
            && contents[0].contains("实际检出 0 个"),
        "告警要写清「一个都没找到」: {}",
        contents[0]
    );
    assert_eq!(state.ai_patrol.status().await["active"], false);
}

/// 2026-11-20 13:38 现场（TK-1112-11 PT2）：狗到点 13 s 后才第一次命中（置信度 0.91），
/// `dwell` 已满、平台刚收到「已离开航点」就摘了窗口并写下「检查 2 个，实际检出 0 个」；
/// 客户端 0.6 s 后送来的 `ai_alert`（`foundCount=1` + 证据图）被当成失效窗口丢掉 ——
/// 群里既拿到错的数量，也丢了一张命中帧（板端 `result.json` 写的是 `found_count: 1`）。
///
/// 关窗后的宽限期就是为这条缝加的：结论按板端给的 `foundCount` 落，不再凭空写 0。
#[tokio::test]
async fn late_count_alert_after_leaving_point_is_not_recorded_as_zero() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(2),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // dwell 4 s（「看够了」的判据 = 4 s）：狗停满就走，和现场一样
    ws.send(Message::Text(
        ai_point_with_dwell(&task_code, 4, false).to_string(),
    ))
    .await
    .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["checkType"], "count", "{start}");
    assert_eq!(start["payload"]["expectCount"], 2, "{start}");
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    tokio::time::sleep(Duration::from_millis(4300)).await;
    ws.send(Message::Text(
        task_progress(&task_code, "执行中", "patrol.returning").to_string(),
    ))
    .await
    .expect("发送离开航点失败");
    next_msg_type(&mut ws, "ai_stop").await;

    // 平台这一刻还不能下结论：客户端正在收尾（停识别 → 板端 `_plan_flush` → 扫盘）
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        alert_contents(&state).await.is_empty(),
        "关窗后不能立刻写「实际检出 0 个」: {:?}",
        alert_contents(&state).await
    );

    // 客户端把板端结论补上来：1 个命中（带图）+ 数量核对不一致 + 窗口结束
    ws.send(Message::Text(
        detect_with_evidence(&window_id, "extinguisher", 0.91).to_string(),
    ))
    .await
    .expect("发送检出失败");
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-20 13:38:04",
            "payload": {
                "windowId": window_id,
                "taskCode": task_code,
                "planId": task_code,
                "pointIndex": 0,
                "expectCount": 2,
                "foundCount": 1,
                "evidence": "/root/261113/backpack_dashboard/backend/detect_jobs/TK-1112-11/pt1/dogcam_20261120_133803.jpg"
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送数量告警失败");
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-20 13:38:04",
            "payload": {
                "windowId": window_id,
                "reason": "已离开航点",
                "hits": 1,
                "expired": false
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(
        contents.len(),
        1,
        "只该有一条数量告警（不能先来一条假的 0 个）: {contents:?}"
    );
    assert!(
        contents[0].contains("检查 2 个")
            && contents[0].contains("实际检出 1 个")
            && contents[0].contains("dogcam_20261120_133803.jpg"),
        "结论要按板端给的 foundCount 落，并带上证据路径: {}",
        contents[0]
    );
    assert_eq!(state.ai_patrol.status().await["active"], false);
}

/// 存在性任务：① 到期没找到不告警；② 误收到数量告警也不落库（不判数量）。
#[tokio::test]
async fn exist_task_never_judges_quantity() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["checkType"], "exist", "{start}");
    assert!(
        start["payload"]["expectCount"].is_null(),
        "存在性任务不该下发检查数量: {start}"
    );
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 即使客户端误报数量不一致，服务端也按「存在性任务不判数量」丢弃
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-16 10:00:02",
            "payload": { "windowId": window_id, "expectCount": 3, "foundCount": 1 }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_alert 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 到期仍未命中：存在性任务 = 没找到，不告警
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 0,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert!(
        contents.is_empty(),
        "存在性任务不该产生数量告警: {contents:?}"
    );
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("窗口结束")),
        "没找到也要在任务时间线留痕: {events:?}"
    );
}

/// 给已播种路线的第一个 AI 动作合并若干字段（模拟编辑器保存的新字段）。
async fn patch_first_ai_action(state: &AppState, patch: Value) {
    let raw: (Option<String>,) =
        sqlx::query_as("SELECT route_data FROM routes WHERE route_code = 'RT-AI-C'")
            .fetch_one(&state.db)
            .await
            .expect("读路线失败");
    let mut data: Value =
        serde_json::from_str(raw.0.as_deref().unwrap_or("{}")).expect("路线不是合法 JSON");
    if let Some(action) = data["points"][0]["actions"][0].as_object_mut()
        && let Some(fields) = patch.as_object()
    {
        for (key, value) in fields {
            action.insert(key.clone(), value.clone());
        }
    }
    sqlx::query("UPDATE routes SET route_data = ?1 WHERE route_code = 'RT-AI-C'")
        .bind(data.to_string())
        .execute(&state.db)
        .await
        .expect("更新路线失败");
}

/// 把已播种路线的 AI 动作改成「未检出也告警」（编辑器写 `alertWhenMissing`）。
///
/// 单独改 JSON 而不是给 `seed_ai_route` 加参数：那 9 个调用点都不需要这个开关。
async fn enable_alert_when_missing(state: &AppState) {
    let raw: (Option<String>,) =
        sqlx::query_as("SELECT route_data FROM routes WHERE route_code = 'RT-AI-C'")
            .fetch_one(&state.db)
            .await
            .expect("读路线失败");
    let mut data: Value =
        serde_json::from_str(raw.0.as_deref().unwrap_or("{}")).expect("路线不是合法 JSON");
    data["points"][0]["actions"][0]["alertWhenMissing"] = json!(true);
    sqlx::query("UPDATE routes SET route_data = ?1 WHERE route_code = 'RT-AI-C'")
        .bind(data.to_string())
        .execute(&state.db)
        .await
        .expect("更新路线失败");
}

/// 把 AI 动作改成「数量一致也通知」（编辑器写 `notifyWhenCountOk`）。
async fn enable_notify_when_count_ok(state: &AppState) {
    let raw: (Option<String>,) =
        sqlx::query_as("SELECT route_data FROM routes WHERE route_code = 'RT-AI-C'")
            .fetch_one(&state.db)
            .await
            .expect("读路线失败");
    let mut data: Value =
        serde_json::from_str(raw.0.as_deref().unwrap_or("{}")).expect("路线不是合法 JSON");
    data["points"][0]["actions"][0]["notifyWhenCountOk"] = json!(true);
    sqlx::query("UPDATE routes SET route_data = ?1 WHERE route_code = 'RT-AI-C'")
        .bind(data.to_string())
        .execute(&state.db)
        .await
        .expect("更新路线失败");
}

/// 客户端上报的「数量核对一致」（板端 `plan_hit.count_ok=true`）
fn ai_count(window_id: &str, task_code: &str) -> Value {
    json!({
        "msgType": "ai_count",
        "ts": "2026-11-16 10:00:02",
        "payload": {
            "windowId": window_id,
            "taskCode": task_code,
            "planId": task_code,
            "pointIndex": 0,
            "expectCount": 3,
            "foundCount": 3,
            "evidence": "/root/backpack_dashboard/backend/detect_jobs/TK-AI-C/pt0/dogcam_1.jpg"
        }
    })
}

/// `exist` + `alertWhenMissing`：窗口正常到期、一个目标都没找到 → 落「未检出」告警。
///
/// 这是 `exist` 缺的那半边语义（「灭火器不见了」）：不加开关时 `exist` 只在**检出**时
/// 告警，缺了只能靠 `count` + `expectCount`。
#[tokio::test]
async fn exist_with_alert_when_missing_reports_when_nothing_found() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    enable_alert_when_missing(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 窗口正常到期，一条检出都没有
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 0,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "未检出也要告警: {contents:?}");
    assert!(
        contents[0].contains("AI 识别未检出")
            && contents[0].contains("新航点 1")
            && contents[0].contains("extinguisher")
            && contents[0].contains("firextinguisher"),
        "告警要写清是哪个航点、找的是什么: {}",
        contents[0]
    );
    // 结构化去重键：同一航点的「未检出」跨轮巡检都算同一件事
    let key: Option<String> =
        sqlx::query_scalar("SELECT dedup_key FROM alerts WHERE content LIKE 'AI 识别未检出%'")
            .fetch_one(&state.db)
            .await
            .expect("查去重键失败");
    assert_eq!(key.as_deref(), Some("ai:RD-AI-1:TK-AI-C:0:missing"));

    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("AI 识别未检出")),
        "未检出也要进任务时间线: {events:?}"
    );
}

/// 没打开 `alertWhenMissing` 时，`exist` 到期没找到**不**告警（默认行为不变）。
#[tokio::test]
async fn exist_without_alert_when_missing_stays_quiet() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 0,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert!(contents.is_empty(), "没开开关就不该告警: {contents:?}");
}

/// 被任务结束/新航点打断（`expired=false`）时不算「未检出」：狗可能还没看够。
#[tokio::test]
async fn interrupted_window_does_not_report_missing() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    enable_alert_when_missing(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:00:20",
            "payload": {
                "windowId": window_id,
                "reason": "任务结束 / 被新航点顶替",
                "hits": 0,
                "expired": false
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert!(contents.is_empty(), "被打断的窗口不记账: {contents:?}");
}

/// 现场形态：狗停满 `dwell` 就走，平台先收到「已离开航点」把窗口摘掉，
/// 客户端随后的 `ai_end` 已经找不到窗口 —— 「没找到也告警」不能因此丢掉。
///
/// 2026-11-18 办公室巡检 pt1「垃圾桶溢出」就是这么漏的：航点停 65 s、窗口 68 s，
/// 窗口永远差几秒到期，「AI 识别未检出」一次都没报出来。
#[tokio::test]
async fn leaving_the_point_after_full_dwell_reports_missing() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    enable_alert_when_missing(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 判据 = dwell.max(4) = 4 s：等到狗「停满」再让它走
    ws.send(Message::Text(
        ai_point_with_dwell(&task_code, 4, false).to_string(),
    ))
    .await
    .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert!(
        start["payload"]["windowId"].as_str().is_some(),
        "ai_start 必须带 windowId: {start}"
    );
    assert_eq!(start["payload"]["secs"], 12, "窗口还是 dwell + 8: {start}");
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    tokio::time::sleep(Duration::from_millis(4300)).await;
    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-16 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "执行中",
                "progress": 50,
                "pointIndex": 0,
                "stage": "patrol.navigating",
                "totalPoints": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送导航阶段失败");

    // 窗口被平台「下班」了，但「看够了」的结论还要结算 —— 只不过要等客户端说完话
    let stop = next_msg_type(&mut ws, "ai_stop").await;
    assert!(
        stop["payload"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("离开"),
        "ai_stop 要说明是离开航点: {stop}"
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        alert_contents(&state).await.is_empty(),
        "关窗那一刻还没收到客户端回报，不能先写「未检出」: {:?}",
        alert_contents(&state).await
    );
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:05",
            "payload": {
                "windowId": window_id,
                "reason": "已离开航点",
                "hits": 0,
                "expired": false
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "停满了没找到，也要告警: {contents:?}");
    assert!(
        contents[0].contains("AI 识别未检出") && contents[0].contains("extinguisher"),
        "告警要写清找的是什么: {}",
        contents[0]
    );
}

/// 没停够 `dwell` 就走了（任务被中止 / 狗提前离开）：狗还没看够，不能报「未检出」。
#[tokio::test]
async fn leaving_the_point_early_stays_quiet() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    enable_alert_when_missing(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // dwell 20 s，却只看几百毫秒就走了
    ws.send(Message::Text(
        ai_point_with_dwell(&task_code, 20, false).to_string(),
    ))
    .await
    .expect("发送 ai_point 失败");
    next_msg_type(&mut ws, "ai_start").await;

    // 提前离开：dwell 20 s，实际只有几百毫秒
    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-16 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "执行中",
                "progress": 50,
                "pointIndex": 0,
                "stage": "patrol.navigating",
                "totalPoints": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送导航阶段失败");
    next_msg_type(&mut ws, "ai_stop").await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    let contents = alert_contents(&state).await;
    assert!(contents.is_empty(), "没看够就不算「未检出」: {contents:?}");
}

/// `alertOn=missing`（未检出才告警）+ `notifyWhenOk`：检出目标**不告警/不建单**，
/// 窗口收尾只推一条「未触发告警」企业微信回执 + 任务时间线。
#[tokio::test]
async fn exist_alert_on_missing_hit_stays_out_of_alerts_and_notifies_normal() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企微就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    patch_first_ai_action(
        &state,
        json!({ "alertOn": "missing", "notifyWhenOk": true }),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    assert_eq!(
        start["alertOn"], "missing",
        "新字段要下发给客户端 / 泵: {start}"
    );
    assert_eq!(start["notifyWhenOk"], true, "{start}");
    assert_eq!(start["alertWhenMissing"], true, "老客户端兼容字段: {start}");
    assert_eq!(start["models"][0]["alertOn"], "missing", "{start}");
    assert_eq!(start["models"][0]["notifyWhenOk"], true, "{start}");
    let window_id = start["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 命中：`missing` 模式下这是「正常」（目标存在），不能落告警
    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.9).to_string(),
    ))
    .await
    .expect("发送 ai_detect 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        alert_contents(&state).await.is_empty(),
        "未检出才告警的任务，命中不能落告警: {:?}",
        alert_contents(&state).await
    );
    assert!(rx.try_recv().is_err(), "命中后窗口还没结算，先不发正常回执");

    // 窗口收尾：只推一条正常回执，不落告警、不建工单
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 1,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let notice = rx.try_recv().expect("未触发告警要推一条企业微信回执");
    assert_eq!(notice.ref_type, "exist", "推送里要能认出是存在性任务回执");
    assert!(
        notice.title.contains("未触发告警"),
        "标题要说清未触发告警: {}",
        notice.title
    );
    assert!(
        notice
            .fields
            .iter()
            .any(|(name, value)| *name == "告警条件" && value.contains("未检出时告警")),
        "卡片要写清配的是哪种告警条件: {:?}",
        notice.fields
    );
    assert!(
        notice
            .fields
            .iter()
            .any(|(name, value)| *name == "识别结果" && value.contains("检出")),
        "卡片要写清本轮结果: {:?}",
        notice.fields
    );
    assert!(
        alert_contents(&state).await.is_empty(),
        "正常回执不能落告警"
    );
    let orders: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_orders")
        .fetch_one(&state.db)
        .await
        .expect("查工单失败");
    assert_eq!(orders, 0, "正常回执不能建工单");
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("AI 识别未触发告警")),
        "任务时间线要留正常回执: {events:?}"
    );
    assert!(
        events.iter().any(|text| text.contains("检出 extinguisher")),
        "命中本身仍要写任务时间线: {events:?}"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// `alertOn=present`（默认，检出才告警）+ `notifyWhenOk`：看满停留仍零检出
/// （未触发告警）→ 只推一条正常回执，不落告警、不建工单。
#[tokio::test]
async fn exist_alert_on_present_notifies_when_nothing_found() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企微就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    patch_first_ai_action(
        &state,
        json!({ "alertOn": "present", "notifyWhenOk": true }),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();
    assert_eq!(start["payload"]["alertOn"], "present");
    assert_eq!(start["payload"]["notifyWhenOk"], true);

    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 0,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    let notice = rx.try_recv().expect("未触发告警要推一条企业微信回执");
    assert_eq!(notice.ref_type, "exist");
    assert!(notice.title.contains("未触发告警"), "{}", notice.title);
    assert!(
        notice
            .fields
            .iter()
            .any(|(name, value)| *name == "告警条件" && value.contains("检出时告警")),
        "卡片要写清配的是哪种告警条件: {:?}",
        notice.fields
    );
    assert!(
        notice
            .fields
            .iter()
            .any(|(name, value)| *name == "识别结果" && value.contains("未检出")),
        "卡片要写清本轮零检出: {:?}",
        notice.fields
    );
    assert!(alert_contents(&state).await.is_empty(), "零检出不是告警");
    let orders: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_orders")
        .fetch_one(&state.db)
        .await
        .expect("查工单失败");
    assert_eq!(orders, 0, "正常回执不能建工单");
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("AI 识别未触发告警")),
        "任务时间线要留正常回执: {events:?}"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 老字段 `alertWhenMissing=true` 现在映射为 `alertOn=missing`：
/// 命中不再落告警（只写时间线），避免「灭火器好好在那儿也每轮建单」。
#[tokio::test]
async fn legacy_alert_when_missing_only_alerts_when_missing() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    enable_alert_when_missing(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.9).to_string(),
    ))
    .await
    .expect("发送 ai_detect 失败");
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-16 10:01:48",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（108s）",
                "hits": 1,
                "expired": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    assert!(
        alert_contents(&state).await.is_empty(),
        "老字段映射为 missing 后，命中只写任务时间线: {:?}",
        alert_contents(&state).await
    );
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("检出 extinguisher")),
        "命中不能连时间线都丢: {events:?}"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 同一航点同一类别的 AI 问题，跨轮巡检只挂**一张**在办工单。
///
/// 老行为按「设备号 + 告警内容前 60 字」比标题，而 AI 内容里带置信度（0.41 → 0.77），
/// 标题一变就新建一张单，一轮巡检攒一张。现在按 `dedup_key` 比。
#[tokio::test]
async fn same_ai_problem_across_patrols_reuses_one_work_order() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 两轮巡检：同一航点、同一类别、不同置信度（= 不同的告警内容/标题）
    for conf in [0.41_f64, 0.77_f64] {
        ws.send(Message::Text(ai_point(&task_code, false).to_string()))
            .await
            .expect("发送 ai_point 失败");
        let start = next_msg_type(&mut ws, "ai_start").await;
        let window_id = start["payload"]["windowId"]
            .as_str()
            .expect("ai_start 必须带 windowId")
            .to_string();
        ws.send(Message::Text(
            detect(&window_id, "extinguisher", conf).to_string(),
        ))
        .await
        .expect("发送检出失败");
        tokio::time::sleep(Duration::from_millis(300)).await;
        ws.send(Message::Text(
            json!({
                "msgType": "ai_end",
                "ts": "2026-11-16 10:01:48",
                "payload": { "windowId": window_id, "reason": "窗口到期（108s）", "hits": 1 }
            })
            .to_string(),
        ))
        .await
        .expect("发送 ai_end 失败");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 2, "两轮各一条告警: {contents:?}");
    let key: Option<String> =
        sqlx::query_scalar("SELECT dedup_key FROM alerts WHERE content LIKE 'AI 识别%' LIMIT 1")
            .fetch_one(&state.db)
            .await
            .expect("查去重键失败");
    assert_eq!(key.as_deref(), Some("ai:RD-AI-1:TK-AI-C:0:extinguisher"));

    // 关键：两张告警挂的是同一张工单（标题不同也不会各建一张）
    let orders: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM work_orders WHERE source = '告警自动派单' AND dedup_key IS NOT NULL",
    )
    .fetch_one(&state.db)
    .await
    .expect("查工单失败");
    assert_eq!(orders, 1, "同一问题只能有一张在办工单");
    let assigned: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT work_order_id FROM alerts WHERE content LIKE 'AI 识别%' ORDER BY id",
    )
    .fetch_all(&state.db)
    .await
    .expect("查派单结果失败");
    assert_eq!(assigned.len(), 2);
    assert!(assigned[0].is_some(), "第一条告警应自动派单: {assigned:?}");
    assert_eq!(
        assigned[0], assigned[1],
        "两条告警应挂同一张单: {assigned:?}"
    );
}

/// 检出告警也要证据图（存在性任务 `exist`：灭火器「在」就告警那一类）：
/// 客户端把命中帧（板端路径 + base64）随 `ai_detect` 带上来，
/// 服务端校验后作为**卡片之后的第二条**消息入队（`msgtype=image`），
/// 告警正文（DB）里也留一份路径给现场 ssh 复核，**但群卡片正文不带**（图就在后面）。
#[tokio::test]
async fn hit_alert_carries_the_relayed_evidence_image() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    ws.send(Message::Text(
        detect_with_evidence(&window_id, "extinguisher", 0.64).to_string(),
    ))
    .await
    .expect("发送带证据图的检出失败");

    // 卡片先入队（图片是消费端在正文之后补发的第二条 HTTP 消息）
    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Some(notice) if notice.image.is_some() => return notice,
                Some(_) => continue,
                None => panic!("推送通道提前关闭"),
            }
        }
    })
    .await
    .expect("等带图告警入队超时");
    let image = notice.image.expect("检出告警应带证据图");
    assert_eq!(image.base64, JPEG_BASE64, "base64 不能带换行/空格");
    assert_eq!(image.md5, JPEG_MD5, "md5 算的是 base64 之前的字节");

    // 群里那张卡片**不带**板端路径：图紧跟在后，路径只是噪音
    let body = notice.body.clone().expect("卡片应有正文");
    assert!(
        !body.contains("证据") && !body.contains("dogcam_1.jpg"),
        "企业微信正文不该再写证据路径: {body}"
    );

    // 告警正文（DB）里照旧带板端路径（告警中心 / 工单详情回头能看）
    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "{contents:?}");
    assert!(
        contents[0].contains("（证据：") && contents[0].contains("dogcam_1.jpg"),
        "告警正文要留证据图路径: {}",
        contents[0]
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 平台侧留档 + 工单详情可看：客户端随检出上报的证据图不只发企业微信，
/// 还要落到 `<alert_evidence_dir>/<alert_id>/`，`GET /api/workorders/{id}` 的
/// `alerts[].evidence` 要带出来，文件接口能取到原图；删除告警时文件一并收掉。
#[tokio::test]
async fn alert_evidence_is_stored_and_served_in_work_order_detail() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    ws.send(Message::Text(
        detect_with_evidence(&window_id, "extinguisher", 0.64).to_string(),
    ))
    .await
    .expect("发送带证据图的检出失败");

    // WS 处理是异步的：等告警 + 证据图都落库
    let (alert_id, order_id, evidence_id) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let row: Option<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
                "SELECT a.id, a.work_order_id, e.id
                       FROM alerts a
                       LEFT JOIN alert_evidence e ON e.alert_id = a.id
                      WHERE a.content LIKE 'AI 识别%'
                      ORDER BY a.id DESC LIMIT 1",
            )
            .fetch_optional(&state.db)
            .await
            .expect("查告警与证据图失败");
            if let Some((alert_id, Some(order_id), Some(evidence_id))) = row {
                return (alert_id, order_id, evidence_id);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("等证据图留档超时");

    let (label, source_path, file_path, file_size, mime): (
        Option<String>,
        Option<String>,
        String,
        i64,
        String,
    ) = sqlx::query_as(
        "SELECT label, source_path, file_path, file_size, mime
           FROM alert_evidence WHERE id = ?1",
    )
    .bind(evidence_id)
    .fetch_one(&state.db)
    .await
    .expect("读证据图记录失败");
    assert_eq!(label.as_deref(), Some("extinguisher"));
    assert!(
        source_path
            .as_deref()
            .is_some_and(|path| path.contains("dogcam_1.jpg")),
        "板端原始路径应保留用于展示: {source_path:?}"
    );
    assert_eq!(mime, "image/jpeg");
    use base64::Engine as _;
    let expected = base64::engine::general_purpose::STANDARD
        .decode(JPEG_BASE64)
        .expect("样本图 base64 非法");
    assert_eq!(file_size as usize, expected.len());
    let disk_path = state.config.alert_evidence_dir.join(&file_path);
    let disk = tokio::fs::read(&disk_path).await.expect("证据图文件应落盘");
    assert_eq!(disk, expected, "落盘字节应与上报的图片一致");

    // 工单详情接口把证据图元数据带给前端
    let http = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let login: Value = http
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "admin", "password": "admin123"}))
        .send()
        .await
        .expect("登录请求失败")
        .json()
        .await
        .expect("登录响应不是 JSON");
    let token = login["data"]["token"].as_str().expect("登录应回 token");
    let detail: Value = http
        .get(format!("{base}/api/workorders/{order_id}"))
        .bearer_auth(token)
        .send()
        .await
        .expect("取工单详情失败")
        .json()
        .await
        .expect("工单详情不是 JSON");
    let alert = detail["data"]["alerts"]
        .as_array()
        .expect("alerts 应为数组")
        .iter()
        .find(|item| item["id"].as_i64() == Some(alert_id))
        .expect("工单详情应包含关联告警");
    let evidence = alert["evidence"]
        .as_array()
        .expect("关联告警应带 evidence 数组");
    assert_eq!(evidence.len(), 1, "{evidence:?}");
    assert_eq!(evidence[0]["id"].as_i64(), Some(evidence_id));
    assert_eq!(evidence[0]["label"].as_str(), Some("extinguisher"));
    assert_eq!(evidence[0]["fileName"].as_str(), Some("dogcam_1.jpg"));

    // 文件接口按 Blob 返回原图
    let response = http
        .get(format!("{base}/api/alerts/evidence/{evidence_id}/file"))
        .bearer_auth(token)
        .send()
        .await
        .expect("取证据图失败");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("image/jpeg")
    );
    let bytes = response.bytes().await.expect("读证据图字节失败");
    assert_eq!(bytes.as_ref(), expected.as_slice());

    // 删除告警：数据库行随外键删掉，磁盘文件也一起收
    let response = http
        .delete(format!("{base}/api/alerts/{alert_id}"))
        .bearer_auth(token)
        .send()
        .await
        .expect("删除告警失败");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alert_evidence WHERE id = ?1")
        .bind(evidence_id)
        .fetch_one(&state.db)
        .await
        .expect("查证据图记录失败");
    assert_eq!(left, 0, "删除告警应级联删掉证据图行");
    assert!(!disk_path.exists(), "删除告警应删掉证据图文件");

    state.ai_patrol.stop("用例结束").await;
}

/// 「卡片已发、图晚到」补发一张图（2026-11-18 19:35 现场回归）：
/// 板端只命中一帧、采样（连采 3 帧）一直没跑完，`plan_hit` 到窗口收尾
/// `_plan_flush` 才发；客户端 8s 兜底先把卡片发了，停识别扫到图后单独报 `ai_evidence`。
/// 服务端这时**只补一张 `msgtype=image`**，不重发卡片、不新建告警。
#[tokio::test]
async fn late_evidence_is_pushed_as_an_image_only_message() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 检出没带图（客户端当时还没拿到命中帧；阈值 0.35，0.42 能过）
    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.42).to_string(),
    ))
    .await
    .expect("发送检出失败");
    let card = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等告警入队超时")
        .expect("推送通道提前关闭");
    assert!(card.image.is_none(), "这条卡片本来就没有图: {card:?}");
    assert!(!card.image_only, "卡片不是「只发图」");
    assert_eq!(alert_count(&state).await, 1, "先落一条检出告警");

    // 窗口收尾补发命中帧：只补图
    ws.send(Message::Text(late_evidence(&window_id).to_string()))
        .await
        .expect("发送 ai_evidence 失败");
    let follow = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Some(notice) if notice.image.is_some() => return notice,
                Some(_) => continue,
                None => panic!("推送通道提前关闭"),
            }
        }
    })
    .await
    .expect("等补发的图片入队超时");
    assert!(follow.image_only, "补发的是「只发图」消息，不能重发卡片");
    assert_eq!(follow.title, "", "只发图的消息不该有卡片标题");
    let image = follow.image.expect("补发消息必须带图");
    assert_eq!(image.base64, JPEG_BASE64);
    assert_eq!(image.md5, JPEG_MD5);
    assert_eq!(
        alert_count(&state).await,
        1,
        "补图不能重复落告警（群里会以为是第二条）"
    );
    // 晚到的图也要留档到平台，工单详情才能看到
    let (stored, source): (i64, Option<String>) =
        sqlx::query_as("SELECT COUNT(*), MAX(source_path) FROM alert_evidence")
            .fetch_one(&state.db)
            .await
            .expect("查证据图留档失败");
    assert_eq!(stored, 1, "晚到的证据图应留档一条");
    assert!(
        source
            .as_deref()
            .is_some_and(|path| path.contains("dogcam_20261118_193557.jpg")),
        "应保留晚到图的板端路径: {source:?}"
    );

    // 重复补发要被吃掉（同一窗口只补一张）
    ws.send(Message::Text(late_evidence(&window_id).to_string()))
        .await
        .expect("发送重复 ai_evidence 失败");
    assert!(
        tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .is_err(),
        "重复补发不该再入队"
    );
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alert_evidence")
        .fetch_one(&state.db)
        .await
        .expect("查证据图留档失败");
    assert_eq!(stored, 1, "重复补发不能重复留档");

    state.ai_patrol.stop("用例结束").await;
}

/// 等一条「只发图」的补发消息（跳过卡片）。
async fn next_image_notice(
    rx: &mut tokio::sync::mpsc::Receiver<robodog_ops_server::alert::notify::Notice>,
) -> robodog_ops_server::alert::notify::Notice {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Some(notice) if notice.image.is_some() => return notice,
                Some(_) => continue,
                None => panic!("推送通道提前关闭"),
            }
        }
    })
    .await
    .expect("等补发的图片入队超时")
}

/// 按内容找一条 AI 告警的告警码（补图该挂到哪条上就靠它断言）
async fn ai_alert_code(state: &AppState, label: &str) -> String {
    sqlx::query_scalar::<_, String>(
        "SELECT alert_code FROM alerts WHERE content LIKE ?1 ORDER BY id DESC LIMIT 1",
    )
    .bind(format!("%{label}%"))
    .fetch_one(&state.db)
    .await
    .unwrap_or_else(|error| panic!("{label} 告警应已落库: {error}"))
}

/// 一个窗口里两类检出都「先卡片、后补图」（航段窗口最常见）：`ai_evidence` 必须按
/// `label` 挂到**对应那条**告警上，而不是「本窗口最近一条还没带图的」。
///
/// 2026-12-03 现场 AL-1715 / AL-1716（导航模式 航段 1→2）：航段中途先后检出
/// `fire_extinguisher`（0.81）与 `trash_bin`（0.79），两条企业微信的图一模一样。
/// 板端（按类别各写一张）+ 客户端（按类别取图）+ 这里（按类别认领）三处缺一不可：
/// 补图挂错告警的话，卡片和图对不上号，排查时比「没图」更坑。
#[tokio::test]
async fn late_evidence_lands_on_the_alert_of_its_own_label() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["fire_extinguisher", "trash_bin"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 两条检出都没带图（板端还在采样 / 航段窗口里图还没落盘）→ 两张卡片先发出去
    for label in ["fire_extinguisher", "trash_bin"] {
        ws.send(Message::Text(detect(&window_id, label, 0.5).to_string()))
            .await
            .expect("发送检出失败");
        let card = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("等告警入队超时")
            .expect("推送通道提前关闭");
        assert!(card.image.is_none(), "这条卡片本来就没有图: {card:?}");
    }
    let fire_code = ai_alert_code(&state, "fire_extinguisher").await;
    let trash_code = ai_alert_code(&state, "trash_bin").await;

    // 故意先补「第一类」的图：老代码按「最近一条还没带图的」认领，会挂到垃圾桶那条上
    ws.send(Message::Text(
        late_evidence_for_label(&window_id, "fire_extinguisher").to_string(),
    ))
    .await
    .expect("发送 ai_evidence 失败");
    let fire_image = next_image_notice(&mut rx).await;
    assert_eq!(
        fire_image.dedupe_key,
        format!("alert-image:{fire_code}"),
        "灭火器那张图得挂在灭火器那条告警上"
    );

    ws.send(Message::Text(
        late_evidence_for_label(&window_id, "trash_bin").to_string(),
    ))
    .await
    .expect("发送 ai_evidence 失败");
    let trash_image = next_image_notice(&mut rx).await;
    assert_eq!(
        trash_image.dedupe_key,
        format!("alert-image:{trash_code}"),
        "垃圾桶那张图得挂在垃圾桶那条告警上"
    );

    // 类别对不上（老客户端 / 传错）就不补：宁可少一张图，也不能挂到别人头上
    ws.send(Message::Text(
        late_evidence_for_label(&window_id, "polar_bear").to_string(),
    ))
    .await
    .expect("发送 ai_evidence 失败");
    assert!(
        tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .is_err(),
        "类别对不上的图不该再入队"
    );
    assert_eq!(alert_count(&state).await, 2, "补图不能重复落告警");

    state.ai_patrol.stop("用例结束").await;
}

/// 现场常态：平台收到「已离开航点」先摘窗口并下发 `ai_stop`，客户端**才**开始收尾
/// （停识别 → 板端 `_plan_flush` 落盘 → 扫盘 → `ai_evidence`）。
///
/// 所以证据图永远落在「窗口已关」之后，只认 `active` 窗口会把每张晚到的图都丢掉
/// ——2026-11-18 21:34 办公室巡检 pt1「Trash over flow」卡片发了、图没发。
#[tokio::test]
async fn late_evidence_after_window_closed_is_still_pushed() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    // 1) 检出没带图（板端还在连采帧画框）→ 先发卡片
    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.42).to_string(),
    ))
    .await
    .expect("发送检出失败");
    let card = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等告警入队超时")
        .expect("推送通道提前关闭");
    assert!(card.image.is_none(), "这条卡片本来就没有图: {card:?}");

    // 2) 狗走了：平台摘窗口 + 下发 ai_stop（客户端收到后才开始扫盘）
    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-16 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "执行中",
                "progress": 50,
                "pointIndex": 0,
                "stage": "patrol.navigating",
                "totalPoints": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送导航阶段失败");
    next_msg_type(&mut ws, "ai_stop").await;
    // 窗口已进入收尾宽限（`closing`）：不再接受新的一轮，但迟到的结论/图仍要认领
    let status = state.ai_patrol.status().await;
    assert_eq!(
        status["closing"].as_str().map(|s| s.contains("离开")),
        Some(true),
        "窗口已收尾：这正是补图容易丢的那一刻: {status}"
    );

    // 3) 图才落盘：`ai_evidence` 晚到，仍然要补出去
    ws.send(Message::Text(late_evidence(&window_id).to_string()))
        .await
        .expect("发送 ai_evidence 失败");
    let follow = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Some(notice) if notice.image.is_some() => return notice,
                Some(_) => continue,
                None => panic!("推送通道提前关闭"),
            }
        }
    })
    .await
    .expect("窗口已关也要能补图，等入队超时");
    assert!(follow.image_only, "补发的是「只发图」消息，不能重发卡片");
    assert_eq!(
        alert_count(&state).await,
        1,
        "补图不能重复落告警（群里会以为是第二条）"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 客户端上报的进度帧（取消 = `status: "异常"` + `stage: patrol.navigating`）
fn task_progress(task_code: &str, status: &str, stage: &str) -> Value {
    json!({
        "msgType": "task_progress",
        "ts": "2026-11-19 11:09:09",
        "payload": {
            "taskCode": task_code,
            "status": status,
            "progress": if status == "异常" { 100 } else { 0 },
            "pointIndex": 0,
            "waypointIndex": 0,
            "stage": stage,
            "totalPoints": 1
        }
    })
}

/// 等平台把某个状态**真正写进库**再继续。
///
/// `gateway::handle_task_progress` 的顺序是「先让 `ai_patrol` 处理（可能立刻下发
/// `ai_stop`）、再 `UPDATE tasks`」。所以测试收到 `ai_stop` 时，那条 UPDATE 可能还在
/// 路上：这时直接改库，会被它覆盖回「异常」，后续告警就被判成「不在执行计划期间」
/// 而不进群 —— 4 路并行跑时约 1/3 概率命中（2026-11 本机复现，单跑从不失败）。
async fn wait_for_task_status(state: &AppState, task_code: &str, expected: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let status: Option<String> =
            sqlx::query_scalar("SELECT task_status FROM tasks WHERE task_code = ?1")
                .bind(task_code)
                .fetch_optional(&state.db)
                .await
                .expect("查任务状态失败");
        if status.as_deref() == Some(expected) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "等任务 {task_code} 变成「{expected}」超时，当前 {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 取下一条**告警**消息（取消任务本身会先入队一条 `task:` 任务异常通知，跳过）
async fn next_alert_notice(
    rx: &mut tokio::sync::mpsc::Receiver<robodog_ops_server::alert::notify::Notice>,
) -> robodog_ops_server::alert::notify::Notice {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match rx.recv().await {
                Some(notice) if notice.ref_type == "alert" => return notice,
                Some(_) => continue,
                None => panic!("推送通道提前关闭"),
            }
        }
    })
    .await
    .expect("等告警入队超时")
}

/// 2026-11-19 现场回归：**取消后重跑，AI 命中照样进群**。
///
/// 那天 TK-1112-11 在 11:09:09 被取消、11:09:20 重新下发，11:09:44 / 11:10:09
/// 两个航点都命中了（AL-879/880/881 都已入库、还挂回了原工单 52/57/58），但
/// `notifications` 一条都没有：上一轮在 11:05:38 / 11:06:06 刚推过同一个问题，
/// 跟单消息共用 `alert-repeat:<工单>` 这个 5 分钟去重键 → 第二轮被静默合并，
/// 群里看着就是「重跑后 AI 没上报」。
///
/// 现在 AI 告警按 `ai:<设备>:<任务>:<航点>:<类别>` + 1 分钟推：「同一分钟内的重复
/// 上报」合并（防抖），跨轮次（几分钟一轮、取消后重跑）照推。这里用「重跑时走到
/// 另一个 AI 航点」验证推送通道没被上一轮的键锁死；同一航点 4 分钟后再命中的
/// 时间维度由 `notify::tests::ai_hit_window_lets_the_next_round_through` 钉住。
#[tokio::test]
async fn restart_after_cancel_still_pushes_the_next_round() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // ① 第一轮：航点 0 到点开窗 + 检出 → 告警入库 + 入队一条推送
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let first = next_msg_type(&mut ws, "ai_start").await;
    let first_window = first["payload"]["windowId"].as_str().unwrap().to_string();
    ws.send(Message::Text(
        detect(&first_window, "extinguisher", 0.92).to_string(),
    ))
    .await
    .expect("发送检出失败");
    let first_notice = next_alert_notice(&mut rx).await;
    assert_eq!(
        first_notice.dedupe_key, "ai:RD-AI-1:TK-AI-C:0:extinguisher",
        "AI 告警按结构化键推，不能跟设备故障共用 alert-repeat:<工单>"
    );
    assert_eq!(
        first_notice.dedupe_window,
        Some(Duration::from_secs(60)),
        "AI 告警的去重窗口是 1 分钟"
    );

    // ② 取消任务：窗口关掉 + 下发 ai_stop
    ws.send(Message::Text(
        task_progress(&task_code, "异常", "patrol.navigating").to_string(),
    ))
    .await
    .expect("发送取消失败");
    next_msg_type(&mut ws, "ai_stop").await;

    // ③ 重新下发（`push_task_dispatch` 会把任务切回执行中）
    //
    // 先等平台把「异常」落库：`ai_stop` 是在 `UPDATE tasks` **之前**发的（见
    // `gateway::handle_task_progress` 的顺序），不等就可能被那条 UPDATE 覆盖回去。
    wait_for_task_status(&state, &task_code, "异常").await;
    sqlx::query("UPDATE tasks SET task_status = '执行中', progress = 0 WHERE task_code = ?1")
        .bind(&task_code)
        .execute(&state.db)
        .await
        .expect("把任务切回执行中失败");

    // ④ 重跑后走到**另一个** AI 航点（航点 1）：必须重新开窗、重新进群
    let mut point = ai_point(&task_code, false);
    point["payload"]["pointIndex"] = json!(1);
    point["payload"]["pointName"] = json!("新航点 2");
    ws.send(Message::Text(point.to_string()))
        .await
        .expect("发送第二次 ai_point 失败");
    let second = next_msg_type(&mut ws, "ai_start").await;
    let second_window = second["payload"]["windowId"].as_str().unwrap().to_string();
    assert_ne!(first_window, second_window, "新窗口要有新的 windowId");
    ws.send(Message::Text(
        detect(&second_window, "extinguisher", 0.93).to_string(),
    ))
    .await
    .expect("发送第二次检出失败");
    // 取消那一步会先入队一条「任务异常」通知，这里只等告警消息
    let second_notice = next_alert_notice(&mut rx).await;
    assert_eq!(
        second_notice.dedupe_key, "ai:RD-AI-1:TK-AI-C:1:extinguisher",
        "重跑后的 AI 命中按自己的结构化键推（不能沿用上一轮已推过的键）"
    );

    // ⑤ 同一航点一分钟内再命中：告警照常入库，只是不再推第二条（防抖）
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-19 11:10:20",
            "payload": { "windowId": second_window, "reason": "已离开航点", "hits": 1 }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送第三次 ai_point 失败");
    let third = next_msg_type(&mut ws, "ai_start").await;
    let third_window = third["payload"]["windowId"].as_str().unwrap().to_string();
    ws.send(Message::Text(
        detect(&third_window, "extinguisher", 0.94).to_string(),
    ))
    .await
    .expect("发送第三次检出失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        alert_count(&state).await,
        3,
        "三轮都要落告警: {:?}",
        alert_contents(&state).await
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 证据图进了企业微信群之后，服务端在**已有的设备 WS 链路**上下发 `ai_cleanup`：
/// 存证在板端磁盘（`detect_jobs/<计划>/pt<n>/` 的画框 JPG + `result.json`），
/// 平台读不到也删不掉，只有与 Agent 同机的客户端能动手。
///
/// 删除不可逆，所以只在**图片真的进群**之后才发：这条用例把 webhook 指向本机假企微，
/// 走真的 `Notifier::enqueue → 消费端 → deliver → msgtype=image` 链路。
#[tokio::test]
async fn pushed_evidence_image_triggers_board_cleanup() {
    let (wecom_port, hits) = spawn_fake_wecom(false).await;
    let (state, _temp) =
        state_with_live_wecom("client", format!("http://127.0.0.1:{wecom_port}/send")).await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    ws.send(Message::Text(
        detect_with_evidence(&window_id, "extinguisher", 0.64).to_string(),
    ))
    .await
    .expect("发送带证据图的检出失败");

    let cleanup = next_msg_type(&mut ws, "ai_cleanup").await;
    assert_eq!(
        cleanup["payload"]["planId"].as_str(),
        Some(task_code.as_str()),
        "计划 id 就是业务任务号（板端拿它建 `detect_jobs/<计划>/`）"
    );
    assert_eq!(
        cleanup["payload"]["pointIndex"].as_i64(),
        Some(0),
        "只删这个航点的目录"
    );
    assert!(
        hits.load(Ordering::Relaxed) >= 2,
        "卡片 + 图片两条都送到了企微才允许删存证"
    );

    state.ai_patrol.stop("用例结束").await;
}

/// 反例：卡片上没图（客户端当时还没扫到命中帧）→ 群里没有图，板端存证不能删。
///
/// 那种情况下客户端收尾时还会扫一次盘补图（`ai_evidence`），删早了那张图就没了。
#[tokio::test]
async fn alert_without_image_keeps_the_board_evidence() {
    let (wecom_port, hits) = spawn_fake_wecom(false).await;
    let (state, _temp) =
        state_with_live_wecom("client", format!("http://127.0.0.1:{wecom_port}/send")).await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();
    ws.send(Message::Text(
        detect(&window_id, "extinguisher", 0.42).to_string(),
    ))
    .await
    .expect("发送检出失败");

    // 卡片发出去了（假企微收到至少一条），但没有图 → 不能发清理指令
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while hits.load(Ordering::Relaxed) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(hits.load(Ordering::Relaxed), 1, "只有卡片一条消息");
    assert_no_msg(&mut ws, "ai_cleanup", Duration::from_millis(800)).await;

    state.ai_patrol.stop("用例结束").await;
}

/// 反例：图片那条被企微拒了（`errcode 93000`）→ 图没进群，板端存证必须留着，能人工补推。
#[tokio::test]
async fn rejected_evidence_image_keeps_the_board_evidence() {
    let (wecom_port, hits) = spawn_fake_wecom(true).await;
    let (state, _temp) =
        state_with_live_wecom("client", format!("http://127.0.0.1:{wecom_port}/send")).await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();
    ws.send(Message::Text(
        detect_with_evidence(&window_id, "extinguisher", 0.64).to_string(),
    ))
    .await
    .expect("发送带证据图的检出失败");

    // 卡片 + 图片两条都发过（图片被拒），但没有 ai_cleanup
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while hits.load(Ordering::Relaxed) < 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hits.load(Ordering::Relaxed) >= 2, "应尝试发过卡片 + 图片");
    assert_no_msg(&mut ws, "ai_cleanup", Duration::from_millis(800)).await;

    state.ai_patrol.stop("用例结束").await;
}

/// 插一条「航段带 AI 识别动作」的路线 + 一条引用它的任务。
///
/// 航段动作挂在 `legs[0]`（从 P1 出发那一段），任务类型 `count` + 检查 2 个：
/// 「到达下一个航点」时窗口关闭，结论（0 ≠ 2）必须还能落下来。
async fn seed_leg_ai_route(state: &AppState) -> String {
    let device: (i64, Option<i64>) = sqlx::query_as("SELECT id, park_id FROM devices LIMIT 1")
        .fetch_one(&state.db)
        .await
        .expect("播种数据里应至少有一台设备");
    let route_data = json!({
        "schemaVersion": 3,
        "loop": "闭环",
        "coordFrame": "map",
        "points": [
            {"name": "新航点 1", "x": 0.0, "y": 0.0, "dwell": 5, "actions": []},
            {"name": "新航点 2", "x": 5.0, "y": 0.0, "dwell": 5, "actions": []}
        ],
        "legs": [{
            "speed": 1.2,
            "actions": [{
                "type": "AI 识别",
                "param": "通道占用 · 全部类别",
                "scene": "firextinguisher",
                "labels": ["extinguisher"],
                "threshold": "置信度 ≥ 0.35",
                "checkType": "count",
                "expectCount": 2,
                "aiEngine": "cloud"
            }]
        }]
    });
    let timestamp = "2026-11-27 10:00:00";
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, loop_mode, default_speed,
            route_data, point_count, created_at, updated_at)
         VALUES ('RT-AI-LEG', '航段 AI 测试路线', ?1, '已发布', '闭环', 1.2, ?2, 2, ?3, ?3)",
    )
    .bind(device.1)
    .bind(route_data.to_string())
    .bind(timestamp)
    .execute(&state.db)
    .await
    .expect("插入路线失败");
    let route_id: i64 = sqlx::query_scalar("SELECT id FROM routes WHERE route_code = 'RT-AI-LEG'")
        .fetch_one(&state.db)
        .await
        .expect("读路线 id 失败");
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, task_type, device_id, park_id, route_id,
            task_status, progress, created_at, updated_at)
         VALUES ('TK-AI-LEG', '航段 AI 测试任务', '定时巡检', ?1, ?2, ?3, '执行中', 0, ?4, ?4)",
    )
    .bind(device.0)
    .bind(device.1)
    .bind(route_id)
    .bind(timestamp)
    .execute(&state.db)
    .await
    .expect("插入任务失败");
    "TK-AI-LEG".to_string()
}

/// 客户端在**起步**（离开起点航点）时上报的航段开窗请求
fn ai_point_leg(task_code: &str) -> Value {
    ai_point_leg_with(task_code, None)
}

/// 同上，带板端能力位（`agentMultiModel`：`/api/detect/status.multi_model`，未知 = 不发）
fn ai_point_leg_with(task_code: &str, agent_multi_model: Option<bool>) -> Value {
    let mut payload = json!({
        "taskCode": task_code,
        "scope": "leg",
        "pointIndex": 0,
        "pointName": "航段 1→2",
        // 段级窗口没有停留时长
        "dwell": 0,
        "hint": "通道占用 · 全部类别",
        "scene": "firextinguisher",
        "labels": ["extinguisher"],
        "threshold": "置信度 ≥ 0.35",
        // 客户端报的是「存在性」，路线里配的是「数量 2」：以路线为准
        "checkType": "exist",
        "tasks": serde_json::from_str::<Value>(TASKS).unwrap(),
        "agentRunning": false,
        "agentCam": "dogcam"
    });
    if let Some(parallel) = agent_multi_model {
        payload["agentMultiModel"] = json!(parallel);
    }
    json!({
        "msgType": "ai_point",
        "ts": "2026-11-27 10:00:01",
        "payload": payload
    })
}

/// 在路线第 0 条航段（`legs[0]`，从 P1 出发）上追加第二个「AI 识别」动作（场景 `fire`）。
async fn add_leg_ai_action(state: &AppState, task_code: &str) {
    let route_data: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(task_code)
    .fetch_one(&state.db)
    .await
    .expect("查路线失败");
    let mut data: Value = serde_json::from_str(&route_data).expect("route_data 非法");
    let actions = data["legs"][0]["actions"]
        .as_array_mut()
        .expect("航段要有 actions");
    actions.push(json!({
        "type": "AI 识别",
        "param": "model_1209_overflow · 火焰",
        "scene": "fire",
        "labels": ["flame"],
        "threshold": "置信度 ≥ 0.40",
        "checkType": "exist",
        "alertOn": "missing",
        "aiLegNearZone": "left",
        "aiLegNearFraction": 0.5,
        "aiLegAlertInterval": 30,
    }));
    sqlx::query(
        "UPDATE routes SET route_data = ?1
         WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)",
    )
    .bind(data.to_string())
    .bind(task_code)
    .execute(&state.db)
    .await
    .expect("更新路线失败");
}

/// 航段 AI 识别：起步开窗 → 行进中**不许**被「已离开航点」关掉 → 到达下一个航点才收口，
/// 而且收口时「走完这一段、一个目标都没有」必须落成数量核对告警（0 ≠ 2）。
#[tokio::test]
async fn leg_window_survives_travel_and_settles_at_the_next_point() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point_leg(&task_code).to_string()))
        .await
        .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["scope"], "leg", "{start}");
    assert_eq!(start["payload"]["pointIndex"], 0, "航段用起点航点下标");
    assert_eq!(start["payload"]["pointName"], "航段 1→2");
    assert_eq!(start["payload"]["secs"], 1800, "段级窗口用 30 分钟兜底");
    assert_eq!(
        start["payload"]["checkType"], "count",
        "任务类型以路线数据为准（客户端报 exist 不算）"
    );
    assert_eq!(start["payload"]["expectCount"], 2);
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();

    // 行进中（5009 每 500ms 一帧）：航段窗口就活在这一段，不能被「已离开航点」关掉
    for _ in 0..3 {
        ws.send(Message::Text(
            json!({
                "msgType": "task_progress",
                "ts": "2026-11-27 10:00:10",
                "payload": {
                    "taskCode": task_code,
                    "status": "执行中",
                    "progress": 30,
                    "pointIndex": 0,
                    "waypointIndex": 0,
                    "stage": "patrol.navigating",
                    "totalPoints": 2
                }
            })
            .to_string(),
        ))
        .await
        .expect("发送导航阶段失败");
    }
    assert_no_msg(&mut ws, "ai_stop", Duration::from_millis(400)).await;
    let status = state.ai_patrol.status().await;
    assert_eq!(status["active"], true, "{status}");
    assert_eq!(status["scope"], "leg");
    assert_eq!(
        status["closing"],
        Value::Null,
        "行进中不该进入收尾: {status}"
    );

    // 走到下一个航点（P2 没有 AI 动作）：现在才收口
    ws.send(Message::Text(
        json!({
            "msgType": "task_progress",
            "ts": "2026-11-27 10:01:00",
            "payload": {
                "taskCode": task_code,
                "status": "执行中",
                "progress": 60,
                "pointIndex": 1,
                "waypointIndex": 1,
                "stage": "patrol.point_arrived",
                "totalPoints": 2
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送到点阶段失败");
    let stop = next_msg_type(&mut ws, "ai_stop").await;
    assert!(
        stop["payload"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("无 AI"),
        "到达无 AI 动作的航点才收口: {stop}"
    );

    // 客户端回报「窗口正常到期、一个都没找到」→ 数量核对 0 ≠ 2
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-27 10:01:05",
            "payload": {"windowId": window_id, "reason": "到达下一个航点", "hits": 0, "expired": true}
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let contents = alert_contents(&state).await;
        if contents
            .iter()
            .any(|text| text.contains("检查 2 个，实际检出 0 个"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "航段窗口收口时要落数量核对结论: {contents:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.ai_patrol.status().await["active"], false);
}

/// 云端模型调用失败的窗口：收尾不能把「一次都没调成功」当成「没找到 = 0 ≠ 2」。
#[tokio::test]
async fn cloud_error_window_does_not_settle_count_zero() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point_leg(&task_code).to_string()))
        .await
        .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();

    tokio::time::sleep(Duration::from_millis(4_200)).await;

    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-27 10:01:05",
            "payload": {
                "windowId": window_id,
                "reason": "到达下一个航点",
                "hits": 0,
                "expired": true,
                "cloudError": true
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = state.ai_patrol.status().await;
        if !status["active"].as_bool().unwrap_or(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "窗口应已收口: {status}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let contents = alert_contents(&state).await;
    assert!(
        !contents
            .iter()
            .any(|text| text.contains("检查 2 个，实际检出 0 个")),
        "云端调用失败不得报 0 ≠ 2: {contents:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// 航段后面紧跟一个**也配了 AI 的航点**：新窗口一建起来，上一段就必须当场结算。
///
/// 航段没有「已离开航点」这个收口点（那正是它开始的时刻），它的终点是下一个航点到点——
/// 而那一刻新窗口已经顶替了旧窗口。不在顶替时结算，`ai_end` 回来时窗口已经不在了
/// （被当成失效上报丢掉），「走完这一段、一个都没找到」就永远报不出来。
#[tokio::test]
async fn replacing_a_leg_window_settles_its_count_conclusion() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point_leg(&task_code).to_string()))
        .await
        .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["scope"], "leg");

    // 段级窗口的「看够了没有」= 至少 4 s（没有停留时长可采用）
    tokio::time::sleep(Duration::from_millis(4_200)).await;

    // 下一个航点也有 AI 动作：客户端到点直接开新窗，旧（航段）窗口被顶替
    let mut point = ai_point(&task_code, false);
    point["payload"]["pointIndex"] = json!(1);
    point["payload"]["pointName"] = json!("新航点 2");
    point["payload"]["scope"] = json!("point");
    ws.send(Message::Text(point.to_string()))
        .await
        .expect("发送航点 ai_point 失败");
    let next = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(next["payload"]["scope"], "point");
    assert_eq!(next["payload"]["pointIndex"], 1);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let contents = alert_contents(&state).await;
        if contents
            .iter()
            .any(|text| text.contains("检查 2 个，实际检出 0 个"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "航段窗口被顶替时要结算「没找到」: {contents:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    state.ai_patrol.stop("用例结束").await;
}

/// 在路线第 0 个航点上追加第二个「AI 识别」动作（场景 `fire`）。
///
/// 模拟现场：一个航点先配「垃圾桶数量核对」，后来又加了「垃圾溢出 / 火焰」——
/// 板端单模型，客户端会按顺序各开一窗（`ai_point.actionIndex` = 0 / 1）。
async fn add_second_ai_action(state: &AppState, task_code: &str) {
    let route_data: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(task_code)
    .fetch_one(&state.db)
    .await
    .expect("查路线失败");
    let mut data: Value = serde_json::from_str(&route_data).expect("route_data 非法");
    let actions = data["points"][0]["actions"]
        .as_array_mut()
        .expect("航点要有 actions");
    actions.push(json!({
        "type": "AI 识别",
        "param": "model_1209_overflow · 火焰",
        "scene": "fire",
        "labels": ["flame"],
        "trigger": "到达即执行",
        "threshold": "置信度 ≥ 0.40",
        "retry": 1,
        "checkType": "exist",
        "alertOn": "missing",
    }));
    sqlx::query(
        "UPDATE routes SET route_data = ?1
         WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)",
    )
    .bind(data.to_string())
    .bind(task_code)
    .execute(&state.db)
    .await
    .expect("更新路线失败");
}

/// 指定 `actionIndex` / `aiActions` 的开窗请求（一个航点多个 AI 动作时用）。
fn ai_point_for_action(task_code: &str, action_index: i64, actions: i64, dwell: i64) -> Value {
    json!({
        "msgType": "ai_point",
        "ts": "2026-12-10 09:35:00",
        "payload": {
            "taskCode": task_code,
            "pointIndex": 0,
            "pointName": "新航点 1",
            "actionIndex": action_index,
            "aiActions": actions,
            "dwell": dwell,
            "hint": "灭火器 · 灭火器",
            "scene": "firextinguisher",
            "labels": ["extinguisher"],
            "threshold": "置信度 ≥ 0.35",
            "tasks": serde_json::from_str::<Value>(TASKS).unwrap(),
            "agentRunning": false,
            "agentCam": "dogcam"
        }
    })
}

/// 一个航点配两个「AI 识别」动作：平台把**两个模型放进同一个窗口**（板端一个模型
/// 一个推理进程，同一帧同时识别），各动作自己的 scene / labels / checkType /
/// expectCount / alertWhenMissing 各归各的；窗口结束时逐个动作结算。
///
/// 现场事故（2026-12-10 `TK-1209-36` RT-036）：航点上配了「垃圾桶数量」+「垃圾溢出」，
/// 只有第一个跑了 —— 客户端与平台两边都只取第一个 AI 动作。
#[tokio::test]
async fn several_ai_actions_at_one_point_share_one_window() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(1),
    )
    .await;
    add_second_ai_action(&state, &task_code).await;
    // 两个动作各配自己的识别相机（右前 / 右后）：板端按 `models[*].cams` 各跑各的。
    set_action_ai_cameras(&state, &task_code, 0, &["cam1"]).await;
    set_action_ai_cameras(&state, &task_code, 1, &["cam2"]).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 到点开窗：一个窗口、两个模型（不再一个动作一窗）
    ws.send(Message::Text(
        ai_point_for_action(&task_code, 0, 2, 10).to_string(),
    ))
    .await
    .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    let models = start["models"].as_array().expect("ai_start 必须带 models");
    assert_eq!(
        models.len(),
        2,
        "一个航点两个动作 = 两个模型同时识别: {start}"
    );
    assert_eq!(models[0]["actionIndex"], 0);
    assert_eq!(models[0]["task"], "firextinguisher");
    assert_eq!(models[0]["checkType"], "count");
    assert_eq!(models[0]["expectCount"], 1);
    assert_eq!(models[1]["actionIndex"], 1, "{start}");
    assert_eq!(models[1]["task"], "fire");
    assert_eq!(models[1]["labels"], json!(["flame"]));
    assert_eq!(models[1]["checkType"], "exist");
    assert_eq!(models[1]["alertOn"], "missing");
    // 每个动作自己的识别相机：一个模型看右前、另一个看右后（不再都跑主动作那几路）
    assert_eq!(models[0]["cams"], json!(["cam1"]), "{start}");
    assert_eq!(models[1]["cams"], json!(["cam2"]), "{start}");
    // 顶层 `cams` / `cam` 仍是主动作（老客户端 / 老板端只认它们）
    assert_eq!(start["cams"], json!(["cam1"]), "{start}");
    assert_eq!(start["cam"], "cam1", "{start}");
    // 老字段 = 主动作（老客户端只认它们）
    assert_eq!(start["task"], "firextinguisher");
    assert_eq!(start["checkType"], "count");
    // 同时识别：窗口还是「停留 + 8s」，不再按动作数翻倍
    assert_eq!(
        start["secs"], 18,
        "一个窗口同时跑两个模型，时长 = dwell 10 + 8: {start}"
    );
    let window_id = start["windowId"].as_str().expect("windowId").to_string();
    let status = state.ai_patrol.status().await;
    assert_eq!(status["actions"], 2, "{status}");
    assert_eq!(
        status["models"].as_array().map(|items| items.len()),
        Some(2),
        "状态里要能看到两个模型: {status}"
    );

    // 只有第二个模型检出（`actionIndex=1`）：不能算到第一个动作头上
    let mut hit = detect(&window_id, "flame", 0.92);
    hit["payload"]["actionIndex"] = json!(1);
    hit["payload"]["task"] = json!("fire");
    ws.send(Message::Text(hit.to_string()))
        .await
        .expect("发送检出失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        alert_contents(&state).await.is_empty(),
        "第二个动作是「未检出才告警」，命中只写任务时间线、不落告警: {:?}",
        alert_contents(&state).await
    );

    // 窗口结束：第一个动作（count 1）没检出 → 数量不一致；第二个动作检出过 flame，
    // **不该**再报「未检出」（去重键带动作序号，各算各的）。
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-12-10 09:35:26",
            "payload": { "windowId": window_id, "reason": "窗口到期（18s）", "hits": 1, "expired": true, "models": 2 }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let keys = alert_keys(&state).await;
    assert!(
        keys.iter().any(|key| key.ends_with(":count")),
        "第一个动作（数量任务）没检出要报数量不一致: {keys:?}"
    );
    assert!(
        !keys.iter().any(|key| key.ends_with(":missing")),
        "第二个动作检出过 flame，不该报未检出: {keys:?}"
    );
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("flame")),
        "第二个动作的检出要归到 flame 并写任务时间线: {events:?}"
    );

    // 第二个窗口：两个动作都没检出 → 各自结算，第二个动作的「未检出」用自己的键
    ws.send(Message::Text(
        ai_point_for_action(&task_code, 0, 2, 10).to_string(),
    ))
    .await
    .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-12-10 09:36:00",
            "payload": { "windowId": window_id, "reason": "窗口到期（18s）", "hits": 0, "expired": true, "models": 2 }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    let mut missing_key = None;
    for _ in 0..40 {
        missing_key = sqlx::query_scalar::<_, String>(
            "SELECT dedup_key FROM alerts WHERE dedup_key LIKE '%:missing' ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&state.db)
        .await
        .expect("查告警失败");
        if missing_key.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let dedup_key = missing_key.expect("两个动作都没检出：第二个动作要报「未检出」");
    assert!(
        dedup_key.ends_with(":a2:missing"),
        "第二个动作的未检出要有自己的去重键（否则被第一个动作顶掉）: {dedup_key}"
    );
}

/// 航段存在性识别：同一类别在航段里允许**重复上报**（客户端按近距 + 间隔 + 同目标
/// 去重后，后面走近看到别的目标会再发一条 `ai_detect`），服务端不能像航点那样
/// 看到同类别就丢弃；`ai_start` 同时把航段策略参数下发给客户端 / 板端。
#[tokio::test]
async fn leg_detects_allow_same_label_again_after_the_client_gate() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    // 把这条航段动作改成存在性任务：检出才落告警（数量任务只落数量结论）
    let route_data: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(&task_code)
    .fetch_one(&state.db)
    .await
    .expect("查路线失败");
    let mut data: Value = serde_json::from_str(&route_data).expect("route_data 非法");
    data["legs"][0]["actions"][0]["checkType"] = json!("exist");
    data["legs"][0]["actions"][0]["expectCount"] = Value::Null;
    data["legs"][0]["actions"][0]["aiLegMinBoxRatio"] = json!(0.03);
    data["legs"][0]["actions"][0]["aiLegMaxBoxRatio"] = json!(0.4);
    data["legs"][0]["actions"][0]["aiLegBoxRatioEnabled"] = json!(true);
    data["legs"][0]["actions"][0]["aiLegNearZone"] = json!("left");
    data["legs"][0]["actions"][0]["aiLegNearFraction"] = json!(0.5);
    data["legs"][0]["actions"][0]["aiLegAlertInterval"] = json!(90);
    sqlx::query(
        "UPDATE routes SET route_data = ?1
         WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)",
    )
    .bind(data.to_string())
    .bind(&task_code)
    .execute(&state.db)
    .await
    .expect("更新路线失败");

    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;
    ws.send(Message::Text(ai_point_leg(&task_code).to_string()))
        .await
        .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["scope"], "leg");
    assert_eq!(start["payload"]["checkType"], "exist");
    assert!(
        (start["payload"]["legMinBoxRatio"].as_f64().unwrap() - 0.03).abs() < 1e-9,
        "航段近距阈值要下发: {start}"
    );
    assert_eq!(
        start["payload"]["legBoxRatioEnabled"], true,
        "航段目标占比过滤开关要下发: {start}"
    );
    assert!(
        (start["payload"]["legMaxBoxRatio"].as_f64().unwrap() - 0.4).abs() < 1e-9,
        "航段目标占比上限要下发: {start}"
    );
    assert_eq!(
        start["payload"]["legNearZone"], "left",
        "航段近距离判定方位要下发: {start}"
    );
    assert!(
        (start["payload"]["legNearFraction"].as_f64().unwrap() - 0.5).abs() < 1e-9,
        "航段近距离范围要下发: {start}"
    );
    assert_eq!(
        start["payload"]["legAlertInterval"], 90,
        "航段告警间隔要下发: {start}"
    );
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();

    // 客户端已经按策略筛过：第一次近距离命中发一条
    let mut first = detect(&window_id, "extinguisher", 0.8);
    first["payload"]["boxRatio"] = json!(0.05);
    ws.send(Message::Text(first.to_string()))
        .await
        .expect("发送第一条检出失败");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while alert_count(&state).await < 1 {
        assert!(tokio::time::Instant::now() < deadline, "第一条告警没落库");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 后面走近看到别的目标（客户端过了间隔后再报同类别）：服务端要收下
    let mut second = detect(&window_id, "extinguisher", 0.85);
    second["payload"]["boxRatio"] = json!(0.12);
    ws.send(Message::Text(second.to_string()))
        .await
        .expect("发送第二条检出失败");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if alert_count(&state).await >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "航段同类别后续检出被丢掉了: {:?}",
            alert_contents(&state).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let keys = alert_keys(&state).await;
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(
        keys[0].contains(":leg:"),
        "航段告警键保留 leg: 前缀: {keys:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// 平台路线动作里选的云端模型（`aiEngine=cloud` + `aiCloudModel`）要随 `ai_start`
/// 下发到 `models[*].model` 和顶层 `model`；老路线没选模型时不带值（板端用默认）。
#[tokio::test]
async fn ai_cloud_model_reaches_ai_start_models() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let raw: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(&task_code)
    .fetch_one(&state.db)
    .await
    .expect("读路线数据失败");
    let mut route: Value = serde_json::from_str(&raw).expect("解析路线数据失败");
    route["points"][0]["actions"][0]["aiEngine"] = json!("cloud");
    route["points"][0]["actions"][0]["aiCloudModel"] = json!("deepseek-v4.1-flash-1214");
    sqlx::query("UPDATE routes SET route_data = ?1 WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)")
        .bind(route.to_string())
        .bind(&task_code)
        .execute(&state.db)
        .await
        .expect("更新路线失败");

    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let payload = &start["payload"];
    assert_eq!(payload["engine"], "cloud", "{payload}");
    assert_eq!(payload["model"], "deepseek-v4.1-flash-1214", "{payload}");
    assert_eq!(payload["models"][0]["engine"], "cloud", "{payload}");
    assert_eq!(
        payload["models"][0]["model"], "deepseek-v4.1-flash-1214",
        "每个动作的云端模型要随模型条目下发: {payload}"
    );
}

/// 云端模型调用失败（额度耗尽 / key 无效 / 断网）：客户端报 `ai_error` → 写任务事件流。
///
/// 这不是告警/工单（不落 `alerts`、不建单、不推企业微信），但绝不能吞掉：
/// 否则现场在时间线上只能看到「未检出 / 数量不一致」，分不清是没目标还是没调通。
#[tokio::test]
async fn cloud_model_error_is_reported_in_the_event_stream() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    let error = json!({
        "msgType": "ai_error",
        "ts": "2026-11-16 10:00:03",
        "payload": {
            "windowId": window_id,
            "planId": task_code,
            "taskCode": task_code,
            "task": "firextinguisher",
            "actionIndex": 0,
            "pointIndex": 0,
            "engine": "cloud",
            "model": "deepseek-v4.1-flash-1214",
            "error": "云端推理 HTTP 403: Free quota exhausted (insufficient_quota)",
            "cam": "dogcam"
        }
    });
    ws.send(Message::Text(error.to_string()))
        .await
        .expect("发送 ai_error 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;
    // 同一错误重复上报（客户端 / 老版本兜底）：只写一条
    ws.send(Message::Text(error.to_string()))
        .await
        .expect("发送重复 ai_error 失败");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let events = event_descriptions(&state).await;
    let errors: Vec<&String> = events
        .iter()
        .filter(|text| text.contains("AI 识别调用失败"))
        .collect();
    assert_eq!(errors.len(), 1, "同一错误只写一条任务事件: {events:?}");
    assert!(
        errors[0].contains("insufficient_quota")
            && errors[0].contains("deepseek-v4.1-flash-1214")
            && errors[0].contains("云端"),
        "失败事件要带错误原因与模型名: {}",
        errors[0]
    );
    assert_eq!(
        alert_count(&state).await,
        0,
        "调用失败只进事件流，不落告警 / 不建工单"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// 云端模型的自定义标签说明与判断原因：
/// 路线动作 `aiLabelNotes` 必须随 `ai_start.models[*].labelNotes` 下发到板端；
/// 客户端回传的 `reason` 必须写进告警正文（企业微信卡片正文与自动工单「告警内容」都读它）。
#[tokio::test]
async fn cloud_label_notes_and_judge_reason_reach_start_alert_and_work_order() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("exist"),
        None,
    )
    .await;
    // 第二个动作：云端模型 + 自定义标签「车停在停车位中」+ 标签说明（同一个航点两个
    // 模型会进同一个 ai_start.models[]；这里直接改第一个动作的字段即可）
    let route_data: String = sqlx::query_scalar(
        "SELECT r.route_data FROM routes r JOIN tasks t ON t.route_id = r.id
         WHERE t.task_code = ?1",
    )
    .bind(&task_code)
    .fetch_one(&state.db)
    .await
    .expect("查路线失败");
    let mut data: Value = serde_json::from_str(&route_data).expect("route_data 非法");
    let action = &mut data["points"][0]["actions"][0];
    action["aiEngine"] = json!("cloud");
    action["aiCloudModel"] = json!("deepseek-v4.1-flash-1214");
    action["labels"] = json!(["车停在停车位中"]);
    action["aiLabelNotes"] = json!({"车停在停车位中": "车辆停在划线车位内，未压线"});
    sqlx::query(
        "UPDATE routes SET route_data = ?1
         WHERE id = (SELECT route_id FROM tasks WHERE task_code = ?2)",
    )
    .bind(data.to_string())
    .bind(&task_code)
    .execute(&state.db)
    .await
    .expect("更新路线失败");

    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["engine"], "cloud", "{start}");
    assert_eq!(
        start["payload"]["models"][0]["labelNotes"]["车停在停车位中"], "车辆停在划线车位内，未压线",
        "自定义标签说明要随 ai_start 下发给板端写进提示词: {start}"
    );
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();

    let mut hit = detect(&window_id, "车停在停车位中", 0.92);
    hit["payload"]["reason"] = json!("画面左侧车辆停在划线车位内，未压线");
    ws.send(Message::Text(hit.to_string()))
        .await
        .expect("发送检出失败");
    tokio::time::sleep(Duration::from_millis(500)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "应落一条告警: {contents:?}");
    assert!(
        contents[0].contains("（判断原因：画面左侧车辆停在划线车位内，未压线）"),
        "告警正文要带判断原因: {}",
        contents[0]
    );
    let description: String = sqlx::query_scalar(
        "SELECT description FROM work_orders WHERE source = '告警自动派单' ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await
    .expect("查工单失败")
    .unwrap_or_default();
    assert!(
        description.contains("判断原因：画面左侧车辆停在划线车位内，未压线"),
        "工单告警内容要带判断原因: {description}"
    );
    let notice = rx.try_recv().expect("应推一条企业微信卡片");
    let body = notice.body.unwrap_or_default();
    assert!(
        body.contains("判断原因：画面左侧车辆停在划线车位内，未压线"),
        "企业微信卡片正文要带判断原因: {body}"
    );
    assert!(
        !body.contains("（证据："),
        "群卡片正文不展示板端证据路径: {body}"
    );
}

/// 数量告警也要带云端模型的判断原因（`ai_alert.reason` → 告警 / 工单 / 企微）。
#[tokio::test]
async fn cloud_judge_reason_reaches_count_alert() {
    let (state, _temp, rx) = test_state_with_wecom("client", true).await;
    let mut rx = rx.expect("开了企业微信就该有消费端");
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(3),
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;
    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let window_id = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 必须带 windowId")
        .to_string();
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-16 10:00:05",
            "payload": {
                "windowId": window_id,
                "taskCode": task_code,
                "planId": task_code,
                "pointIndex": 0,
                "expectCount": 3,
                "foundCount": 1,
                "foundCam": "dogcam",
                "foundCamTitle": "机器狗前置",
                "evidence": "/tmp/x/dogcam_1.jpg",
                "reason": "画面中只看到 1 个灭火器，其余被货物遮挡",
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_alert 失败");
    tokio::time::sleep(Duration::from_millis(500)).await;

    let contents = alert_contents(&state).await;
    assert_eq!(contents.len(), 1, "应落一条数量告警: {contents:?}");
    assert!(
        contents[0].contains("（判断原因：画面中只看到 1 个灭火器，其余被货物遮挡）"),
        "数量告警正文要带判断原因: {}",
        contents[0]
    );
    let description: String = sqlx::query_scalar(
        "SELECT description FROM work_orders WHERE source = '告警自动派单' ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await
    .expect("查工单失败")
    .unwrap_or_default();
    assert!(
        description.contains("判断原因：画面中只看到 1 个灭火器，其余被货物遮挡"),
        "工单要带判断原因: {description}"
    );
    let notice = rx.try_recv().expect("应推一条企业微信卡片");
    let body = notice.body.unwrap_or_default();
    assert!(
        body.contains("判断原因：画面中只看到 1 个灭火器，其余被货物遮挡"),
        "企业微信卡片要带判断原因: {body}"
    );
}

/// 航段配多个「AI 识别」动作 + 新板端（`multi_model=true`）：平台一个窗口下发全部
/// 模型（`ai_start.models`），每个动作各归各的结论（数量核对 / 未检出），
/// 去重键带 `leg:` 与 `a2:` 不互相顶掉。
#[tokio::test]
async fn several_ai_actions_on_a_leg_share_one_window_when_the_board_supports_it() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    add_leg_ai_action(&state, &task_code).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(
        ai_point_leg_with(&task_code, Some(true)).to_string(),
    ))
    .await
    .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    let models = start["models"].as_array().expect("ai_start 必须带 models");
    assert_eq!(models.len(), 2, "航段两个动作 = 两个模型同时识别: {start}");
    assert_eq!(models[0]["task"], "firextinguisher");
    assert_eq!(models[0]["checkType"], "count");
    assert_eq!(models[0]["expectCount"], 2);
    assert_eq!(models[1]["task"], "fire", "{start}");
    assert_eq!(models[1]["labels"], json!(["flame"]));
    assert_eq!(models[1]["checkType"], "exist");
    assert_eq!(models[1]["alertOn"], "missing");
    // 每个动作自己的航段策略：第 2 个配了左方 + 30s，第 1 个还是默认
    assert_eq!(models[1]["legNearZone"], "left", "{start}");
    assert_eq!(models[1]["legNearFraction"], 0.5, "{start}");
    assert_eq!(models[1]["legAlertInterval"], 30, "{start}");
    assert_eq!(models[0]["legNearZone"], "bottom", "{start}");
    assert!(
        (models[0]["legNearFraction"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9,
        "没配范围的动作回落 1/3: {start}"
    );
    assert_eq!(models[0]["legAlertInterval"], 10, "{start}");
    assert_eq!(start["scope"], "leg");
    assert_eq!(start["secs"], 1800, "航段窗口仍是 30 分钟兜底");
    let status = state.ai_patrol.status().await;
    assert_eq!(status["actions"], 2, "{status}");
    let window_id = start["windowId"].as_str().unwrap().to_string();

    // 窗口收口（到达下一个航点 / 任务结束）：两个动作都没检出 → 各算各的
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-27 10:01:00",
            "payload": {
                "windowId": window_id,
                "reason": "到达下一个航点 / 任务结束",
                "hits": 0,
                "expired": true,
                "models": 2
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    let mut keys: Vec<String> = Vec::new();
    for _ in 0..40 {
        keys = alert_keys(&state).await;
        if keys.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        keys.iter().any(|key| key.ends_with(":leg:count")),
        "第 1 个动作（数量 2）没检出要报数量不一致: {keys:?}"
    );
    assert!(
        keys.iter().any(|key| key.ends_with(":leg:a2:missing")),
        "第 2 个动作（未检出告警）要有自己的 leg + 动作序号去重键: {keys:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// 航段配多个「AI 识别」动作 + 老板端（`multi_model` 缺失 / false）：只跑第一个，
/// 跳过的动作写任务时间线（现场不能「配了不生效」），而且**不能**结算成未检出。
#[tokio::test]
async fn leg_with_several_ai_actions_on_an_old_board_runs_only_the_first_and_records_the_rest() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    add_leg_ai_action(&state, &task_code).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    // 老板端：能力位 false（老客户端不发这个字段，口径一样 = 只能单模型）
    ws.send(Message::Text(
        ai_point_leg_with(&task_code, Some(false)).to_string(),
    ))
    .await
    .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let start = &start["payload"];
    let models = start["models"].as_array().expect("ai_start 必须带 models");
    assert_eq!(models.len(), 1, "老板端航段只下发第 1 个模型: {start}");
    assert_eq!(models[0]["task"], "firextinguisher");
    let status = state.ai_patrol.status().await;
    assert_eq!(status["actions"], 1, "只开了一个动作的窗口: {status}");

    let events = event_descriptions(&state).await;
    assert!(
        events
            .iter()
            .any(|text| text.contains("AI 识别未执行") && text.contains("fire")),
        "跳过的第 2 个动作要写任务时间线: {events:?}"
    );

    let window_id = start["windowId"].as_str().unwrap().to_string();
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-11-27 10:01:00",
            "payload": {
                "windowId": window_id,
                "reason": "到达下一个航点 / 任务结束",
                "hits": 0,
                "expired": true,
                "models": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    let mut keys: Vec<String> = Vec::new();
    for _ in 0..40 {
        keys = alert_keys(&state).await;
        if keys.iter().any(|key| key.ends_with(":leg:count")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        keys.iter().any(|key| key.ends_with(":leg:count")),
        "跑了的第 1 个动作照旧结算: {keys:?}"
    );
    assert!(
        !keys.iter().any(|key| key.contains(":a2:")),
        "没跑的第 2 个动作不能被结算成未检出: {keys:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// `ai_end.models` = 实际跑了几个模型：平台下发了多个模型但客户端只跑了一个
/// （老客户端 / 老板端）时，没跑的动作不能结算成「未检出 / 数量不一致」。
#[tokio::test]
async fn ai_end_models_skips_settling_actions_that_never_ran() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        Some(1),
    )
    .await;
    add_second_ai_action(&state, &task_code).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(
        ai_point_for_action(&task_code, 0, 2, 10).to_string(),
    ))
    .await
    .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(
        start["payload"]["models"]
            .as_array()
            .map(|items| items.len()),
        Some(2),
        "航点窗口照旧下发两个模型: {start}"
    );
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();

    // 老客户端：只跑了第一个（models = 1）
    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-12-10 09:40:00",
            "payload": {
                "windowId": window_id,
                "reason": "窗口到期（18s）",
                "hits": 0,
                "expired": true,
                "models": 1
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    let mut keys: Vec<String> = Vec::new();
    for _ in 0..40 {
        keys = alert_keys(&state).await;
        if keys.iter().any(|key| key.ends_with(":count")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        keys.iter().any(|key| key.ends_with(":count")),
        "跑了的第 1 个动作（数量 1）照旧结算: {keys:?}"
    );
    assert!(
        !keys.iter().any(|key| key.ends_with(":missing")),
        "没跑的第 2 个动作不能被结算成「未检出」: {keys:?}"
    );
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("AI 识别未执行")),
        "没跑的动作要留痕: {events:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}

/// 航段窗口被下一个航点顶替后，客户端收尾才补上来的数量结论（板端 `_plan_flush`
/// 落盘晚）也要能落库：`active` 已经是新航点窗口，老窗口只能从 `recent` 里按
/// `windowId` 认回来（不然有命中的航段数量核对结论 / 标记视频永远丢）。
#[tokio::test]
async fn late_leg_count_alert_after_replacement_is_still_recorded() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_leg_ai_route(&state).await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point_leg(&task_code).to_string()))
        .await
        .expect("发送航段 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    let old_window = start["payload"]["windowId"]
        .as_str()
        .expect("ai_start 要带 windowId")
        .to_string();

    // 航段有命中：收尾时不会走 `settle_no_hit` 的 0 命中告警
    ws.send(Message::Text(
        json!({
            "msgType": "ai_detect",
            "ts": "2026-11-27 10:00:20",
            "payload": {
                "windowId": old_window,
                "task": "firextinguisher",
                "label": "extinguisher",
                "conf": 0.9
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_detect 失败");

    // 下一个航点也有 AI 动作：新窗口顶替旧（航段）窗口
    let mut point = ai_point(&task_code, false);
    point["payload"]["pointIndex"] = json!(1);
    point["payload"]["pointName"] = json!("新航点 2");
    point["payload"]["scope"] = json!("point");
    ws.send(Message::Text(point.to_string()))
        .await
        .expect("发送航点 ai_point 失败");
    let next = next_msg_type(&mut ws, "ai_start").await;
    assert_ne!(
        next["payload"]["windowId"].as_str().unwrap_or_default(),
        old_window,
        "新窗口要有新的 windowId"
    );

    // 旧窗口的板端结论这时才补上来
    ws.send(Message::Text(
        json!({
            "msgType": "ai_alert",
            "ts": "2026-11-27 10:00:30",
            "payload": {
                "windowId": old_window,
                "taskCode": task_code,
                "planId": task_code,
                "pointIndex": 0,
                "actionIndex": 0,
                "expectCount": 2,
                "foundCount": 1,
                "foundCam": "dogcam",
                "evidence": ""
            }
        })
        .to_string(),
    ))
    .await
    .expect("发送迟到的数量告警失败");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let contents = alert_contents(&state).await;
        if contents
            .iter()
            .any(|text| text.contains("检查 2 个，实际检出 1 个"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "被顶替的航段窗口晚到的数量结论也要落库: {contents:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    state.ai_patrol.stop("用例结束").await;
}

/// 数量任务却没填「检查目标数量」：不能静默什么都不做（现场只会觉得「计数不生效」），
/// 要在任务时间线写清原因，且不落告警 / 工单。
#[tokio::test]
async fn count_task_without_expect_count_writes_timeline_instead_of_alert() {
    let (state, _temp) = test_state("client").await;
    let task_code = seed_ai_route(
        &state,
        Some("firextinguisher"),
        &["extinguisher"],
        Some("count"),
        None,
    )
    .await;
    let port = spawn_server(state.clone()).await;
    let (mut ws, _device) = register_device(port).await;

    ws.send(Message::Text(ai_point(&task_code, false).to_string()))
        .await
        .expect("发送 ai_point 失败");
    let start = next_msg_type(&mut ws, "ai_start").await;
    assert_eq!(start["payload"]["checkType"], "count", "{start}");
    assert_eq!(start["payload"]["expectCount"], Value::Null, "{start}");
    let window_id = start["payload"]["windowId"].as_str().unwrap().to_string();

    ws.send(Message::Text(
        json!({
            "msgType": "ai_end",
            "ts": "2026-12-29 16:05:18",
            "payload": {"windowId": window_id, "reason": "窗口到期", "hits": 0, "expired": true}
        })
        .to_string(),
    ))
    .await
    .expect("发送 ai_end 失败");
    tokio::time::sleep(Duration::from_millis(400)).await;

    assert!(
        alert_contents(&state).await.is_empty(),
        "没填检查数量不能凭空判数量不一致: {:?}",
        alert_contents(&state).await
    );
    let events = event_descriptions(&state).await;
    assert!(
        events.iter().any(|text| text.contains("没填检查目标数量")),
        "任务时间线要写清数量任务缺 expectCount: {events:?}"
    );
    state.ai_patrol.stop("用例结束").await;
}
