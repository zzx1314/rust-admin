//! 中台设备台账「状态」同步回归。
//!
//! 现场：业务平台里设备已经离线 / 在跑任务 / 任务跑完回到在线待命，中台「设备管理」
//! 的状态还停在旧值。根因是只有「设备注册」和「心跳里台账字段变化」两条路径会推中台，
//! 断连、心跳看门狗、任务进度（执行任务 / 在线待命）、指令切状态都不推。
//! 这里用假中台记录 upsert，钉住这几条路径都会把最新状态推过去。

mod common;

use common::*;

use axum::Json;
use axum::Router;
use axum::routing::post;
use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use robodog_ops_server::device::gateway;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEVICE_CODE: &str = "RD-002";

async fn spawn_fake_zentai() -> (String, Arc<Mutex<Vec<Value>>>) {
    let records = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    let app = Router::new().route(
        "/api/dogInternal/devices/upsert",
        post(move |Json(body): Json<Value>| {
            let sink = sink.clone();
            async move {
                sink.lock().unwrap().push(body);
                Json(json!({"code": 10200, "msg": "success", "data": {}}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake zentai");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), records)
}

async fn state_with_zentai() -> (AppState, TempDb, Arc<Mutex<Vec<Value>>>) {
    let (base, records) = spawn_fake_zentai().await;
    let db_dir = temp_db("device-status-sync");
    let mut config = test_config(&db_dir.dir);
    config.zentai_base_url = Some(base);
    config.service_token = Some(SERVICE_TOKEN.to_string());
    let (state, db) = boot(config, db_dir).await;
    complete_seed_tasks(&state).await;
    (state, db, records)
}

fn pushed_statuses(records: &Arc<Mutex<Vec<Value>>>) -> Vec<String> {
    records
        .lock()
        .unwrap()
        .iter()
        .filter(|body| body["deviceId"].as_str() == Some(DEVICE_CODE))
        .filter_map(|body| body["status"].as_str().map(str::to_string))
        .collect()
}

async fn wait_for_status(records: &Arc<Mutex<Vec<Value>>>, expected: &str) {
    for _ in 0..40 {
        if pushed_statuses(records)
            .iter()
            .any(|status| status == expected)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "中台没收到状态 {expected}，收到的状态序列：{:?}",
        pushed_statuses(records)
    );
}

async fn insert_task(state: &AppState, code: &str, name: &str) {
    let pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(&state.db)
        .await
        .expect("设备应在台账里");
    let stamp = "2026-01-01 00:00:00";
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, device_id, task_status, progress,
            created_at, updated_at, progress_updated_at)
         VALUES (?1, ?2, ?3, '执行中', 0, ?4, ?4, ?4)",
    )
    .bind(code)
    .bind(name)
    .bind(pk)
    .bind(stamp)
    .execute(&state.db)
    .await
    .expect("插入任务失败");
    sqlx::query(
        "UPDATE devices SET park_id = COALESCE(park_id, 1), status = '在线待命',
            current_task_name = ?1 WHERE device_id = ?2",
    )
    .bind(name)
    .bind(DEVICE_CODE)
    .execute(&state.db)
    .await
    .expect("设备置空闲失败");
}

async fn send_progress(ws: &mut DeviceWs, task_code: &str, status: &str, progress: i64) {
    let frame = json!({
        "msgType": "task_progress",
        "ts": "2026-01-01 00:00:00",
        "payload": {
            "taskCode": task_code,
            "status": status,
            "progress": progress,
            "message": "测试上报",
        },
    });
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        frame.to_string(),
    ))
    .await
    .expect("发送 task_progress 失败");
    next_msg_type(ws, "task_progress_ack").await;
}

#[tokio::test]
async fn task_status_transitions_are_pushed_to_zentai() {
    let (state, _db, records) = state_with_zentai().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    insert_task(&state, "TK-SYNC-1", "巡检同步").await;
    records.lock().unwrap().clear();

    send_progress(&mut ws, "TK-SYNC-1", "执行中", 30).await;
    assert!(
        pushed_statuses(&records)
            .iter()
            .any(|status| status == "执行任务"),
        "任务开始后中台状态应更新为「执行任务」：{:?}",
        pushed_statuses(&records)
    );

    records.lock().unwrap().clear();
    send_progress(&mut ws, "TK-SYNC-1", "已完成", 100).await;
    assert!(
        pushed_statuses(&records)
            .iter()
            .any(|status| status == "在线待命"),
        "任务结束后中台状态应回到「在线待命」：{:?}",
        pushed_statuses(&records)
    );
}

#[tokio::test]
async fn disconnect_marks_offline_and_pushes_to_zentai() {
    let (state, _db, records) = state_with_zentai().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    records.lock().unwrap().clear();

    // 客户端断开：连接清理把台账改成「离线」，中台要跟着变
    ws.close(None).await.expect("关闭连接失败");
    wait_for_status(&records, "离线").await;
}

#[tokio::test]
async fn heartbeat_watchdog_offline_is_pushed_to_zentai() {
    let (state, _db, records) = state_with_zentai().await;
    sqlx::query(
        "UPDATE devices SET park_id = COALESCE(park_id, 1), status = '在线待命',
            last_heartbeat = '2026-01-01 00:00:00' WHERE device_id = ?1",
    )
    .bind(DEVICE_CODE)
    .execute(&state.db)
    .await
    .expect("设备置在线失败");
    records.lock().unwrap().clear();

    let offline = gateway::sweep_stale_devices(&state)
        .await
        .expect("心跳看门狗应能执行");
    assert!(offline >= 1, "超时设备应被判定离线");
    wait_for_status(&records, "离线").await;
}

#[tokio::test]
async fn self_heal_offline_is_pushed_to_zentai() {
    let (state, _db, records) = state_with_zentai().await;
    sqlx::query(
        "UPDATE devices SET park_id = COALESCE(park_id, 1), status = '在线待命'
         WHERE device_id = ?1",
    )
    .bind(DEVICE_CODE)
    .execute(&state.db)
    .await
    .expect("设备置在线失败");
    records.lock().unwrap().clear();

    let healed = gateway::mark_offline_if_online(&state.config, &state.db, DEVICE_CODE).await;
    assert!(healed, "连接池无该设备时应纠正为离线");
    wait_for_status(&records, "离线").await;
}
