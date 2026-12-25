//! 航点「跳过（不下发）」：`routeData.points[].skip = true` 的点在任务下发前剔除，
//! 快照与客户端收到的是同一份（下标从 0 重新连续），全部跳过时拒绝下发。

mod common;

use common::*;
use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-002";
const TASK_CODE: &str = "TK-SKIP-1";

async fn test_state() -> (AppState, TempDb) {
    let (state, db) = test_state_for_service().await;
    mark_device_dispatchable(&state, DEVICE_CODE).await;
    (state, db)
}

async fn insert_real_map(pool: &sqlx::SqlitePool) -> String {
    let map_id = "TEST-MAP@v1.0";
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, status, map_width, map_height, file_path, source, created_at)
         VALUES (?1, 1, 'TEST-MAP', 'v1.0', 'test_map', 'ROS map_server', '-14.85, -13.45, 0.0',
            '0.05 m/px', '已发布', 1088, 940, 'maps/test-model.zip', 'backend', '2026-11-01 00:00:00')",
    )
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap();
    map_id.to_string()
}

async fn insert_route(pool: &sqlx::SqlitePool, map_id: &str, code: &str, all_skipped: bool) -> i64 {
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            {"name": "P1", "x": -10.0, "y": -10.0, "dwell": 0, "heading": 0,
             "headingMode": "manual", "onFail": "终止任务", "skip": all_skipped, "actions": []},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 5, "heading": 0,
             "headingMode": "manual", "onFail": "终止任务", "skip": true, "actions": []},
            {"name": "P3", "x": 0.0, "y": 0.0, "dwell": 5, "heading": 90,
             "headingMode": "manual", "onFail": "跳过继续", "skip": all_skipped, "actions": []},
            {"name": "P4", "x": 5.0, "y": 5.0, "dwell": 0, "heading": 0,
             "headingMode": "manual", "onFail": "终止任务", "skip": all_skipped, "actions": []}
        ],
        "legs": [
            {"speed": 1.2, "actions": [{"type": "语音播报", "param": "L1"}]},
            {"speed": 1.2, "actions": [{"type": "语音播报", "param": "L2"}]},
            {"speed": 1.2, "actions": [{"type": "语音播报", "param": "L3"}]}
        ],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, '跳过航点路线', 1, '已发布', 'v1.0', '往返', 1.2, ?2, 4, 14.1,
            12, 0, ?3, '2026-11-01 00:00:00', '2026-11-01 00:00:00', 1)",
    )
    .bind(code)
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64, task_code: &str) -> i64 {
    let device_pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(pool)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            created_at, updated_at)
         VALUES (?1, '跳过航点', '定时巡检', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
            '待执行', 0, '已发布', ?4, ?4)
         RETURNING id",
    )
    .bind(task_code)
    .bind(device_pk)
    .bind(route_id)
    .bind(&stamp)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 设备上报一条进度；等服务端 ack（保证写库已经发生）
async fn report(ws: &mut DeviceWs, payload: Value) {
    ws.send(Message::Text(
        json!({ "msgType": "task_progress", "payload": payload }).to_string(),
    ))
    .await
    .expect("发送进度帧失败");
    next_msg_type(ws, "task_progress_ack").await;
}

#[tokio::test]
async fn skipped_waypoints_are_not_dispatched_and_snapshot_matches() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id, "RT-SKIP-1", false).await;
    let id = insert_task(&state.db, route_id, TASK_CODE).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);

    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    let points = frame["payload"]["routeData"]["points"]
        .as_array()
        .expect("routeData.points");
    let names: Vec<&str> = points
        .iter()
        .map(|point| point["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, vec!["P1", "P3", "P4"], "P2 标记跳过不应下发");
    let legs = frame["payload"]["routeData"]["legs"]
        .as_array()
        .expect("routeData.legs");
    assert_eq!(legs.len(), 2, "航段跟着剩余航点数对齐");
    assert_eq!(legs[0]["actions"][0]["param"], json!("L1"));
    assert_eq!(
        legs[1]["actions"][0]["param"],
        json!("L3"),
        "P2 出发的 L2 被剔除"
    );

    let snapshot: Option<String> =
        sqlx::query_scalar("SELECT route_snapshot FROM tasks WHERE id = ?1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    let snapshot: Value = serde_json::from_str(&snapshot.expect("应写路线快照")).unwrap();
    let snapshot_names: Vec<&str> = snapshot["routeData"]["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        snapshot_names,
        vec!["P1", "P3", "P4"],
        "任务地图用的快照与下发一致"
    );
}

#[tokio::test]
async fn all_skipped_waypoints_are_rejected() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let _ws = register_device(port, DEVICE_CODE).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id, "RT-SKIP-ALL", true).await;
    let id = insert_task(&state.db, route_id, "TK-SKIP-ALL").await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 400);
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(
        message.contains("跳过") || message.contains("可下发"),
        "拒绝原因要说明所有航点都被跳过: {body}"
    );
}

/// 跳过点剔除后下标重新连续：客户端上报的失败点下标必须按**剔除后的路线**套用
/// 异常策略（否则会错套到被跳过的 P2 的「终止任务」上，不再自动重派）。
#[tokio::test]
async fn failure_index_uses_the_dispatched_route_after_skipping() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id, "RT-SKIP-STRATEGY", false).await;
    let id = insert_task(&state.db, route_id, TASK_CODE).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let _frame = next_msg_type(&mut ws, "task_dispatch").await;

    // 下发路线 = [P1, P3(跳过继续), P4]；上报失败点下标 1 = P3 → 应触发「跳过继续」
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "执行中", "progress": 30,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.point_completed",
            "message": "航点作业完成",
        }),
    )
    .await;
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": 30,
            "failedIndex": 1, "stage": "patrol.point_completed",
            "message": "巡检任务失败: 到点拍照失败",
        }),
    )
    .await;

    let (status, resume, skipped): (String, Option<i64>, i64) = sqlx::query_as(
        "SELECT task_status, resume_index, skipped_waypoints FROM tasks WHERE task_code = ?1",
    )
    .bind(TASK_CODE)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(status, "异常");
    assert_eq!(
        resume,
        Some(2),
        "按剔除后的路线，P3 是下标 1，跳过后从下标 2 继续"
    );
    assert_eq!(skipped, 1);

    let frame = next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("按 P3 的「跳过继续」应自动重派");
    assert_eq!(frame["payload"]["startIndex"], json!(2));
    assert_eq!(
        frame["payload"]["routeData"]["points"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "重派载荷仍是不含跳过点的三条航点"
    );
}
