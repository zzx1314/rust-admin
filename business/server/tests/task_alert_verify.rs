//! 计划关联告警 + 验收闭环回归。
//!
//! 需求：计划页看关联告警数；业务人员点告警「已处理」后工单进入「待验收」；
//! 计划页「验收」生成验收任务且只执行触发告警的航点 / 航段；点「执行」前检查
//! 待验收告警是否都已处理，处理完的自动标「已完成」。

mod common;

use common::*;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use serde_json::Value;
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn insert_order(state: &AppState, code: &str, status: &str) -> i64 {
    sqlx::query(
        "INSERT INTO work_orders (order_code, title, order_type, source, priority, assignee,
            status, progress, created_at, updated_at)
         VALUES (?1, '验收回归工单', '告警处置', '告警自动派单', '高', '测试责任人', ?2,
            CASE WHEN ?2 = '处理中' THEN 30 ELSE 0 END,
            '2026-12-20 09:00:00', '2026-12-20 09:00:00')",
    )
    .bind(code)
    .bind(status)
    .execute(&state.db)
    .await
    .expect("插入工单失败");
    sqlx::query_scalar("SELECT id FROM work_orders WHERE order_code = ?1")
        .bind(code)
        .fetch_one(&state.db)
        .await
        .expect("读工单 id 失败")
}

async fn insert_alert(
    state: &AppState,
    code: &str,
    dedup_key: &str,
    task_id: i64,
    order_id: Option<i64>,
) -> i64 {
    sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, status, occurred_at, created_at,
            dedup_key, task_id, work_order_id)
         VALUES (?1, '警告', '计划关联告警', '未处理', '2026-12-20 09:05:00',
            '2026-12-20 09:05:00', ?2, ?3, ?4)",
    )
    .bind(code)
    .bind(dedup_key)
    .bind(task_id)
    .bind(order_id)
    .execute(&state.db)
    .await
    .expect("插入告警失败");
    sqlx::query_scalar("SELECT id FROM alerts WHERE alert_code = ?1")
        .bind(code)
        .fetch_one(&state.db)
        .await
        .expect("读告警 id 失败")
}

async fn seed_plan_task(state: &AppState) -> (i64, String) {
    sqlx::query_as("SELECT id, task_code FROM tasks WHERE route_id IS NOT NULL ORDER BY id LIMIT 1")
        .fetch_one(&state.db)
        .await
        .expect("应存在带路线的种子任务")
}

#[tokio::test]
async fn plan_alerts_summary_and_acceptance_flow() {
    let (state, _temp) = test_state().await;
    let (task_id, task_code) = seed_plan_task(&state).await;

    // 一张工单挂两条告警（航点 + 航段各一条）：必须两条都处理完才进入「待验收」并允许验收通过
    let order_id = insert_order(&state, "WO-ACCEPT-1", "处理中").await;
    let point_key = format!("ai:DEV:{task_code}:1:fire");
    let leg_key = format!("ai:DEV:{task_code}:0:leg:car");
    let alert_a = insert_alert(&state, "AL-ACCEPT-1", &point_key, task_id, Some(order_id)).await;
    let alert_b = insert_alert(&state, "AL-ACCEPT-2", &leg_key, task_id, Some(order_id)).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    // 1) 计划页能拿到关联告警数 / 计划详情能列出来源工单
    let (status, summary) = call(&app, Method::GET, "/api/tasks/alert-summary", &token, None).await;
    assert_eq!(status, StatusCode::OK, "汇总接口应成功: {summary}");
    let row = summary["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["taskId"].as_i64() == Some(task_id))
        .expect("计划应出现在告警汇总里");
    assert_eq!(row["alertCount"], 2);
    assert_eq!(row["pendingAlertCount"], 2);

    let (status, alerts) = call(
        &app,
        Method::GET,
        &format!("/api/tasks/{task_id}/alerts"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "关联告警列表应成功: {alerts}");
    assert_eq!(alerts["data"].as_array().map(Vec::len), Some(2));
    assert!(
        alerts["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["workOrderCode"] == "WO-ACCEPT-1"),
        "关联告警应带出来源工单: {alerts}"
    );

    // 2) 处理第一条告警：工单还停在「处理中」（另一条告警未处理）
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/alerts/{alert_a}/handle"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let order_status: String = sqlx::query_scalar("SELECT status FROM work_orders WHERE id = ?1")
        .bind(order_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(
        order_status, "处理中",
        "同一工单还有未处理告警时不能提前进入待验收"
    );

    // 3) 处理第二条告警：工单自动进入「待验收」
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/alerts/{alert_b}/handle"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let order_status: String = sqlx::query_scalar("SELECT status FROM work_orders WHERE id = ?1")
        .bind(order_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(order_status, "待验收", "告警都处理完后工单进入待验收");

    let (_, summary) = call(&app, Method::GET, "/api/tasks/alert-summary", &token, None).await;
    let row = summary["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["taskId"].as_i64() == Some(task_id))
        .unwrap();
    assert_eq!(row["pendingAlertCount"], 0);
    assert_eq!(row["pendingVerifyCount"], 1);

    // 4) 计划页「验收」：自动完成已处理告警的工单；生成新验收任务且只带告警航点/航段
    let (status, result) = call(
        &app,
        Method::POST,
        &format!("/api/tasks/{task_id}/verify"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "验收接口应成功: {result}");
    assert_eq!(result["data"]["totalAlerts"], 2);
    assert_eq!(result["data"]["handledAlerts"], 2);
    assert_eq!(result["data"]["verifiedOrders"], 1);
    assert_eq!(result["data"]["pendingOrders"], 0);
    assert_eq!(result["data"]["verifyPoints"], serde_json::json!([1]));
    assert_eq!(result["data"]["verifyLegs"], serde_json::json!([0]));
    let verify_task_id = result["data"]["verifyTaskId"]
        .as_i64()
        .expect("应生成新的验收任务");
    assert!(result["data"]["verifyTaskCode"].as_str().is_some());

    let (verify_points, verify_legs, verify_source, task_name): (
        Option<String>,
        Option<String>,
        Option<i64>,
        String,
    ) = sqlx::query_as(
        "SELECT verify_points, verify_legs, verify_source_task_id, task_name
           FROM tasks WHERE id = ?1",
    )
    .bind(verify_task_id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(verify_source, Some(task_id));
    assert_eq!(verify_points.as_deref(), Some("1"));
    assert_eq!(verify_legs.as_deref(), Some("0"));
    assert!(
        task_name.contains("验收"),
        "新任务名应标明验收: {task_name}"
    );

    let (status, progress, closed_at): (String, i64, Option<String>) =
        sqlx::query_as("SELECT status, progress, closed_at FROM work_orders WHERE id = ?1")
            .bind(order_id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(status, "已完成");
    assert_eq!(progress, 100);
    assert!(closed_at.is_some(), "完成应写 closed_at");

    let logs: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM work_order_logs WHERE work_order_id = ?1 ORDER BY id",
    )
    .bind(order_id)
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert!(
        logs.iter().any(|content| content == "验收通过，工单关闭"),
        "验收通过要留处理轨迹: {logs:?}"
    );

    // 重复验收幂等：不再新增完成记录，也不重复生成验收任务
    let log_count = logs.len();
    let (_, again) = call(
        &app,
        Method::POST,
        &format!("/api/tasks/{task_id}/verify"),
        &token,
        None,
    )
    .await;
    assert_eq!(again["data"]["verifiedOrders"], 0);
    assert_eq!(again["data"]["completedOrders"], 1);
    assert!(
        again["data"]["verifyTaskId"].is_null(),
        "没有待验收告警时不再生成验收任务: {again}"
    );
    let after_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM work_order_logs WHERE work_order_id = ?1")
            .bind(order_id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(after_count as usize, log_count, "重复验收不应重复写轨迹");
}

#[tokio::test]
async fn unhandled_alert_blocks_acceptance_and_workorder_submit_syncs_alert() {
    let (state, _temp) = test_state().await;
    let (task_id, task_code) = seed_plan_task(&state).await;

    // 工单仍在处理中、告警未处理 → 验收不能直接关闭它
    let order_id = insert_order(&state, "WO-ACCEPT-2", "处理中").await;
    let point_key = format!("ai:DEV:{task_code}:0:fire");
    let alert_id = insert_alert(&state, "AL-ACCEPT-3", &point_key, task_id, Some(order_id)).await;

    let app = build_router(state.clone());
    let token = login(&app).await;

    let (status, result) = call(
        &app,
        Method::POST,
        &format!("/api/tasks/{task_id}/verify"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        result["data"]["pendingOrders"], 1,
        "未处理告警时工单不能算通过"
    );
    assert_eq!(
        result["data"]["verifyPoints"],
        serde_json::json!([0]),
        "验收任务只检查触发告警的航点"
    );
    let order_status: String = sqlx::query_scalar("SELECT status FROM work_orders WHERE id = ?1")
        .bind(order_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(order_status, "处理中");

    // 业务人员在工单页点「已处理」→ 待验收，同时关联告警落「已处理」
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/workorders/{order_id}/status"),
        &token,
        Some(serde_json::json!({ "status": "待验收" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (order_status, alert_status): (String, String) = sqlx::query_as(
        "SELECT w.status, a.status FROM work_orders w, alerts a WHERE w.id = ?1 AND a.id = ?2",
    )
    .bind(order_id)
    .bind(alert_id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(order_status, "待验收");
    assert_eq!(alert_status, "已处理", "提交验收要同步把关联告警标为已处理");

    // 点击「执行」时自动验收：即便设备离线 / 下发被拒，已处理完的告警工单也要自动标「已完成」
    let (_status, _dispatch) = call(
        &app,
        Method::POST,
        &format!("/api/tasks/{task_id}/dispatch"),
        &token,
        Some(serde_json::json!({})),
    )
    .await;
    let (closed, progress): (String, i64) =
        sqlx::query_as("SELECT status, progress FROM work_orders WHERE id = ?1")
            .bind(order_id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(closed, "已完成", "执行前检查通过后工单应自动完成");
    assert_eq!(progress, 100);
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT title FROM task_events WHERE task_id = ?1 AND event_type = 'verify' ORDER BY id DESC LIMIT 1",
    )
    .bind(task_id)
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert!(
        events
            .iter()
            .any(|title| title.contains("执行前验收告警工单")),
        "任务事件流应有执行前验收记录: {events:?}"
    );
}

#[tokio::test]
async fn unscoped_device_alert_cannot_build_acceptance_task() {
    let (state, _temp) = test_state().await;
    let (task_id, task_code) = seed_plan_task(&state).await;
    let order_id = insert_order(&state, "WO-ACCEPT-3", "待接单").await;
    let key = format!("fault:DEV:{task_code}:42");
    insert_alert(&state, "AL-ACCEPT-4", &key, task_id, Some(order_id)).await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let (status, result) = call(
        &app,
        Method::POST,
        &format!("/api/tasks/{task_id}/verify"),
        &token,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "设备级告警无法定位航点: {result}"
    );
    assert!(
        result["msg"]
            .as_str()
            .unwrap_or_default()
            .contains("航点或航段"),
        "应给出明确原因: {result}"
    );
}
