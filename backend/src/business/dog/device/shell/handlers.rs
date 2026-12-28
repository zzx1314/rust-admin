//! 远程终端：代理拨入的 WS 端点 + 设备页使用的 HTTP 接口。
//!
//! 中台在这里**直接**跟现场代理说话（不经过业务平台）：终端代理只为排障存在，
//! 业务平台（巡检编排）挂了、设备客户端起不来时，它仍然要能用。

use super::domain::{
    DEFAULT_TIMEOUT_SECS, ExecPath, MAX_COMMAND_LEN, MIN_TIMEOUT_SECS, OutputQuery, RecentQuery,
    ShellExecRequest, ShellWsQuery, valid_device_code,
};
use super::hub::{AgentInfo, Frame, SERVICE_TOKEN_HEADER};
use super::store::{FinishShellExec, NewShellExec};
use super::MAX_TIMEOUT_SECS;
use crate::api::AppState;
use crate::api::middleware::RequestUser;
use crate::business::dog::device::domain::DogDevice;
use crate::business::dog::device::handlers::IdParam;
use crate::common::error::{ApiResponse, AppError};
use crate::common::util::{format_datetime, generate_id};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tracing::{info, warn};

/// 心跳间隔：只有下行命令时也要能发现半开连接。
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// 拨进来之后多久内必须完成 `hello`，否则断开。
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// 历史列表默认条数。
const RECENT_LIMIT: u32 = 20;

// ---------------------------------------------------------------------------
// WS：现场终端代理拨入
// ---------------------------------------------------------------------------

/// `GET /api/dogDevice/shell/ws` — 现场终端代理拨入中台（只校验共享服务令牌）。
pub async fn shell_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<ShellWsQuery>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let expected = state
        .shell_api
        .token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            AppError::BadRequest(
                "中台未启用远程终端（[dog] shell_token / APP_DOG__SHELL_TOKEN 未配置）".to_string(),
            )
        })?;
    let provided = headers
        .get(SERVICE_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if provided.trim() != expected {
        return Err(AppError::Unauthorized("终端服务令牌无效".to_string()));
    }

    Ok(ws.on_upgrade(move |socket| handle_socket(socket, state, query.device_code)))
}

async fn handle_socket(socket: WebSocket, state: AppState, queried_code: Option<String>) {
    let (mut sink, mut stream) = socket.split();

    let Some((device_code, info)) = handshake(&mut stream, &state, queried_code).await else {
        return;
    };

    let (conn_id, mut outgoing) = state.shell_api.hub.register(info.clone()).await;
    info!(
        device = %device_code,
        hostname = %info.hostname,
        version = %info.version,
        user = %info.user,
        "终端代理已接入中台（connection {conn_id}）"
    );

    let mut ticker = tokio::time::interval(PING_INTERVAL);
    ticker.tick().await;

    loop {
        tokio::select! {
            frame = outgoing.recv() => {
                let Some(frame) = frame else { break };
                let text = serde_json::to_string(&frame).unwrap_or_default();
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            incoming = stream.next() => {
                let Some(message) = incoming else { break };
                match message {
                    Ok(Message::Text(text)) => {
                        if let Some(reply) = handle_agent_frame(&state, &device_code, text.as_str()).await {
                            let text = serde_json::to_string(&reply).unwrap_or_default();
                            if sink.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            _ = ticker.tick() => {
                let frame = Frame::new("ping", json!({}));
                let text = serde_json::to_string(&frame).unwrap_or_default();
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
        }
    }

    let interrupted = state
        .shell_api
        .hub
        .unregister(&device_code, conn_id)
        .await;
    for exec_id in &interrupted {
        mark_interrupted(&state, exec_id, "终端代理连接断开，命令执行结果未知").await;
    }
    warn!(
        device = %device_code,
        interrupted = interrupted.len(),
        "终端代理已断开（connection {conn_id}）"
    );
}

/// 等 `hello` 帧，返回（设备编号、机器信息）。校验失败时直接断开（代理侧会看到连接关闭
/// 并在日志里写原因；`hello` 之前还没有可回帧的双向通道）。
async fn handshake(
    stream: &mut futures_util::stream::SplitStream<WebSocket>,
    state: &AppState,
    queried_code: Option<String>,
) -> Option<(String, AgentInfo)> {
    let deadline = tokio::time::Instant::now() + HELLO_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            warn!("终端代理在 {HELLO_TIMEOUT:?} 内未完成握手，断开");
            return None;
        }
        let message = tokio::time::timeout(remaining, stream.next()).await.ok()??;
        let text = match message {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        };
        let frame: Frame = match serde_json::from_str(text.as_str()) {
            Ok(frame) => frame,
            Err(error) => {
                warn!("终端代理握手帧无法解析: {error}");
                return None;
            }
        };
        if frame.kind != "hello" {
            continue;
        }

        let code = frame.payload["deviceCode"]
            .as_str()
            .map(str::to_string)
            .or(queried_code)
            .unwrap_or_default();
        if !valid_device_code(&code) {
            warn!("终端代理上报的设备编号不合法: {code:?}");
            return None;
        }
        match state.shell_api.store.device_exists(&code).await {
            Ok(true) => {}
            Ok(false) => {
                warn!(
                    device = %code,
                    "终端代理上报的设备编号不在中台台账（先由业务平台同步设备）"
                );
                return None;
            }
            Err(error) => {
                warn!("校验终端代理设备编号失败: {error}");
                return None;
            }
        }

        let info = AgentInfo::from_hello(code.clone(), &frame.payload);
        return Some((code, info));
    }
}

/// 处理代理上报的帧；需要回应的（`ping`）返回一帧。
async fn handle_agent_frame(state: &AppState, device_code: &str, text: &str) -> Option<Frame> {
    let frame: Frame = match serde_json::from_str(text) {
        Ok(frame) => frame,
        Err(error) => {
            warn!("终端代理发来无法解析的消息: {error}");
            return None;
        }
    };

    match frame.kind.as_str() {
        "output" => {
            let exec_id = frame.payload["execId"].as_str().unwrap_or_default();
            let seq = frame.payload["seq"].as_u64().unwrap_or(0);
            let stream = frame.payload["stream"].as_str().unwrap_or("stdout");
            let data = frame.payload["data"].as_str().unwrap_or_default();
            if !exec_id.is_empty() && seq > 0 {
                state
                    .shell_api
                    .hub
                    .append_output(device_code, exec_id, seq, stream, data)
                    .await;
            }
        }
        "result" => {
            let exec_id = frame.payload["execId"].as_str().unwrap_or_default().to_string();
            if exec_id.is_empty() {
                return None;
            }
            let status = frame.payload["status"]
                .as_str()
                .filter(|status| !status.is_empty())
                .unwrap_or("failed")
                .to_string();
            let exit_code = frame.payload["exitCode"].as_i64().map(|code| code as i32);
            let duration_ms = frame.payload["durationMs"].as_i64();
            let error = frame.payload["error"]
                .as_str()
                .map(str::to_string)
                .filter(|error| !error.is_empty());

            // 只接受这台连接自己设备的命令，避免代理串号。
            // ⚠️ 必须先核对、再 `finish_exec`：反过来就是「先结算、后检查」，
            // 别人那条命令已经被标成结束，真正的结果帧反而会被当成重复丢掉。
            if let Some(live) = state.shell_api.hub.snapshot(&exec_id).await
                && live.device_code != device_code
            {
                warn!(
                    device = %device_code,
                    exec = %exec_id,
                    "终端代理回报了不属于本设备的命令，忽略"
                );
                return None;
            }
            if let Some(live) = state
                .shell_api
                .hub
                .finish_exec(&exec_id, &status, exit_code, error.clone(), duration_ms)
                .await
            {
                let (output, truncated) =
                    live.merged_output(state.shell_api.history_output_limit());
                if let Err(error) = state
                    .shell_api
                    .store
                    .finish(
                        &exec_id,
                        FinishShellExec {
                            status: &live.status,
                            exit_code: live.exit_code,
                            output: &output,
                            output_bytes: live.total_bytes(),
                            truncated,
                            duration_ms: live.duration_ms,
                            error: error.as_deref(),
                        },
                    )
                    .await
                {
                    warn!(exec = %exec_id, "写终端执行台账失败: {error}");
                }
            }
            state.shell_api.hub.prune().await;
        }
        "ping" => return Some(Frame::new("pong", json!({}))),
        "hello" | "pong" => {}
        other => warn!(kind = other, "终端代理发来未处理的消息类型"),
    }
    None
}

// ---------------------------------------------------------------------------
// HTTP：设备页
// ---------------------------------------------------------------------------

pub(crate) async fn ensure_allowed(
    state: &AppState,
    user: &RequestUser,
) -> Result<(), AppError> {
    if !state.shell_api.enabled() {
        return Err(AppError::BadRequest(
            "中台未启用远程终端（[dog] shell_token / APP_DOG__SHELL_TOKEN 未配置）".to_string(),
        ));
    }
    if state.shell_api.admin_only && !user.is_admin {
        return Err(AppError::AuthError(
            "远程终端仅对管理员开放（[dog] shell_admin_only = true）".to_string(),
        ));
    }
    Ok(())
}

/// 设备必须存在且当前账号可见（与「下发指令」同一套数据权限）。
pub(crate) async fn resolve_device(
    state: &AppState,
    user: &RequestUser,
    id: i64,
) -> Result<DogDevice, AppError> {
    state.dog_device_service.get(id, &user.data_scope()).await
}

/// 一次命令下发（HTTP 与「发布包」等内部调用共用）。
pub(crate) struct ExecDispatch<'a> {
    pub device_code: &'a str,
    pub user: &'a RequestUser,
    pub command: &'a str,
    pub cwd: Option<&'a str>,
    pub timeout_secs: Option<u64>,
}

/// 把一条命令登记成执行记录并推给代理，返回给调用方的 JSON（含 `execId`）。
///
/// 异步语义：只回 `execId`，输出与结论靠 `GET .../shell/exec/{execId}` 轮询。
/// 不等待命令跑完是刻意的：`journalctl` / `df` / `tail` 都可能几十秒，占着 HTTP
/// 连接既会被网关掐断，也会让页面看起来「卡死」。
pub(crate) async fn dispatch_exec(
    state: &AppState,
    req: ExecDispatch<'_>,
) -> Result<Value, AppError> {
    let command = req.command.trim().to_string();
    if command.is_empty() {
        return Err(AppError::BadRequest("命令不能为空".to_string()));
    }
    if command.len() > MAX_COMMAND_LEN {
        return Err(AppError::BadRequest(format!(
            "命令过长（{} 字节，上限 {MAX_COMMAND_LEN}）",
            command.len()
        )));
    }
    let cwd = req
        .cwd
        .map(|cwd| cwd.trim().to_string())
        .filter(|cwd| !cwd.is_empty());
    if let Some(cwd) = cwd.as_deref()
        && !cwd.starts_with('/')
    {
        return Err(AppError::BadRequest(
            "工作目录必须是绝对路径（例如 /root）".to_string(),
        ));
    }

    // 注意 `clamp(min, max)` 在 max < min 时会 panic：配置写小了也不能把接口打崩
    // 常量区间（5 < 3600），可以直接 clamp；配置值再离谱也不会 panic
    let max_timeout = state
        .shell_api
        .max_timeout_secs
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(MIN_TIMEOUT_SECS, max_timeout);

    let exec_id = format!("sh-{}", generate_id());
    let started_at = format_datetime(Utc::now());
    let device_code = req.device_code;
    state
        .shell_api
        .store
        .insert(NewShellExec {
            exec_id: &exec_id,
            device_code,
            user_id: req.user.user_id,
            username: &req.user.username,
            command: &command,
            cwd: cwd.as_deref(),
        })
        .await?;

    let delivered = state
        .shell_api
        .hub
        .start_exec(
            &exec_id,
            device_code,
            &command,
            cwd.as_deref(),
            timeout_secs,
            state.shell_api.max_output_bytes,
        )
        .await;

    if let Err(reason) = delivered {
        state
            .shell_api
            .store
            .finish(
                &exec_id,
                FinishShellExec {
                    status: "failed",
                    exit_code: None,
                    output: "",
                    output_bytes: 0,
                    truncated: false,
                    duration_ms: Some(0),
                    error: Some(&reason),
                },
            )
            .await?;
        return Err(AppError::BadRequest(reason));
    }

    // 顺手清一次过期历史（30 天），不单独起定时任务
    let store = state.shell_api.store.clone();
    tokio::spawn(async move {
        if let Err(error) = store.sweep_expired().await {
            warn!("清理终端执行历史失败: {error}");
        }
    });

    info!(
        device = %device_code,
        exec = %exec_id,
        operator = %req.user.username,
        "远程终端下发命令"
    );

    Ok(json!({
        "deviceId": device_code,
        "execId": exec_id,
        "command": command,
        "cwd": cwd,
        "status": "running",
        "timeoutSecs": timeout_secs,
        "startedAt": started_at,
    }))
}

/// `POST /api/dogDevice/{id}/shell/exec` — 下发一条命令。
pub async fn shell_exec_handler(
    State(state): State<AppState>,
    Extension(user): Extension<RequestUser>,
    Path(params): Path<IdParam>,
    Json(req): Json<ShellExecRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    ensure_allowed(&state, &user).await?;
    let device = resolve_device(&state, &user, params.id).await?;
    let data = dispatch_exec(
        &state,
        ExecDispatch {
            device_code: &device.device_id,
            user: &user,
            command: &req.command,
            cwd: req.cwd.as_deref(),
            timeout_secs: req.timeout_secs,
        },
    )
    .await?;
    Ok(Json(ApiResponse::ok(data)))
}

/// `GET /api/dogDevice/{id}/shell/exec/{exec_id}?afterSeq=` — 增量读取输出。
///
/// 命令还在内存里就走实时缓冲（`chunks` 按 `afterSeq` 增量返回）；已经回收
/// （页面刷新 / 中台重启 / 5 分钟后）就回落到数据库的截断输出（`replay: true`，
/// 前端整体替换而不是追加）。
pub async fn shell_output_handler(
    State(state): State<AppState>,
    Extension(user): Extension<RequestUser>,
    Path(params): Path<ExecPath>,
    Query(query): Query<OutputQuery>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let device = resolve_device(&state, &user, params.id).await?;
    let exec_id = params.exec_id.trim().to_string();
    if exec_id.is_empty() {
        return Err(AppError::BadRequest("缺少 execId".to_string()));
    }
    let after = query.after_seq.unwrap_or(0);

    if let Some(live) = state.shell_api.hub.snapshot(&exec_id).await {
        if live.device_code != device.device_id {
            return Err(AppError::NotFound(format!("命令 {exec_id} 不存在")));
        }
        let chunks: Vec<_> = live
            .chunks
            .iter()
            .filter(|chunk| chunk.seq > after)
            .cloned()
            .collect();
        let next_seq = chunks.last().map(|chunk| chunk.seq).unwrap_or(after);
        return Ok(Json(ApiResponse::ok(json!({
            "execId": exec_id,
            "deviceId": live.device_code,
            "command": live.command,
            "status": live.status,
            "exitCode": live.exit_code,
            "chunks": chunks,
            "nextSeq": next_seq,
            "bytes": live.total_bytes(),
            "truncated": live.truncated,
            "durationMs": live.duration_ms,
            "error": live.error,
            "replay": false,
        }))));
    }

    let Some(record) = state.shell_api.store.find(&exec_id).await? else {
        return Err(AppError::NotFound(format!("命令 {exec_id} 不存在")));
    };
    if record.device_code != device.device_id {
        return Err(AppError::NotFound(format!("命令 {exec_id} 不存在")));
    }
    // 进程重启 / 事件丢失：行还停在 running，但内存里已经没有它了
    if record.status == "running" {
        mark_interrupted(&state, &exec_id, "中台已重启或命令记录已回收，执行结果未知").await;
    }
    let status = if record.status == "running" {
        "interrupted".to_string()
    } else {
        record.status.clone()
    };
    Ok(Json(ApiResponse::ok(json!({
        "execId": exec_id,
        "deviceId": record.device_code,
        "command": record.command,
        "status": status,
        "exitCode": record.exit_code,
        "chunks": [{
            "seq": 0,
            "stream": "merged",
            "data": record.output_text.clone().unwrap_or_default(),
        }],
        "nextSeq": 1,
        "bytes": record.output_bytes,
        "truncated": record.truncated != 0,
        "durationMs": record.duration_ms,
        "error": record.error,
        "replay": true,
        "startedAt": record.create_time,
    }))))
}

/// `POST /api/dogDevice/{id}/shell/exec/{exec_id}/cancel` — 取消（SIGKILL 进程组）。
pub async fn shell_cancel_handler(
    State(state): State<AppState>,
    Extension(user): Extension<RequestUser>,
    Path(params): Path<ExecPath>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    ensure_allowed(&state, &user).await?;
    let device = resolve_device(&state, &user, params.id).await?;
    state
        .shell_api
        .hub
        .cancel_exec(&device.device_id, params.exec_id.trim())
        .await
        .map_err(AppError::BadRequest)?;
    Ok(Json(ApiResponse::ok(json!({
        "execId": params.exec_id,
        "status": "cancelling",
    }))))
}

/// `GET /api/dogDevice/{id}/shell/status` — 代理在线状态 + 正在跑的命令 + 最近历史。
pub async fn shell_status_handler(
    State(state): State<AppState>,
    Extension(user): Extension<RequestUser>,
    Path(params): Path<IdParam>,
    Query(query): Query<RecentQuery>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let device = resolve_device(&state, &user, params.id).await?;
    let device_code = device.device_id.clone();
    let enabled = state.shell_api.enabled();
    let allowed = !state.shell_api.admin_only || user.is_admin;
    let limit = query.limit.unwrap_or(RECENT_LIMIT).clamp(1, 100);

    let info = state.shell_api.hub.agent_info(&device_code).await;
    let running: Vec<Value> = state
        .shell_api
        .hub
        .running(&device_code)
        .await
        .into_iter()
        .map(|live| {
            json!({
                "execId": live.exec_id,
                "command": live.command,
                "status": live.status,
                "startedAt": format_datetime(
                    Utc::now() - chrono::Duration::from_std(live.started.elapsed()).unwrap_or_default()
                ),
                "bytes": live.total_bytes(),
            })
        })
        .collect();

    let mut recent = if enabled && allowed {
        state.shell_api.store.recent(&device_code, limit).await?
    } else {
        Vec::new()
    };
    // 中台重启 / 代理断线后残留的 running 行：自愈成 interrupted，别一直显示「执行中」
    for record in recent.iter_mut() {
        if record.status == "running" && state.shell_api.hub.snapshot(&record.exec_id).await.is_none()
        {
            mark_interrupted(&state, &record.exec_id, "中台已重启或连接已断开，执行结果未知").await;
            record.status = "interrupted".to_string();
            record.error = Some("中台已重启或连接已断开，执行结果未知".to_string());
        }
    }

    let recent_json: Vec<Value> = recent
        .iter()
        .map(|record| {
            json!({
                "execId": record.exec_id,
                "username": record.username,
                "command": record.command,
                "cwd": record.cwd,
                "status": record.status,
                "exitCode": record.exit_code,
                "outputBytes": record.output_bytes,
                "truncated": record.truncated != 0,
                "durationMs": record.duration_ms,
                "error": record.error,
                "createTime": record.create_time,
            })
        })
        .collect();

    Ok(Json(ApiResponse::ok(json!({
        "deviceId": device_code,
        "enabled": enabled,
        "allowed": allowed,
        "online": enabled && state.shell_api.hub.online(&device_code).await,
        "agent": info.map(|info| json!({
            "deviceCode": info.device_code,
            "hostname": info.hostname,
            "version": info.version,
            "user": info.user,
            "cwd": info.cwd,
            "shell": info.shell,
            "connectedAt": info.connected_at,
            "sinceSecs": info.since.elapsed().as_secs(),
        })),
        "running": running,
        "recent": recent_json,
        "maxTimeoutSecs": state.shell_api.max_timeout_secs.min(MAX_TIMEOUT_SECS),
        "defaultTimeoutSecs": DEFAULT_TIMEOUT_SECS,
        // 页面提示要用：输出上限（下发 / 历史落库同一个值）
        "maxOutputBytes": state.shell_api.max_output_bytes,
        "historyOutputBytes": state.shell_api.history_output_limit(),
    }))))
}

/// 一条命令没等到结果就结束（断线 / 重启）：标成 `interrupted` 落库。
async fn mark_interrupted(state: &AppState, exec_id: &str, reason: &str) {
    if let Some(live) = state.shell_api.hub.snapshot(exec_id).await
        && live.finished.is_some()
    {
        // 已经结算过（结果帧先到、断开帧后到），不要覆盖真实结论
        return;
    }
    let (output, truncated) = match state.shell_api.hub.snapshot(exec_id).await {
        Some(live) => live.merged_output(state.shell_api.history_output_limit()),
        None => (String::new(), false),
    };
    state
        .shell_api
        .hub
        .finish_exec(exec_id, "interrupted", None, Some(reason.to_string()), None)
        .await;
    if let Err(error) = state
        .shell_api
        .store
        .finish(
            exec_id,
            FinishShellExec {
                status: "interrupted",
                exit_code: None,
                output: &output,
                output_bytes: 0,
                truncated,
                duration_ms: None,
                error: Some(reason),
            },
        )
        .await
    {
        warn!(exec = %exec_id, "写中断结论失败: {error}");
    }
}
