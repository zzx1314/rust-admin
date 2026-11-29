//! 中台「发布」→ 业务库自动对齐（`maps/align.rs`）。
//!
//! 现场问题（2026-11-27）：中台把 `2026_11_27_09_54_17_1` **派生**出版本 v1.1 并发布，
//! 业务平台里却看不到——派生只在中台 `dog_map` 加一行；业务库的地图行只能由设备回传
//! 创建，`sync_map_statuses` 又只 `UPDATE ... WHERE source_id`。父版本已被归档，
//! 新版本没有行，于是「中台已发布、业务平台没有」。
//!
//! 这里锁住自动对齐的三条口径：
//! 1. 能认回同一张本体图（同设备 + 同图名）时**原地更新那一行**：地图 id、园区基线、
//!    路线引用一律不动（否则每派生一次就要重绑一遍路线）；
//! 2. 业务库里完全没有这张图时新建一行，并在园区还没基线时顺手绑上；
//! 3. 幂等 + 只收「已发布」。

use robodog_ops_server::app::AppState;
use robodog_ops_server::config::Config;
use robodog_ops_server::handlers::maps::{AlignMapRequest, apply_align_map};
use robodog_ops_server::{db, gateway, seed};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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
        "robodog-map-align-{}-{}",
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
        service_token: Some("service-token".to_string()),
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
        notifier: robodog_ops_server::notify::Notifier::disabled(),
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

/// 建一个「中台 dog_map」假库，结构与根 backend 迁移后的列一致。
async fn fake_zentai(state: &AppState) -> sqlx::SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str(&format!(
                "sqlite://{}",
                state.config.backend_db_path.display()
            ))
            .expect("解析中台库路径失败")
            .create_if_missing(true),
        )
        .await
        .expect("创建假中台库失败");
    sqlx::query(
        "CREATE TABLE dog_map (
            id INTEGER PRIMARY KEY, map_name TEXT, map_type TEXT, park_code TEXT, park_name TEXT,
            device_code TEXT, user_id INTEGER, file_name TEXT, file_path TEXT,
            file_format TEXT, file_size INTEGER, remarks TEXT, map_version TEXT, frame_id TEXT,
            crs TEXT, map_origin TEXT, resolution TEXT, floors TEXT, road_count INTEGER,
            nogo_count INTEGER, map_status TEXT, map_hash TEXT, publish_time TEXT,
            map_width INTEGER, map_height INTEGER, create_time TEXT,
            is_deleted INTEGER NOT NULL DEFAULT 0)",
    )
    .execute(&pool)
    .await
    .expect("建 dog_map 失败");
    sqlx::query("CREATE TABLE p_sys_user (id INTEGER PRIMARY KEY, username TEXT)")
        .execute(&pool)
        .await
        .expect("建 p_sys_user 失败");
    pool
}

/// 写入一张中台地图（`status` 由调用方给：已发布 / 草稿 / 部分标定）。
#[allow(clippy::too_many_arguments)]
async fn insert_zentai_map(
    pool: &sqlx::SqlitePool,
    id: i64,
    map_name: &str,
    version: &str,
    status: &str,
    device_code: &str,
    park_code: &str,
    map_hash: &str,
) {
    sqlx::query(
        "INSERT INTO dog_map (id, map_name, park_code, park_name, device_code, user_id,
            file_name, file_path, file_format, file_size, map_version, map_origin, resolution,
            map_status, map_hash, publish_time, map_width, map_height, create_time, is_deleted)
         VALUES (?1, ?2, ?3, NULL, ?4, 1, ?5, 'maps/published.zip', 'zip', 1024, ?6,
            '-1.0, -2.0, 0.0', '0.05 m/px', ?7, ?8, '2026-11-27 10:00:00', 1088, 940,
            '2026-11-27 09:54:17', 0)",
    )
    .bind(id)
    .bind(map_name)
    .bind(park_code)
    .bind(device_code)
    .bind(format!("{map_name}.zip"))
    .bind(version)
    .bind(status)
    .bind(map_hash)
    .execute(pool)
    .await
    .expect("插入中台地图失败");
}

/// 业务库里「本体回传」的一行（开发板/现场 ingest 写出来的形状）。
async fn insert_robot_row(state: &AppState, id: &str, source_id: &str, status: &str, park_id: i64) {
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, device_code, map_name, version, frame_id, crs,
            origin, resolution, floors, road_count, no_go_count, status, map_hash, map_width,
            map_height, note, published_at, created_at, source, source_id, file_name, file_path,
            file_size, source_ref)
         VALUES (?1, ?2, 'RD-TEST-1', '2026_11_27_09_54_17_1', 'v1.0', 'ros_map_100 / 局部米制',
            'ROS map_server / 局部 ENU', '-1.0, -2.0, 0.0', '0.05 m/px', '1F', 0, 0, ?3,
            'hash-100', 1088, 940, '机器人建图自动回传 · 中台 dog_map #100',
            '2026-11-27 10:00:00', '2026-11-27 09:56:00', 'robot-mapping', ?4,
            '2026_11_27_09_54_17_1.zip', 'maps/robot.zip', 1024,
            '/ota/alg_data/map/history_map/2026_11_27_09_54_17_1')",
    )
    .bind(id)
    .bind(park_id)
    .bind(status)
    .bind(source_id)
    .execute(&state.db)
    .await
    .expect("插入业务地图失败");
}

fn align(map_id: i64) -> AlignMapRequest {
    AlignMapRequest {
        map_id,
        request_id: Some(format!("map-publish-{map_id}")),
    }
}

/// 派生版本发布后：**原地**接回同一张本体图的业务行（id 不变、路线与基线引用不变）。
#[tokio::test]
async fn published_derived_version_is_aligned_onto_the_same_business_row() {
    let (state, _db) = test_state().await;
    // 父版本 v1.0：本体回传入库，中台发布后已被归档（状态同步会把它改成「已归档」）
    insert_robot_row(&state, "ROS-MAP-100@v1.0", "100", "已归档", 1).await;
    // 园区基线 + 路线都钉在这一行上
    sqlx::query("UPDATE parks SET map_version_id = 'ROS-MAP-100@v1.0' WHERE id = 1")
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE routes SET map_version_id = 'ROS-MAP-100@v1.0' WHERE route_code = 'RT-001'",
    )
    .execute(&state.db)
    .await
    .unwrap();

    // 中台：派生出版本 v1.1（新 id）并发布
    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        200,
        "2026_11_27_09_54_17_1",
        "v1.1",
        "已发布",
        "RD-TEST-1",
        "PK-001",
        "hash-200",
    )
    .await;
    zentai.close().await;

    let data = apply_align_map(&state, &align(200))
        .await
        .expect("已发布版本应能对齐");
    assert_eq!(
        data["mapId"].as_str(),
        Some("ROS-MAP-100@v1.0"),
        "沿用原业务行"
    );
    assert_eq!(data["sourceId"].as_str(), Some("200"));
    assert_eq!(data["created"].as_bool(), Some(false));
    assert_eq!(data["updated"].as_bool(), Some(true));

    let row: (String, String, String, Option<String>) = sqlx::query_as(
        "SELECT status, version, source_id, source_ref FROM map_versions
         WHERE id = 'ROS-MAP-100@v1.0'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(row.0, "已发布", "业务库要显示中台的新状态");
    assert_eq!(row.1, "v1.1", "版本号跟着中台走");
    assert_eq!(row.2, "200", "中台链接指向新版本");
    assert_eq!(
        row.3.as_deref(),
        Some("/ota/alg_data/map/history_map/2026_11_27_09_54_17_1"),
        "本体目录名不能被对齐冲掉（下发地图靠它）"
    );
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM map_versions WHERE device_code = 'RD-TEST-1'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(rows, 1, "不能多出一行同名地图");

    // 园区基线与路线都没被改动：派生一次不用重绑一遍
    let baseline: Option<String> =
        sqlx::query_scalar("SELECT map_version_id FROM parks WHERE id = 1")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(baseline.as_deref(), Some("ROS-MAP-100@v1.0"));
    let route_map: Option<String> =
        sqlx::query_scalar("SELECT map_version_id FROM routes WHERE route_code = 'RT-001'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(route_map.as_deref(), Some("ROS-MAP-100@v1.0"));

    // 幂等：中台重复通知（信道重连 / 人工重放）不会再动一次
    let again = apply_align_map(&state, &align(200))
        .await
        .expect("重复对齐应成功");
    assert_eq!(again["created"].as_bool(), Some(false));
    assert_eq!(again["updated"].as_bool(), Some(false));
    assert_eq!(again["reason"].as_str(), Some("业务库已有这一版"));
}

/// 业务库里完全没有这张图（中台手工上传 / 历史行被删）：新建一行，园区没基线时顺手绑上。
#[tokio::test]
async fn alignment_without_a_business_row_creates_it_and_binds_an_empty_park() {
    let (state, _db) = test_state().await;
    // 园区 3 清空基线，模拟「刚建的园区还没有图」
    sqlx::query("UPDATE parks SET map_version_id = NULL, map_status = '待标定' WHERE id = 3")
        .execute(&state.db)
        .await
        .unwrap();

    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        300,
        "2026_11_28_08_00_00",
        "v1.0",
        "已发布",
        "RD-TEST-2",
        "PK-003",
        "hash-300",
    )
    .await;
    zentai.close().await;

    let data = apply_align_map(&state, &align(300)).await.expect("应对齐");
    assert_eq!(data["mapId"].as_str(), Some("ROS-MAP-300@v1.0"));
    assert_eq!(data["created"].as_bool(), Some(true));
    assert_eq!(data["bound"].as_bool(), Some(true), "空园区应顺手绑上");

    let row: (Option<i64>, String, String, Option<String>) = sqlx::query_as(
        "SELECT park_id, status, version, device_code FROM map_versions WHERE id = 'ROS-MAP-300@v1.0'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(row.0, Some(3), "按中台 parkCode 反查园区");
    assert_eq!(row.1, "已发布");
    assert_eq!(row.2, "v1.0");
    assert_eq!(row.3.as_deref(), Some("RD-TEST-2"));

    let baseline: Option<String> =
        sqlx::query_scalar("SELECT map_version_id FROM parks WHERE id = 3")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(baseline.as_deref(), Some("ROS-MAP-300@v1.0"));
    let park_status: String = sqlx::query_scalar("SELECT map_status FROM parks WHERE id = 3")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(park_status, "已标定");
}

/// 园区已有别的基线时**不抢**：只在 `map_version_id IS NULL` 时才绑。
#[tokio::test]
async fn alignment_keeps_an_existing_park_baseline() {
    let (state, _db) = test_state().await;
    let before: Option<String> =
        sqlx::query_scalar("SELECT map_version_id FROM parks WHERE id = 1")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert!(before.is_some(), "播种的园区 1 本来就有基线");

    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        400,
        "another-map",
        "v1.0",
        "已发布",
        "RD-TEST-3",
        "PK-001",
        "hash-400",
    )
    .await;
    zentai.close().await;

    let data = apply_align_map(&state, &align(400)).await.expect("应对齐");
    assert_eq!(data["bound"].as_bool(), Some(false));
    let after: Option<String> = sqlx::query_scalar("SELECT map_version_id FROM parks WHERE id = 1")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(after, before, "已有基线不能被自动对齐替换");
}

/// 只有「已发布」的版本才收：草稿 / 部分标定进业务库会被园区基线门禁拒掉。
#[tokio::test]
async fn alignment_rejects_unpublished_versions() {
    let (state, _db) = test_state().await;
    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        500,
        "draft-map",
        "v1.1",
        "部分标定",
        "RD-TEST-1",
        "PK-001",
        "hash-500",
    )
    .await;
    zentai.close().await;

    let error = apply_align_map(&state, &align(500))
        .await
        .expect_err("未发布的版本不该对齐");
    assert!(
        error.to_string().contains("已发布"),
        "错误要说清「先在中台发布」: {error}"
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM map_versions WHERE source_id = '500'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 0, "被拒的版本不能在业务库留下任何行");
}

/// 自愈：发布通知没送到（信道重连 / 业务平台重启）或本功能上线前就已经派生发布过的
/// 存量数据，靠状态同步那 30s 一次的扫描顺手补对齐——不用人工再跑一遍 `import-backend`。
#[tokio::test]
async fn status_sync_heals_a_published_version_that_never_reached_the_business_db() {
    let (state, _db) = test_state().await;
    insert_robot_row(&state, "ROS-MAP-100@v1.0", "100", "已归档", 1).await;
    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        200,
        "2026_11_27_09_54_17_1",
        "v1.1",
        "已发布",
        "RD-TEST-1",
        "PK-001",
        "hash-200",
    )
    .await;
    zentai.close().await;

    robodog_ops_server::handlers::maps::sync_map_statuses(&state)
        .await
        .expect("状态同步不应失败");

    let row: (String, String) =
        sqlx::query_as("SELECT status, source_id FROM map_versions WHERE id = 'ROS-MAP-100@v1.0'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(row.0, "已发布", "补对齐后要跟着中台显示已发布");
    assert_eq!(row.1, "200", "链接指向刚发布的那一版");
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM map_versions WHERE device_code = 'RD-TEST-1'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(rows, 1, "补对齐同样不能多出同名地图");

    // 幂等：再扫一次没有任何变化
    robodog_ops_server::handlers::maps::sync_map_statuses(&state)
        .await
        .expect("重复同步不应失败");
    let row_again: (String, String) =
        sqlx::query_as("SELECT status, source_id FROM map_versions WHERE id = 'ROS-MAP-100@v1.0'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(row_again, row);
}

/// 自愈不会凭空造图：业务库里没有这张本体图的行时，留给人来确认（`import-backend`）。
#[tokio::test]
async fn status_sync_does_not_invent_business_rows() {
    let (state, _db) = test_state().await;
    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        600,
        "never-returned",
        "v1.0",
        "已发布",
        "RD-UNKNOWN",
        "PK-001",
        "hash-600",
    )
    .await;
    zentai.close().await;

    robodog_ops_server::handlers::maps::sync_map_statuses(&state)
        .await
        .expect("状态同步不应失败");

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM map_versions WHERE source_id = '600'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 0, "自愈只做认得回的那一半，不新建地图");
}

/// 父图是从「backend 地图库」导入的那行（`ROS-MAP-<id>`、`device_code` 为空）时，
/// 靠本体目录名（`source_ref`）也要认得回来 —— 否则每次派生都会多出一张同名地图。
#[tokio::test]
async fn alignment_recognises_an_imported_parent_row_by_its_body_directory() {
    let (state, _db) = test_state().await;
    // 导入行：名字是 ROS-MAP-<id>、没有 device_code，但 source_ref 指向本体目录
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, status, created_at, source,
            source_id, file_name, source_ref)
         VALUES ('ROS-MAP-100@v1.0', 1, 'ROS-MAP-100', 'v1.0', '已归档', '2026-11-27 09:56:00',
            'backend', '100', '2026_11_27_09_54_17_1.zip',
            '/ota/alg_data/map/history_map/2026_11_27_09_54_17_1')",
    )
    .execute(&state.db)
    .await
    .expect("插入导入行失败");

    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        200,
        "2026_11_27_09_54_17_1",
        "v1.1",
        "已发布",
        "RD-SOMEONE-ELSE",
        "PK-001",
        "hash-200",
    )
    .await;
    zentai.close().await;

    let data = apply_align_map(&state, &align(200)).await.expect("应对齐");
    assert_eq!(
        data["mapId"].as_str(),
        Some("ROS-MAP-100@v1.0"),
        "按本体目录名认回导入行，不新建"
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM map_versions WHERE source_ref LIKE '%2026_11_27_09_54_17_1%'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(rows, 1, "同一张本体图只能有一行");
}

/// 地图名也跟着中台走：现场「中台 `..._17_1` 已发布、业务平台按名字找不到」就是因为
/// 业务行还留着旧名字。id 不变，只把 `map_name` / 版本 / 状态刷成中台的。
#[tokio::test]
async fn alignment_follows_the_zentai_map_name() {
    let (state, _db) = test_state().await;
    insert_robot_row(&state, "ROS-MAP-100@v1.0", "100", "已归档", 1).await;
    let zentai = fake_zentai(&state).await;
    insert_zentai_map(
        &zentai,
        200,
        "2026_11_27_09_54_17_1",
        "v1.1",
        "已发布",
        "RD-TEST-1",
        "PK-001",
        "hash-200",
    )
    .await;
    zentai.close().await;

    apply_align_map(&state, &align(200)).await.expect("应对齐");
    let name: String =
        sqlx::query_scalar("SELECT map_name FROM map_versions WHERE id = 'ROS-MAP-100@v1.0'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(
        name, "2026_11_27_09_54_17_1",
        "业务平台要能按中台的图名找到它"
    );
}

/// 同一张本体图有**两条都已发布**的中台记录（中台按「名字 + 设备」认图，改名上传就成了
/// 另一条：现场 `2026_11_27_09_54_17` v1.0 与 `2026_11_27_09_54_17_1` v1.1 都停在已发布）。
/// 自愈必须收敛到**最新发布**的那一版，并且**不能每 30s 在两版之间翻来翻去**
/// （2026-11-29 上线后现场实测到的抖动）。
#[tokio::test]
async fn two_published_versions_do_not_flap_the_business_row() {
    let (state, _db) = test_state().await;
    insert_robot_row(&state, "ROS-MAP-100@v1.0", "100", "已归档", 1).await;

    let zentai = fake_zentai(&state).await;
    // v1.0：老名字，先发布
    insert_zentai_map(
        &zentai,
        810,
        "2026_11_27_09_54_17",
        "v1.0",
        "已发布",
        "RD-TEST-1",
        "PK-001",
        "hash-810",
    )
    .await;
    sqlx::query("UPDATE dog_map SET publish_time = '2026-11-29 14:47:18' WHERE id = 810")
        .execute(&zentai)
        .await
        .unwrap();
    // v1.1：改名成 ..._1，后发布
    insert_zentai_map(
        &zentai,
        820,
        "2026_11_27_09_54_17_1",
        "v1.1",
        "已发布",
        "RD-TEST-1",
        "PK-001",
        "hash-820",
    )
    .await;
    sqlite_query(
        &zentai,
        "UPDATE dog_map SET publish_time = '2026-11-29 15:27:38' WHERE id = 820",
    )
    .await;
    zentai.close().await;

    // 连扫三次：第一次收敛到最新发布的 v1.1，之后不能再变
    for round in 0..3 {
        robodog_ops_server::handlers::maps::sync_map_statuses(&state)
            .await
            .expect("状态同步不应失败");
        let row: (String, String) = sqlx::query_as(
            "SELECT source_id, version FROM map_versions WHERE id = 'ROS-MAP-100@v1.0'",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(row.0, "820", "第 {round} 轮应停在最新发布的 v1.1: {row:?}");
        assert_eq!(row.1, "v1.1");
    }

    // 两条中台记录都在，但业务库里同一张本体图仍然只有一行
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM map_versions WHERE device_code = 'RD-TEST-1'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(rows, 1);

    // 行停在**旧的**已发布版本上（现场 2026-11-29 就是这个状态：v1.0 已发布、v1.1 也发布了）：
    // 允许向前追到最新一版，但推上去之后不能再回头
    sqlx::query(
        "UPDATE map_versions SET source_id = '810', version = 'v1.0' WHERE id = 'ROS-MAP-100@v1.0'",
    )
    .execute(&state.db)
    .await
    .unwrap();
    for round in 0..3 {
        robodog_ops_server::handlers::maps::sync_map_statuses(&state)
            .await
            .expect("状态同步不应失败");
        let row: (String, String) = sqlx::query_as(
            "SELECT source_id, version FROM map_versions WHERE id = 'ROS-MAP-100@v1.0'",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(
            row.0, "820",
            "第 {round} 轮应追到最新发布的 v1.1 并停住: {row:?}"
        );
        assert_eq!(row.1, "v1.1");
    }
}

async fn sqlite_query(pool: &sqlx::SqlitePool, sql: &str) {
    sqlx::query(sql).execute(pool).await.expect("执行 SQL 失败");
}
