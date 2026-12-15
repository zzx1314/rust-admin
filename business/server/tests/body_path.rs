//! 本体规划路径（1405 局部 / 1407 全局）→ 任务监控地图的整条链路。
//!
//! 现场问题：任务监控地图上只有「我们下发的航点直连」，狗实际绕开障碍走的那条线
//! 谁也看不到，运维只能问「它为什么不走直线」。协议 §2.2.2.4 把本体自己规划的
//! 路径推在 bulkdata 上（1405 局部 / 1407 全局），客户端按任务号转发上来，
//! 平台只做**进程内缓存**（不落库），任务页按任务号查。
//!
//! 这里守住四条口径：
//! 1. 全局路径能查到（含 `frame` 与执行期位姿）；
//! 2. **任务号对不上就返回空**——不能把上一轮巡检的路径画在新任务的地图上；
//! 3. 任务终态（完成 / 异常 / 取消）就清掉，页面不该再挂着那条线；
//! 4. 设备离线时清掉。
//!
//! 老客户端根本不发这两条消息：接口照常返回空数组，不是 404 / 500。

mod common;

use common::*;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_util::SinkExt;
use robodog_ops_server::app::{AppState, build_router};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

const DEVICE_CODE: &str = "RD-002";

async fn test_state() -> (AppState, TempDb) {
    test_state_for_service().await
}

async fn register_device(port: u16, device_id: &str) -> DeviceWs {
    common::register_device(port, device_id).await
}

async fn send_msg(ws: &mut DeviceWs, msg_type: &str, payload: Value) {
    ws.send(Message::Text(
        json!({"msgType": msg_type, "ts": "2026-01-01 00:00:00", "payload": payload}).to_string(),
    ))
    .await
    .expect("发送消息失败");
}

/// WS 处理是异步的：发完消息后要等它落进缓存，用查询自身轮询代替 sleep
async fn wait_for(app: &Router, token: &str, path: &str, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let request = Request::get(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path} 应返回 200");
        let body = json_body(response).await;
        if check(&body["data"]) {
            return body["data"].clone();
        }
        if std::time::Instant::now() > deadline {
            panic!("{path} 在 5s 内没有达到预期状态，最后一次：{body}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn device_row_id(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

#[tokio::test]
async fn global_path_and_pose_reach_the_task_map() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let port = spawn_router(app.clone()).await;
    let token = login(&app).await;
    let id = device_row_id(&state).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    send_msg(
        &mut ws,
        "path",
        json!({
            "taskCode": "TK-1",
            "navTaskId": "nav-abc",
            "kind": "global",
            "frame": "map",
            "points": [[0.0, 0.0], [3.5, 4.5], [8.0, 9.0]],
        }),
    )
    .await;
    send_msg(
        &mut ws,
        "body_pose",
        json!({"taskCode": "TK-1", "x": 1.5, "y": 2.5, "yaw": 1.0}),
    )
    .await;

    let data = wait_for(
        &app,
        &token,
        &format!("/api/devices/{id}/path?taskCode=TK-1"),
        |data| {
            data["global"]["points"]
                .as_array()
                .is_some_and(|points| points.len() == 3)
                && !data["pose"].is_null()
        },
    )
    .await;

    assert_eq!(data["taskCode"], "TK-1");
    assert_eq!(data["navTaskId"], "nav-abc");
    assert_eq!(
        data["global"]["frame"], "map",
        "map 系的路径才能叠在栅格地图上"
    );
    assert_eq!(
        data["global"]["points"],
        json!([[0.0, 0.0], [3.5, 4.5], [8.0, 9.0]])
    );
    let pose = &data["pose"];
    assert_eq!(pose["x"], 1.5, "执行期位姿要一起带出来（心跳 10s 太粗）");
    assert_eq!(pose["y"], 2.5);
    assert_eq!(pose["yaw"], 1.0);
}

#[tokio::test]
async fn a_path_from_a_previous_task_is_not_served() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let port = spawn_router(app.clone()).await;
    let token = login(&app).await;
    let id = device_row_id(&state).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    send_msg(
        &mut ws,
        "path",
        json!({
            "taskCode": "TK-old",
            "kind": "global",
            "frame": "map",
            "points": [[0.0, 0.0], [1.0, 1.0]],
        }),
    )
    .await;
    wait_for(
        &app,
        &token,
        &format!("/api/devices/{id}/path?taskCode=TK-old"),
        |data| {
            data["global"]["points"]
                .as_array()
                .is_some_and(|points| points.len() == 2)
        },
    )
    .await;

    // 新一轮任务：上一轮那条线不能画上去（现场会看着像「狗要绕回上一轮的地方去」）
    let request = Request::get(format!("/api/devices/{id}/path?taskCode=TK-new"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let body = json_body(response).await;
    assert_eq!(
        body["data"]["global"]["points"],
        json!([]),
        "任务号对不上必须返回空：{body}"
    );
    assert_eq!(body["data"]["taskCode"], Value::Null);
}

#[tokio::test]
async fn a_finished_task_clears_the_path() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let port = spawn_router(app.clone()).await;
    let token = login(&app).await;
    let id = device_row_id(&state).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    send_msg(
        &mut ws,
        "path",
        json!({
            "taskCode": "TK-1",
            "kind": "global",
            "frame": "map",
            "points": [[0.0, 0.0], [1.0, 1.0]],
        }),
    )
    .await;
    wait_for(
        &app,
        &token,
        &format!("/api/devices/{id}/path?taskCode=TK-1"),
        |data| {
            data["global"]["points"]
                .as_array()
                .is_some_and(|points| !points.is_empty())
        },
    )
    .await;

    // 任务跑完了：客户端不再推路径，平台这边也得把线收掉（否则页面永远挂着它）
    send_msg(
        &mut ws,
        "task_progress",
        json!({
            "taskCode": "TK-1",
            "status": "已完成",
            "progress": 100,
            "message": "巡检完成",
        }),
    )
    .await;
    wait_for(
        &app,
        &token,
        &format!("/api/devices/{id}/path?taskCode=TK-1"),
        |data| {
            data["global"]["points"]
                .as_array()
                .is_some_and(|points| points.is_empty())
        },
    )
    .await;
}

#[tokio::test]
async fn disconnecting_clears_the_path() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let port = spawn_router(app.clone()).await;
    let token = login(&app).await;
    let id = device_row_id(&state).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    send_msg(
        &mut ws,
        "path",
        json!({
            "taskCode": "TK-1",
            "kind": "global",
            "frame": "map",
            "points": [[0.0, 0.0], [2.0, 2.0]],
        }),
    )
    .await;
    wait_for(
        &app,
        &token,
        &format!("/api/devices/{id}/path?taskCode=TK-1"),
        |data| {
            data["global"]["points"]
                .as_array()
                .is_some_and(|points| !points.is_empty())
        },
    )
    .await;

    ws.close(None).await.expect("关闭连接失败");
    wait_for(
        &app,
        &token,
        &format!("/api/devices/{id}/path?taskCode=TK-1"),
        |data| {
            data["global"]["points"]
                .as_array()
                .is_some_and(|points| points.is_empty())
        },
    )
    .await;
}

/// 老客户端 / 不推 1405、1407 的固件：接口照常返回空对象，不是 404 / 500。
#[tokio::test]
async fn a_client_without_paths_gets_an_empty_result() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let port = spawn_router(app.clone()).await;
    let token = login(&app).await;
    let id = device_row_id(&state).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    send_msg(
        &mut ws,
        "heartbeat",
        json!({"battery": 80, "bodyOnline": true, "mode": "robot"}),
    )
    .await;
    next_msg_type(&mut ws, "heartbeat_ack").await;

    let request = Request::get(format!("/api/devices/{id}/path?taskCode=TK-1"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["data"]["global"]["points"], json!([]));
    assert_eq!(body["data"]["local"]["points"], json!([]));
    assert_eq!(body["data"]["global"]["frame"], Value::Null);
    assert_eq!(body["data"]["pose"], Value::Null);
}
