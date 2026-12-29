//! 中台内部接口（`/api/dogInternal/*`）测试。
//!
//! 这组接口让业务平台用共享服务令牌完成「设备台账同步 / 分配关系查询 /
//! 设备删除 / 地图回传」，从而不需要中台账号与 JWT 会话。重点验证：
//!   1. 没有令牌或令牌错误一律 401；
//!   2. 台账 upsert 幂等、分配关系原样返回（业务平台据此做数据权限）；
//!   3. 删除幂等（重复删除不报错）；
//!   4. 地图包回传落到 dog_map，并按 `ownerUserId` 归属到设备所属用户。

use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use x_rust::api::AppState;
use x_rust::app::App;
use x_rust::business::dog::device::audit::{self, NewCommandAudit};
use x_rust::common::error::AppError;
use x_rust::common::traits::{DynFuture, TokenStore};
use zip::write::SimpleFileOptions;

const JWT_SECRET: &str = "test-secret";
const TOKEN: &str = "test-service-token";

struct FakeTokenStore {
    store: Arc<Mutex<HashMap<String, String>>>,
}

impl FakeTokenStore {
    fn new() -> Self {
        Self {
            store: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl TokenStore for FakeTokenStore {
    fn set_token(
        &self,
        user_id: &str,
        token: &str,
        _ttl_secs: u64,
    ) -> DynFuture<Result<(), AppError>> {
        let store = self.store.clone();
        let key = format!("auth:token:{}", user_id);
        let token = token.to_string();
        Box::pin(async move {
            store.lock().unwrap().insert(key, token);
            Ok(())
        })
    }

    fn get_token(&self, user_id: &str) -> DynFuture<Result<Option<String>, AppError>> {
        let store = self.store.clone();
        let key = format!("auth:token:{}", user_id);
        Box::pin(async move { Ok(store.lock().unwrap().get(&key).cloned()) })
    }

    fn delete_token(&self, user_id: &str) -> DynFuture<Result<(), AppError>> {
        let store = self.store.clone();
        let key = format!("auth:token:{}", user_id);
        Box::pin(async move {
            store.lock().unwrap().remove(&key);
            Ok(())
        })
    }

    fn set_refresh_token(
        &self,
        user_id: &str,
        token: &str,
        _ttl_secs: u64,
    ) -> DynFuture<Result<(), AppError>> {
        let store = self.store.clone();
        let key = format!("auth:refresh:{}", user_id);
        let token = token.to_string();
        Box::pin(async move {
            store.lock().unwrap().insert(key, token);
            Ok(())
        })
    }

    fn get_refresh_token(&self, user_id: &str) -> DynFuture<Result<Option<String>, AppError>> {
        let store = self.store.clone();
        let key = format!("auth:refresh:{}", user_id);
        Box::pin(async move { Ok(store.lock().unwrap().get(&key).cloned()) })
    }

    fn delete_refresh_token(&self, user_id: &str) -> DynFuture<Result<(), AppError>> {
        let store = self.store.clone();
        let key = format!("auth:refresh:{}", user_id);
        Box::pin(async move {
            store.lock().unwrap().remove(&key);
            Ok(())
        })
    }
}

async fn test_state(token: Option<&str>) -> AppState {
    let app = App::new("sqlite::memory:")
        .await
        .expect("in-memory database must migrate");
    let mut state = app.build_state_with_token_store(Arc::new(FakeTokenStore::new()), JWT_SECRET);
    state.business_api_token = token.map(str::to_string);
    state
}

/// 启动一个真实监听的中台，返回基地址。
async fn spawn_zentai(state: AppState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind zentai");
    let addr = listener.local_addr().expect("local addr");
    let router = x_rust::api::routes::create_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

async fn json(response: reqwest::Response) -> Value {
    let text = response.text().await.unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
}

async fn upsert_device(base: &str, token: &str, body: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/devices/upsert"))
        .header("x-service-token", token)
        .json(&body)
        .send()
        .await
        .expect("upsert request")
}

#[tokio::test]
async fn internal_endpoints_require_service_token() {
    let base = spawn_zentai(test_state(Some(TOKEN)).await).await;

    for header in [None, Some("wrong-token")] {
        let mut request =
            reqwest::Client::new().get(format!("{base}/api/dogInternal/devices/assignments"));
        if let Some(token) = header {
            request = request.header("x-service-token", token);
        }
        let response = request.send().await.expect("request");
        assert_eq!(response.status(), 401, "令牌缺失/错误必须拒绝");
    }
}

#[tokio::test]
async fn internal_endpoints_reject_when_token_not_configured() {
    // 中台没配 APP_DOG__BUSINESS_API_TOKEN：内部接口整体不可用（400 提示配置）
    let base = spawn_zentai(test_state(None).await).await;
    let response = reqwest::Client::new()
        .get(format!("{base}/api/dogInternal/devices/assignments"))
        .header("x-service-token", TOKEN)
        .send()
        .await
        .expect("request");
    assert_eq!(response.status(), 400);
    let body = json(response).await;
    assert!(
        body["msg"]
            .as_str()
            .unwrap_or_default()
            .contains("APP_DOG__BUSINESS_API_TOKEN"),
        "应提示缺失的配置项，实际：{}",
        body["msg"]
    );
}

#[tokio::test]
async fn upsert_then_list_assignments() {
    let state = test_state(Some(TOKEN)).await;
    // 分配关系在查询时会 JOIN p_sys_user，所以只能用库里真实存在的用户
    let users = state
        .dog_device_service
        .assignable_users()
        .await
        .expect("可分配用户");
    let user_id = users.first().expect("种子数据应有中台用户").id;
    let base = spawn_zentai(state).await;

    let created = upsert_device(
        &base,
        TOKEN,
        json!({
            "deviceId": "RD-200",
            "deviceName": "测试狗",
            "status": "在线待命",
            "parkCode": "P01",
            "parkName": "A 区",
            "userIds": [user_id],
        }),
    )
    .await;
    assert_eq!(created.status(), 200);
    assert_eq!(json(created).await["data"]["deviceId"], "RD-200");

    // 再 upsert 一次：幂等，不会产生第二条台账
    let again = upsert_device(
        &base,
        TOKEN,
        json!({"deviceId": "RD-200", "status": "执行任务"}),
    )
    .await;
    assert_eq!(again.status(), 200);

    let response = reqwest::Client::new()
        .get(format!("{base}/api/dogInternal/devices/assignments"))
        .header("x-service-token", TOKEN)
        .send()
        .await
        .expect("assignments request");
    assert_eq!(response.status(), 200);
    let body = json(response).await;
    let devices = body["data"].as_array().expect("data must be array");
    assert_eq!(devices.len(), 1, "重复 upsert 不应产生多条台账");
    assert_eq!(devices[0]["deviceId"], "RD-200");
    assert_eq!(devices[0]["userId"], json!(0), "平台同步的台账创建者记为 0");
    let user_ids: Vec<i64> = devices[0]["userIds"]
        .as_array()
        .expect("userIds must be array")
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    assert_eq!(user_ids, vec![user_id], "分配关系必须原样返回");
}

#[tokio::test]
async fn delete_is_idempotent() {
    let base = spawn_zentai(test_state(Some(TOKEN)).await).await;
    let created = upsert_device(&base, TOKEN, json!({"deviceId": "RD-201"})).await;
    assert_eq!(created.status(), 200);

    let client = reqwest::Client::new();
    for expected in [true, false] {
        let response = client
            .delete(format!("{base}/api/dogInternal/devices/RD-201"))
            .header("x-service-token", TOKEN)
            .send()
            .await
            .expect("delete request");
        assert_eq!(response.status(), 200);
        assert_eq!(json(response).await["data"]["deleted"], json!(expected));
    }
}

/// 「同步媒体」状态回报：业务平台把客户端进度/结论写回中台指令审计。
///
/// 这条链路决定了设备页能不能看到「同步中 / 已完成 / 还有几张没传」，
/// 所以要卡住三件事：没有服务令牌不许写、设备编号必须对得上、
/// 只能改「同步媒体」那一条审计（不能借内部令牌改别的指令结论）。
#[tokio::test]
async fn media_sync_status_report_updates_only_its_own_audit() {
    let state = test_state(Some(TOKEN)).await;
    for (request_id, device_code, action) in [
        ("req-media-1", "RD-300", "同步媒体"),
        ("req-charge-1", "RD-300", "召回充电"),
    ] {
        state
            .dog_device_service
            .begin_command(NewCommandAudit {
                user_id: 1,
                username: "admin",
                device_code,
                action,
                request_id,
                params: None,
            })
            .await
            .expect("写入 pending 审计");
    }
    let base = spawn_zentai(state.clone()).await;
    let url = format!("{base}/api/dogInternal/media/sync-status");

    // 没令牌 → 401（内部通道不允许匿名改审计）
    let anonymous = reqwest::Client::new()
        .post(&url)
        .json(&json!({
            "deviceCode": "RD-300",
            "requestId": "req-media-1",
            "status": "succeeded",
            "message": "不该写进去",
        }))
        .send()
        .await
        .expect("request");
    assert_eq!(anonymous.status(), 401);

    let client = reqwest::Client::new();
    let report = |body: Value| {
        let client = client.clone();
        let url = url.clone();
        async move {
            client
                .post(&url)
                .header("x-service-token", TOKEN)
                .json(&body)
                .send()
                .await
                .expect("请求成功但状态码异常")
        }
    };

    // 进度：仍停在 pending，只刷新文案
    let running = report(json!({
        "deviceCode": "RD-300",
        "requestId": "req-media-1",
        "status": "running",
        "message": "同步中：已上传 8/24 张",
    }))
    .await;
    assert_eq!(running.status(), 200);
    let record = state
        .dog_device_service
        .find_command("req-media-1")
        .await
        .expect("查询审计")
        .expect("审计存在");
    assert_eq!(record.status, audit::STATUS_PENDING);
    assert!(record.message.unwrap_or_default().contains("8/24"));

    // 结论：终态 + 结构化细节（设备页据此显示「目录已清空 / 还有 N 张」）
    let done = report(json!({
        "deviceCode": "RD-300",
        "requestId": "req-media-1",
        "status": "succeeded",
        "message": "媒体回传完成：扫描 24 张，已删除板端文件 24；板端目录已清空",
        "detail": {"drained": true, "uploaded": 24, "remaining": 0},
    }))
    .await;
    assert_eq!(done.status(), 200);
    let record = state
        .dog_device_service
        .find_command("req-media-1")
        .await
        .expect("查询审计")
        .expect("审计存在");
    assert_eq!(record.status, audit::STATUS_SUCCEEDED);
    let detail: Value =
        serde_json::from_str(&record.result.unwrap_or_default()).expect("细节是 JSON");
    assert_eq!(detail["drained"], true);

    // 设备编号对不上 → 拒绝（防止串台设备的状态写进来）
    let wrong_device = report(json!({
        "deviceCode": "RD-999",
        "requestId": "req-media-1",
        "status": "failed",
        "message": "不该生效",
    }))
    .await;
    assert_eq!(wrong_device.status(), 400);

    // 不是「同步媒体」的审计 → 拒绝
    let wrong_action = report(json!({
        "deviceCode": "RD-300",
        "requestId": "req-charge-1",
        "status": "succeeded",
        "message": "不该生效",
    }))
    .await;
    assert_eq!(wrong_action.status(), 400);
}

/// 「同步地图」也是长任务：发给它的进度/结论要能写进它自己的审计行。
///
/// 2026-11-27 现场：中台点「同步地图」后审计立刻是「成功」，设备其实一张图都没传
/// （客户端 TLS 客户端构造失败），设备页看不出任何异常。这条用例守住两件事：
/// ①「同步地图」被认作长任务，回报能落库；② 指令名对不上仍然拒。
#[tokio::test]
async fn map_sync_status_report_updates_its_own_audit() {
    let state = test_state(Some(TOKEN)).await;
    for (request_id, action) in [("req-map-sync-1", "同步地图"), ("req-media-2", "同步媒体")]
    {
        state
            .dog_device_service
            .begin_command(NewCommandAudit {
                user_id: 1,
                username: "admin",
                device_code: "RD-300",
                action,
                request_id,
                params: None,
            })
            .await
            .expect("写入 pending 审计");
    }
    let base = spawn_zentai(state.clone()).await;
    let url = format!("{base}/api/dogInternal/media/sync-status");
    let client = reqwest::Client::new();
    let report = |body: Value| {
        let client = client.clone();
        let url = url.clone();
        async move {
            client
                .post(&url)
                .header("x-service-token", TOKEN)
                .json(&body)
                .send()
                .await
                .expect("请求成功但状态码异常")
        }
    };

    // 进度：审计仍是 pending，只刷新文案（设备页显示「已处理 2/5 张」）
    let running = report(json!({
        "deviceCode": "RD-300",
        "action": "同步地图",
        "requestId": "req-map-sync-1",
        "status": "running",
        "message": "同步中：已处理 2/5 张（新增/更新 1）",
        "detail": {"running": true, "done": 2, "total": 5},
    }))
    .await;
    assert_eq!(running.status(), 200);
    let record = state
        .dog_device_service
        .find_command("req-map-sync-1")
        .await
        .expect("查询审计")
        .expect("审计存在");
    assert_eq!(record.status, audit::STATUS_PENDING);
    assert!(record.message.unwrap_or_default().contains("2/5"));

    // 结论：失败也要落库（哪张图失败、为什么，就是靠这里的 message）
    let done = report(json!({
        "deviceCode": "RD-300",
        "action": "同步地图",
        "requestId": "req-map-sync-1",
        "status": "failed",
        "message": "地图刷新完成：共 5 张，新增/更新 0，失败 5；失败原因：2026_11_27_09_54_17: 登录业务服务失败",
        "detail": {"total": 5, "uploaded": 0, "failed": 5},
    }))
    .await;
    assert_eq!(done.status(), 200);
    let record = state
        .dog_device_service
        .find_command("req-map-sync-1")
        .await
        .expect("查询审计")
        .expect("审计存在");
    assert_eq!(record.status, audit::STATUS_FAILED);
    assert!(
        record
            .message
            .unwrap_or_default()
            .contains("2026_11_27_09_54_17"),
        "失败原因要留在审计里，设备页才说得清哪张没上来"
    );
    let detail: Value =
        serde_json::from_str(&record.result.unwrap_or_default()).expect("细节是 JSON");
    assert_eq!(detail["failed"], 5);

    // 指令名对不上（拿「同步地图」的 requestId 报「同步媒体」）→ 拒绝
    let mismatched = report(json!({
        "deviceCode": "RD-300",
        "action": "同步媒体",
        "requestId": "req-map-sync-1",
        "status": "succeeded",
        "message": "不该生效",
    }))
    .await;
    assert_eq!(mismatched.status(), 400);
}

#[tokio::test]
async fn map_upload_lands_in_dog_map_with_owner() {
    let state = test_state(Some(TOKEN)).await;
    let owner = state
        .dog_device_service
        .assignable_users()
        .await
        .expect("可分配用户")
        .first()
        .expect("种子数据应有中台用户")
        .id;
    let base = spawn_zentai(state).await;

    let info = json!({
        "mapName": "A 区机器人建图",
        "mapType": "2D栅格",
        "parkCode": "P01",
        "parkName": "A 区",
        "deviceCode": "RD-201",
        "ownerUserId": owner,
        "remarks": "业务平台回传",
        "frameId": "ros_map_42 / 局部米制",
        "floors": "1F / B1",
    });
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(sample_package())
                .file_name("map.zip")
                .mime_str("application/zip")
                .expect("mime"),
        )
        .text("mapInfo", info.to_string());
    let response = reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/maps/upload"))
        .header("x-service-token", TOKEN)
        .multipart(form)
        .send()
        .await
        .expect("upload request");

    assert_eq!(response.status(), 200);
    let body = json(response).await;
    assert!(body["data"]["id"].as_i64().unwrap_or(0) > 0);
    assert_eq!(body["data"]["mapName"], "A 区机器人建图");
    assert_eq!(
        body["data"]["userId"],
        json!(owner),
        "地图应归属 ownerUserId"
    );
    assert_eq!(body["data"]["parkCode"], "P01");
    assert_eq!(
        body["data"]["deviceCode"], "RD-201",
        "地图应记录上报设备编号"
    );
    assert_eq!(
        body["data"]["frameId"], "ros_map_42 / 局部米制",
        "frame_id 应原样落库"
    );
    assert_eq!(body["data"]["floors"], "1F / B1", "覆盖楼层应原样落库");
    assert!(body["data"]["filePath"].as_str().is_some());
}

/// `POST /api/dogInternal/maps/exists`：只认未软删除的地图。
///
/// 业务平台据此判断「业务库已导入、中台又删了」的地图：这类地图不能算已同步，
/// 否则设备端永远不会重传。
#[tokio::test]
async fn map_exists_ignores_soft_deleted_maps() {
    let state = test_state(Some(TOKEN)).await;
    let service = state.dog_map_service.clone();
    let base = spawn_zentai(state).await;

    let info = json!({
        "mapName": "B 区机器人建图",
        "mapType": "2D栅格",
        "parkCode": "P02",
        "parkName": "B 区",
    });
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(sample_package())
                .file_name("map.zip")
                .mime_str("application/zip")
                .expect("mime"),
        )
        .text("mapInfo", info.to_string());
    let response = reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/maps/upload"))
        .header("x-service-token", TOKEN)
        .multipart(form)
        .send()
        .await
        .expect("upload request");
    assert_eq!(response.status(), 200);
    let map_id = json(response).await["data"]["id"]
        .as_i64()
        .expect("地图 id");

    async fn exists(base: &str, ids: Vec<i64>) -> Value {
        let response = reqwest::Client::new()
            .post(format!("{base}/api/dogInternal/maps/exists"))
            .header("x-service-token", TOKEN)
            .json(&json!({ "ids": ids }))
            .send()
            .await
            .expect("exists request");
        assert_eq!(response.status(), 200);
        json(response).await
    }

    let body = exists(&base, vec![map_id, 999_999_999]).await;
    assert_eq!(body["data"]["existing"], json!([map_id]));

    service
        .delete(map_id, &x_rust::common::data_scope::DataScope::new(0, true))
        .await
        .expect("删除地图");
    let body = exists(&base, vec![map_id]).await;
    assert_eq!(
        body["data"]["existing"],
        json!([]),
        "软删除的地图不能再算存在"
    );
}

/// 带 `id` 覆盖既有地图时，不能被 `ownerUserId` 的归属过滤挡成 404。
///
/// 现场 2026-12-07：`2026_11_27_09_54_17` 第一次回传时设备还没分配用户，
/// 地图落成 `user_id=0`；后来设备分配了用户，再点「同步地图」带 `id` +
/// `ownerUserId` 覆盖，中台按新归属人过滤旧行 → `Map with id … not found` 400。
/// `exists` 判定那张图还活着（不看 user_id），于是同步永远失败。
/// 现在覆盖时按调用者（管理员）范围找图，并把归属人改成设备当前归属人。
#[tokio::test]
async fn map_upload_with_id_replaces_map_even_when_owner_differs() {
    let state = test_state(Some(TOKEN)).await;
    let owner = state
        .dog_device_service
        .assignable_users()
        .await
        .expect("可分配用户")
        .first()
        .expect("种子数据应有中台用户")
        .id;
    let base = spawn_zentai(state).await;

    let upload = |info: Value| {
        let base = base.clone();
        async move {
            let form = reqwest::multipart::Form::new()
                .part(
                    "file",
                    reqwest::multipart::Part::bytes(sample_package())
                        .file_name("map.zip")
                        .mime_str("application/zip")
                        .expect("mime"),
                )
                .text("mapInfo", info.to_string());
            reqwest::Client::new()
                .post(format!("{base}/api/dogInternal/maps/upload"))
                .header("x-service-token", TOKEN)
                .multipart(form)
                .send()
                .await
                .expect("upload request")
        }
    };

    // 第一次回传：设备还没有归属用户 → 地图 user_id = 0
    let first = upload(json!({
        "mapName": "2026_11_27_09_54_17",
        "mapType": "2D栅格",
        "deviceCode": "RD-201",
        "mapStatus": "部分标定",
    }))
    .await;
    assert_eq!(first.status(), 200);
    let first_body = json(first).await;
    let map_id = first_body["data"]["id"].as_i64().expect("地图 id");
    assert_eq!(first_body["data"]["userId"], json!(0));

    // 第二次「同步地图」：带同一个 id 覆盖，并带上设备当前的归属用户
    let second = upload(json!({
        "id": map_id,
        "mapName": "2026_11_27_09_54_17",
        "mapType": "2D栅格",
        "deviceCode": "RD-201",
        "ownerUserId": owner,
        "mapStatus": "部分标定",
    }))
    .await;
    assert_eq!(second.status(), 200, "覆盖既有地图不能因归属人不同 404");
    let second_body = json(second).await;
    assert_eq!(
        second_body["data"]["id"].as_i64(),
        Some(map_id),
        "原地覆盖，不新增副本"
    );
    assert_eq!(
        second_body["data"]["userId"],
        json!(owner),
        "覆盖后归属人跟着变成设备当前归属用户"
    );
}

/// 一个最小可解析的地图包：`model.pgm` + `model.yaml`。
fn sample_package() -> Vec<u8> {
    // 2x2 灰度 PGM
    let pgm = b"P5\n2 2\n255\n\x00\x40\x80\xff".to_vec();
    let yaml = b"image: model.pgm\nresolution: 0.05\norigin: [1.0, 2.0, 0.0]\nnegate: 0\n";
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in [("model.pgm", pgm), ("model.yaml", yaml.to_vec())] {
        writer.start_file(name, options).expect("start file");
        writer.write_all(&data).expect("write file");
    }
    writer.finish().expect("finish zip").into_inner()
}

// ---------------------------------------------------------------------------
// 媒体资源回传：板端 AI 存证图（`/media/media-data/picture/<plan>/pt<n>/*.jpg`）
// ---------------------------------------------------------------------------

fn jpeg_bytes(payload: u8) -> Vec<u8> {
    // 服务端只校验文件头（真实 JPG 的 SOI），后面字节随便，够证明「落盘的是原字节」
    let mut bytes = vec![0xFF, 0xD8, 0xFF];
    bytes.extend_from_slice(&[payload; 128]);
    bytes
}

async fn upload_media(base: &str, info: &Value, file_name: &str, bytes: Vec<u8>) -> Value {
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes)
                .file_name(file_name.to_string())
                .mime_str("image/jpeg")
                .expect("mime"),
        )
        .text("mediaInfo", info.to_string());
    let response = reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/media/upload"))
        .header("x-service-token", TOKEN)
        .multipart(form)
        .send()
        .await
        .expect("media upload request");
    json(response).await
}

#[tokio::test]
async fn media_upload_lands_in_dog_media_and_dedupes_by_sha256() {
    let mut state = test_state(Some(TOKEN)).await;
    // 落盘目录指到临时目录：默认的 `data/device_uploads` 会把测试图片写进仓库
    let upload_dir = std::env::temp_dir().join(format!(
        "zentai-media-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&upload_dir);
    state.upload_dir = upload_dir.clone();
    let service = state.dog_media_service.clone();
    let base = spawn_zentai(state).await;

    let info = json!({
        "deviceCode": "RD-201",
        "planId": "TK-9",
        "pointIndex": 2,
        "capturedAt": "2026-11-20 10:00:00",
        "source": "ai-patrol",
        "remarks": "dogcam_01.jpg",
    });
    let body = upload_media(&base, &info, "dogcam_01.jpg", jpeg_bytes(1)).await;
    assert_eq!(body["code"], json!(10200), "上传应成功：{body}");
    let data = &body["data"];
    assert_eq!(data["created"], json!(true));
    let media = &data["media"];
    let id = media["id"].as_i64().expect("媒体 id");
    assert_eq!(media["deviceCode"], "RD-201");
    assert_eq!(media["planId"], "TK-9");
    assert_eq!(media["pointIndex"], 2);
    assert_eq!(media["source"], "ai-patrol");
    assert_eq!(media["mediaType"], "图片");
    assert_eq!(media["capturedAt"], "2026-11-20 10:00:00");
    let relative = media["mediaPath"].as_str().expect("相对路径");
    assert!(
        relative.starts_with("media/RD-201/TK-9/pt2/"),
        "落盘路径应带设备/计划/航点：{relative}"
    );
    assert!(
        !relative.contains("..") && !relative.starts_with('/'),
        "mediaPath 必须是上传目录下的相对路径：{relative}"
    );
    assert!(
        upload_dir.join(relative).is_file(),
        "图片应真实落盘：{}",
        upload_dir.join(relative).display()
    );

    // 同一张图重复回传（板端重试 / 客户端重连）：复用同一条记录，不刷重复行
    let again = upload_media(&base, &info, "dogcam_01.jpg", jpeg_bytes(1)).await;
    assert_eq!(again["data"]["created"], json!(false));
    assert_eq!(again["data"]["media"]["id"], json!(id));

    // 软删除后同一张图再传回来：恢复原记录（普通唯一索引会挡住重复插入，
    // 恢复语义也让「删了又被同一个客户端重传」不会 500）
    service.delete(id).await.expect("删除应成功");
    let revived = upload_media(&base, &info, "dogcam_01.jpg", jpeg_bytes(1)).await;
    assert_eq!(revived["data"]["created"], json!(true));
    assert_eq!(
        revived["data"]["media"]["id"],
        json!(id),
        "应恢复同一条记录"
    );
    let record = service.get_by_id(id).await.expect("恢复后应可查询");
    assert_eq!(record.is_deleted, 0, "恢复后 is_deleted 必须清回 0");
    assert_eq!(record.device_code.as_deref(), Some("RD-201"));

    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn media_upload_rejects_non_image_payload() {
    let mut state = test_state(Some(TOKEN)).await;
    state.upload_dir = std::env::temp_dir().join("zentai-media-reject");
    let base = spawn_zentai(state).await;

    let info = json!({"deviceCode": "RD-201", "planId": "TK-9", "pointIndex": 0});
    // 扩展名对、内容不是 JPG：不信任客户端声明的 mime
    let response = reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/media/upload"))
        .header("x-service-token", TOKEN)
        .multipart(
            reqwest::multipart::Form::new()
                .part(
                    "file",
                    reqwest::multipart::Part::bytes(b"not a jpeg".to_vec())
                        .file_name("frame.jpg")
                        .mime_str("image/jpeg")
                        .expect("mime"),
                )
                .text("mediaInfo", info.to_string()),
        )
        .send()
        .await
        .expect("request");
    assert_eq!(response.status(), 400, "内容与扩展名不符应拒绝");

    // 不支持的扩展名同样拒绝
    let response = reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/media/upload"))
        .header("x-service-token", TOKEN)
        .multipart(
            reqwest::multipart::Form::new()
                .part(
                    "file",
                    reqwest::multipart::Part::bytes(jpeg_bytes(2))
                        .file_name("clip.mp4")
                        .mime_str("video/mp4")
                        .expect("mime"),
                )
                .text("mediaInfo", info.to_string()),
        )
        .send()
        .await
        .expect("request");
    assert_eq!(response.status(), 400, "媒体只接受 JPG/PNG");
}

#[tokio::test]
async fn media_config_exposes_seeded_capture_settings() {
    let base = spawn_zentai(test_state(Some(TOKEN)).await).await;
    let body = reqwest::Client::new()
        .get(format!("{base}/api/dogInternal/media/config"))
        .header("x-service-token", TOKEN)
        .send()
        .await
        .expect("request")
        .json::<Value>()
        .await
        .expect("json");
    assert_eq!(body["code"], json!(10200), "{body}");
    assert_eq!(body["data"]["pictureDir"], "/media/media-data/picture");
    assert_eq!(body["data"]["frames"], 3);
    // 采集总开关默认关：不配置就不攒训练数据（告警证据图不受影响）
    assert_eq!(body["data"]["enabled"], json!(false), "{body}");
}

/// 客户端现行方式：一个 zip 传 N 张（`mediaInfo.entries` 逐条目带计划/航点）。
#[tokio::test]
async fn media_zip_upload_stores_every_declared_entry() {
    let mut state = test_state(Some(TOKEN)).await;
    let upload_dir = std::env::temp_dir().join(format!(
        "zentai-media-zip-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&upload_dir);
    state.upload_dir = upload_dir.clone();
    let service = state.dog_media_service.clone();
    let base = spawn_zentai(state).await;

    // 包内 4 个条目：2 个正常、1 个没在 entries 里声明、1 个名字不合法（声明了也不用）
    let zip_bytes = media_zip(&[
        ("0001.jpg", jpeg_bytes(11)),
        ("0002.jpg", jpeg_bytes(12)),
        ("0003.jpg", jpeg_bytes(13)),
        ("../evil.jpg", jpeg_bytes(14)),
    ]);
    let info = json!({
        "deviceCode": "RD-201",
        "source": "ai-patrol",
        "entries": [
            {"name": "0001.jpg", "planId": "TK-9", "pointIndex": 0, "capturedAt": "2026-11-20 10:00:00", "remarks": "dogcam_01.jpg"},
            {"name": "0002.jpg", "planId": "TK-9", "pointIndex": 2, "capturedAt": "2026-11-20 10:00:02", "remarks": "dogcam_02.jpg"},
            {"name": "../evil.jpg", "planId": "TK-9", "pointIndex": 0},
        ],
    });
    let body = upload_media_zip(&base, &info, zip_bytes).await;
    assert_eq!(body["code"], json!(10200), "批量上传应成功：{body}");
    let data = &body["data"];
    assert_eq!(data["total"], 4);
    assert_eq!(data["failed"], 2, "未声明与非法名各算一个失败");
    let results = data["results"].as_array().expect("results 数组");
    let by_name = |name: &str| {
        results
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("缺少条目 {name}：{results:?}"))
    };
    assert_eq!(by_name("0001.jpg")["ok"], json!(true));
    assert_eq!(by_name("0002.jpg")["ok"], json!(true));
    assert_eq!(
        by_name("0003.jpg")["ok"],
        json!(false),
        "未声明的条目必须拒绝"
    );
    assert!(
        by_name("../evil.jpg")["ok"] == json!(false),
        "包内名不合法必须拒绝"
    );
    let (id1, id2) = (
        by_name("0001.jpg")["mediaId"].as_i64().expect("媒体 id"),
        by_name("0002.jpg")["mediaId"].as_i64().expect("媒体 id"),
    );

    let first = service.get_by_id(id1).await.expect("第一条应可查");
    assert_eq!(first.plan_id.as_deref(), Some("TK-9"));
    assert_eq!(first.point_index, Some(0));
    assert_eq!(first.device_code.as_deref(), Some("RD-201"));
    assert_eq!(first.source.as_deref(), Some("ai-patrol"));
    let second = service.get_by_id(id2).await.expect("第二条应可查");
    assert_eq!(second.point_index, Some(2));

    // 两张图各自落盘（一张一条记录、一个文件）
    let files = std::fs::read_dir(upload_dir.join("media/RD-201/TK-9/pt0"))
        .expect("航点目录应存在")
        .flatten()
        .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("jpg"))
        .count();
    assert!(files >= 1, "pt0 下应至少有一张图");

    // 同一个包重传：全部按 sha256 命中已有记录，不新增行（客户端据此删板端文件）
    let again = upload_media_zip(
        &base,
        &json!({
            "deviceCode": "RD-201",
            "entries": [
                {"name": "0001.jpg", "planId": "TK-9", "pointIndex": 0},
                {"name": "0002.jpg", "planId": "TK-9", "pointIndex": 2},
            ],
        }),
        media_zip(&[("0001.jpg", jpeg_bytes(11)), ("0002.jpg", jpeg_bytes(12))]),
    )
    .await;
    let results = again["data"]["results"].as_array().expect("results");
    assert!(
        results
            .iter()
            .all(|item| item["ok"] == json!(true) && item["created"] == json!(false)),
        "重复包应全部命中已有记录：{results:?}"
    );

    let _ = std::fs::remove_dir_all(&upload_dir);
}

fn media_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in entries {
        use std::io::Write;
        writer.start_file(*name, options).expect("写入条目");
        writer.write_all(bytes).expect("写入内容");
    }
    writer.finish().expect("生成 zip").into_inner()
}

async fn upload_media_zip(base: &str, info: &Value, bytes: Vec<u8>) -> Value {
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes)
                .file_name("media.zip")
                .mime_str("application/zip")
                .expect("mime"),
        )
        .text("mediaInfo", info.to_string());
    let response = reqwest::Client::new()
        .post(format!("{base}/api/dogInternal/media/upload"))
        .header("x-service-token", TOKEN)
        .multipart(form)
        .send()
        .await
        .expect("zip upload request");
    json(response).await
}

/// 「参数配置」页改的两项是板端媒体目录的真源：写图（`ai_start`）与回传
/// （`同步媒体` 指令 / 客户端扫描）都读它，写坏了要回退默认值而不是卡住巡检。
#[tokio::test]
async fn media_capture_config_reads_params_and_falls_back_on_garbage() {
    use x_rust::business::dog::config::domain::UpdateConfigRequest;
    use x_rust::business::dog::media::service::{DEFAULT_MEDIA_PICTURE_DIR, load_capture_config};

    let state = test_state(Some(TOKEN)).await;
    let configs = state
        .dog_config_service
        .list_all()
        .await
        .expect("配置表应可读");
    let by_name = |name: &str| {
        configs
            .iter()
            .find(|config| config.config_name == name)
            .unwrap_or_else(|| panic!("缺少预置配置 {name}"))
            .id
    };
    let dir_id = by_name("media_picture_dir");
    let frames_id = by_name("media_frames");
    let enabled_id = by_name("media_capture_enabled");

    // 默认关：升级后不再自动往媒体归档目录攒图
    assert!(
        !load_capture_config(&state.dog_config_service).await.enabled,
        "media_capture_enabled 预置值必须是关"
    );

    // 正常值：原样生效
    state
        .dog_config_service
        .update(
            dir_id,
            UpdateConfigRequest {
                config_name: None,
                config_value: Some("/data/picture".to_string()),
                description: None,
            },
        )
        .await
        .expect("改目录");
    state
        .dog_config_service
        .update(
            frames_id,
            UpdateConfigRequest {
                config_name: None,
                config_value: Some("5".to_string()),
                description: None,
            },
        )
        .await
        .expect("改帧数");
    state
        .dog_config_service
        .update(
            enabled_id,
            UpdateConfigRequest {
                config_name: None,
                config_value: Some("1".to_string()),
                description: None,
            },
        )
        .await
        .expect("开采集");
    let config = load_capture_config(&state.dog_config_service).await;
    assert_eq!(config.picture_dir, "/data/picture");
    assert_eq!(config.frames, 5);
    assert!(config.enabled, "media_capture_enabled=1 应视为开");

    // 写坏（相对路径 / 超出 1~10）：逐项回退，不影响另一个合法值
    state
        .dog_config_service
        .update(
            dir_id,
            UpdateConfigRequest {
                config_name: None,
                config_value: Some("../etc".to_string()),
                description: None,
            },
        )
        .await
        .expect("改坏目录");
    state
        .dog_config_service
        .update(
            frames_id,
            UpdateConfigRequest {
                config_name: None,
                config_value: Some("99".to_string()),
                description: None,
            },
        )
        .await
        .expect("改大帧数");
    state
        .dog_config_service
        .update(
            enabled_id,
            UpdateConfigRequest {
                config_name: None,
                config_value: Some("garbage".to_string()),
                description: None,
            },
        )
        .await
        .expect("写坏开关");
    let config = load_capture_config(&state.dog_config_service).await;
    assert_eq!(
        config.picture_dir, DEFAULT_MEDIA_PICTURE_DIR,
        "坏路径回退默认"
    );
    assert_eq!(config.frames, 10, "帧数上限 10");
    assert!(!config.enabled, "开关写坏按关处理，不能默默开始攒图");
}

/// 训练数据下载：单张给原文件，批量给 zip（原图 + manifest.json）。
#[tokio::test]
async fn media_download_returns_file_and_export_bundles_manifest() {
    use x_rust::business::dog::media::domain::{CreateMediaRequest, ExportMediaQuery};

    let mut state = test_state(Some(TOKEN)).await;
    let upload_dir = std::env::temp_dir().join(format!(
        "zentai-media-export-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&upload_dir);
    state.upload_dir = upload_dir.clone();
    let service = state.dog_media_service.clone();
    let base = spawn_zentai(state).await;

    let mut ids = Vec::new();
    for (index, point) in [(1u8, 0i32), (2, 1)] {
        let info = json!({
            "deviceCode": "RD-EXPORT",
            "planId": "TK-EXPORT",
            "pointIndex": point,
            "capturedAt": "2026-11-20 13:00:00",
            "source": "ai-patrol",
            "remarks": format!("frame-{index}.jpg"),
        });
        let body = upload_media(&base, &info, "frame.jpg", jpeg_bytes(index)).await;
        ids.push(body["data"]["media"]["id"].as_i64().expect("媒体 id"));
    }

    // 单张下载：拿回原字节 + 可用的下载文件名
    let (bytes, file_name, content_type) = service
        .load_file(ids[0], &upload_dir)
        .await
        .expect("单张下载");
    assert_eq!(bytes, jpeg_bytes(1), "应为原图字节");
    assert_eq!(file_name, format!("media-{}.jpg", ids[0]));
    assert_eq!(content_type, "image/jpeg");

    // 单张预览：JSON + base64 data URL（列表演示与现场排查用，批量仍走 export）
    let preview = service
        .load_image(ids[0], &upload_dir)
        .await
        .expect("单张预览");
    assert_eq!(preview.content_type, "image/jpeg");
    assert_eq!(preview.size as usize, jpeg_bytes(1).len());
    assert!(
        preview.image.starts_with("data:image/jpeg;base64,"),
        "预览应是 data URL：{}",
        preview.image
    );

    // 手工登记且没有文件的记录：预览与导出都给明确的 404/跳过，而不是 500
    //（放在下面创建，见 preview 断言）
    let manual = service
        .create(CreateMediaRequest {
            media_name: "手工登记".to_string(),
            source: Some("manual".to_string()),
            ..Default::default()
        })
        .await
        .expect("手工记录");

    // 批量导出（勾选两条 + 一条没有文件的）
    let export = service
        .export_zip(
            ExportMediaQuery {
                ids: Some(format!("{},{},{}", ids[0], ids[1], manual.id)),
                ..Default::default()
            },
            &upload_dir,
        )
        .await
        .expect("批量导出");
    assert_eq!(export.count, 2, "两张有文件的应进包");
    assert_eq!(export.skipped, 1, "没有文件的记 skipped");
    assert!(
        export.file_name.starts_with("media-export-") && export.file_name.ends_with(".zip"),
        "{}",
        export.file_name
    );

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(export.bytes)).expect("能解包");
    let names: Vec<String> = (0..archive.len())
        .map(|index| archive.by_index(index).expect("取条目").name().to_string())
        .collect();
    assert_eq!(names.len(), 3, "两张图 + manifest.json");
    assert!(names.contains(&"manifest.json".to_string()));
    assert!(
        names
            .iter()
            .filter(|name| name.ends_with(".jpg"))
            .all(|name| name.starts_with("RD-EXPORT_TK-EXPORT_pt")),
        "包内名应带设备/计划/航点：{names:?}"
    );
    let mut manifest = String::new();
    {
        use std::io::Read;
        archive
            .by_name("manifest.json")
            .expect("manifest")
            .read_to_string(&mut manifest)
            .expect("读 manifest");
    }
    let manifest: Value = serde_json::from_str(&manifest).expect("manifest 是 JSON");
    assert_eq!(manifest["count"], json!(2));
    assert_eq!(manifest["skipped"], json!(1));
    let items = manifest["items"].as_array().expect("items");
    assert!(
        items.iter().any(|item| item["error"]
            .as_str()
            .is_some_and(|e| e.contains("没有文件路径"))),
        "缺文件的条目要有 error：{items:?}"
    );

    // 按筛选条件导出（不传 ids）
    let by_filter = service
        .export_zip(
            ExportMediaQuery {
                plan_id: Some("TK-EXPORT".to_string()),
                ..Default::default()
            },
            &upload_dir,
        )
        .await
        .expect("按计划导出");
    assert_eq!(by_filter.count, 2);
    assert_eq!(by_filter.skipped, 0, "筛选只命中落盘过的行");

    // 什么都没有：明确报错（而不是给一个空包）
    let empty = service
        .export_zip(
            ExportMediaQuery {
                plan_id: Some("NOT-EXIST".to_string()),
                ..Default::default()
            },
            &upload_dir,
        )
        .await;
    assert!(empty.is_err(), "空结果应报错");

    let _ = std::fs::remove_dir_all(&upload_dir);
}
