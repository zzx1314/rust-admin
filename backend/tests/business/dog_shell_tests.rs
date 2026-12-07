//! 远程终端（独立 shell 代理）测试。
//!
//! 这里用一个「假的现场代理」直接拨中台的 `/api/dogDevice/shell/ws`，验证整条
//! 链路：握手 → 下发命令 → 输出增量 → 结论落库 → 取消 / 断线收尾。
//!
//! 刻意不碰设备客户端与业务平台：终端这条通道就是为「它们都不在」准备的，
//! 测试里也不应该依赖它们。

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State as AxumState};
use axum::Extension;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use x_rust::api::AppState;
use x_rust::api::middleware::RequestUser;
use x_rust::api::routes::create_router;
use x_rust::app::App;
use x_rust::business::dog::device::domain::CreateDeviceRequest;
use x_rust::business::dog::device::handlers::IdParam;
use x_rust::business::dog::device::shell::domain::{
    ExecPath, OutputQuery, RecentQuery, ShellExecRequest,
};
use x_rust::business::dog::device::shell::handlers::{
    shell_cancel_handler, shell_exec_handler, shell_output_handler, shell_status_handler,
};
use x_rust::common::data_scope::DataScope;
use x_rust::common::error::AppError;
use x_rust::system::auth::memory_store::InMemoryTokenStore;

const JWT_SECRET: &str = "test-secret-for-shell-agent";
const SHELL_TOKEN: &str = "test-shell-token-0123456789";
const DEVICE: &str = "RD-100";

type Socket = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

async fn test_state() -> AppState {
    let app = App::new("sqlite::memory:")
        .await
        .expect("in-memory database must migrate");
    let mut state = app.build_state_with_token_store(
        Arc::new(InMemoryTokenStore::new()),
        JWT_SECRET,
    );
    state.business_api_url = None;
    state.business_api_token = None;
    state.shell_api.token = Some(SHELL_TOKEN.to_string());
    state.shell_api.admin_only = true;
    state
}

async fn create_device(state: &AppState, code: &str) -> i64 {
    state
        .dog_device_service
        .create(
            CreateDeviceRequest {
                device_id: code.to_string(),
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
        .expect("device must be created")
        .id
}

fn admin() -> RequestUser {
    RequestUser {
        user_id: 1,
        username: "admin".to_string(),
        is_admin: true,
    }
}

async fn spawn_zentai(state: AppState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind zentai");
    let addr = listener.local_addr().expect("local addr");
    let router = create_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("ws://{addr}/api/dogDevice/shell/ws")
}

async fn dial(url: &str, token: &str) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
    let mut request = url.into_client_request().expect("build ws request");
    request
        .headers_mut()
        .insert("x-service-token", HeaderValue::from_str(token).unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(socket, _)| socket)
}

async fn send(socket: &mut Socket, frame: Value) {
    socket
        .send(Message::Text(frame.to_string()))
        .await
        .expect("send frame");
}

async fn next_frame(socket: &mut Socket) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("frame must arrive")
        .expect("socket alive")
        .expect("frame ok");
    match message {
        Message::Text(text) => serde_json::from_str(text.as_str()).expect("valid frame"),
        other => panic!("unexpected message: {other:?}"),
    }
}

fn hello(device_code: &str) -> Value {
    json!({
        "type": "hello",
        "payload": {
            "deviceCode": device_code,
            "hostname": "backpack-246",
            "version": "0.1.0",
            "user": "root",
            "cwd": "/root",
            "shell": "/bin/sh",
        }
    })
}

async fn wait_online(state: &AppState, device_code: &str) {
    for _ in 0..250 {
        if state.shell_api.hub.online(device_code).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("终端代理没有上线");
}

async fn exec(
    state: &AppState,
    device_id: i64,
    command: &str,
) -> Result<Value, AppError> {
    shell_exec_handler(
        AxumState(state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: device_id }),
        axum::Json(ShellExecRequest {
            command: command.to_string(),
            cwd: None,
            timeout_secs: None,
        }),
    )
    .await
    .map(|json| json.0.data)
}

async fn output(
    state: &AppState,
    device_id: i64,
    exec_id: &str,
    after_seq: u64,
) -> Result<Value, AppError> {
    shell_output_handler(
        AxumState(state.clone()),
        Extension(admin()),
        AxumPath(ExecPath {
            id: device_id,
            exec_id: exec_id.to_string(),
        }),
        Query(OutputQuery {
            after_seq: Some(after_seq),
        }),
    )
    .await
    .map(|json| json.0.data)
}

#[tokio::test]
async fn agent_streams_output_and_the_execution_is_audited() {
    let state = test_state().await;
    let device_id = create_device(&state, DEVICE).await;
    let url = spawn_zentai(state.clone()).await;
    let mut socket = dial(&url, SHELL_TOKEN).await.expect("agent connects");
    send(&mut socket, hello(DEVICE)).await;
    wait_online(&state, DEVICE).await;

    let started = exec(&state, device_id, "uptime").await.expect("exec");
    let exec_id = started["execId"].as_str().unwrap().to_string();
    assert_eq!(started["status"], "running");

    // 代理侧：收到 exec，回两段输出 + 结论
    let frame = next_frame(&mut socket).await;
    assert_eq!(frame["type"], "exec");
    assert_eq!(frame["payload"]["execId"], exec_id.as_str());
    assert_eq!(frame["payload"]["command"], "uptime");
    let seq = frame["payload"]["execId"].as_str().unwrap().to_string();
    assert_eq!(seq, exec_id);

    for (seq, stream, data) in [(1u64, "stdout", "up 1 day\n"), (2, "stderr", "warn\n")] {
        send(
            &mut socket,
            json!({
                "type": "output",
                "payload": {"execId": exec_id, "seq": seq, "stream": stream, "data": data},
            }),
        )
        .await;
    }
    send(
        &mut socket,
        json!({
            "type": "result",
            "payload": {
                "execId": exec_id,
                "status": "succeeded",
                "exitCode": 0,
                "durationMs": 12,
                "bytes": 21,
                "truncated": false,
            },
        }),
    )
    .await;

    // 增量读取：先拿两段，再拿不到新的
    let polled = wait_for_chunks(&state, device_id, &exec_id).await;
    assert_eq!(polled["nextSeq"], 2);
    assert_eq!(polled["chunks"].as_array().unwrap().len(), 2);

    let final_state = wait_for_status(&state, device_id, &exec_id, "succeeded").await;
    assert_eq!(final_state["exitCode"], 0);
    assert_eq!(final_state["replay"], false);
    assert_eq!(final_state["durationMs"], 12);

    // 设备页状态：最近历史里有这条（操作人、命令、退出码）
    let status = shell_status_handler(
        AxumState(state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: device_id }),
        Query(RecentQuery { limit: None }),
    )
    .await
    .expect("status")
    .0
    .data;
    assert_eq!(status["online"], true);
    assert_eq!(status["agent"]["hostname"], "backpack-246");
    assert_eq!(status["recent"][0]["execId"], exec_id.as_str());
    assert_eq!(status["recent"][0]["status"], "succeeded");
    assert_eq!(status["recent"][0]["username"], "admin");
    assert_eq!(status["recent"][0]["exitCode"], 0);

    // 结束 5 分钟后从数据库回放（这里直接查库行为：模拟内存回收）
    state.shell_api.hub.prune().await;
    let _ = socket.close(None).await;
}

/// 等两段输出都到达（断言用的是增量语义，不受时序影响）
async fn wait_for_chunks(state: &AppState, device_id: i64, exec_id: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = output(state, device_id, exec_id, 0).await.expect("output");
        if last["chunks"].as_array().is_some_and(|chunks| chunks.len() >= 2) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("输出没有到达：{last}");
}

async fn wait_for_status(state: &AppState, device_id: i64, exec_id: &str, status: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = output(state, device_id, exec_id, 0).await.expect("output");
        if last["status"] == status {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("命令没有变成 {status}：{last}");
}

#[tokio::test]
async fn exec_without_an_agent_is_refused_and_still_audited() {
    let state = test_state().await;
    let device_id = create_device(&state, DEVICE).await;

    let error = exec(&state, device_id, "uptime")
        .await
        .expect_err("offline agent must be refused");
    assert!(
        matches!(&error, AppError::BadRequest(message) if message.contains("未在线")),
        "{error:?}"
    );

    let status = shell_status_handler(
        AxumState(state.clone()),
        Extension(admin()),
        AxumPath(IdParam { id: device_id }),
        Query(RecentQuery { limit: None }),
    )
    .await
    .expect("status")
    .0
    .data;
    assert_eq!(status["online"], false);
    // 失败也要留痕（谁在什么时候试过什么）
    assert_eq!(status["recent"][0]["status"], "failed");
    assert_eq!(status["recent"][0]["command"], "uptime");
}

#[tokio::test]
async fn a_wrong_token_cannot_connect() {
    let state = test_state().await;
    let _device_id = create_device(&state, DEVICE).await;
    let url = spawn_zentai(state.clone()).await;

    let error = dial(&url, "wrong-token")
        .await
        .expect_err("wrong token must be rejected");
    let text = error.to_string();
    assert!(
        text.contains("401") || text.contains("Unauthorized"),
        "{text}"
    );
    assert!(!state.shell_api.hub.online(DEVICE).await);
}

#[tokio::test]
async fn an_unknown_device_code_is_not_accepted() {
    let state = test_state().await;
    let url = spawn_zentai(state.clone()).await;
    let mut socket = dial(&url, SHELL_TOKEN).await.expect("connect");
    send(&mut socket, hello("RD-NOT-IN-LEDGER")).await;

    // 服务端会直接关闭连接，且不会登记成在线
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = socket.next().await {
            if matches!(message, Ok(Message::Close(_)) | Err(_)) {
                return true;
            }
        }
        true
    })
    .await
    .expect("server must close");
    assert!(closed);
    assert!(!state.shell_api.hub.online("RD-NOT-IN-LEDGER").await);
}

#[tokio::test]
async fn non_admin_is_denied_by_default() {
    let state = test_state().await;
    let device_id = create_device(&state, DEVICE).await;

    let operator = RequestUser {
        user_id: 2,
        username: "operator".to_string(),
        is_admin: false,
    };
    let error = shell_exec_handler(
        AxumState(state.clone()),
        Extension(operator),
        AxumPath(IdParam { id: device_id }),
        axum::Json(ShellExecRequest {
            command: "uptime".to_string(),
            cwd: None,
            timeout_secs: None,
        }),
    )
    .await
    .expect_err("non-admin must be denied");
    assert!(matches!(error, AppError::AuthError(_)), "{error:?}");
}

#[tokio::test]
async fn cancel_reaches_the_agent() {
    let state = test_state().await;
    let device_id = create_device(&state, DEVICE).await;
    let url = spawn_zentai(state.clone()).await;
    let mut socket = dial(&url, SHELL_TOKEN).await.expect("connect");
    send(&mut socket, hello(DEVICE)).await;
    wait_online(&state, DEVICE).await;

    let started = exec(&state, device_id, "sleep 300").await.expect("exec");
    let exec_id = started["execId"].as_str().unwrap().to_string();
    let frame = next_frame(&mut socket).await;
    assert_eq!(frame["type"], "exec");

    let _ = shell_cancel_handler(
        AxumState(state.clone()),
        Extension(admin()),
        AxumPath(ExecPath {
            id: device_id,
            exec_id: exec_id.clone(),
        }),
    )
    .await
    .expect("cancel");

    let frame = next_frame(&mut socket).await;
    assert_eq!(frame["type"], "cancel");
    assert_eq!(frame["payload"]["execId"], exec_id.as_str());

    // 代理回了 result（cancelled）之后状态落定为 cancelled
    send(
        &mut socket,
        json!({
            "type": "result",
            "payload": {"execId": exec_id, "status": "cancelled", "exitCode": null, "durationMs": 30},
        }),
    )
    .await;
    let final_state = wait_for_status(&state, device_id, &exec_id, "cancelled").await;
    assert_eq!(final_state["exitCode"], Value::Null);
}

#[tokio::test]
async fn disconnecting_the_agent_marks_running_commands_as_interrupted() {
    let state = test_state().await;
    let device_id = create_device(&state, DEVICE).await;
    let url = spawn_zentai(state.clone()).await;
    let mut socket = dial(&url, SHELL_TOKEN).await.expect("connect");
    send(&mut socket, hello(DEVICE)).await;
    wait_online(&state, DEVICE).await;

    let started = exec(&state, device_id, "sleep 300").await.expect("exec");
    let exec_id = started["execId"].as_str().unwrap().to_string();
    next_frame(&mut socket).await;

    socket.close(None).await.expect("close");
    let final_state = wait_for_status(&state, device_id, &exec_id, "interrupted").await;
    assert!(
        final_state["error"]
            .as_str()
            .unwrap_or_default()
            .contains("连接断开"),
        "{final_state}"
    );
    assert!(!state.shell_api.hub.online(DEVICE).await);
}

#[tokio::test]
async fn results_from_another_device_are_dropped() {
    let state = test_state().await;
    let first_id = create_device(&state, DEVICE).await;
    let second_id = create_device(&state, "RD-200").await;
    let url = spawn_zentai(state.clone()).await;

    let mut first = dial(&url, SHELL_TOKEN).await.expect("connect first");
    send(&mut first, hello(DEVICE)).await;
    let mut second = dial(&url, SHELL_TOKEN).await.expect("connect second");
    send(&mut second, hello("RD-200")).await;
    wait_online(&state, DEVICE).await;
    wait_online(&state, "RD-200").await;

    // 命令发到 RD-200 上
    let started = exec(&state, second_id, "uptime").await.expect("exec");
    let exec_id = started["execId"].as_str().unwrap().to_string();
    assert_eq!(next_frame(&mut second).await["type"], "exec");

    // RD-100 的代理冒充回报 RD-200 的命令：必须被丢掉（不能结算成结束）
    send(
        &mut first,
        json!({
            "type": "output",
            "payload": {"execId": exec_id, "seq": 1, "stream": "stdout", "data": "spoof"},
        }),
    )
    .await;
    send(
        &mut first,
        json!({
            "type": "result",
            "payload": {"execId": exec_id, "status": "succeeded", "exitCode": 0, "durationMs": 1},
        }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let still_running = output(&state, second_id, &exec_id, 0)
        .await
        .expect("output");
    assert_eq!(still_running["status"], "running", "{still_running}");
    assert_eq!(still_running["chunks"].as_array().unwrap().len(), 0);

    // 真正的主人才结算得掉
    send(
        &mut second,
        json!({
            "type": "output",
            "payload": {"execId": exec_id, "seq": 1, "stream": "stdout", "data": "up 1 day\n"},
        }),
    )
    .await;
    send(
        &mut second,
        json!({
            "type": "result",
            "payload": {"execId": exec_id, "status": "succeeded", "exitCode": 0, "durationMs": 3},
        }),
    )
    .await;
    let final_state = wait_for_status(&state, second_id, &exec_id, "succeeded").await;
    assert_eq!(final_state["exitCode"], 0);
    let _ = first_id;
}
