//! 设备「当前任务」只反映真正在跑的任务。
//!
//! 现场（2026-12-18，`0202222672400046`）：狗早已跑完、设备状态是「在线待命」，
//! 设备管理里「当前任务」却一直挂着上一轮巡检名。两个来源叠在一起：
//! 1. 任务报「已完成」时把 `devices.current_task_name` 清成「—」，但客户端可能还有
//!    一条**收尾前构造好的心跳**在路上，带着上一轮任务名到达后又把它写了回去；
//!    之后心跳不带任务时服务端又不会清，残留就一直留着；
//! 2. 设备运行态快照 `currentTask` 取的是「该设备最新一条任务」而不看状态，
//!    已完成 / 异常 / 待执行的历史任务也会被当成「当前任务」展示。

mod common;

use common::*;

use axum::body::Body;
use axum::http::Request;
use futures_util::SinkExt;
use robodog_ops_server::app::{AppState, build_router};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

const DEVICE_CODE: &str = "RD-CURRENT-1";

async fn heartbeat(ws: &mut DeviceWs, current_task: Option<&str>) {
    let mut payload = json!({ "battery": 80 });
    if let Some(task) = current_task {
        payload["currentTask"] = json!(task);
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

async fn device_pk(state: &AppState, code: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(code)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里")
}

async fn insert_task(state: &AppState, task_code: &str, name: &str, status: &str) -> i64 {
    let pk = device_pk(state, DEVICE_CODE).await;
    let stamp = "2026-01-01 00:00:00";
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, device_id, task_status, progress,
            created_at, updated_at, progress_updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5, ?5) RETURNING id",
    )
    .bind(task_code)
    .bind(name)
    .bind(pk)
    .bind(status)
    .bind(stamp)
    .fetch_one(&state.db)
    .await
    .expect("插入任务失败")
}

async fn current_task_name(state: &AppState, code: &str) -> Option<String> {
    sqlx::query_scalar("SELECT current_task_name FROM devices WHERE device_id = ?1")
        .bind(code)
        .fetch_one(&state.db)
        .await
        .expect("查设备失败")
}

#[tokio::test]
async fn a_late_heartbeat_cannot_resurrect_a_finished_task() {
    let (state, _temp) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    insert_task(&state, "TK-OLD", "上一轮巡检", "已完成").await;

    // 任务收尾前构造、收尾后才到达的旧心跳仍带着上一轮任务名
    heartbeat(&mut ws, Some("上一轮巡检")).await;

    assert_eq!(
        current_task_name(&state, DEVICE_CODE).await.as_deref(),
        Some("—"),
        "已完成的任务名不能被心跳重新写回「当前任务」"
    );
}

#[tokio::test]
async fn heartbeat_clears_a_stale_task_name_when_nothing_is_running() {
    let (state, _temp) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    sqlx::query("UPDATE devices SET current_task_name = '上一轮巡检' WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写入残留任务名失败");

    heartbeat(&mut ws, None).await;

    assert_eq!(
        current_task_name(&state, DEVICE_CODE).await.as_deref(),
        Some("—"),
        "空闲设备的历史残留任务名应随心跳清掉"
    );
}

#[tokio::test]
async fn heartbeat_shows_the_running_task() {
    let (state, _temp) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    insert_task(&state, "TK-RUN", "当前巡检", "执行中").await;

    heartbeat(&mut ws, Some("当前巡检")).await;

    assert_eq!(
        current_task_name(&state, DEVICE_CODE).await.as_deref(),
        Some("当前巡检")
    );
}

#[tokio::test]
async fn runtime_snapshot_only_reports_an_active_task() {
    let (state, _temp) = test_state_with_token(Some(SERVICE_TOKEN)).await;
    let port = spawn_server(state.clone()).await;
    let _ws = register_device(port, DEVICE_CODE).await;
    insert_task(&state, "TK-DONE", "上一轮巡检", "已完成").await;
    insert_task(&state, "TK-DRAFT", "下一轮巡检", "待执行").await;
    let app = build_router(state.clone());

    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/api/zentai/devices/{DEVICE_CODE}/runtime"))
                .header("x-service-token", SERVICE_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body = json_body(response).await;
    assert!(
        body["data"]["currentTask"].is_null(),
        "没有执行中 / 已暂停的任务时不该返回历史任务: {}",
        body["data"]["currentTask"]
    );

    insert_task(&state, "TK-ACTIVE", "正在跑的巡检", "执行中").await;
    let response = app
        .oneshot(
            Request::get(format!("/api/zentai/devices/{DEVICE_CODE}/runtime"))
                .header("x-service-token", SERVICE_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = json_body(response).await;
    assert_eq!(body["data"]["currentTask"]["taskName"], "正在跑的巡检");
}
