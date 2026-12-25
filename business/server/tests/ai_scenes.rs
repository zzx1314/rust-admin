//! 平台 AI 模型库回归测试。
//!
//! 背景：路线模板是园区 / 平台级资产，不属于某只狗；模型目录（`rknn/models/<scene>/`）
//! 是每只狗自己板端的事实。现在客户端随心跳 `aiCatalog` 上报自己的板端目录，平台汇总成
//! 「平台 AI 模型库」（`GET /api/ai/scenes`）并记录每台设备的可用场景；路线编辑器只读
//! 平台库、不依赖任何狗在线。
//!
//! 守三条：
//! 1. 心跳带 `aiCatalog` → 场景进平台模型库、设备快照落库；
//! 2. 多只狗各自上报 → 平台库取并集，设备维度各自记录（互不覆盖）；
//! 3. 心跳不带 `aiCatalog`（老客户端 / Agent 暂时读不到）→ 保留上次快照，不刷空。

mod common;

use common::*;

use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

async fn heartbeat_with_catalog(ws: &mut DeviceWs, catalog: Option<Value>) {
    let mut payload = json!({
        "battery": 80,
        "bodyOnline": true,
        "mode": "robot",
        "robotMode": "remote",
    });
    if let Some(catalog) = catalog {
        payload["aiCatalog"] = catalog;
    }
    ws.send(Message::Text(
        json!({
            "msgType": "heartbeat",
            "ts": "2026-01-01 00:00:00",
            "payload": payload,
        })
        .to_string(),
    ))
    .await
    .expect("发送心跳失败");
    next_msg_type(ws, "heartbeat_ack").await;
}

type SceneSpec<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn catalog_of(scenes: &[SceneSpec<'_>]) -> Value {
    let tasks: Vec<Value> = scenes
        .iter()
        .map(|(task, name, labels)| {
            let labels: Vec<Value> = labels
                .iter()
                .map(|(id, zh)| json!({ "id": 0, "name": id, "zh": zh }))
                .collect();
            json!({
                "task": task,
                "name": name,
                "desc": "",
                "nc": labels.len(),
                "labels": labels,
                "conf": 0.5,
                "ok": true,
                "issues": [],
            })
        })
        .collect();
    json!({ "count": tasks.len(), "ready": tasks.len(), "tasks": tasks })
}

async fn library(port: u16) -> Value {
    let token = login_http(port).await;
    let body: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/api/ai/scenes"))
        .bearer_auth(token)
        .send()
        .await
        .expect("模型库请求失败")
        .json()
        .await
        .expect("模型库响应不是 JSON");
    body["data"].clone()
}

fn scenes_of(library: &Value) -> Vec<String> {
    library["scenes"]
        .as_array()
        .expect("scenes 应是数组")
        .iter()
        .filter_map(|item| item["task"].as_str().map(str::to_string))
        .collect()
}

fn device_scenes(library: &Value, device: &str) -> Option<Vec<String>> {
    library["devices"].as_array()?.iter().find_map(|item| {
        (item["deviceCode"] == device).then(|| {
            item["scenes"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|scene| scene.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        })
    })
}

#[tokio::test]
async fn heartbeat_catalog_populates_the_platform_library() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port, "RD-002").await;

    heartbeat_with_catalog(
        &mut ws,
        Some(catalog_of(&[("fire", "烟火检测", &[("flame", "火焰")])])),
    )
    .await;

    let lib = library(port).await;
    assert_eq!(scenes_of(&lib), vec!["fire".to_string()]);
    assert_eq!(
        lib["scenes"][0]["labels"][0]["zh"], "火焰",
        "场景 payload 原样保留（编辑器要拿类别清单）"
    );
    assert_eq!(
        device_scenes(&lib, "RD-002"),
        Some(vec!["fire".to_string()]),
        "设备维度记录自己上报的场景"
    );

    // 老客户端 / Agent 读不到目录：心跳不带该字段，上次快照要保留（不刷空）
    heartbeat_with_catalog(&mut ws, None).await;
    let lib = library(port).await;
    assert_eq!(scenes_of(&lib), vec!["fire".to_string()]);
    assert_eq!(
        device_scenes(&lib, "RD-002"),
        Some(vec!["fire".to_string()])
    );
}

#[tokio::test]
async fn several_devices_merge_into_one_library_without_overwriting_each_other() {
    let (state, _temp): (AppState, TempDb) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut first = register_device(port, "RD-002").await;
    let mut second = register_device(port, "RD-003").await;

    heartbeat_with_catalog(
        &mut first,
        Some(catalog_of(&[
            ("fire", "烟火检测", &[("flame", "火焰")]),
            ("meter", "仪表读数", &[("meter", "仪表")]),
        ])),
    )
    .await;
    heartbeat_with_catalog(
        &mut second,
        Some(catalog_of(&[("fire", "烟火检测", &[("flame", "火焰")])])),
    )
    .await;

    let lib = library(port).await;
    assert_eq!(
        scenes_of(&lib),
        vec!["fire".to_string(), "meter".to_string()],
        "平台库是各设备场景的并集（按 scene 排序）"
    );
    assert_eq!(
        device_scenes(&lib, "RD-002"),
        Some(vec!["fire".to_string(), "meter".to_string()])
    );
    assert_eq!(
        device_scenes(&lib, "RD-003"),
        Some(vec!["fire".to_string()]),
        "第二台设备只报了自己的场景，不能把第一台的快照覆盖掉"
    );
}
