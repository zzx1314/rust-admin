//! 设备运行指标口径回归：今日运行时长（实际分钟、跨天清零）与累计里程（米 → 公里、跨重启累计）。
//!
//! 背景：客户端以前把 1Hz 的 1315 帧数当 `runtimeMinutes`（快 60 倍、重启清零、不按天重置），
//! 把 1315 `mile_data`（单位米）直接当 `odometer` 上报，平台原样落库、前端再标 km（大 1000 倍，
//! 且本体重启就归零）。现在平台按心跳间隔累计今日运行秒数，按设备上报的累计米读数增量累计公里。

mod common;

use common::*;
use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use robodog_ops_server::core::db::{now, today};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-STATS";

async fn test_state() -> (AppState, TempDb) {
    test_state_for_service().await
}

async fn send_heartbeat(ws: &mut DeviceWs, odometer_m: f64, runtime_minutes: i64) {
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "ts": now(),
            "payload": {
                "battery": 80,
                "bodyOnline": true,
                "mode": "robot",
                "runtimeMinutes": runtime_minutes,
                "odometer": odometer_m,
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    next_msg_type(ws, "heartbeat_ack").await;
}

/// 把上一次心跳时间拨回 10 秒前，模拟正常心跳间隔（避免用例瞬时连发时 gap=0）
async fn rewind_last_heartbeat(state: &AppState) {
    sqlx::query(
        "UPDATE devices SET last_heartbeat = datetime('now', 'localtime', '-10 seconds')
         WHERE device_id = ?1",
    )
    .bind(DEVICE_CODE)
    .execute(&state.db)
    .await
    .expect("回拨 last_heartbeat");
}

async fn device_from_api(port: u16) -> Value {
    let client = reqwest::Client::new();
    let login: Value = client
        .post(format!("http://127.0.0.1:{port}/api/auth/login"))
        .json(&json!({ "username": "admin", "password": "admin123" }))
        .send()
        .await
        .expect("登录请求失败")
        .json()
        .await
        .expect("登录响应不是 JSON");
    let token = login["data"]["token"].as_str().expect("缺少 token");
    let body: Value = client
        .get(format!("http://127.0.0.1:{port}/api/devices"))
        .bearer_auth(token)
        .send()
        .await
        .expect("设备列表请求失败")
        .json()
        .await
        .expect("设备列表响应不是 JSON");
    body["data"]
        .as_array()
        .expect("设备列表应是数组")
        .iter()
        .find(|device| device["deviceId"] == DEVICE_CODE)
        .cloned()
        .expect("设备列表里应有该设备")
}

#[tokio::test]
async fn runtime_minutes_follow_heartbeat_and_odometer_accumulates_kilometers() {
    let (state, _temp) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    // 预置：今日已运行 600s；累计 1.000 km，上一次本体米读数 500m
    sqlx::query(
        "UPDATE devices SET runtime_day = ?1, runtime_seconds = 600, runtime_minutes = 10,
            odometer = 1.0, odometer_raw = 500.0 WHERE device_id = ?2",
    )
    .bind(today())
    .bind(DEVICE_CODE)
    .execute(&state.db)
    .await
    .expect("预置设备运行指标");
    rewind_last_heartbeat(&state).await;

    // 心跳间隔 ~10s：今日运行时长 +10s；旧客户端把 runtimeMinutes 报成 9999 不应被采信。
    // 里程 500m → 510m = +10m = +0.01 km
    send_heartbeat(&mut ws, 510.0, 9999).await;
    let (seconds, minutes, odo, raw): (i64, i64, f64, Option<f64>) = sqlx::query_as(
        "SELECT runtime_seconds, runtime_minutes, odometer, odometer_raw
         FROM devices WHERE device_id = ?1",
    )
    .bind(DEVICE_CODE)
    .fetch_one(&state.db)
    .await
    .expect("读设备指标");
    assert!(
        (608..=615).contains(&seconds),
        "今日运行秒数应按心跳间隔累计（600 + ~10），实际 {seconds}"
    );
    assert_eq!(minutes, seconds / 60, "runtime_minutes 列应与秒数同步");
    assert!(
        (odo - 1.01).abs() < 1e-6,
        "10m 应按公里累加（1.0 + 0.01），实际 {odo}"
    );
    assert_eq!(raw, Some(510.0));

    // 再走 5m
    rewind_last_heartbeat(&state).await;
    send_heartbeat(&mut ws, 515.0, 1).await;
    let odo: f64 = sqlx::query_scalar("SELECT odometer FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("读里程");
    assert!(
        (odo - 1.015).abs() < 1e-6,
        "再走 5m 应到 1.015 km，实际 {odo}"
    );

    // 本体重启：里程读数掉回 0 → 累计不回退，只重设基准
    rewind_last_heartbeat(&state).await;
    send_heartbeat(&mut ws, 0.0, 1).await;
    let (odo, raw): (f64, Option<f64>) =
        sqlx::query_as("SELECT odometer, odometer_raw FROM devices WHERE device_id = ?1")
            .bind(DEVICE_CODE)
            .fetch_one(&state.db)
            .await
            .expect("读里程");
    assert!(
        (odo - 1.015).abs() < 1e-6,
        "读数回落后累计不回退，实际 {odo}"
    );
    assert_eq!(raw, Some(0.0));

    // 重启后走 20m → 从新基准继续累计
    rewind_last_heartbeat(&state).await;
    send_heartbeat(&mut ws, 20.0, 1).await;

    // 接口读回来的是公里（不是米）与今日实际分钟（不是帧计数）
    let device = device_from_api(port).await;
    assert_eq!(
        device["runtimeMinutes"].as_i64(),
        Some(seconds / 60),
        "接口 runtimeMinutes 应是今日实际分钟：{device}"
    );
    let odometer = device["odometer"].as_f64().expect("odometer 数字");
    assert!(
        (odometer - 1.035).abs() < 1e-6,
        "接口 odometer 应是累计公里 1.035，实际 {odometer}"
    );
}
