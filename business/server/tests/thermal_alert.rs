//! 航点红外测温 → 告警中心的集成回归。
//!
//! 客户端在到点测温后上报 `event(msgType) / eventType = "thermal"`，平台要做的只有两件事：
//!
//! 1. **任务时间线**：不管正常 / 超阈值 / 测温失败都留一行（现场对账「哪一轮哪一点量了多少」）；
//! 2. **告警**：只有 `over = true` 才落 `alerts` + 走统一出口（自动建单 / 企业微信）——
//!    读数正常不是处置事项，模组没上电也不该半夜叫人。
//!
//! 去重键是结构化的 `thermal:<设备>:<任务号>:<航点下标>`：同一处过热在 24h 内复用同一张
//! 工单，不拿带温度读数的标题比相等（每轮读数都会变）。

mod common;

use common::*;

use futures_util::SinkExt;
use robodog_ops_server::alert::notify::Notice;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

async fn build_state() -> (AppState, mpsc::Receiver<Notice>, TempDb) {
    test_state_with_notices("thermal-alert").await
}

/// 播种数据里「正在执行计划」的那台设备（`devices.device_id` 字符串）与任务号。
async fn device_in_task(state: &AppState) -> (String, String) {
    sqlx::query_as::<_, (String, String)>(
        "SELECT d.device_id, t.task_code
           FROM tasks t JOIN devices d ON d.id = t.device_id
          WHERE t.task_status = '执行中' AND t.device_id IS NOT NULL
          ORDER BY t.id ASC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .expect("播种数据里应至少有一条执行中的任务")
}

async fn register_device(port: u16, device_code: &str) -> DeviceWs {
    common::register_device(port, device_code).await
}

async fn send_thermal(ws: &mut DeviceWs, data: Value, message: &str) {
    let event = json!({
        "msgType": "event",
        "ts": "2026-12-02 10:00:01",
        "payload": {
            "eventType": "thermal",
            "message": message,
            "data": data,
        },
    });
    ws.send(Message::Text(event.to_string()))
        .await
        .expect("发送测温事件失败");
}

/// 等库里的行数达标（WS 消息处理是异步的）
async fn wait_count(state: &AppState, sql: &str, expected: i64) -> i64 {
    let mut last = 0;
    for _ in 0..150 {
        last = sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(&state.db)
            .await
            .expect("查计数失败");
        if last >= expected {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    last
}

#[tokio::test]
async fn over_threshold_creates_alert_and_work_order() {
    let (state, mut rx, _temp) = build_state().await;
    let (device, task_code) = device_in_task(&state).await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, &device).await;

    send_thermal(
        &mut ws,
        json!({
            "taskCode": task_code,
            "pointIndex": 2,
            "pointName": "配电柜 A",
            "ok": true,
            "over": true,
            "temperature": 88.6,
            "threshold": 65.0,
            "region": 1,
            "regionName": "区域 2",
        }),
        "任务 TK 航点「配电柜 A」红外测温 区域 2 88.6℃（阈值 65.0℃）超阈值",
    )
    .await;

    let alerts = wait_count(
        &state,
        "SELECT COUNT(*) FROM alerts WHERE alert_code LIKE 'AL-THERM-%'",
        1,
    )
    .await;
    assert_eq!(alerts, 1, "超阈值应落一条告警");

    let row: (String, String, String) = sqlx::query_as(
        "SELECT level, content, dedup_key FROM alerts WHERE alert_code LIKE 'AL-THERM-%' LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .expect("查告警失败");
    assert_eq!(row.0, "严重", "过热按严重处理: {row:?}");
    assert!(row.1.contains("配电柜 A"), "内容要带航点名: {row:?}");
    assert!(row.1.contains("88.6"), "内容要带读数: {row:?}");
    assert_eq!(
        row.2,
        format!("thermal:{device}:{task_code}:2"),
        "去重键要结构化（设备 + 任务 + 航点）"
    );

    // 执行计划期间：自动建单 + 推群
    let order = wait_count(
        &state,
        "SELECT COUNT(*) FROM work_orders WHERE source = '告警自动派单'",
        1,
    )
    .await;
    assert_eq!(order, 1, "执行计划期间的过热应自动建单");
    let notice = rx.try_recv().expect("应推一条企业微信");
    assert!(
        notice.title.contains("已自动派单"),
        "消息应带派单结论: {}",
        notice.title
    );

    // 任务时间线也要有一条
    let events = wait_count(
        &state,
        "SELECT COUNT(*) FROM task_events WHERE event_type = 'thermal'",
        1,
    )
    .await;
    assert_eq!(events, 1, "测温要留任务时间线");
}

#[tokio::test]
async fn normal_reading_only_leaves_a_timeline_row() {
    let (state, mut rx, _temp) = build_state().await;
    let (device, task_code) = device_in_task(&state).await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, &device).await;

    send_thermal(
        &mut ws,
        json!({
            "taskCode": task_code,
            "pointIndex": 0,
            "pointName": "P1",
            "ok": true,
            "over": false,
            "temperature": 31.2,
            "threshold": 65.0,
            "region": null,
            "regionName": "全屏最高温",
        }),
        "航点 P1 红外测温 全屏最高温 31.2℃（阈值 65.0℃）正常",
    )
    .await;

    let events = wait_count(
        &state,
        "SELECT COUNT(*) FROM task_events WHERE event_type = 'thermal'",
        1,
    )
    .await;
    assert_eq!(events, 1, "正常读数也要留一行时间线");
    let alerts = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM alerts WHERE alert_code LIKE 'AL-THERM-%'",
    )
    .fetch_one(&state.db)
    .await
    .expect("查告警失败");
    assert_eq!(alerts, 0, "读数正常不该落告警");
    assert!(rx.try_recv().is_err(), "读数正常不该推企业微信");
}

#[tokio::test]
async fn failed_measurement_is_not_an_alert() {
    let (state, mut rx, _temp) = build_state().await;
    let (device, task_code) = device_in_task(&state).await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, &device).await;

    send_thermal(
        &mut ws,
        json!({
            "taskCode": task_code,
            "pointIndex": 1,
            "pointName": "P2",
            "ok": false,
            "over": false,
            "threshold": 65.0,
            "region": null,
            "error": "连不上热成像模组",
        }),
        "任务 TK 航点「P2」红外测温失败：连不上热成像模组",
    )
    .await;

    let events = wait_count(
        &state,
        "SELECT COUNT(*) FROM task_events WHERE event_type = 'thermal'",
        1,
    )
    .await;
    assert_eq!(
        events, 1,
        "测温失败也要留一行时间线（现场要能看出模组没上电）"
    );
    let title: String = sqlx::query_scalar(
        "SELECT title FROM task_events WHERE event_type = 'thermal' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .expect("查任务事件失败");
    assert!(title.contains("红外测温失败"), "标题要写明失败: {title}");
    let alerts = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM alerts WHERE alert_code LIKE 'AL-THERM-%'",
    )
    .fetch_one(&state.db)
    .await
    .expect("查告警失败");
    assert_eq!(alerts, 0, "模组没上电不该半夜叫人");
    assert!(rx.try_recv().is_err(), "测温失败不该推企业微信");
}
