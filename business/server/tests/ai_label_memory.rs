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
