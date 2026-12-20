//! `register_ack` 里的「定位目标图」（`mapId` / `mapDir`）。
//!
//! 现场背景：客户端启动后手上可能**没有任何**目标图（第一次装 / 本地留痕被清），
//! `loc_state` 停在 `0 空闲（未载图）`，看门狗不知道该载哪张，只能干等第一次派单——
//! 于是「启动后自动定位」根本无从谈起。平台在注册回执里告诉它「这台设备应该在 X 上」，
//! 看门狗才能当场把图载好（`business/client/src/body/locate_watch.rs`）。
//!
//! 解析顺序与「重新定位」接口一致：`devices.active_map_id`（设备上次上报）→ 园区地图基线。
//! `mapDir` 必须是**本体目录名**（`map_versions.source_ref` 末段），业务 ID 合成出来的
//! 目录在本体上不存在，`4030` 会直接失败。

mod common;

use common::*;

use axum::body::Body;
use axum::http::Request;
use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::app::{AppState, build_router};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-LOCATE-1";

async fn test_state() -> (AppState, TempDb) {
    test_state_for_service().await
}

/// 注册并返回 `register_ack` 的载荷（测试只关心这个）
async fn register(port: u16, device_id: &str) -> (DeviceWs, Value) {
    let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws/device"))
        .await
        .expect("设备连不上网关");
    let register = json!({
        "msgType": "register",
        "ts": "2026-01-01 00:00:00",
        "payload": {
            "deviceId": device_id,
            "secret": null,
            "model": "X30-Pro",
            "firmware": "test-fw",
        },
    });
    ws.send(Message::Text(register.to_string()))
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

/// 取一圈「园区 + 它的地图」，并把地图的 `source_ref` 写成真实的本体目录
async fn seeded_park_and_map(state: &AppState, dir_name: &str) -> (i64, String) {
    let park_id: i64 = sqlx::query_scalar("SELECT id FROM parks ORDER BY id LIMIT 1")
        .fetch_one(&state.db)
        .await
        .expect("种子数据里应有园区");
    let map_id: String =
        sqlx::query_scalar("SELECT id FROM map_versions WHERE park_id = ?1 ORDER BY id LIMIT 1")
            .bind(park_id)
            .fetch_one(&state.db)
            .await
            .expect("种子数据里园区应有地图");
    sqlx::query("UPDATE map_versions SET source_ref = ?1 WHERE id = ?2")
        .bind(format!("/ota/alg_data/map/history_map/{dir_name}"))
        .bind(&map_id)
        .execute(&state.db)
        .await
        .expect("写 source_ref 失败");
    (park_id, map_id)
}

#[tokio::test]
async fn register_ack_carries_the_map_the_device_should_load() {
    let (state, _temp) = test_state().await;
    let (park_id, map_id) = seeded_park_and_map(&state, "2026_11_27_09_54_17").await;
    let port = spawn_server(state.clone()).await;

    // ① 首次注册：设备是「待绑定」，没有园区 / 没有地图 → 不带定位目标
    let (mut ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["success"], true, "注册应成功: {ack}");
    assert!(
        ack.get("mapId").is_none(),
        "未绑定园区、也没上报过地图时不该下发目标图：{ack}"
    );
    ws.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // ② 绑定园区（园区有地图基线）→ 回执带「园区基线」+ 本体目录名
    sqlx::query("UPDATE devices SET park_id = ?1 WHERE device_id = ?2")
        .bind(park_id)
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("绑定园区失败");
    sqlx::query("UPDATE parks SET map_version_id = ?1 WHERE id = ?2")
        .bind(&map_id)
        .bind(park_id)
        .execute(&state.db)
        .await
        .expect("设置园区基线失败");
    let (mut ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["mapId"], map_id, "应下发园区基线地图: {ack}");
    assert_eq!(
        ack["mapDir"], "2026_11_27_09_54_17",
        "本体目录名必须来自 source_ref（业务 ID 合成的目录在本体上不存在）: {ack}"
    );
    ws.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // ③ 设备上次上报的地图优先于园区基线
    let other_map: String =
        sqlx::query_scalar("SELECT id FROM map_versions WHERE park_id = ?1 AND id <> ?2 LIMIT 1")
            .bind(park_id)
            .bind(&map_id)
            .fetch_optional(&state.db)
            .await
            .expect("查询地图失败")
            .unwrap_or_else(|| map_id.clone());
    sqlx::query("UPDATE map_versions SET source_ref = ?1 WHERE id = ?2")
        .bind("/ota/alg_data/map/history_map/2026_11_23_10_49_02")
        .bind(&other_map)
        .execute(&state.db)
        .await
        .expect("写 source_ref 失败");
    sqlx::query("UPDATE devices SET active_map_id = ?1 WHERE device_id = ?2")
        .bind(&other_map)
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写 active_map_id 失败");
    let (_ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(
        ack["mapId"], other_map,
        "设备上报过的地图优先于园区基线: {ack}"
    );
    assert_eq!(ack["mapDir"], "2026_11_23_10_49_02", "{ack}");
}

/// 台账里的 `active_map_id` 本身就是目录名（老客户端）时，照样把它当目录名发下去：
/// 客户端会用 4013 列表核对，对不上就不会发 `4030`。
#[tokio::test]
async fn register_ack_falls_back_to_using_the_value_as_dir() {
    let (state, _temp) = test_state().await;
    let (park_id, _map_id) = seeded_park_and_map(&state, "2026_11_10_16_15_06").await;
    let port = spawn_server(state.clone()).await;

    let (mut ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["success"], true, "{ack}");
    ws.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;

    sqlx::query("UPDATE devices SET park_id = ?1, active_map_id = ?2 WHERE device_id = ?3")
        .bind(park_id)
        .bind("2026_11_16_14_36_37")
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写台账失败");

    let (_ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["mapId"], "2026_11_16_14_36_37", "{ack}");
    assert_eq!(
        ack["mapDir"], "2026_11_16_14_36_37",
        "解析不出目录名时原样下发，交给客户端用 4013 核对: {ack}"
    );
}

/// 台账里 `active_map_id` 存成了**目录名**（老客户端 / 早期看门狗只报目录）：
/// 回执要把业务 ID 认回来，否则客户端心跳再报回去就一直是目录名，
/// 任务实时地图会一直提示「本体载图 ≠ 路线地图」。
#[tokio::test]
async fn register_ack_resolves_a_dir_name_back_to_the_business_map_id() {
    let (state, _temp) = test_state().await;
    let (park_id, map_id) = seeded_park_and_map(&state, "2026_11_27_09_54_17").await;
    let port = spawn_server(state.clone()).await;

    let (mut ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["success"], true, "{ack}");
    ws.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 台账被写成了目录名（正是 2026-12-02 现场的状态）
    sqlx::query("UPDATE devices SET park_id = ?1, active_map_id = ?2 WHERE device_id = ?3")
        .bind(park_id)
        .bind("2026_11_27_09_54_17")
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写台账失败");

    let (_ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(
        ack["mapId"], map_id,
        "目录名要认回业务 ID（否则心跳一直报目录，平台比对不上路线地图）: {ack}"
    );
    assert_eq!(ack["mapDir"], "2026_11_27_09_54_17", "{ack}");
}

/// 换园区后 `active_map_id` 还是旧园区的图：不能把它当目标图下发，要回退园区基线。
///
/// 2026-12-20 现场：设备 0202222672400046 从园区 12 改到 16 后，`active_map_id` 仍停在
/// 园区 12 的旧图（它只在客户端确认载图收敛后才被覆写），每次重连 `register_ack` 都把
/// 旧图当目标图，与园区 16 的任务图抢「本体同一时刻只允许载一张图」的槽位。
#[tokio::test]
async fn register_ack_ignores_an_active_map_from_another_park() {
    let (state, _temp) = test_state().await;
    // 种子数据：园区 1 基线 MAP-ZJ-01@v2.1，园区 2 基线 MAP-LG-01@v1.4
    let (park_id, map_id) = seeded_park_and_map(&state, "2026_11_27_09_54_17").await;
    let other_park_map: String = sqlx::query_scalar(
        "SELECT id FROM map_versions WHERE park_id IS NOT NULL AND park_id <> ?1
         ORDER BY park_id, id LIMIT 1",
    )
    .bind(park_id)
    .fetch_one(&state.db)
    .await
    .expect("种子数据里应有另一个园区的地图");
    sqlx::query("UPDATE parks SET map_version_id = ?1 WHERE id = ?2")
        .bind(&map_id)
        .bind(park_id)
        .execute(&state.db)
        .await
        .expect("设置园区基线失败");
    let port = spawn_server(state.clone()).await;

    let (mut ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["success"], true, "{ack}");
    ws.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 换园区后旧园区的地图还留在设备台账上（2026-12-20 现场状态）
    sqlx::query("UPDATE devices SET park_id = ?1, active_map_id = ?2 WHERE device_id = ?3")
        .bind(park_id)
        .bind(&other_park_map)
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写台账失败");

    let (_ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(
        ack["mapId"], map_id,
        "旧园区的 active_map_id 不能当目标图，应回退当前园区基线: {ack}"
    );
    assert_eq!(ack["mapDir"], "2026_11_27_09_54_17", "{ack}");
}

/// 共用地图（`park_map_bindings` 绑进来、主归属在别的园区）仍算当前园区的可用图：
/// 设备上报它时应保留，不能因为主归属不在本园区就丢掉。
#[tokio::test]
async fn register_ack_keeps_an_active_map_bound_to_the_park() {
    let (state, _temp) = test_state().await;
    let (park_id, map_id) = seeded_park_and_map(&state, "2026_11_27_09_54_17").await;
    let other_park_map: String = sqlx::query_scalar(
        "SELECT id FROM map_versions WHERE park_id IS NOT NULL AND park_id <> ?1
         ORDER BY park_id, id LIMIT 1",
    )
    .bind(park_id)
    .fetch_one(&state.db)
    .await
    .expect("种子数据里应有另一个园区的地图");
    sqlx::query("UPDATE map_versions SET source_ref = ?1 WHERE id = ?2")
        .bind("/ota/alg_data/map/history_map/2026_12_14_14_24_12")
        .bind(&other_park_map)
        .execute(&state.db)
        .await
        .expect("写 source_ref 失败");
    sqlx::query(
        "INSERT INTO park_map_bindings (park_id, map_version_id, is_default, sort_order, created_at)
         VALUES (?1, ?2, 0, 1, '2026-12-20 00:00:00')",
    )
    .bind(park_id)
    .bind(&other_park_map)
    .execute(&state.db)
    .await
    .expect("绑定共用地图失败");
    let port = spawn_server(state.clone()).await;

    let (mut ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(ack["success"], true, "{ack}");
    ws.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(300)).await;

    sqlx::query("UPDATE devices SET park_id = ?1, active_map_id = ?2 WHERE device_id = ?3")
        .bind(park_id)
        .bind(&other_park_map)
        .bind(DEVICE_CODE)
        .execute(&state.db)
        .await
        .expect("写台账失败");

    let (_ws, ack) = register(port, DEVICE_CODE).await;
    assert_eq!(
        ack["mapId"], other_park_map,
        "共用地图绑定到当前园区后，设备上报它应该保留: {ack}"
    );
    assert_eq!(ack["mapDir"], "2026_12_14_14_24_12", "{ack}");
    assert_ne!(ack["mapId"], map_id, "不应回退到默认图: {ack}");
}

/// 顺带回归：注册帧仍在（`/api/health` 之外的 Router 装配没被改坏）
#[tokio::test]
async fn router_still_serves_health() {
    let (state, _temp) = test_state().await;
    let router = build_router(state);
    let response = tower::ServiceExt::oneshot(
        router,
        Request::get("/api/health").body(Body::empty()).unwrap(),
    )
    .await
    .expect("请求失败");
    assert_eq!(response.status(), 200);
}
