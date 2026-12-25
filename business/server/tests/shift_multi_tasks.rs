//! 排班支持关联多个巡检计划（`shift_tasks` 多对多）。
//!
//! 关注：新建 / 更新 / 列表 / 详情返回全部 `tasks`（`taskId` / `taskName` 仍保留第一个
//! 兼容旧调用方）、单条拖拽复制与整段复制都带着全部计划、不存在的计划直接拒绝。

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use robodog_ops_server::app::build_router;
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn shifts_can_link_multiple_tasks() {
    let (state, _temp) = test_state().await;
    let tasks: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, task_name FROM tasks ORDER BY id ASC LIMIT 2")
            .fetch_all(&state.db)
            .await
            .expect("查播种计划失败");
    assert_eq!(tasks.len(), 2, "播种数据里应有至少两条巡检计划");
    let (task_a, name_a) = tasks[0].clone();
    let (task_b, name_b) = tasks[1].clone();

    let app = build_router(state.clone());
    let token = login(&app).await;
    let auth = |method: &str, path: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::empty())
            .unwrap()
    };
    let send = |request: Request<Body>| {
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            (response.status(), json_body(response).await)
        }
    };
    let post = |path: &str, body: String| {
        let mut request = auth("POST", path);
        *request.body_mut() = Body::from(body);
        request
    };
    let put = |path: &str, body: String| {
        let mut request = auth("PUT", path);
        *request.body_mut() = Body::from(body);
        request
    };

    // 责任人
    let (status, staff) = send(post(
        "/api/staff",
        r#"{"name":"多计划责任人","role":"运维工程师"}"#.to_string(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "建责任人失败: {staff}");
    let staff_id = staff["data"]["id"].as_i64().unwrap();

    // 新建排班：关联两个计划
    let (status, created) = send(post(
        "/api/shifts",
        format!(
            r#"{{"shiftDate":"2032-05-01","slot":"早班","staffId":{staff_id},
                "parkId":1,"status":"已发布","taskIds":[{task_a},{task_b}]}}"#
        ),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "多计划排班新建失败: {created}");
    let shift_id = created["data"]["id"].as_i64().unwrap();
    let linked = created["data"]["tasks"]
        .as_array()
        .expect("应返回 tasks 数组");
    assert_eq!(linked.len(), 2, "应关联两个计划: {created}");
    assert_eq!(linked[0]["taskId"], task_a);
    assert_eq!(linked[0]["taskName"], name_a.as_str());
    assert_eq!(linked[1]["taskId"], task_b);
    assert_eq!(linked[1]["taskName"], name_b.as_str());
    // 旧字段保留第一个关联计划，兼容旧调用方
    assert_eq!(created["data"]["taskId"], task_a);
    assert_eq!(created["data"]["taskName"], name_a.as_str());

    // 列表与详情同样带全部计划
    let (status, listed) = send(auth("GET", "/api/shifts?from=2032-05-01&to=2032-05-01")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["data"][0]["tasks"].as_array().map(Vec::len), Some(2));
    let (status, detail) = send(auth("GET", &format!("/api/shifts/{shift_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["data"]["tasks"].as_array().map(Vec::len), Some(2));

    // 不存在的计划直接 400，不落非法关联
    let (status, missing) = send(post(
        "/api/shifts",
        format!(
            r#"{{"shiftDate":"2032-05-03","slot":"早班","staffId":{staff_id},
                "taskIds":[999999]}}"#
        ),
    ))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "未知计划应拒绝: {missing}");
    assert!(
        missing["msg"]
            .as_str()
            .unwrap_or_default()
            .contains("999999"),
        "错误应点明哪个计划不存在: {missing}"
    );

    // 拖拽单条复制：两个计划一起复制
    let (status, duplicated) = send(post(
        &format!("/api/shifts/{shift_id}/duplicate"),
        r#"{"shiftDate":"2032-05-02","slot":"中班"}"#.to_string(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "复制失败: {duplicated}");
    let copied = duplicated["data"]["tasks"].as_array().unwrap();
    assert_eq!(
        copied
            .iter()
            .filter_map(|task| task["taskId"].as_i64())
            .collect::<Vec<_>>(),
        vec![task_a, task_b],
        "单条复制应带上全部关联计划: {duplicated}"
    );

    // 更新：把关联计划改成只剩第二个
    let (status, updated) = send(put(
        &format!("/api/shifts/{shift_id}"),
        format!(r#"{{"taskIds":[{task_b}]}}"#),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "改多计划失败: {updated}");
    assert_eq!(updated["data"]["tasks"].as_array().map(Vec::len), Some(1));
    assert_eq!(updated["data"]["tasks"][0]["taskId"], task_b);
    assert_eq!(updated["data"]["taskId"], task_b);

    // 更新：清空关联计划（显式空数组）
    let (status, cleared) = send(put(
        &format!("/api/shifts/{shift_id}"),
        r#"{"taskIds":[]}"#.to_string(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "清空关联计划失败: {cleared}");
    assert_eq!(cleared["data"]["tasks"].as_array().map(Vec::len), Some(0));
    assert!(cleared["data"]["taskId"].is_null());
    assert!(cleared["data"]["taskName"].is_null());

    // 改回两个计划，供整段复制验证
    let (status, restored) = send(put(
        &format!("/api/shifts/{shift_id}"),
        format!(r#"{{"taskIds":[{task_a},{task_b}]}}"#),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "恢复多计划失败: {restored}");

    // 整段复制（周复制）：目标日期的排班同样带两个计划
    let (status, copy) = send(post(
        "/api/shifts/copy",
        r#"{"sourceFrom":"2032-04-26","sourceTo":"2032-05-02",
            "targetFrom":"2032-05-03","targetTo":"2032-05-09"}"#
            .to_string(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "整段复制失败: {copy}");
    assert_eq!(copy["data"]["created"], 2, "两条排班都应复制: {copy}");
    let (_, target) = send(auth("GET", "/api/shifts?from=2032-05-08&to=2032-05-08")).await;
    let rows = target["data"].as_array().expect("shifts 应为数组");
    assert_eq!(rows.len(), 1, "5/1 早班应复制到 5/8: {target}");
    let copied_tasks: Vec<i64> = rows[0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|task| task["taskId"].as_i64())
        .collect();
    assert_eq!(copied_tasks, vec![task_a, task_b]);

    // 旧字段兼容：只传单个 taskId 也能落进关系表
    let (status, legacy) = send(post(
        "/api/shifts",
        format!(
            r#"{{"shiftDate":"2032-05-10","slot":"早班","staffId":{staff_id},
                "taskId":{task_a}}}"#
        ),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "旧字段 taskId 应兼容: {legacy}");
    let legacy_tasks: Vec<i64> = legacy["data"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|task: &Value| task["taskId"].as_i64())
        .collect();
    assert_eq!(legacy_tasks, vec![task_a]);
}
