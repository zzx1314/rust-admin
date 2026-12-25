//! 任务下发时冻结路线坐标（`tasks.route_snapshot`，迁移 048）的回归测试。
//!
//! 现场背景（2026-12-14）：路线 39 在 11:29:45 被改过（旧 P1 `17.43,-78.40` → 新
//! `11.582,-76.85`，差 6.3 m）。任务详情 / 监控地图按 `task.routeId` 取的是
//! **`routes` 里现在那份**，于是回看 11:15 那轮就成了「规划线停在半路、狗不在航点图标上」
//! ——其实本体到的就是它收到的那个坐标。
//!
//! 现在真正发 `task_dispatch` 之前会把那一份 `routeData`（含重算过的 `auto` 朝向）连同
//! 地图 ID 冻结进 `tasks.route_snapshot`，任务接口原样返回；前端 `routeOf` 优先用它。
//!
//! 钉住四件事：
//! 1. 下发后有快照，坐标 / 地图 ID 与下发载荷一致；
//! 2. **改路线之后，任务接口仍然返回下发时那份坐标**（这正是修的那条）；
//! 3. 心跳补发也算一次下发（同样刷新快照）；
//! 4. 从没下发过的任务没有快照（前端退回当前路线，老行为）；
//! 5. 列表只带轻量版本号 `routeSnapshotVersion`（不带整份 `routeSnapshot`），
//!    每次重新下发都 +1——前端弹窗开着时靠它发现「又下发了一轮」并重取快照。

mod common;

use common::*;

use robodog_ops_server::app::AppState;
use serde_json::{Value, json};

const DEVICE_CODE: &str = "RD-003";
const TASK_CODE: &str = "TK-SNAPSHOT-1";
const ROUTE_CODE: &str = "RT-SNAPSHOT-1";
const MAP_ID: &str = "TEST-MAP@v1.0";

async fn test_state() -> (AppState, TempDb) {
    let (state, db) = test_state_for_service().await;
    mark_device_dispatchable(&state, DEVICE_CODE).await;
    (state, db)
}

async fn register_device(port: u16) -> DeviceWs {
    common::register_device(port, DEVICE_CODE).await
}

async fn get_task(port: u16, token: &str, id: i64) -> Value {
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://127.0.0.1:{port}/api/tasks/{id}"))
        .bearer_auth(token)
        .send()
        .await
        .expect("任务详情请求失败");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("任务详情不是 JSON");
    body["data"].clone()
}

async fn dispatch_task(port: u16, token: &str, id: i64) -> u16 {
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(token)
        .send()
        .await
        .expect("下发请求失败");
    response.status().as_u16()
}

async fn list_tasks(port: u16, token: &str) -> Vec<Value> {
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://127.0.0.1:{port}/api/tasks"))
        .bearer_auth(token)
        .send()
        .await
        .expect("任务列表请求失败");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("任务列表不是 JSON");
    body["data"].as_array().cloned().expect("任务列表应为数组")
}

async fn insert_real_map(pool: &sqlx::SqlitePool) {
    let _ = sqlx::query("DELETE FROM map_versions WHERE id = ?1")
        .bind(MAP_ID)
        .execute(pool)
        .await;
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, status, map_width, map_height, file_path, source, created_at)
         VALUES (?1, 1, 'TEST-MAP', 'v1.0', 'test_map', 'ROS map_server', '-14.85, -13.45, 0.0',
            '0.05 m/px', '已发布', 1088, 940, 'maps/test-model.zip', 'backend', '2026-11-01 00:00:00')",
    )
    .bind(MAP_ID)
    .execute(pool)
    .await
    .unwrap();
}

/// 三个航点（`(-10,-10) → (-5,-5) → (0,0)`），坐标就是断言用的「下发时那份」
fn route_data(x0: f64) -> Value {
    json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            {"name": "P1", "x": x0, "y": -10.0, "dwell": 0, "heading": 0, "actions": []},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 0, "heading": 0, "actions": []},
            {"name": "P3", "x": 0.0, "y": 0.0, "dwell": 0, "heading": 0, "actions": []},
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    })
}

async fn insert_route(pool: &sqlx::SqlitePool) -> i64 {
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, '快照路线', 1, '已发布', 'v1.0', '往返', 1.2, ?2, 3, 18.0,
            18, 0, ?3, '2026-11-01 00:00:00', '2026-11-01 00:00:00', 1)",
    )
    .bind(ROUTE_CODE)
    .bind(route_data(-10.0).to_string())
    .bind(MAP_ID)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64, code: &str) -> i64 {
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
         VALUES (?1, '快照任务', '定时巡检', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
            '待执行', 0, '已发布', ?4, ?4)
         RETURNING id",
    )
    .bind(code)
    .bind(device_pk)
    .bind(route_id)
    .bind(&stamp)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn dispatched_task_keeps_its_route_coordinates_after_the_route_is_edited() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login_http(port).await;
    insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db).await;
    let id = insert_task(&state.db, route_id, TASK_CODE).await;

    // ① 下发：快照随 `task_dispatch` 一起落库
    assert_eq!(dispatch_task(port, &token, id).await, 200);
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert_eq!(
        frame["payload"]["routeData"]["points"][0]["x"],
        json!(-10.0),
        "下发载荷应当是路线里那份坐标：{frame}"
    );

    let task = get_task(port, &token, id).await;
    let snapshot = task
        .get("routeSnapshot")
        .filter(|value| !value.is_null())
        .unwrap_or_else(|| panic!("下发后必须冻结路线快照：{task}"));
    assert_eq!(snapshot["routeData"]["points"][0]["x"], json!(-10.0));
    assert_eq!(snapshot["routeId"], json!(route_id));
    assert_eq!(snapshot["mapVersionId"], json!(MAP_ID), "地图 ID 也要冻结");
    assert!(
        snapshot["mapVersionId"].is_string(),
        "业务地图 ID 是字符串（`ROS-MAP-…@v1.1`），不是主键：{snapshot}"
    );

    // ② 现场改路线（拖点 / 换朝向 / 重排都会改这一列）
    sqlx::query("UPDATE routes SET route_data = ?1, updated_at = ?2 WHERE id = ?3")
        .bind(route_data(-12.0).to_string())
        .bind(robodog_ops_server::core::db::now())
        .bind(route_id)
        .execute(&state.db)
        .await
        .unwrap();

    // 任务接口仍然返回**下发时**那份坐标：地图画的是它收到的路线，
    // 否则规划线 / 狗点位 / 跳过航点标号会整体错位（2026-12-14 现场）。
    let task = get_task(port, &token, id).await;
    assert_eq!(
        task["routeSnapshot"]["routeData"]["points"][0]["x"],
        json!(-10.0),
        "改路线之后历史任务必须还看得到下发时的坐标：{task}"
    );
    assert_ne!(
        task["routeSnapshot"]["routeData"]["points"][0]["x"],
        json!(-12.0)
    );

    // ③ 从没下发过的任务没有快照：前端退回当前路线（老行为，不许报错）
    let pending = insert_task(&state.db, route_id, "TK-SNAPSHOT-2").await;
    let task = get_task(port, &token, pending).await;
    assert!(
        task.get("routeSnapshot").is_none_or(Value::is_null),
        "没下发过的任务不该有快照：{task}"
    );
}

/// 列表只带轻量版本号；弹窗开着期间「改路线 + 又下发一轮」版本号会递增，
/// 前端轮询据此重取 `/tasks/{id}` 换掉地图上的路线（否则页面停在旧坐标上）。
#[tokio::test]
async fn route_snapshot_version_in_list_tracks_each_dispatch() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login_http(port).await;
    insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db).await;
    let id = insert_task(&state.db, route_id, TASK_CODE).await;

    // 没下发过：列表里有版本号 0、不带整份 routeSnapshot
    let row = list_tasks(port, &token)
        .await
        .into_iter()
        .find(|row| row["id"] == json!(id))
        .expect("列表里应有这条任务");
    assert_eq!(row["routeSnapshotVersion"], json!(0));
    assert!(
        row.get("routeSnapshot").is_none_or(Value::is_null),
        "列表不能带整份路线快照（会把列表撑大）：{row}"
    );

    // 第一次下发：版本 1，详情快照 = -10
    assert_eq!(dispatch_task(port, &token, id).await, 200);
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert_eq!(
        frame["payload"]["routeData"]["points"][0]["x"],
        json!(-10.0)
    );
    let row = list_tasks(port, &token)
        .await
        .into_iter()
        .find(|row| row["id"] == json!(id))
        .expect("列表里应有这条任务");
    assert_eq!(row["routeSnapshotVersion"], json!(1));
    assert_eq!(
        get_task(port, &token, id).await["routeSnapshot"]["routeData"]["points"][0]["x"],
        json!(-10.0)
    );

    // 改路线 + 重新下发（心跳补发 / 自动重派 / 从断点继续 同一条路径）：
    // 版本号再 +1，任务快照换成这一轮真正下发的坐标
    sqlx::query("UPDATE routes SET route_data = ?1, updated_at = ?2 WHERE id = ?3")
        .bind(route_data(-12.0).to_string())
        .bind(robodog_ops_server::core::db::now())
        .bind(route_id)
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(dispatch_task(port, &token, id).await, 200);
    let frame = next_msg_type(&mut ws, "task_dispatch").await;
    assert_eq!(
        frame["payload"]["routeData"]["points"][0]["x"],
        json!(-12.0)
    );
    let row = list_tasks(port, &token)
        .await
        .into_iter()
        .find(|row| row["id"] == json!(id))
        .expect("列表里应有这条任务");
    assert_eq!(
        row["routeSnapshotVersion"],
        json!(2),
        "每次真正下发都要递增版本号：{row}"
    );
    assert_eq!(
        get_task(port, &token, id).await["routeSnapshot"]["routeData"]["points"][0]["x"],
        json!(-12.0),
        "第二轮下发后的快照必须是这一轮收到的坐标"
    );
}
