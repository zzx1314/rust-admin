//! AI 自定义标签 + 说明的平台共享记忆回归测试。
//!
//! 以前自定义标签和标签说明只记在操作员浏览器 localStorage：换电脑 / 清缓存就丢，
//! 别人写的说明也看不到。现在落业务库 `ai_label_memory`，全平台登录用户共享。
//!
//! 守几条：
//! 1. 加标签 / 存说明 / 删标签后，另一个请求（等价于另一台电脑 / 另一个操作员）都能读到；
//! 2. 说明是「该标签最近一次保存的」：重复记标签不冲掉已有说明，新说明覆盖旧说明；
//! 3. 标签名忽略大小写去重（保留第一次输入的写法）；
//! 4. 空标签 / 空说明不入库，未登录被拦（401）。

mod common;

use common::*;
use reqwest::StatusCode;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

async fn api_data(response: reqwest::Response) -> Value {
    let status = response.status();
    let body: Value = response.json().await.expect("响应不是 JSON");
    assert_eq!(status, StatusCode::OK, "响应状态异常: {body}");
    assert_eq!(body["code"], 10200, "业务码异常: {body}");
    body["data"].clone()
}

async fn list(port: u16, token: &str) -> Vec<(String, String)> {
    let data = api_data(
        client()
            .get(format!("http://127.0.0.1:{port}/api/ai-label-memory"))
            .bearer_auth(token)
            .send()
            .await
            .expect("读取标签记忆失败"),
    )
    .await;
    data.as_array()
        .expect("data 应是数组")
        .iter()
        .map(|item| {
            (
                item["label"].as_str().unwrap_or_default().to_string(),
                item["note"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

async fn touch(port: u16, token: &str, label: &str) -> Value {
    api_data(
        client()
            .post(format!(
                "http://127.0.0.1:{port}/api/ai-label-memory/labels"
            ))
            .bearer_auth(token)
            .json(&json!({ "label": label }))
            .send()
            .await
            .expect("记标签失败"),
    )
    .await
}

async fn save_notes(port: u16, token: &str, notes: Value) -> Value {
    api_data(
        client()
            .post(format!("http://127.0.0.1:{port}/api/ai-label-memory/notes"))
            .bearer_auth(token)
            .json(&json!({ "notes": notes }))
            .send()
            .await
            .expect("保存说明失败"),
    )
    .await
}

#[tokio::test]
async fn label_and_note_are_shared_across_requests() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login_http(port).await;

    assert!(list(port, &token).await.is_empty());

    // 操作员 A：加标签并写说明
    touch(port, &token, "消防通道堵塞").await;
    save_notes(
        port,
        &token,
        json!({ "消防通道堵塞": "纸箱堆放超过通道宽度一半" }),
    )
    .await;

    // 另一次请求（等价于另一台电脑 / 另一个操作员）直接能读到
    assert_eq!(
        list(port, &token).await,
        vec![(
            "消防通道堵塞".to_string(),
            "纸箱堆放超过通道宽度一半".to_string()
        )]
    );
}

#[tokio::test]
async fn touch_keeps_note_and_orders_by_recent_use() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login_http(port).await;

    touch(port, &token, "消防通道堵塞").await;
    save_notes(port, &token, json!({ "消防通道堵塞": "通道被占" })).await;
    touch(port, &token, "明火").await;

    // 最近使用在前
    let rows = list(port, &token).await;
    assert_eq!(
        rows.iter()
            .map(|(label, _)| label.as_str())
            .collect::<Vec<_>>(),
        vec!["明火", "消防通道堵塞"]
    );

    // 再点一次旧标签：置顶，说明不丢
    touch(port, &token, "消防通道堵塞").await;
    let rows = list(port, &token).await;
    assert_eq!(
        rows,
        vec![
            ("消防通道堵塞".to_string(), "通道被占".to_string()),
            ("明火".to_string(), String::new()),
        ]
    );
}

#[tokio::test]
async fn notes_use_latest_saved_and_labels_dedupe_ignore_case() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login_http(port).await;

    touch(port, &token, "Fire").await;
    touch(port, &token, "fire").await;
    let rows = list(port, &token).await;
    assert_eq!(rows.len(), 1, "忽略大小写应只有一条: {rows:?}");
    assert_eq!(rows[0].0, "Fire", "应保留第一次输入的写法");

    // 用不同大小写写说明：应更新同一行（最近一次保存的生效）
    save_notes(port, &token, json!({ "FIRE": "第一版说明" })).await;
    save_notes(port, &token, json!({ "Fire": "第二版说明" })).await;
    assert_eq!(
        list(port, &token).await,
        vec![("Fire".to_string(), "第二版说明".to_string())]
    );

    // 空说明 / 纯空白不覆盖已有说明，也不新建行
    save_notes(port, &token, json!({ "Fire": "   ", "不存在的标签": "" })).await;
    assert_eq!(
        list(port, &token).await,
        vec![("Fire".to_string(), "第二版说明".to_string())]
    );
}

#[tokio::test]
async fn delete_label_removes_its_note_and_bad_input_is_rejected() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login_http(port).await;

    touch(port, &token, "消防通道堵塞").await;
    save_notes(port, &token, json!({ "消防通道堵塞": "通道被占" })).await;

    let data = api_data(
        client()
            .delete(format!(
                "http://127.0.0.1:{port}/api/ai-label-memory/labels"
            ))
            .query(&[("label", "消防通道堵塞")])
            .bearer_auth(&token)
            .send()
            .await
            .expect("删除标签失败"),
    )
    .await;
    assert!(data.as_array().expect("data 应是数组").is_empty());

    // 空标签：400
    let empty = client()
        .post(format!(
            "http://127.0.0.1:{port}/api/ai-label-memory/labels"
        ))
        .bearer_auth(&token)
        .json(&json!({ "label": "   " }))
        .send()
        .await
        .expect("空标签请求失败");
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    // 未登录：401
    let anonymous = client()
        .get(format!("http://127.0.0.1:{port}/api/ai-label-memory"))
        .send()
        .await
        .expect("匿名请求失败");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn backfill_seeds_memory_from_existing_route_actions() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login_http(port).await;

    // 模拟升级前保存的路线：说明只在动作 `aiLabelNotes` 里，共享表还是空的
    let make_route = |note: &str| {
        json!({
            "schemaVersion": 3,
            "coordFrame": "map",
            "loop": "闭环",
            "points": [
                {
                    "name": "新航点 1",
                    "actions": [{
                        "type": "AI 识别",
                        "scene": "fire-lane",
                        "aiEngine": "cloud",
                        "labels": ["未规范停车"],
                        "aiLabelNotes": { "未规范停车": note }
                    }]
                },
                { "name": "新航点 2", "actions": [] }
            ],
            "legs": [{
                "actions": [{
                    "type": "AI 识别",
                    "scene": "fire-lane",
                    "aiEngine": "hybrid",
                    "labels": ["自定义无说明"],
                    "aiLabelNotes": {}
                }]
            }],
            "returnLeg": null
        })
    };
    let insert_route =
        |code: &'static str, name: &'static str, note: &'static str, at: &'static str| {
            let data = make_route(note).to_string();
            let db = state.db.clone();
            async move {
                sqlx::query(
                    "INSERT INTO routes
                    (route_code, route_name, status, version, loop_mode, default_speed,
                     route_data, created_at, updated_at)
                 VALUES (?1, ?2, '草稿', 'v0.1', '闭环', 1.2, ?3, ?4, ?4)",
                )
                .bind(code)
                .bind(name)
                .bind(data)
                .bind(at)
                .execute(&db)
                .await
                .expect("插入历史路线失败");
            }
        };
    insert_route("RT-OLD", "旧路线", "旧路线里的说明", "2026-12-20 10:00:00").await;
    insert_route(
        "RT-NEW",
        "新路线",
        "最近路线里的说明",
        "2026-12-21 10:00:00",
    )
    .await;

    let touched = robodog_ops_server::handlers::ai_label_memory::backfill_from_routes(&state.db)
        .await
        .expect("回填失败");
    assert_eq!(touched, 1, "同一标签应只补一条，实际 {touched}");

    let rows = list(port, &token).await;
    assert_eq!(
        rows,
        vec![("未规范停车".to_string(), "最近路线里的说明".to_string())],
        "应带出最近更新路线里的说明，且无说明的 labels 不应回填"
    );

    // 之后在新界面保存了新说明：重复回填不能把新说明覆盖回去
    save_notes(port, &token, json!({ "未规范停车": "新的判定口径" })).await;
    robodog_ops_server::handlers::ai_label_memory::backfill_from_routes(&state.db)
        .await
        .expect("重复回填失败");
    let rows = list(port, &token).await;
    assert_eq!(
        rows,
        vec![("未规范停车".to_string(), "新的判定口径".to_string())],
        "回填只补空位、不覆盖已有说明"
    );
}
