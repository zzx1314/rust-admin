//! 集成测试共享夹具。
//!
//! `tests/*.rs` 里的每个文件都是一个独立的测试二进制，以前每个文件都抄一份
//! `TempDb` + 40 个字段的 `Config` 字面量 + `test_state` + `spawn_server` + `login`
//! （37 个文件里 30 份重复），`Config` 加一个字段就要改 30 处。
//!
//! 这里收口成一份：用例文件用 `mod common; use common::*;` 直接用。
//! 文件自己的特殊装配（额外 SQL、假 Agent、wecom 消费端）在用例文件里调
//! [`boot`] / [`boot_with_notifier`] 组合，不要另抄一份 `Config`。
//!
//! 注意：这是集成测试公共模块（`tests/common/mod.rs`，不是 `tests/common.rs`），
//! 每个 `mod common;` 都会把整个模块编进对应测试二进制，未用到的项用
//! `#![allow(dead_code)]` 压掉警告。

#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use robodog_ops_server::alert::notify::{Notice, Notifier};
use robodog_ops_server::app::{AppState, build_router};
use robodog_ops_server::core::config::Config;
use robodog_ops_server::{core::db, device::gateway, support::seed};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

static SEQ: AtomicUsize = AtomicUsize::new(0);

/// 测试配置里的 JWT 密钥（≥32 字节）。
pub const JWT_SECRET: &str = "test-secret-at-least-32-bytes-long!!";
/// 中台内部接口令牌（带令牌的用例统一用它）。
pub const SERVICE_TOKEN: &str = "test-service-token";
/// 假企业微群机器人地址：只验「入没入队」，消费端不启动所以不会真发外网。
pub const WECOM_WEBHOOK: &str =
    "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=test-key";

/// 用例专属临时目录（含 SQLite 库、录像 / 照片 / 上传落盘目录），Drop 时整目录清掉。
pub struct TempDb {
    pub dir: PathBuf,
}

impl TempDb {
    /// 测试库文件路径（`test.db`）。
    pub fn path(&self) -> PathBuf {
        self.dir.join("test.db")
    }

    /// 临时目录下的某个子路径。
    pub fn join(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 生成一个进程内递增的序号（需要自造临时文件名时用）。
pub fn next_seq() -> usize {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// 建一个用例专属临时目录（`robodog-ops-<prefix>-<pid>-<seq>`）。
pub fn temp_db(prefix: &str) -> TempDb {
    let dir = std::env::temp_dir().join(format!(
        "robodog-ops-{prefix}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录失败");
    TempDb { dir }
}

/// 测试用配置：所有路径落在 `dir` 下，外部依赖（中台 / 背包 / 企业微信）默认全关。
///
/// 用例需要打开某个开关时改返回的 `Config` 再交给 [`boot`] / [`boot_with_notifier`]，
/// **不要**在用例文件里再抄一份 40 字段的字面量。
pub fn test_config(dir: &Path) -> Config {
    Config {
        port: 0,
        database_path: dir.join("test.db"),
        jwt_secret: JWT_SECRET.to_string(),
        jwt_ttl_hours: 1,
        https_port: 0,
        tls_cert: None,
        tls_key: None,
        web_dist: dir.join("web-dist"),
        backend_db_path: dir.join("backend.db"),
        zentai_base_url: None,
        zentai_username: None,
        zentai_password: None,
        ingest_dir: dir.join("map_ingest"),
        recording_dir: dir.join("recordings"),
        photo_dir: dir.join("photos"),
        recording_keep_days: 30,
        photo_keep_days: 90,
        alert_evidence_dir: dir.join("alert_evidence"),
        alert_evidence_keep_days: 90,
        service_token: None,
        zentai_ws_url: None,
        device_timeout_secs: 90,
        task_timeout_secs: 120,
        task_stuck_secs: 600,
        backpack_base_url: None,
        backpack_webrtc_url: None,
        backpack_browser_url: None,
        mediamtx_url: None,
        backpack_tunnel_device: None,
        backpack_devices: Vec::new(),
        point_ai: "auto".to_string(),
        ai_window_max_secs: 300,
        public_url: None,
        wecom_enabled: false,
        wecom_webhook: None,
        wecom_min_level: "警告".to_string(),
        wecom_mention_all: false,
    }
}

/// 用给定配置起实例：临时库 + 迁移 + 播种，通知句柄用传入的 `notifier`。
pub async fn boot_with_notifier(
    config: Config,
    db_dir: TempDb,
    notifier: Notifier,
) -> (AppState, TempDb) {
    let pool = db::connect(&config).await.expect("连接测试库失败");
    db::migrate(&pool).await.expect("迁移失败");
    seed::seed(&pool).await.expect("播种失败");
    let state = AppState {
        db: pool,
        notifier,
        config: Arc::new(config),
        device_connections: gateway::new_device_connections(),
        command_results: gateway::new_command_result_waiters(),
        video_hub: Default::default(),
        agent_tunnel: Default::default(),
        phone_audio: Default::default(),
        ai_patrol: Default::default(),
        caches: Default::default(),
    };
    (state, db_dir)
}

/// 用给定配置起实例（通知句柄禁用：不发企业微信）。
pub async fn boot(config: Config, db_dir: TempDb) -> (AppState, TempDb) {
    boot_with_notifier(config, db_dir, Notifier::disabled()).await
}

/// 默认测试实例：临时库 + 迁移 + 播种，不配置服务令牌 / 企业微信。
pub async fn test_state() -> (AppState, TempDb) {
    test_state_with_token(None).await
}

/// 同 [`test_state`]，`service_token` 为 `Some` 时启用中台内部接口。
pub async fn test_state_with_token(service_token: Option<&str>) -> (AppState, TempDb) {
    let db_dir = temp_db("state");
    let mut config = test_config(&db_dir.dir);
    config.service_token = service_token.map(str::to_string);
    boot(config, db_dir).await
}

/// 同 [`test_state`]，默认带上中台内部接口令牌 [`SERVICE_TOKEN`]。
pub async fn test_state_for_service() -> (AppState, TempDb) {
    test_state_with_token(Some(SERVICE_TOKEN)).await
}

/// 打开企业微信（只入队、不启动消费端、不碰外网），把通知接收端一起交回。
///
/// 用于断言「某条告警 / AI 检出有没有进推送队列、消息长什么样」。
pub async fn test_state_with_notices(
    db_prefix: &str,
) -> (AppState, tokio::sync::mpsc::Receiver<Notice>, TempDb) {
    let db_dir = temp_db(db_prefix);
    let mut config = test_config(&db_dir.dir);
    config.wecom_enabled = true;
    config.wecom_webhook = Some(WECOM_WEBHOOK.to_string());
    let (notifier, rx) = Notifier::channel(&config, None);
    let (state, db_dir) = boot_with_notifier(config, db_dir, notifier).await;
    (state, rx.expect("部署开关开着时应有消费端"), db_dir)
}

/// 把演示设备置成「可下发」状态：园区已绑 + sim 模式（跳过本体就绪门禁）。
///
/// 默认种子里设备没有绑园区、`run_mode = real`，用例要验证下发 / 心跳判据时先调它。
pub async fn mark_device_dispatchable(state: &AppState, device_code: &str) {
    sqlx::query(
        "UPDATE devices SET park_id = COALESCE(park_id, 1), run_mode = 'sim',
            body_online = 1, estop_software = 0, sdk_node_available = 1, ctrl_source = 0
         WHERE device_id = ?1",
    )
    .bind(device_code)
    .execute(&state.db)
    .await
    .expect("设备置为可下发失败");
}

/// 把种子里的演示任务全部收尾：不这么做，设备注册 / 心跳的「待执行补发」和
/// `schedule::sweep` 会顺手把别的演示计划推出去，断言就不稳了。
pub async fn complete_seed_tasks(state: &AppState) {
    sqlx::query("UPDATE tasks SET task_status = '已完成' WHERE task_status = '待执行'")
        .execute(&state.db)
        .await
        .expect("演示任务清零失败");
}

/// 起真实监听端口（WebSocket 必须走 TCP），返回端口。
pub async fn spawn_server(state: AppState) -> u16 {
    spawn_router(build_router(state)).await
}

/// 起真实监听端口（直接给 Router），返回端口。
pub async fn spawn_router(router: Router) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定随机端口失败");
    let port = listener.local_addr().expect("取端口失败").port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("测试服务运行失败");
    });
    port
}

/// 把响应体读成 JSON。
pub async fn json_body(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("读取响应体失败");
    serde_json::from_slice(&bytes).expect("响应不是合法 JSON")
}

/// `oneshot` 方式登录（不经过网络），返回管理员默认账号的令牌。
pub async fn login(app: &Router) -> String {
    login_as(app, "admin", "admin123").await
}

/// `oneshot` 方式用指定账号登录，返回令牌。
pub async fn login_as(app: &Router, username: &str, password: &str) -> String {
    let request = Request::post("/api/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(
            r#"{{"username":"{username}","password":"{password}"}}"#
        )))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "账号 {username} 应能登录"
    );
    let body = json_body(response).await;
    body["data"]["token"]
        .as_str()
        .expect("登录响应缺少 token")
        .to_string()
}

/// 起真实端口后的登录（`reqwest` 走网络），返回默认管理员令牌。
pub async fn login_http(port: u16) -> String {
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/auth/login"))
        .json(&json!({"username": "admin", "password": "admin123"}))
        .send()
        .await
        .expect("登录请求失败");
    let body: Value = response.json().await.expect("登录响应不是 JSON");
    body["data"]["token"]
        .as_str()
        .expect("登录响应缺少 token")
        .to_string()
}

pub type DeviceWs = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// 扮演设备客户端：连上网关并注册，`register_ack` 成功才返回连接。
pub async fn register_device(port: u16, device_id: &str) -> DeviceWs {
    use tokio_tungstenite::connect_async;
    let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws/device"))
        .await
        .expect("设备连不上网关");
    ws.send(Message::Text(
        json!({
            "msgType": "register",
            "ts": "2026-01-01 00:00:00",
            "payload": {
                "deviceId": device_id,
                "secret": null,
                "model": "X30-Pro",
                "firmware": "test-fw",
            },
        })
        .to_string(),
    ))
    .await
    .expect("发送注册帧失败");
    let ack = next_msg_type(&mut ws, "register_ack").await;
    assert_eq!(ack["payload"]["success"], true, "注册应成功: {ack}");
    ws
}

/// 等指定类型的帧；`None` 表示超时（用来断言「不该下发」）。
pub async fn next_msg(ws: &mut DeviceWs, msg_type: &str, wait: Duration) -> Option<Value> {
    tokio::time::timeout(wait, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).expect("消息不是合法 JSON");
                    if value["msgType"] == msg_type {
                        return value;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => panic!("{msg_type} 连接异常: {error}"),
                None => panic!("{msg_type} 连接已关闭"),
            }
        }
    })
    .await
    .ok()
}

/// 等指定类型的帧，超时即 panic（15s：`cargo test` 并行跑十几个测试二进制时可能被拖慢）。
pub async fn next_msg_type(ws: &mut DeviceWs, msg_type: &str) -> Value {
    next_msg(ws, msg_type, Duration::from_secs(15))
        .await
        .unwrap_or_else(|| panic!("{msg_type} 在 15s 内没有收到"))
}
