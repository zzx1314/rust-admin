//! 发布包分发测试：列表 / 签名下载（含断点续传）/ 经终端通道下发安装命令。
//!
//! 关键断言都围绕「不能装错包」：签名只对某个文件名 + 有效期有效、链接不能跨目录、
//! 下发的脚本必须先 `sha256sum -c` 再 `install`。

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::Extension;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue as WsHeader;
use tower::ServiceExt;
use x_rust::api::AppState;
use x_rust::api::middleware::RequestUser;
use x_rust::api::routes::create_router;
use x_rust::app::App;
use x_rust::business::dog::device::domain::CreateDeviceRequest;
use x_rust::business::dog::device::handlers::IdParam;
use x_rust::business::dog::device::release::{
    ReleaseApi, ReleaseDispatchRequest, dispatch_release_handler, list_releases_handler,
};
use x_rust::common::data_scope::DataScope;
use x_rust::common::error::AppError;
use x_rust::system::auth::memory_store::InMemoryTokenStore;

const JWT_SECRET: &str = "test-secret-release-packages";
const SHELL_TOKEN: &str = "test-shell-token-release-0123456789";
const DEVICE: &str = "RD-RELEASE-1";
const PACKAGE: &str = "client-aarch64-v9.9.9.tgz";
const PAYLOAD: &[u8] = b"fake-release-package-bytes-0123456789";

type Socket = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

struct Harness {
    state: AppState,
    device_id: i64,
    dir: std::path::PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn harness() -> Harness {
    // 每个用例一个独立目录（同进程里并行跑，共用目录会互相删文件）
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let dir = std::env::temp_dir().join(format!(
        "dog-release-test-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(PACKAGE), PAYLOAD).unwrap();

    let app = App::new("sqlite::memory:")
        .await
        .expect("in-memory database must migrate");
    let mut state = app.build_state_with_token_store(
        Arc::new(InMemoryTokenStore::new()),
        JWT_SECRET,
    );
    state.shell_api.token = Some(SHELL_TOKEN.to_string());
    state.shell_api.admin_only = true;
    state.release = ReleaseApi::new(dir.clone(), JWT_SECRET.as_bytes().to_vec());
    state.release.base_url = Some("http://127.0.0.1:1".to_string());

    let device_id = state
        .dog_device_service
        .create(
            CreateDeviceRequest {
                device_id: DEVICE.to_string(),
                device_name: Some("测试狗".to_string()),
                model: None,
                status: Some("在线待命".to_string()),
                firmware: None,
                device_ip: None,
                park_code: None,
                park_name: None,
                remarks: None,
                user_ids: None,
            },
            &DataScope::new(1, true),
        )
        .await
        .expect("device")
        .id;

    Harness {
        state,
        device_id,
        dir,
    }
}

fn admin() -> RequestUser {
    RequestUser {
        user_id: 1,
        username: "admin".to_string(),
        is_admin: true,
    }
}

fn host_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("zentai.test:3007"));
    headers
}

async fn spawn(state: AppState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = create_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

async fn connect_agent(base: &str) -> Socket {
    let url = format!(
        "{}/api/dogDevice/shell/ws",
        base.replacen("http://", "ws://", 1)
    );
    let mut request = url.as_str().into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-service-token", WsHeader::from_static(SHELL_TOKEN));
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "payload": {"deviceCode": DEVICE, "hostname": "board", "version": "0.1.0",
                            "user": "root", "cwd": "/root", "shell": "/bin/sh"}
            })
            .to_string(),
        ))
        .await
        .unwrap();
    socket
}

async fn wait_online(state: &AppState) {
    for _ in 0..250 {
        if state.shell_api.hub.online(DEVICE).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("代理未上线");
}

#[tokio::test]
async fn lists_packages_with_size_and_sha() {
    let h = harness().await;
    let data = list_releases_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
    )
    .await
    .expect("list")
    .0
    .data;

    assert_eq!(data["deviceId"], DEVICE);
    let packages = data["packages"].as_array().unwrap();
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0]["name"], PACKAGE);
    assert_eq!(packages[0]["size"], PAYLOAD.len() as u64);
    assert_eq!(packages[0]["sha256"].as_str().unwrap().len(), 64);
    // 升级目标由包名决定，前端只有一个「升级」按钮
    assert_eq!(packages[0]["upgradeAction"], "install-client");
}

#[tokio::test]
async fn signed_url_serves_the_bytes_and_supports_resume() {
    let h = harness().await;
    let base = spawn(h.state.clone()).await;
    let exp = chrono::Utc::now().timestamp() + 600;
    let url = h.state.release.signed_url(&base, PACKAGE, exp);

    let response = reqwest::get(&url).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("x-package-sha256")
            .unwrap()
            .to_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), PAYLOAD);

    // 断点续传：Range 只要尾巴
    let client = reqwest::Client::new();
    let response = client
        .get(&url)
        .header(header::RANGE, "bytes=5-")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 5-{}/{}", PAYLOAD.len() - 1, PAYLOAD.len())
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), &PAYLOAD[5..]);
}

#[tokio::test]
async fn a_wrong_or_expired_signature_is_rejected() {
    let h = harness().await;
    let base = spawn(h.state.clone()).await;
    let exp = chrono::Utc::now().timestamp() + 600;

    // 拿 A 的签名去请求 B：签名覆盖了文件名，必须拒绝
    let signed = h.state.release.signed_url(&base, PACKAGE, exp);
    let query = signed.split_once('?').expect("query").1;
    let swapped = format!("{base}/api/dogDevice/release/other.tgz?{query}");
    assert_eq!(
        reqwest::get(&swapped).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 过期
    let stale = chrono::Utc::now().timestamp() - 5;
    let expired = h.state.release.signed_url(&base, PACKAGE, stale);
    assert_eq!(
        reqwest::get(&expired).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 手改 sig 的最后一个字符
    let good = h.state.release.signed_url(&base, PACKAGE, exp);
    let mut tampered = good.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'a' { 'b' } else { 'a' });
    assert_eq!(
        reqwest::get(&tampered).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_signed_name_outside_the_directory_is_not_found() {
    let h = harness().await;
    let base = spawn(h.state.clone()).await;
    let exp = chrono::Utc::now().timestamp() + 600;
    // 名字本身合法（白名单），但目录里没有
    let missing = h
        .state
        .release
        .signed_url(&base, "nope-20260101.tgz", exp);
    assert_eq!(
        reqwest::get(&missing).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn dispatch_sends_download_verify_install_script() {
    let mut h = harness().await;
    // 不配固定下载地址 → 走请求 Host（设备能访问到的那台中台）
    h.state.release.base_url = None;
    let base = spawn(h.state.clone()).await;
    let mut agent = connect_agent(&base).await;
    wait_online(&h.state).await;

    let data = dispatch_release_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
        host_headers(),
        axum::Json(ReleaseDispatchRequest {
            name: PACKAGE.to_string(),
            action: Some("install-client".to_string()),
            unit: Some("robodog-device-client".to_string()),
            post_install: None,
        }),
    )
    .await
    .expect("dispatch")
    .0
    .data;

    let exec_id = data["execId"].as_str().unwrap().to_string();
    assert_eq!(data["package"]["name"], PACKAGE);
    assert_eq!(data["action"], "install-client");

    let frame = tokio::time::timeout(Duration::from_secs(5), agent.next())
        .await
        .expect("exec frame")
        .unwrap()
        .unwrap();
    let Message::Text(text) = frame else {
        panic!("expect text frame")
    };
    let frame: Value = serde_json::from_str(text.as_str()).unwrap();
    assert_eq!(frame["type"], "exec");
    assert_eq!(frame["payload"]["execId"], exec_id.as_str());

    let command = frame["payload"]["command"].as_str().unwrap();
    // 默认按请求 Host 拼链接（测试里没配 base_url 时）
    assert!(
        command.contains("http://zentai.test:3007/api/dogDevice/release/client-aarch64-v9.9.9.tgz?exp="),
        "{command}"
    );
    let verify = command.find("sha256sum -c -").expect("must verify");
    let install = command.find("install -m 0755").expect("must install");
    assert!(verify < install, "校验必须早于安装：{command}");
    assert!(command.contains("systemctl restart robodog-device-client"));
    // 断点续传
    assert!(command.contains("curl -fsS --retry 3 --retry-delay 2 -C -"));
}

#[tokio::test]
async fn dispatch_without_action_infers_upgrade_target_from_package_name() {
    let mut h = harness().await;
    h.state.release.base_url = None;
    let base = spawn(h.state.clone()).await;
    let mut agent = connect_agent(&base).await;
    wait_online(&h.state).await;

    let data = dispatch_release_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
        host_headers(),
        axum::Json(ReleaseDispatchRequest {
            name: PACKAGE.to_string(),
            action: None,
            unit: None,
            post_install: None,
        }),
    )
    .await
    .expect("dispatch")
    .0
    .data;

    assert_eq!(data["action"], "install-client");
    let frame = tokio::time::timeout(Duration::from_secs(5), agent.next())
        .await
        .expect("exec frame")
        .unwrap()
        .unwrap();
    let Message::Text(text) = frame else {
        panic!("expect text frame")
    };
    let frame: Value = serde_json::from_str(text.as_str()).unwrap();
    let command = frame["payload"]["command"].as_str().unwrap();
    assert!(command.contains("install -m 0755 \"$pkg\" /opt/robodog/client/robodog-device-client"));
    assert!(command.contains("systemctl restart robodog-device-client"));
}

#[tokio::test]
async fn explicit_action_must_match_package_name() {
    let h = harness().await;
    let backpack = "backpack-dashboard-backend.tgz";
    std::fs::write(h.dir.join(backpack), PAYLOAD).unwrap();
    let error = dispatch_release_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
        host_headers(),
        axum::Json(ReleaseDispatchRequest {
            name: backpack.to_string(),
            action: Some("install-client".to_string()),
            unit: None,
            post_install: None,
        }),
    )
    .await
    .expect_err("mismatched action");
    assert!(matches!(error, AppError::BadRequest(_)), "{error:?}");
}

#[tokio::test]
async fn custom_action_requires_a_post_install_command() {
    let h = harness().await;
    let error = dispatch_release_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
        host_headers(),
        axum::Json(ReleaseDispatchRequest {
            name: PACKAGE.to_string(),
            action: Some("custom".to_string()),
            unit: None,
            post_install: None,
        }),
    )
    .await
    .expect_err("custom without postInstall");
    assert!(matches!(error, AppError::BadRequest(_)), "{error:?}");
}

#[tokio::test]
async fn unknown_package_and_unknown_action_are_refused() {
    let h = harness().await;
    let error = dispatch_release_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
        host_headers(),
        axum::Json(ReleaseDispatchRequest {
            name: "not-there.tgz".to_string(),
            action: None,
            unit: None,
            post_install: None,
        }),
    )
    .await
    .expect_err("missing package");
    assert!(matches!(error, AppError::NotFound(_)), "{error:?}");

    let error = dispatch_release_handler(
        AxumState(h.state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: h.device_id }),
        host_headers(),
        axum::Json(ReleaseDispatchRequest {
            name: PACKAGE.to_string(),
            action: Some("reboot".to_string()),
            unit: None,
            post_install: None,
        }),
    )
    .await
    .expect_err("unknown action");
    assert!(matches!(error, AppError::BadRequest(_)), "{error:?}");
}

#[tokio::test]
async fn download_route_works_without_jwt() {
    // 设备没有平台账号：这条路由挂在「无 JWT」那组里
    let h = harness().await;
    let exp = chrono::Utc::now().timestamp() + 600;
    let url = h
        .state
        .release
        .signed_url("http://device.test", PACKAGE, exp);
    let path = url
        .split("/api/dogDevice/release/")
        .nth(1)
        .expect("path")
        .to_string();

    let response = create_router(h.state.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/dogDevice/release/{path}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
