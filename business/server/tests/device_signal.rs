//! 设备 WiFi 信号上报的回归测试。
//!
//! 现场背景：`devices.signal` 曾经是**配置里的假值**（模拟信号 0~4），页面显示的是
//! 拍脑袋的数字，2026-11-11 直接摘掉了这一列。现在信号有了真实来源——板端 Agent
//! 的 `/api/network`（WiFi 的 `nmcli` SIGNAL 优先，没连 WiFi 时用 4G 的 `AT+CSQ` 折算，
//! 都是 0-100），由同机的设备客户端随心跳 `signal` / `signalSource` 上报，
//! 平台「设备管理」按 优/良/中/差 + WiFi / 4G 展示。
//!
//! 这个用例守四条：
//! 1. 心跳带 `signal` + `signalSource` → 落库并能从 `GET /api/devices` 读回；
//! 2. 心跳**不带** `signal`（老客户端 / 没连网）→ 保留库里原值，不刷成 0；
//! 3. 越界值夹到 0~100（nmcli 偶尔给负数 / 100+）；
//! 4. 不认识的来源（写错 / 老客户端只带 `signal`）→ `signal_source` 置空，不瞎标。

mod common;

use common::*;

use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-002";

async fn test_state() -> (AppState, TempDb) {
    test_state_for_service().await
}

async fn register_device(port: u16) -> DeviceWs {
    common::register_device(port, DEVICE_CODE).await
}

/// 上报一帧心跳（`signal` / `source` 由调用方决定是否带，模拟老客户端不报信号）
async fn heartbeat_with_signal(ws: &mut DeviceWs, signal: Option<i64>, source: Option<&str>) {
    let mut payload = json!({
        "battery": 80,
        "bodyOnline": true,
        "mode": "robot",
        "robotMode": "remote",
    });
    if let Some(signal) = signal {
        payload["signal"] = json!(signal);
    }
    if let Some(source) = source {
        payload["signalSource"] = json!(source);
    }
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "ts": "2026-01-01 00:00:00",
            "payload": payload,
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    // 心跳回执在处理完之后才发，等到它就能保证库已写完
    next_msg_type(ws, "heartbeat_ack").await;
}

async fn signal_of(state: &AppState) -> (i64, Option<String>) {
    sqlx::query_as("SELECT signal, signal_source FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

/// 设备列表接口也要能读出 `signal`（`DEVICE_SELECT` 漏列时这里会 500）
async fn signal_from_api(port: u16) -> Value {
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
async fn heartbeat_signal_lands_in_the_device_ledger() {
    let (state, _temp) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;

    // WiFi：72 → 良
    heartbeat_with_signal(&mut ws, Some(72), Some("wifi")).await;
    assert_eq!(
        signal_of(&state).await,
        (72, Some("wifi".to_string())),
        "板端 WiFi 信号应随心跳落库"
    );
    let device = signal_from_api(port).await;
    assert_eq!(device["signal"], json!(72), "设备列表应带 signal");
    assert_eq!(device["signalSource"], json!("wifi"), "设备列表应带来源");

    // 未连 WiFi → 板端退 4G：45 → 中
    heartbeat_with_signal(&mut ws, Some(45), Some("cellular")).await;
    assert_eq!(signal_of(&state).await, (45, Some("cellular".to_string())));

    // 没连网 / 老客户端：不带 signal，库里保留上一次的真实值（不刷成 0）
    heartbeat_with_signal(&mut ws, None, None).await;
    assert_eq!(signal_of(&state).await, (45, Some("cellular".to_string())));

    // 老客户端只带 signal 不带来源：来源置空（不让旧标签配新数值）
    heartbeat_with_signal(&mut ws, Some(61), None).await;
    assert_eq!(signal_of(&state).await, (61, None));

    // 不认识的来源不瞎标
    heartbeat_with_signal(&mut ws, Some(70), Some("satellite")).await;
    assert_eq!(signal_of(&state).await, (70, None));

    // 越界值夹到 0~100（nmcli 偶尔给负数或 100+）
    heartbeat_with_signal(&mut ws, Some(130), Some("wifi")).await;
    assert_eq!(signal_of(&state).await, (100, Some("wifi".to_string())));
    heartbeat_with_signal(&mut ws, Some(-3), Some("wifi")).await;
    assert_eq!(signal_of(&state).await, (0, Some("wifi".to_string())));
}
