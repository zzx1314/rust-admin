//! 设备管理里为设备选用「园区下的某一张地图」（`devices.map_version_id`）。
//!
//! 契约：
//! 1. 编辑设备可选园区绑定的地图；必须属于该园区（跨园区 / 已归档 / 未选园区都 400）；
//! 2. 选中的地图大于 `active_map_id`（上次上报），`register_ack` 的定位目标按它下发；
//! 3. 修改设备地图后自动下发「重新定位」（载图 + 重定位），payload 带 `mapId` / `mapDir`；
//! 4. 换园区 / 解除绑定清空人工选定地图，回退到园区默认基线。

mod common;

use common::*;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::domain::gateway_types::PendingCommand;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::broadcast;
use tower::ServiceExt;

async fn put_device(app: axum::Router, token: &str, id: i64, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::put(format!("/api/devices/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

async fn first_park_device(state: &AppState) -> (i64, String) {
    sqlx::query_as("SELECT id, device_id FROM devices WHERE park_id = 1 LIMIT 1")
        .fetch_one(&state.db)
        .await
        .expect("种子数据里园区 1 应有设备")
}

/// 园区 1 的第二张可用地图（测试里把 v2.0 从已归档改回已发布并写好本体目录名）
async fn second_park_map(state: &AppState, dir: &str) -> String {
    let map_id = "MAP-ZJ-01@v2.0".to_string();
    sqlx::query("UPDATE map_versions SET status = '已发布', source_ref = ?1 WHERE id = ?2")
        .bind(format!("/ota/alg_data/map/history_map/{dir}"))
        .bind(&map_id)
        .execute(&state.db)
        .await
        .expect("准备第二张地图失败");
    map_id
}

async fn connect_ws(state: &AppState, device_code: &str) -> broadcast::Receiver<PendingCommand> {
    let (tx, rx) = broadcast::channel(8);
    state
        .device_connections
        .write()
        .await
        .insert(device_code.to_string(), tx);
    rx
}

async fn recv_command(rx: &mut broadcast::Receiver<PendingCommand>) -> PendingCommand {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("5s 内应收到下发指令")
        .expect("指令通道异常")
}

#[tokio::test]
async fn editing_device_map_saves_and_triggers_relocalize() {
    let (state, _db) = test_state().await;
    complete_seed_tasks(&state).await;
    let app = build_router(state.clone());
    let token = login(&app).await;
    let (id, code) = first_park_device(&state).await;
    mark_device_dispatchable(&state, &code).await;
    let map_id = second_park_map(&state, "2026_11_23_10_49_02").await;

    // 不改地图时不应下发重新定位
    let mut rx = connect_ws(&state, &code).await;
    let (status, body) = put_device(
        app.clone(),
        &token,
        id,
        json!({ "deviceId": code, "parkId": 1, "battery": 66 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "改设备应成功: {body}");
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "没改地图不该触发重新定位"
    );

    // 选中园区 1 的另一张图 → 落库并下发「重新定位」（带业务 ID + 本体目录名）
    let (status, body) = put_device(
        app.clone(),
        &token,
        id,
        json!({ "deviceId": code, "parkId": 1, "mapVersionId": map_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "选园区地图应成功: {body}");
    assert_eq!(body["data"]["mapVersionId"].as_str(), Some(map_id.as_str()));
    let frame = recv_command(&mut rx).await;
    assert_eq!(frame.cmd_type, "remote_command");
    assert_eq!(frame.payload["command"], "重新定位");
    assert_eq!(frame.payload["params"]["params"]["mapId"], map_id);
    assert_eq!(
        frame.payload["params"]["params"]["mapDir"], "2026_11_23_10_49_02",
        "必须下发本体目录名（source_ref 末段）: {frame:?}"
    );

    // 清回跟随园区默认（显式 null）→ 清空字段并再次触发到园区基线
    let (status, body) = put_device(
        app.clone(),
        &token,
        id,
        json!({ "deviceId": code, "parkId": 1, "mapVersionId": null }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "清空设备地图应成功: {body}");
    assert!(body["data"]["mapVersionId"].is_null(), "{body}");
    let frame = recv_command(&mut rx).await;
    assert_eq!(frame.payload["command"], "重新定位");
    assert_eq!(
        frame.payload["params"]["params"]["mapId"], "MAP-ZJ-01@v2.1",
        "清空后应回退园区默认基线: {frame:?}"
    );
}

#[tokio::test]
async fn device_map_must_belong_to_the_park_and_not_be_archived() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let token = login(&app).await;
    let (id, code) = first_park_device(&state).await;

    // 别的园区的地图 → 400
    let (status, body) = put_device(
        app.clone(),
        &token,
        id,
        json!({ "deviceId": code, "parkId": 1, "mapVersionId": "MAP-LG-01@v1.4" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["msg"]
            .as_str()
            .unwrap_or_default()
            .contains("不属于园区"),
        "{body}"
    );

    // 已归档的地图 → 400
    let (status, body) = put_device(
        app.clone(),
        &token,
        id,
        json!({ "deviceId": code, "parkId": 1, "mapVersionId": "MAP-ZJ-01@v2.0" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("已归档"),
        "{body}"
    );

    // 未选园区却选地图（新建）→ 400
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/devices")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "deviceId": "RD-NO-PARK-MAP",
                        "parkId": null,
                        "mapVersionId": "MAP-ZJ-01@v2.1"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("园区"),
        "{body}"
    );
}

#[tokio::test]
async fn changing_park_or_unbinding_clears_the_selected_map() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let token = login(&app).await;
    let (id, code) = first_park_device(&state).await;
    let map_id = "MAP-ZJ-01@v2.1".to_string();
    sqlx::query("UPDATE devices SET map_version_id = ?1 WHERE id = ?2")
        .bind(&map_id)
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();

    // 换园区（不带 mapVersionId）→ 旧园区的选图不保留
    let (status, body) = put_device(
        app.clone(),
        &token,
        id,
        json!({ "deviceId": code, "parkId": 2 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["data"]["mapVersionId"].is_null(), "{body}");

    // 解除绑定同样清空
    sqlx::query("UPDATE devices SET map_version_id = ?1 WHERE id = ?2")
        .bind(&map_id)
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::delete(format!("/api/devices/{id}/bind"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert!(body["data"]["mapVersionId"].is_null(), "{body}");
}

/// 人工选定的地图优先于设备心跳上报的 `active_map_id`，`register_ack` 按它下发定位目标。
#[tokio::test]
async fn register_ack_prefers_the_selected_device_map() {
    let (state, _db) = test_state().await;
    let device_code = "RD-MAPSELECT-1";
    sqlx::query(
        "INSERT INTO devices (device_id, model, park_id, status, battery, signal, temperature,
            runtime_minutes, odometer, current_task_name, firmware, created_at, updated_at,
            active_map_id, map_version_id)
         VALUES (?1, 'X30-Pro', 1, '待绑定', 100, 0, 32.0, 0, 0, '—', 'v2.6.1',
            '2026-01-01 00:00:00', '2026-01-01 00:00:00', 'MAP-ZJ-01@v2.1', 'MAP-ZJ-01@v2.0')",
    )
    .bind(device_code)
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query("UPDATE map_versions SET source_ref = ?1 WHERE id = 'MAP-ZJ-01@v2.0'")
        .bind("/ota/alg_data/map/history_map/2026_11_23_10_49_02")
        .execute(&state.db)
        .await
        .unwrap();

    let port = spawn_server(state.clone()).await;
    let (_ws, ack) = register_and_capture_ack(port, device_code).await;
    assert_eq!(ack["mapId"], "MAP-ZJ-01@v2.0", "{ack}");
    assert_eq!(
        ack["mapDir"], "2026_11_23_10_49_02",
        "人工选图优先于 active_map_id，并带本体目录名: {ack}"
    );
}

async fn register_and_capture_ack(port: u16, device_id: &str) -> (DeviceWs, Value) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws/device"))
        .await
        .expect("设备连不上网关");
    ws.send(Message::Text(
        json!({
            "msgType": "register",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "deviceId": device_id,
                "secret": null,
                "model": "X30-Pro",
                "firmware": "test-fw",
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送注册帧失败");
    let ack = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).expect("消息不是合法 JSON");
                    if value["msgType"] == "register_ack" {
                        return value["payload"].clone();
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => panic!("注册连接异常: {error}"),
                None => panic!("注册连接已关闭"),
            }
        }
    })
    .await
    .expect("5s 内没有收到 register_ack");
    (ws, ack)
}

/// 在「绑定园区」弹窗里换园区同样要触发载图 + 重定位（按新园区默认基线）。
#[tokio::test]
async fn binding_device_to_another_park_triggers_relocalize() {
    let (state, _db) = test_state().await;
    complete_seed_tasks(&state).await;
    let app = build_router(state.clone());
    let token = login(&app).await;
    let (id, code) = first_park_device(&state).await;
    mark_device_dispatchable(&state, &code).await;
    let mut rx = connect_ws(&state, &code).await;

    let response = app
        .oneshot(
            Request::post(format!("/api/devices/{id}/bind"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "parkId": 2, "zoneId": null }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["data"]["parkId"], 2, "{body}");
    assert!(
        body["data"]["mapVersionId"].is_null(),
        "换园区要清空旧选图: {body}"
    );

    // 先收到 park_binding，再收到「重新定位」
    let frame = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = rx.recv().await.expect("指令通道异常");
            if frame.cmd_type == "remote_command" {
                return frame;
            }
        }
    })
    .await
    .expect("5s 内应收到重新定位指令");
    assert_eq!(frame.payload["command"], "重新定位");
    assert_eq!(
        frame.payload["params"]["params"]["mapId"], "MAP-LG-01@v1.4",
        "应按新园区（园区 2）默认基线载图: {:?}",
        frame
    );
}
