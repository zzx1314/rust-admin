//! 保存路线时校验「停留时长 < 航点录像时长」：实际停留是 `max(dwell, recordSeconds)`，
//! 配了 300s 录像却只写 10s 停留会让现场以为狗卡住；保存就应拒掉并点明是哪个航点。

mod common;

use common::*;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::build_router;
use serde_json::{Value, json};
use tower::ServiceExt;

fn conflicting_data() -> Value {
    json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "闭环",
        "points": [
            {"name": "新航点 1", "x": 8.9, "y": -138.1, "dwell": 10, "heading": 270,
             "headingMode": "manual", "onFail": "跳过继续", "actions": [
                {"type": "录像采集", "recordSeconds": 300, "recordCameras": ["dogcam"]}
            ]},
            {"name": "新航点 2", "x": 3.9, "y": -137.6, "dwell": 60, "heading": 270,
             "headingMode": "manual", "onFail": "跳过继续", "actions": [
                {"type": "录像采集", "recordSeconds": 60, "recordCameras": ["dogcam"]}
            ]}
        ],
        "legs": [{"speed": 1.2, "actions": []}],
        "returnLeg": {"speed": 1.5, "actions": []}
    })
}

fn valid_data() -> Value {
    let mut data = conflicting_data();
    data["points"][0]["dwell"] = json!(300);
    data
}

async fn post_route(app: &axum::Router, token: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/routes")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

async fn put_route(app: &axum::Router, token: &str, id: i64, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::put(format!("/api/routes/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

#[tokio::test]
async fn saving_a_route_rejects_a_waypoint_whose_recording_outlasts_its_dwell() {
    let (state, _db) = test_state().await;
    let app = build_router(state.clone());
    let token = login(&app).await;

    // ① 新建：带着矛盾（P1 停 10s、录 300s）直接 400，文案点名 P1 与两个时长
    let (status, body) = post_route(
        &app,
        &token,
        json!({
            "routeName": "停留录像矛盾",
            "parkId": 1,
            "mapVersionId": "ROS-MAP-1796003095924@v1.1",
            "routeData": conflicting_data()
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let msg = body["msg"].as_str().unwrap_or_default();
    assert!(msg.contains("P1「新航点 1」停留 10s < 录像 300s"), "{msg}");
    assert!(msg.contains("请把停留时长调到"), "{msg}");
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM routes WHERE route_name = '停留录像矛盾'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(count, 0, "矛盾路线不应落库");

    // ② 停留调到 ≥300s 后可以保存
    let (status, body) = post_route(
        &app,
        &token,
        json!({
            "routeName": "停留录像一致",
            "parkId": 1,
            "routeData": valid_data()
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().expect("应返回路线 id");

    // ③ 更新（编辑器自动保存走的同一条 PUT）：把停留改回 10s 也必须被拦下，库里仍是 300
    let mut bad = valid_data();
    bad["points"][0]["dwell"] = json!(10);
    let (status, body) = put_route(
        &app,
        &token,
        id,
        json!({
            "routeName": "停留录像一致",
            "routeData": bad
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let msg = body["msg"].as_str().unwrap_or_default();
    assert!(msg.contains("新航点 1"), "{msg}");
    let stored: String = sqlx::query_scalar("SELECT route_data FROM routes WHERE id = ?1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        stored["points"][0]["dwell"], 300,
        "被拦下的保存不能覆盖原值"
    );

    // ④ 把录像时长调到 ≤ 停留时长也能保存（不是只许改成 300）
    let mut ok = valid_data();
    ok["points"][0]["dwell"] = json!(10);
    ok["points"][0]["actions"][0]["recordSeconds"] = json!(10);
    let (status, body) = put_route(
        &app,
        &token,
        id,
        json!({
            "routeName": "停留录像一致",
            "routeData": ok
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
