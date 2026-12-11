//! 删除园区：先校验关联关系，只允许删「园区专属 + 历史数据」。
//!
//! 两段历史：
//! - 2026-11-29 现场：删 `test` 园区报「数据库操作失败」。日志里是
//!   `FOREIGN KEY constraint failed` —— `work_orders.park_id` / `shifts.park_id` 是真外键，
//!   而 `delete_park` 以前只清 `zones` / `devices` / `tasks` / `park_map_bindings`，
//!   那 16 条工单还指着园区，SQLite 直接拒删。
//! - 2026-12：只「清干净」还不够——把设备 / 路线 / 排班 / 绑定地图 / 正在跑的任务
//!   静默摘掉 `park_id`，现场看到的是「园区已删除」，却不知道这些东西变成了「未归属」。
//!
//! 现在口径：**设备 / 路线 / 未结束的任务 / 排班 / 绑定地图还在时 400 拒删**，文案点名
//! 各几个与下一步；校验通过后**园区专属的（区域、地图绑定）删掉，跨园区的历史数据保留、
//! 只把 `park_id` 清空**（已完成任务 / 告警 / 工单 / 地图 / 录像 / 照片）——它们是历史与
//! 审计数据，不能跟着园区一起消失。另外外键冲突本身也是 400 + 可读文案（不再 500）。

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::{core::db, device::gateway, support::seed};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDb {
    dir: PathBuf,
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_db() -> TempDb {
    let dir = std::env::temp_dir().join(format!(
        "robodog-park-delete-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    TempDb { dir }
}

async fn test_state() -> (AppState, TempDb) {
    let db_dir = temp_db();
    let dir = db_dir.dir.clone();
    let config = Arc::new(Config {
        port: 0,
        database_path: db_dir.dir.join("test.db"),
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
        service_token: None,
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
    (state, db_dir)
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("读取响应体失败");
    serde_json::from_slice(&bytes).expect("响应不是合法 JSON")
}

async fn login(app: &axum::Router) -> String {
    let request = Request::post("/api/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"username":"admin","password":"admin123"}"#))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "默认账号应能登录");
    json_body(response).await["data"]["token"]
        .as_str()
        .expect("登录响应缺少 token")
        .to_string()
}

/// 造一个「园区 + 区域 + 地图绑定 + 路线 + 工单 + 排班」的园区，返回园区 id。
/// 园区建档的公共前置：id / 编号 / 名称按用例给。
async fn seed_park(state: &AppState, id: i64, park_code: &str, name: &str) {
    sqlx::query(
        "INSERT INTO parks (id, park_code, park_name, area, status, color, created_at,
            updated_at, created_by)
         VALUES (?1, ?2, ?3, 1.0, '运行中', '#0284c7', '2026-11-29 09:00:00',
            '2026-11-29 09:00:00', 1)",
    )
    .bind(id)
    .bind(park_code)
    .bind(name)
    .execute(&state.db)
    .await
    .unwrap();
}

/// 造一个「区域 + 地图绑定 + 路线 + 工单 + 排班」的园区（对应新口径下的
/// 「有设备 / 路线 / 排班 / 绑定地图 → 不许直接删」场景）。
async fn seed_park_with_references(state: &AppState) -> i64 {
    seed_park(state, 900, "PK-900", "test").await;
    sqlx::query(
        "INSERT INTO zones (park_id, zone_name, zone_type, frequency, status, created_at,
            updated_at)
         VALUES (900, 'A 区', '生产区', '每日', '正常', '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, status, created_at, source)
         VALUES ('MAP-900@v1.0', 900, 'test-map', 'v1.0', '已发布', '2026-11-29 09:00:00',
            'backend')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO park_map_bindings (park_id, map_version_id, is_default, sort_order, created_at) VALUES (900, 'MAP-900@v1.0', 1, 0, '2026-11-29 09:00:00')")
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            created_at, updated_at, created_by)
         VALUES ('RT-900', 'test 路线', 900, '草稿', 'v1.0', '闭环', 1.2, '{}', 0, 0, 0, 0,
            '2026-11-29 09:00:00', '2026-11-29 09:00:00', 1)",
    )
    .execute(&state.db)
    .await
    .unwrap();
    // ★ 真外键：工单 / 排班
    sqlx::query(
        "INSERT INTO work_orders (order_code, title, assignee, park_id, created_at, updated_at)
         VALUES ('WO-900', 'test 工单', '张工', 900, '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shifts (shift_code, shift_date, slot, time_range, owner_name, park_id,
            created_at, updated_at)
         VALUES ('SH-900', '2026-11-29', '早班', '08:00-12:00', '张工', 900,
            '2026-11-29 09:00:00', '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    // 未结束的任务：还在用这个园区，不能跟着园区一起被摘掉
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, park_id, task_status, created_at, updated_at)
         VALUES ('TK-900', '执行中的计划', 900, '执行中', '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    900
}

/// 删园区前先校验关联关系：路线 / 排班 / 绑定地图还在就拒删，并说清各几个。
#[tokio::test]
async fn deleting_a_park_with_relations_is_rejected_with_a_readable_reason() {
    let (state, _db) = test_state().await;
    let park_id = seed_park_with_references(&state).await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let response = app
        .oneshot(
            Request::delete(format!("/api/parks/{park_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = json_body(response).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "园区还有关联数据时不能删: {body}"
    );
    let msg = body["msg"].as_str().unwrap_or_default();
    for expected in ["1 条路线", "1 条未结束的任务", "1 条排班", "1 张绑定地图"] {
        assert!(msg.contains(expected), "文案要说明「{expected}」: {msg}");
    }
    assert!(
        msg.contains("请先解除关联后再删除"),
        "文案要给出下一步: {msg}"
    );

    // 园区和它的关联数据都还原样在（不能「拒删了但顺手把 park_id 清了」）。
    let parks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM parks WHERE id = ?1")
        .bind(park_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(parks, 1, "被拒删的园区要还在");
    for (table, code_column, code) in [
        ("routes", "route_code", "RT-900"),
        ("shifts", "shift_code", "SH-900"),
    ] {
        let row: Option<Option<i64>> = sqlx::query_scalar(&format!(
            "SELECT park_id FROM {table} WHERE {code_column} = ?1"
        ))
        .bind(code)
        .fetch_optional(&state.db)
        .await
        .unwrap();
        assert_eq!(row, Some(Some(park_id)), "{table} 的归属不能被改掉");
    }
    let bindings: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM park_map_bindings WHERE park_id = ?1")
            .bind(park_id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(bindings, 1, "地图绑定不能被改掉");
}

/// 设备还在园区里时同样拒删；把它解绑（或改到别的园区）之后就能删了。
#[tokio::test]
async fn a_device_bound_to_the_park_blocks_deletion_until_it_is_unbound() {
    let (state, _db) = test_state().await;
    seed_park(&state, 901, "PK-901", "有设备的园区").await;
    sqlx::query(
        "INSERT INTO devices (device_id, park_id, status, created_at, updated_at)
         VALUES ('RD-901', 901, '在线待命', '2026-11-29 09:00:00', '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();

    let app = build_router(state.clone());
    let token = login(&app).await;
    let response = app
        .clone()
        .oneshot(
            Request::delete("/api/parks/901")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "有设备时不能删");
    let body = json_body(response).await;
    assert!(
        body["msg"]
            .as_str()
            .unwrap_or_default()
            .contains("1 台设备"),
        "文案要点名是设备占着: {body}"
    );

    // 运维把设备解绑后再删。
    sqlx::query("UPDATE devices SET park_id = NULL WHERE device_id = 'RD-901'")
        .execute(&state.db)
        .await
        .unwrap();
    let response = app
        .oneshot(
            Request::delete("/api/parks/901")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "解除关联后应能删除");
}

/// 只剩「园区专属」与「历史 / 审计」数据时可以删：区域随园区删掉，
/// 工单 / 排班这类历史记录保留、只把 `park_id` 清空（外键也不许把它卡住）。
#[tokio::test]
async fn deleting_a_cleared_park_keeps_history_instead_of_failing() {
    let (state, _db) = test_state().await;
    seed_park(&state, 902, "PK-902", "test").await;
    sqlx::query(
        "INSERT INTO zones (park_id, zone_name, zone_type, frequency, status, created_at,
            updated_at)
         VALUES (902, 'A 区', '生产区', '每日', '正常', '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO work_orders (order_code, title, assignee, park_id, created_at, updated_at)
         VALUES ('WO-902', 'test 工单', '张工', 902, '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    // 已完成任务是历史记录：不拦删除，删完只清 `park_id`
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, park_id, task_status, created_at, updated_at)
         VALUES ('TK-902', '已完成的计划', 902, '已完成', '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();

    let app = build_router(state.clone());
    let token = login(&app).await;
    let response = app
        .oneshot(
            Request::delete("/api/parks/902")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "只剩历史数据时应能删除");

    let zones: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM zones WHERE park_id = 902")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(zones, 0, "区域是园区专属数据，应一起删掉");
    let order_park: Option<i64> =
        sqlx::query_scalar("SELECT park_id FROM work_orders WHERE order_code = 'WO-902'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(order_park, None, "工单是历史记录，保留并清空 park_id");
    let task_park: Option<i64> =
        sqlx::query_scalar("SELECT park_id FROM tasks WHERE task_code = 'TK-902'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(
        task_park, None,
        "已完成的任务是历史记录，不能拦删园区，保留并清空 park_id"
    );
}

/// 外键冲突本身：不再是 500「数据库操作失败」，而是 400 + 说明被谁引用。
#[tokio::test]
async fn foreign_key_violation_reports_a_readable_reason() {
    let (state, _db) = test_state().await;
    // 设备被工单引用：删设备会撞 `work_orders.device_id` 外键
    sqlx::query(
        "INSERT INTO devices (device_id, status, created_at, updated_at)
         VALUES ('RD-900', '在线待命', '2026-11-29 09:00:00', '2026-11-29 09:00:00')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    let device_pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = 'RD-900'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO work_orders (order_code, title, assignee, device_id, created_at, updated_at)
         VALUES ('WO-901', '引用设备的工单', '张工', ?1, '2026-11-29 09:00:00',
            '2026-11-29 09:00:00')",
    )
    .bind(device_pk)
    .execute(&state.db)
    .await
    .unwrap();

    let app = build_router(state.clone());
    let token = login(&app).await;
    let response = app
        .oneshot(
            Request::delete(format!("/api/devices/{device_pk}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = json_body(response).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "外键冲突要给可读的 400: {body}"
    );
    assert!(
        body["msg"].as_str().unwrap_or_default().contains("引用"),
        "文案要说明是「被其它数据引用」: {body}"
    );
}
