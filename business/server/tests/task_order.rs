//! 计划管理的排序口径：**按修改时间（`tasks.updated_at`）倒序**，不是按创建时间。
//!
//! 现场诉求（2026-12）：计划列表里刚改过的计划要排在最前面。以前按 `created_at`
//! 排序，改动一条老计划（改时间窗 / 发布 / 改名）它还是沉在列表底部，得往下翻很久。
//! 另外「执行中」的计划会被进度上报不停刷新 `updated_at`，正好也是运维最关心的那几条。

mod common;

use common::*;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use robodog_ops_server::app::{AppState, build_router};
use tower::ServiceExt;

/// 直接插一行任务：只看排序，不关心下发链路。
async fn insert_task(state: &AppState, code: &str, name: &str, created_at: &str, updated_at: &str) {
    sqlx::query(
        "INSERT INTO tasks (task_code, task_name, task_status, created_at, updated_at)
         VALUES (?1, ?2, '待执行', ?3, ?4)",
    )
    .bind(code)
    .bind(name)
    .bind(created_at)
    .bind(updated_at)
    .execute(&state.db)
    .await
    .expect("插入任务失败");
}

#[tokio::test]
async fn tasks_are_listed_by_updated_at_desc() {
    let (state, _db) = test_state().await;
    // 老计划（创建最早）刚被改过 → 必须排第一
    insert_task(
        &state,
        "TK-ORDER-1",
        "最早建、最近改",
        "2026-12-01 08:00:00",
        "2026-12-03 20:00:00",
    )
    .await;
    // 最新建的计划，但一直没动过
    insert_task(
        &state,
        "TK-ORDER-2",
        "最新建、没改过",
        "2026-12-03 09:00:00",
        "2026-12-03 09:00:00",
    )
    .await;
    // 中间那条
    insert_task(
        &state,
        "TK-ORDER-3",
        "中间",
        "2026-12-02 10:00:00",
        "2026-12-02 11:00:00",
    )
    .await;

    let app = build_router(state.clone());
    let token = login(&app).await;
    let response = app
        .oneshot(
            Request::get("/api/tasks")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    let ordered: Vec<String> = body["data"]
        .as_array()
        .expect("data 应为数组")
        .iter()
        .filter_map(|item| item["taskCode"].as_str().map(str::to_string))
        .filter(|code| code.starts_with("TK-ORDER-"))
        .collect();
    assert_eq!(
        ordered,
        vec!["TK-ORDER-1", "TK-ORDER-2", "TK-ORDER-3"],
        "计划应按下发/修改时间倒序，刚改过的那条排最前"
    );
}
