//! 中台「标注」点位的只读投影（`GET /api/map-versions/{id}/markers`）。
//!
//! 现场问题（2026-11-29）：在中台地图编辑器里用「标注」工具放了 3 个点
//! （2 个垃圾桶 + 1 个消防栓），业务平台的路线上什么都看不到。标注只存在中台
//! `dog_map_marker`（不在地图包里、不下发本体），业务平台以前根本没有这个概念。
//!
//! 现在按 `map_versions.source_id` 去中台库只读查询，不落业务库。这里锁住三条：
//! 1. 有中台链接的图能读到标注（含坐标与类型）；
//! 2. 没有中台链接的图（本地派生 / 演示图）返回空；
//! 3. 中台库没有标注表（老中台）时**降级为空**，不能把路线编辑页搞挂。

mod common;

use common::*;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use tower::ServiceExt;

async fn zentai_pool(state: &AppState) -> sqlx::SqlitePool {
    SqlitePoolOptions::new()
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
        .expect("创建假中台库失败")
}

async fn insert_business_map(state: &AppState, id: &str, source_id: Option<&str>) {
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, status, created_at, source,
            source_id)
         VALUES (?1, 1, '2026_11_27_09_54_17_1', 'v1.1', '已发布', '2026-11-29 09:00:00',
            'robot-mapping', ?2)",
    )
    .bind(id)
    .bind(source_id)
    .execute(&state.db)
    .await
    .expect("插入业务地图失败");
}

async fn insert_markers(zentai: &sqlx::SqlitePool, map_id: i64) {
    sqlx::query(
        "CREATE TABLE dog_map_marker (
            id INTEGER PRIMARY KEY, map_id INTEGER NOT NULL, marker_type TEXT NOT NULL,
            marker_name TEXT, x REAL NOT NULL, y REAL NOT NULL, remarks TEXT, user_id INTEGER,
            create_time TEXT NOT NULL, update_time TEXT,
            is_deleted INTEGER NOT NULL DEFAULT 0)",
    )
    .execute(zentai)
    .await
    .expect("建标注表失败");
    for (id, marker_type, x, y, deleted) in [
        (1, "trash", 3441.36, 2559.9, 0),
        (2, "hydrant", 3568.95, 433.42, 0),
        // 删掉的标注不该出现在业务平台上
        (3, "extinguisher", 100.0, 100.0, 1),
    ] {
        sqlx::query(
            "INSERT INTO dog_map_marker (id, map_id, marker_type, marker_name, x, y, remarks,
                create_time, is_deleted)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, NULL, '2026-11-29 07:27:01', ?6)",
        )
        .bind(id)
        .bind(map_id)
        .bind(marker_type)
        .bind(x)
        .bind(y)
        .bind(deleted)
        .execute(zentai)
        .await
        .expect("插入标注失败");
    }
}

async fn get_markers(app: axum::Router, token: &str, map_id: &str) -> Value {
    let response = app
        .oneshot(
            Request::get(format!("/api/map-versions/{map_id}/markers"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "标注接口不该失败");
    json_body(response).await["data"].clone()
}

/// 有中台链接的图：标注点位（类型 / 栅格像素坐标）要能读到，软删的不算。
#[tokio::test]
async fn markers_are_read_through_from_the_zentai_db() {
    let (state, _db) = test_state().await;
    insert_business_map(&state, "ROS-MAP-9@v1.1", Some("9")).await;
    let zentai = zentai_pool(&state).await;
    insert_markers(&zentai, 9).await;
    zentai.close().await;

    let app = build_router(state);
    let token = login(&app).await;
    let data = get_markers(app, &token, "ROS-MAP-9@v1.1").await;
    let items = data.as_array().expect("应返回数组");
    assert_eq!(items.len(), 2, "软删的标注不该出现: {data}");
    assert_eq!(items[0]["markerType"].as_str(), Some("trash"));
    assert_eq!(items[0]["x"].as_f64(), Some(3441.36));
    assert_eq!(items[0]["y"].as_f64(), Some(2559.9));
    assert_eq!(items[1]["markerType"].as_str(), Some("hydrant"));
}

/// 没有中台链接的图（本地派生 / 演示图）：没有标注可读，但接口不能报错。
#[tokio::test]
async fn maps_without_a_zentai_link_have_no_markers() {
    let (state, _db) = test_state().await;
    insert_business_map(&state, "LOCAL-MAP@v1.0", None).await;

    let app = build_router(state);
    let token = login(&app).await;
    let data = get_markers(app, &token, "LOCAL-MAP@v1.0").await;
    assert_eq!(data.as_array().map(Vec::len), Some(0));
}

/// 老中台还没有标注表：降级为空，不能把路线编辑页带崩。
#[tokio::test]
async fn missing_marker_table_degrades_to_an_empty_list() {
    let (state, _db) = test_state().await;
    insert_business_map(&state, "ROS-MAP-11@v1.0", Some("11")).await;
    // 假中台库只有一张无关的表
    let zentai = zentai_pool(&state).await;
    sqlx::query("CREATE TABLE dog_map (id INTEGER PRIMARY KEY)")
        .execute(&zentai)
        .await
        .unwrap();
    zentai.close().await;

    let app = build_router(state);
    let token = login(&app).await;
    let data = get_markers(app, &token, "ROS-MAP-11@v1.0").await;
    assert_eq!(data.as_array().map(Vec::len), Some(0));
}
