//! 中台 → 业务平台内部接口。
//!
//! 中台设备页的「同步地图」按钮不能直连设备：它调用这里，由业务平台通过
//! 已建立的设备 WebSocket 下发 `同步地图` 指令。接口用共享服务令牌鉴权，
//! 令牌只在两个服务端之间配置，不下发到浏览器或设备。

use crate::app::AppState;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use crate::device::gateway;
use crate::handlers::maps;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};

/// 服务令牌请求头（与中台 `APP_DOG__BUSINESS_API_TOKEN` 对应）
const SERVICE_TOKEN_HEADER: &str = "x-service-token";

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncMapsRequest {
    /// `manual`（默认，中台手动触发：刷新全部地图）/ `auto`（只补平台没有的图）
    ///
    /// 这个值会原样透传给设备客户端，客户端再用它决定 ingest 的 `mode`。
    #[serde(default)]
    pub mode: Option<String>,
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), AppError> {
    let expected = state.config.service_token.as_deref().ok_or_else(|| {
        AppError::Internal(
            "业务平台未配置服务令牌（ROBODOG_SERVICE_TOKEN），无法接受中台内部请求".to_string(),
        )
    })?;
    let provided = headers
        .get(SERVICE_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if provided.is_empty() || provided != expected {
        return Err(AppError::Unauthorized("服务令牌无效".to_string()));
    }
    Ok(())
}

/// `POST /api/zentai/devices/{device_id}/sync-maps`
///
/// 中台设备列表点击「同步地图」→ 这里向设备下发 `同步地图` 指令 →
/// 客户端用 4012 拉地图列表、从文件服务下载缺失/有变化的地图并回传。
///
/// `mode=manual`（缺省）要求全量刷新（内容未变的图仍会跳过），
/// `mode=auto` 只补平台没有的图。
pub async fn sync_device_maps(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    payload: Option<Json<SyncMapsRequest>>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    authorize(&state, &headers)?;
    let mode = payload
        .and_then(|Json(request)| request.mode)
        .unwrap_or_else(|| "manual".to_string());
    // 中台的 `requestId` 要原样透传给设备：客户端回报 `command_progress` /
    // `command_result` 时靠它关联回中台那条审计，否则状态回不到设备页。
    let meta = ControlMeta::from_headers(&headers, None);
    let data = apply_sync_maps(&state, &device_id, &mode, &meta.request_id).await?;
    Ok(ApiResponse::ok(data))
}

/// 地图同步的实际实现：HTTP 链路与反向控制信道共用。
///
/// `request_id`：中台本次下发的幂等键。它会被塞进 `同步地图` 的指令参数，
/// 客户端执行时原样带回来（`command_progress` / `command_result`），业务平台据此
/// 回写中台审计——没有它，设备页只会看到「已下发」，同步到底成没成永远不知道。
pub async fn apply_sync_maps(
    state: &AppState,
    device_id: &str,
    mode: &str,
    request_id: &str,
) -> Result<Value, AppError> {
    let device_id = device_id.trim();
    let mode = mode.trim();
    let device: Option<(i64, Option<i64>, String)> =
        sqlx::query_as("SELECT id, park_id, status FROM devices WHERE device_id = ?1 LIMIT 1")
            .bind(device_id.trim())
            .fetch_optional(&state.db)
            .await?;
    let Some((device_pk, park_id, status)) = device else {
        return Err(AppError::NotFound(format!(
            "设备 {} 不在业务平台台账中",
            device_id
        )));
    };
    // 地图只跟设备有关系：设备没绑定园区也能同步。
    // 园区只用来给园区地图带个归属，客户端拿到 null 就只按设备判重 / 入库。
    let park_label = park_id
        .map(|park_id| park_id.to_string())
        .unwrap_or_else(|| "未绑定".to_string());

    let timestamp = now();
    // 中台点「同步地图」= 显式要求「全部更新到本体最新」，只补缺的语义不够用，
    // 所以 manual 模式要求客户端做刷新（`onlyMissing = false`），
    // 客户端还会把同一个 mode 透传给 `/api/map-versions/ingest`。
    let refresh = mode != "auto";
    let dispatched = gateway::send_command_to_device(
        &state.device_connections,
        device_id,
        "同步地图",
        Some(json!({
            "mode": mode,
            "refresh": refresh,
            "onlyMissing": !refresh,
            "parkId": park_id,
            "deviceId": device_id.trim(),
            "requestedAt": timestamp,
            // 中台审计的关联键：客户端回执（进度 / 结论）原样带回来
            "requestId": request_id.trim(),
        })),
    )
    .await;
    if !dispatched {
        // 连接池没有这台设备：台账里的「在线待命 / 充电中」只是残留状态，
        // 顺手纠正，免得运维在中台看到在线、点「同步地图」却一直报未连接。
        let healed =
            gateway::mark_offline_if_online(&state.config, &state.db, device_id.trim()).await;
        return Err(AppError::BadRequest(format!(
            "设备 {} 未连接（未接入业务平台或连接已失效：台账状态 {}，连接池无该设备连接），无法下发同步指令{}；请确认设备客户端已启动且能连上业务平台",
            device_id.trim(),
            status,
            if healed {
                "，已将其标记为离线"
            } else {
                ""
            },
        )));
    }

    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('map_sync', ?1, ?2, ?3, NULL, ?4)",
    )
    .bind(format!("中台触发地图同步：{device_id}"))
    .bind(format!(
        "模式：{mode}（{}）；园区：{park_label}",
        if refresh {
            "刷新全部地图"
        } else {
            "只补缺失地图"
        }
    ))
    .bind(device_pk)
    .bind(&timestamp)
    .execute(&state.db)
    .await?;

    Ok(json!({
        "deviceId": device_id,
        "parkId": park_id,
        "mode": mode,
        "dispatched": true,
        "requestId": request_id.trim(),
        "requestedAt": timestamp,
    }))
}

// ─── 中台控制面：指令 / 任务 / 运行态 ──────────────────────────────
//
// 中台可以有「设备页下发指令」「给设备下任务」的按钮，但它不持有设备 WebSocket：
// 请求经两条链路之一到达这里，执行逻辑完全一致：
//   - HTTP：中台直连本服务（同网部署），`Authorization` 换成共享服务令牌；
//   - WS  ：业务平台主动拨入中台的反向信道（内网部署），帧里带同样的字段。
//
// 三条约定：
//   1. `requestId` 是幂等键，命中 `zentai_requests` 直接回放上次响应；
//   2. 操作人（中台账号 id + 是否管理员）用于二次鉴权与事件留痕；
//   3. 设备离线时显式报错，不把「未送达」记成成功。

use super::{devices, tasks};
use crate::device::zentai;
use crate::domain::models::TaskRequest;
use tracing::warn;

const OPERATOR_HEADER: &str = "x-operator-id";
const OPERATOR_ADMIN_HEADER: &str = "x-operator-admin";
const REQUEST_ID_HEADER: &str = "x-request-id";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRequest {
    pub command: String,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDispatchRequest {
    pub task_name: String,
    pub route_id: i64,
    #[serde(default)]
    pub plan_start: Option<String>,
    #[serde(default)]
    pub plan_end: Option<String>,
    #[serde(default)]
    pub execute_mode: Option<String>,
    /// 结束动作（返航开关）：缺省 = 跟随路线；`none` / `return_to_start` / `return_to_charge`
    #[serde(default)]
    pub end_task: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
}

/// 设备当前任务（运行态只读）的投影，避免在 handler 里出现六元组。
#[derive(Debug, sqlx::FromRow)]
struct CurrentTaskRow {
    task_code: String,
    task_name: String,
    task_status: String,
    progress: i64,
    plan_start: Option<String>,
    plan_end: Option<String>,
}

/// 一次控制请求的调用方身份：HTTP 头与 WS 帧归一化后都变成它。
pub struct ControlMeta {
    pub request_id: String,
    pub operator: Option<i64>,
    pub operator_admin: bool,
}

impl ControlMeta {
    fn from_headers(headers: &HeaderMap, body_request_id: Option<String>) -> Self {
        Self {
            request_id: request_id_of(headers, body_request_id),
            operator: operator_of(headers),
            operator_admin: operator_is_admin(headers),
        }
    }
}

fn header_of(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn operator_of(headers: &HeaderMap) -> Option<i64> {
    header_of(headers, OPERATOR_HEADER).and_then(|value| value.parse::<i64>().ok())
}

fn operator_is_admin(headers: &HeaderMap) -> bool {
    matches!(
        header_of(headers, OPERATOR_ADMIN_HEADER).as_deref(),
        Some("1") | Some("true")
    )
}

/// 幂等键：优先用请求头，其次请求体；都没有就生成一个（老客户端没走幂等）。
fn request_id_of(headers: &HeaderMap, body: Option<String>) -> String {
    header_of(headers, REQUEST_ID_HEADER)
        .or_else(|| {
            body.map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| {
            format!(
                "zt-{}",
                chrono::Local::now()
                    .timestamp_nanos_opt()
                    .unwrap_or_default()
            )
        })
}

/// 命中幂等键时返回上次的响应体（`response IS NULL` 表示上次没送达，允许重试）。
async fn replay_request(state: &AppState, request_id: &str) -> Result<Option<Value>, AppError> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT response FROM zentai_requests WHERE request_id = ?1 AND response IS NOT NULL",
    )
    .bind(request_id)
    .fetch_optional(&state.db)
    .await?;
    Ok(row.map(|(response,)| {
        response
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null)
    }))
}

async fn begin_request(
    state: &AppState,
    request_id: &str,
    kind: &str,
    device_code: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT OR IGNORE INTO zentai_requests (request_id, kind, device_code, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
    )
    .bind(request_id)
    .bind(kind)
    .bind(device_code)
    .bind(now())
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn finish_request(state: &AppState, request_id: &str, response: &Value) {
    if let Err(error) =
        sqlx::query("UPDATE zentai_requests SET response = ?2 WHERE request_id = ?1")
            .bind(request_id)
            .bind(response.to_string())
            .execute(&state.db)
            .await
    {
        warn!("记录中台请求响应失败（{request_id}）: {error}");
    }
}

/// 二次鉴权：中台已按 `dog_user_device` 校验过一次，这里再用中台分配关系核一遍。
///
/// 中台查询失败时放行（授权在中台，共享令牌本身已被信任），只记日志，
/// 避免中台偶发抖动导致指令链路整条不可用。
async fn ensure_operator_access(
    state: &AppState,
    operator: Option<i64>,
    is_admin: bool,
    device_code: &str,
) -> Result<(), AppError> {
    let Some(operator) = operator else {
        return Ok(());
    };
    match zentai::user_can_access_device(&state.config, Some(operator), is_admin, device_code).await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(AppError::Unauthorized(format!(
            "中台账号 {operator} 未被分配设备 {device_code}"
        ))),
        Err(error) => {
            warn!("中台分配关系校验失败，按中台授权结果放行（{device_code}）: {error}");
            Ok(())
        }
    }
}

/// 执行一条指令（幂等 + WS 下发）。HTTP 与反向信道共用。
pub async fn apply_command(
    state: &AppState,
    meta: &ControlMeta,
    device_code: &str,
    payload: &CommandRequest,
) -> Result<Value, AppError> {
    let device_code = device_code.trim();
    if let Some(previous) = replay_request(state, &meta.request_id).await? {
        return Ok(json!({
            "duplicated": true,
            "requestId": meta.request_id,
            "result": previous,
        }));
    }

    let device = devices::fetch_device_by_code(state, device_code).await?;
    let operator = meta.operator.map(|id| id.to_string());
    begin_request(state, &meta.request_id, "command", device_code).await?;
    let view = devices::push_command(
        state,
        &device,
        &payload.command,
        payload.params.clone(),
        operator.as_deref(),
    )
    .await?;

    // 未送达要显式失败：中台据此把审计记成 failed，而不是「已下发」
    if view.get("wsDelivered").and_then(Value::as_bool) == Some(false) {
        // 台账状态可能因为进程重启 / 旧连接残留停在「在线待命」，顺手纠正
        let healed = gateway::mark_offline_if_online(&state.config, &state.db, device_code).await;
        return Err(AppError::BadRequest(format!(
            "设备 {device_code} 未连接（未接入业务平台或连接已失效：台账状态 {}，连接池无该设备连接），指令未送达{}；请确认设备客户端已启动且能连上业务平台",
            device.status,
            if healed {
                "，已将其标记为离线"
            } else {
                ""
            },
        )));
    }

    finish_request(state, &meta.request_id, &view).await;
    Ok(json!({
        "duplicated": false,
        "requestId": meta.request_id,
        "result": view,
    }))
}

/// 给设备下发一条任务（幂等）。HTTP 与反向信道共用。
///
/// 中台只给路线 ID 与计划时间；航点/航段/动作、地图绑定、限速与结束动作
/// 由业务平台按 `routes.route_data` 组装。
pub async fn apply_task(
    state: &AppState,
    meta: &ControlMeta,
    device_code: &str,
    payload: &TaskDispatchRequest,
) -> Result<Value, AppError> {
    let device_code = device_code.trim();
    if let Some(previous) = replay_request(state, &meta.request_id).await? {
        return Ok(json!({
            "duplicated": true,
            "requestId": meta.request_id,
            "result": previous,
        }));
    }

    if payload.task_name.trim().is_empty() {
        return Err(AppError::BadRequest("任务名称不能为空".to_string()));
    }
    if payload.route_id <= 0 {
        return Err(AppError::BadRequest("请选择要执行的路线".to_string()));
    }

    let device = devices::fetch_device_by_code(state, device_code).await?;
    let park_id = device.park_id.ok_or_else(|| {
        AppError::BadRequest(format!(
            "设备 {device_code} 尚未绑定园区，无法下发任务；请先在业务平台绑定园区"
        ))
    })?;

    begin_request(state, &meta.request_id, "task", device_code).await?;
    let task = tasks::create_task_core_as(
        state,
        TaskRequest {
            task_code: None,
            task_name: payload.task_name.trim().to_string(),
            task_type: None,
            execute_mode: payload.execute_mode.clone(),
            end_task: Some(payload.end_task.clone()),
            // 中台「一键下发」不配灯光：航点动作里的 lightFill / lightLed 照旧生效，
            // 但不加「仅夜间」限制（中台没有这个开关，别自己发明一个默认值）
            light_night_only: None,
            light_fill: None,
            light_led: None,
            light_night_start: None,
            light_night_end: None,
            locate_retries: None,
            locate_timeout_secs: None,
            level: payload.level.clone(),
            device_id: Some(device.id),
            park_id: Some(park_id),
            zone_id: device.zone_id,
            route_id: Some(Some(payload.route_id)),
            plan_start: payload.plan_start.clone(),
            plan_end: payload.plan_end.clone(),
            schedule_days: None,
            // 中台控制面「一键下发」建出来的任务必须立刻生效：它就是一次人工派单，
            // 存成草稿会让设备永远等不到这条任务
            publish_status: Some(crate::device::schedule::PUBLISHED.to_string()),
            task_status: Some("待执行".to_string()),
            progress: None,
            dispatch_policy: None,
            description: payload.description.clone(),
        },
        None, // 中台控制面下发，不记录业务创建人
        Some("中台"),
    )
    .await?;

    let view = json!({
        "taskId": task.id,
        "taskCode": task.task_code,
        "taskName": task.task_name,
        "taskStatus": task.task_status,
        "deviceId": device_code,
        "routeId": payload.route_id,
    });
    finish_request(state, &meta.request_id, &view).await;
    Ok(json!({
        "duplicated": false,
        "requestId": meta.request_id,
        "result": view,
    }))
}

/// 设备运行态快照（只读）：在线、状态、电量、当前任务与进度、接管人。
pub async fn runtime_snapshot(state: &AppState, device_code: &str) -> Result<Value, AppError> {
    let device_code = device_code.trim();
    let device = devices::fetch_device_by_code(state, device_code).await?;
    let online = state
        .device_connections
        .read()
        .await
        .contains_key(device_code);

    // 只返回正在执行 / 暂停着的任务：以前不过滤状态，最新一条历史任务（已完成 /
    // 异常 / 待执行）会被当成「当前任务」显示在设备运行态里，看起来像狗还在跑。
    let current: Option<CurrentTaskRow> = sqlx::query_as(
        "SELECT task_code, task_name, task_status, progress, plan_start, plan_end \
         FROM tasks WHERE device_id = ?1 AND task_status IN ('执行中', '已暂停') \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(device.id)
    .fetch_optional(&state.db)
    .await?;

    Ok(json!({
        "deviceId": device.device_id,
        "online": online,
        "status": device.status,
        "battery": device.battery,
        // 本体工作模式（1315 mode / MachineStatus）
        "robotMode": device.robot_mode,
        "temperature": device.temperature,
        "position": device.position,
        "heading": device.heading,
        "lastHeartbeat": device.last_heartbeat,
        // 本体链路与客户端模式：false 时电量/温度等数值不可信（模拟模式 / 本体掉线）
        "bodyOnline": device.body_online,
        "runMode": device.run_mode,
        // 充电状态来自本体 1315，不是按电量猜的
        "charging": device.charging,
        "currentTaskName": device.current_task_name,
        "parkId": device.park_id,
        "parkName": device.park_name,
        "teleopHolder": device.teleop_holder,
        "currentTask": current.map(|task| json!({
            "taskCode": task.task_code,
            "taskName": task.task_name,
            "taskStatus": task.task_status,
            "progress": task.progress,
            "planStart": task.plan_start,
            "planEnd": task.plan_end,
        })),
        "serverTs": now(),
    }))
}

/// `POST /api/zentai/devices/{device_id}/push-map` — HTTP 链路（同网部署）。
///
/// 中台地图编辑（橡皮擦）后调用：刷新业务库副本 + 让设备客户端把最新包写回本体。
pub async fn push_map(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_code): Path<String>,
    Json(payload): Json<maps::PushMapRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    authorize(&state, &headers)?;
    let meta = ControlMeta::from_headers(&headers, payload.request_id.clone());
    ensure_operator_access(
        &state,
        meta.operator,
        meta.operator_admin,
        device_code.trim(),
    )
    .await?;
    let data = maps::apply_push_map(&state, &device_code, &payload).await?;
    Ok(ApiResponse::ok(data))
}

/// `POST /api/zentai/maps/align` — 中台「发布」后把这一版对齐进业务库（HTTP 链路）。
///
/// 中台地图派生（`newVersion`）只在中台加一行，业务库的地图行只能由设备回传创建，
/// 于是「中台已发布、业务平台没有」；这个接口把派生版本原地接回它那张本体图的业务行
/// （地图 id 不变，路线 / 园区基线 / 任务引用不用改），认不回来时才新建一行。
pub async fn align_map(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<maps::AlignMapRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    authorize(&state, &headers)?;
    let data = maps::apply_align_map(&state, &payload).await?;
    Ok(ApiResponse::ok(data))
}

/// `POST /api/zentai/devices/{device_id}/command` — HTTP 链路（同网部署）。
pub async fn device_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_code): Path<String>,
    Json(payload): Json<CommandRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    authorize(&state, &headers)?;
    let meta = ControlMeta::from_headers(&headers, payload.request_id.clone());
    ensure_operator_access(
        &state,
        meta.operator,
        meta.operator_admin,
        device_code.trim(),
    )
    .await?;
    let data = apply_command(&state, &meta, &device_code, &payload).await?;
    Ok(ApiResponse::ok(data))
}

/// `POST /api/zentai/devices/{device_id}/tasks` — HTTP 链路（同网部署）。
pub async fn dispatch_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_code): Path<String>,
    Json(payload): Json<TaskDispatchRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    authorize(&state, &headers)?;
    let meta = ControlMeta::from_headers(&headers, payload.request_id.clone());
    ensure_operator_access(
        &state,
        meta.operator,
        meta.operator_admin,
        device_code.trim(),
    )
    .await?;
    let data = apply_task(&state, &meta, &device_code, &payload).await?;
    Ok(ApiResponse::ok(data))
}

/// `GET /api/zentai/devices/{device_id}/runtime` — HTTP 链路（同网部署）。
pub async fn device_runtime(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_code): Path<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    authorize(&state, &headers)?;
    let data = runtime_snapshot(&state, &device_code).await?;
    Ok(ApiResponse::ok(data))
}
