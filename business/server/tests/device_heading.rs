//! 设备当前朝向上报的回归测试。
//!
//! 现场「实时打点」以前只能按设备实时位置落点，新航点到点朝向只能靠手填 / 自动。
//! 现在设备客户端随心跳上报当前朝向 `heading`（度，地图系 0° = +X、逆时针为正），
//! 平台落 `devices.heading`，路线编辑器实时打点时直接作为新航点的「到点朝向」。
//!
//! 这个用例守三条：
//! 1. 心跳带 `heading` → 落库并能从 `GET /api/devices` 读回（`DEVICE_SELECT` 漏列会 500）；
//! 2. 心跳**不带** `heading`（老客户端 / 还没收到可信位姿）→ 保留库里原值；
//! 3. 越界 / 负角度归一化到 `[0,360)`（`-90` → `270`）。

mod common;

use common::*;

use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-HEADING-1";

/// 上报一帧心跳（`heading` 由调用方决定是否带，模拟老客户端 / 无可靠位姿）
async fn heartbeat_with_heading(ws: &mut DeviceWs, heading: Option<f64>) {
    let mut payload = json!({
        "battery": 80,
        "bodyOnline": true,
        "mode": "robot",
        "robotMode": "remote",
        "position": "1.00, 2.00",
    });
    if let Some(heading) = heading {
        payload["heading"] = json!(heading);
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
    next_msg_type(ws, "heartbeat_ack").await;
}

async fn heading_of(state: &AppState) -> Option<f64> {
    sqlx::query_scalar("SELECT heading FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

async fn device_from_api(port: u16) -> Value {
    let token = login_http(port).await;
    let body: Value = reqwest::Client::new()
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
async fn heartbeat_heading_lands_in_the_device_ledger() {
    let (state, _temp) = test_state_for_service().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    assert_eq!(heading_of(&state).await, None, "新注册设备还没上报朝向");

    heartbeat_with_heading(&mut ws, Some(271.3)).await;
    assert_eq!(heading_of(&state).await, Some(271.3));
    let device = device_from_api(port).await;
    assert_eq!(device["heading"], json!(271.3), "设备列表应带 heading");

    // 老客户端 / 没有可信位姿：不带 heading，保留库里的上次值
    heartbeat_with_heading(&mut ws, None).await;
    assert_eq!(heading_of(&state).await, Some(271.3));

    // 负角度归一化到 [0, 360)
    heartbeat_with_heading(&mut ws, Some(-90.0)).await;
    assert_eq!(heading_of(&state).await, Some(270.0));
    heartbeat_with_heading(&mut ws, Some(359.98)).await;
    assert_eq!(heading_of(&state).await, Some(0.0));
}
