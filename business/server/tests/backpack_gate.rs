//! 「计划的动作依赖背包服务（板端 `backpack-agent`）但背包服务异常」的下发门禁。
//!
//! 现场背景：AI 识别 / 拍照 / 录像 / 语音播报 / 红外测温 / 灯光都由设备客户端在板端
//! 调 `127.0.0.1:8000` 的背包 Agent；Agent 挂了 / 没起来时平台照样把任务推下去，
//! 巡检能走完但那些动作一个都执行不了，现场只看到「任务跑了、什么都没拍到」。
//!
//! 现在客户端 30s 探一次 `GET /api/cameras` 随心跳上报（`devices.backpack_ok` /
//! `backpack_error` / `backpack_at`），平台下发前按计划是否含这些动作做门禁：
//!
//! 1. 含依赖动作 + 快照新鲜且异常 → 人工下发 400 + 可照着做的提示，任务保持待执行；
//! 2. 不含依赖动作（纯导航巡检）→ 背包挂了也照常下发；
//! 3. 快照过期 / 老客户端没上报过 / 模拟模式 → 当「不知道」，不拦（升级不堵老现场）。

mod common;

use common::*;

use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-002";
const TASK_CODE: &str = "TK-BACKPACK-1";
const MAP_ID: &str = "TEST-MAP@v1.0";
const MAP_DIR: &str = "2026_12_02_10_30_00";

async fn test_state() -> (AppState, TempDb) {
    let (state, db) = test_state_for_service().await;
    mark_device_dispatchable(&state, DEVICE_CODE).await;
    // 门禁只对真机生效（模拟模式跳过，前端联调用）——这里按真实设备跑
    sqlx::query("UPDATE devices SET run_mode = 'robot' WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("设置真机模式失败");
    (state, db)
}

async fn insert_real_map(pool: &sqlx::SqlitePool) -> String {
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, status, map_width, map_height, file_path, source_ref, source,
            created_at)
         VALUES (?1, 1, 'TEST-MAP', 'v1.0', 'test_map', 'ROS map_server',
            '-14.85, -13.45, 0.0', '0.05 m/px', '已发布', 1088, 940, 'maps/test-model.zip',
            ?2, 'backend', '2026-12-01 00:00:00')",
    )
    .bind(MAP_ID)
    .bind(format!("/ota/alg_data/map/history_map/{MAP_DIR}"))
    .execute(pool)
    .await
    .unwrap();
    MAP_ID.to_string()
}

/// 2 个航点的可下发路线，P1 上挂给定的动作列表
async fn insert_route(pool: &sqlx::SqlitePool, map_id: &str, actions: Value) -> i64 {
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            {"name": "P1", "x": -10.0, "y": -10.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": actions},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []}
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES ('RT-BACKPACK-1', '背包门禁路线', 1, '已发布', 'v1.0', '往返', 1.2, ?1, 2, 7.1,
            6, 0, ?2, '2026-12-01 00:00:00', '2026-12-01 00:00:00', 1)",
    )
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64) -> i64 {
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
         VALUES (?1, '背包门禁', '临时任务', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
            '待执行', 0, '已发布', ?4, ?4)
         RETURNING id",
    )
    .bind(TASK_CODE)
    .bind(device_pk)
    .bind(route_id)
    .bind(&stamp)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 设备心跳带来的背包服务健康快照（平台侧落库的样子）
async fn set_backpack(
    pool: &sqlx::SqlitePool,
    ok: Option<bool>,
    error: Option<&str>,
    reported_secs_ago: i64,
) {
    let at = (chrono::Local::now() - chrono::Duration::seconds(reported_secs_ago))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    sqlx::query(
        "UPDATE devices SET backpack_ok = ?1, backpack_error = ?2, backpack_at = ?3
         WHERE device_id = ?4",
    )
    .bind(ok.map(i64::from))
    .bind(error)
    .bind(at)
    .bind(DEVICE_CODE)
    .execute(pool)
    .await
    .expect("写入背包服务快照失败");
}

async fn dispatch_task(port: u16, token: &str, id: i64) -> (u16, Value) {
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(token)
        .send()
        .await
        .expect("下发请求失败");
    let status = response.status().as_u16();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn task_status(state: &AppState) -> String {
    sqlx::query_scalar("SELECT task_status FROM tasks WHERE task_code = ?1")
        .bind(TASK_CODE)
        .fetch_one(&state.db)
        .await
        .expect("任务应存在")
}

/// 准备好「设备在线 + 有地图、路线、任务」的现场
async fn setup(state: &AppState, actions: Value) -> (u16, String, i64) {
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, DEVICE_CODE).await;
    tokio::spawn(async move { while let Some(Ok(_)) = ws.next().await {} });
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    // 本体此刻正载着这张图 → 地图门禁直接放行，只验证背包门禁
    sqlx::query("UPDATE devices SET active_map_id = ?1 WHERE device_id = ?2")
        .bind(&map_id)
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写入当前地图失败");
    let route_id = insert_route(&state.db, &map_id, actions).await;
    let task_id = insert_task(&state.db, route_id).await;
    (port, token, task_id)
}

async fn register_device(port: u16, device_code: &str) -> common::DeviceWs {
    common::register_device(port, device_code).await
}

/// 计划含 AI 动作 + 背包服务报异常 → 400 + 提示，任务保持待执行
#[tokio::test]
async fn dispatch_is_blocked_when_backpack_is_down_and_plan_needs_it() {
    let (state, _db) = test_state().await;
    set_backpack(
        &state.db,
        Some(false),
        Some("请求失败: connection refused"),
        5,
    )
    .await;
    let (port, token, task_id) = setup(&state, json!([{"type": "AI 识别", "scene": "fire"}])).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 400, "背包服务异常时必须拒绝下发：{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(
        message.contains("背包服务异常"),
        "提示要写清是背包服务异常：{message}"
    );
    assert!(
        message.contains("AI 识别"),
        "提示要列出依赖背包服务的动作：{message}"
    );
    assert!(
        message.contains("backpack-agent"),
        "提示要告诉现场是板端 backpack-agent 的问题：{message}"
    );
    assert!(
        message.contains("connection refused"),
        "要带上客户端上报的异常原因：{message}"
    );
    assert_eq!(
        task_status(&state).await,
        "待执行",
        "被拦下的任务必须留在待执行（不能假装已下发）"
    );
}

/// 纯导航计划（没有依赖背包服务的动作）→ 背包挂了也照常下发
#[tokio::test]
async fn plain_patrol_passes_when_backpack_is_down() {
    let (state, _db) = test_state().await;
    set_backpack(&state.db, Some(false), Some("HTTP 503"), 5).await;
    let (port, token, task_id) = setup(&state, json!([])).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "不含依赖动作的巡检不该被背包门禁拦：{body}");
    assert_eq!(task_status(&state).await, "执行中");
}

/// 背包服务正常 → 含动作的计划正常下发
#[tokio::test]
async fn dispatch_passes_when_backpack_is_healthy() {
    let (state, _db) = test_state().await;
    set_backpack(&state.db, Some(true), None, 5).await;
    let (port, token, task_id) = setup(&state, json!([{"type": "可见光拍照"}])).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "背包服务正常就该下发：{body}");
    assert_eq!(task_status(&state).await, "执行中");
}

/// 过期快照（超过 `BACKPACK_FRESH_SECS`）不当证据：不拦，等心跳刷新
#[tokio::test]
async fn stale_backpack_report_does_not_block_dispatch() {
    let (state, _db) = test_state().await;
    set_backpack(&state.db, Some(false), Some("HTTP 503"), 3600).await;
    let (port, token, task_id) = setup(&state, json!([{"type": "录像采集"}])).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "过期快照不能拿来拦任务：{body}");
}

/// 老客户端 / 从未上报过背包服务状态 → NULL = 不知道，行为与升级前一致
#[tokio::test]
async fn old_client_without_backpack_report_is_not_blocked() {
    let (state, _db) = test_state().await;
    let (port, token, task_id) = setup(&state, json!([{"type": "语音播报"}])).await;

    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "没上报过就当不知道，不拦：{body}");
}

/// 心跳 `backpackOk` / `backpackError` 链路：上报后立即生效，恢复后放行
#[tokio::test]
async fn heartbeat_carries_backpack_health() {
    let (state, _db) = test_state().await;
    let (port, token, task_id) = setup(&state, json!([{"type": "AI 识别"}])).await;
    let mut ws = register_device(port, DEVICE_CODE).await;

    // ① 心跳报背包服务异常 → 下发被拦
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "payload": { "backpackOk": false, "backpackError": "HTTP 502" },
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    next_msg_type(&mut ws, "heartbeat_ack").await;
    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 400, "心跳报背包异常就要拦：{body}");
    let message = body["msg"].as_str().unwrap_or_default();
    assert!(message.contains("HTTP 502"), "{message}");

    // ② 心跳改口说恢复正常 → 放行，且异常原因清掉
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "payload": { "backpackOk": true },
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    next_msg_type(&mut ws, "heartbeat_ack").await;
    let (status, body) = dispatch_task(port, &token, task_id).await;
    assert_eq!(status, 200, "背包恢复后应该放行：{body}");
    let stored_error: Option<String> =
        sqlx::query_scalar("SELECT backpack_error FROM devices WHERE device_id = ?1")
            .bind(DEVICE_CODE)
            .fetch_one(&state.db)
            .await
            .expect("设备应存在");
    assert_eq!(stored_error, None, "恢复后要清掉上次的异常原因");
}
