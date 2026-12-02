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

use axum::body::Body;
use axum::http::Request;
use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::{core::db, device::gateway, support::seed};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

const SERVICE_TOKEN: &str = "test-service-token";
const DEVICE_CODE: &str = "RD-LOCATE-1";

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDb {
    dir: PathBuf,
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn test_state() -> (AppState, TempDb) {
    let dir = std::env::temp_dir().join(format!(
        "robodog-ops-register-map-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    let temp = TempDb { dir: dir.clone() };

    let config = Arc::new(Config {
        port: 0,
        database_path: dir.join("test.db"),
        jwt_secret: "test-secret-at-least-32-bytes-long!!".to_string(),
        jwt_ttl_hours: 1,
        https_port: 0,
        tls_cert: None,
        tls_key: None,
        web_dist: dir.join("web-dist"),
        backend_db_path: dir.join("backend.db"),
        zentai_base_url: None,
        zentai_username: None,
        zentai_password: None,
        ingest_dir: dir.join("map_ingest"),
        recording_dir: dir.join("recordings"),
        photo_dir: dir.join("photos"),
        recording_keep_days: 30,
        photo_keep_days: 90,
        service_token: Some(SERVICE_TOKEN.to_string()),
        zentai_ws_url: None,
        device_timeout_secs: 90,
        task_timeout_secs: 120,
        task_stuck_secs: 600,
        backpack_base_url: None,
        backpack_webrtc_url: None,
        backpack_browser_url: None,
        mediamtx_url: None,
        backpack_tunnel_device: None,
        backpack_devices: Vec::new(),
        point_ai: "auto".to_string(),
        ai_window_max_secs: 300,
        public_url: None,
        wecom_enabled: false,
        wecom_webhook: None,
        wecom_min_level: "警告".to_string(),
        wecom_mention_all: false,
    });

    let pool = db::connect(&config).await.expect("连接测试库失败");
    db::migrate(&pool).await.expect("迁移失败");
    seed::seed(&pool).await.expect("播种失败");

    let state = AppState {
        db: pool,
        notifier: robodog_ops_server::alert::notify::Notifier::disabled(),
        config,
        device_connections: gateway::new_device_connections(),
        command_results: gateway::new_command_result_waiters(),
        video_hub: Default::default(),
        agent_tunnel: Default::default(),
        phone_audio: Default::default(),
        ai_patrol: Default::default(),
        caches: Default::default(),
    };
    (state, temp)
}

async fn spawn_server(state: AppState) -> u16 {
    let router = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定随机端口失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("测试服务运行失败");
    });
    port
}

type DeviceWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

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
