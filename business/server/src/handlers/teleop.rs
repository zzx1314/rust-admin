//! 远程接管与遥控
//!
//! 遥控直接驱动机器狗，误操作代价高，所以这里有一道**接管态**闸门：
//!
//! ```text
//! 无人接管 ──take-over──► 已接管（只允许同一个 holder 发遥控）
//!     ▲                        │
//!     └──release / 超时 / 断连──┘
//! ```
//!
//! 例外是**急停**：任何状态下都放行，不受接管态约束。
//!
//! 接管态落库（`devices.teleop_holder` / `teleop_at`），不用内存，
//! 这样多实例部署或服务重启后不会留下「幽灵接管」。

use crate::app::AppState;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use crate::device::gateway;
use crate::domain::models::{Device, TeleopRequest};
use axum::Json;
use axum::extract::{Path, State};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tracing::{info, warn};

/// 接管超时（秒）。超过这个时间没有任何遥控指令，接管自动失效。
const TELEOP_IDLE_TIMEOUT_SECS: i64 = 120;

/// 强制接管时等待客户端回报 `1204` 结果的上限。
///
/// 客户端自己最多等 3s（`take_control` 20 × 150ms），留 3s 给 WS 往返 / 4G 抖动。
/// 老客户端不回 `command_result` 时也只会多等这一下，不会把 HTTP 请求拖死。
const TAKEOVER_RESULT_TIMEOUT: Duration = Duration::from_secs(6);

/// 接管请求号：`requestId` 是「设备回执」与「这次接管」唯一的关联键。
static TAKEOVER_SEQ: AtomicU64 = AtomicU64::new(0);

fn takeover_request_id(device_id: &str) -> String {
    format!(
        "teleop-{device_id}-{}-{}",
        chrono::Local::now().timestamp_millis(),
        TAKEOVER_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 本体是否正在移动（`1315 motion_status`：`walk` / `crawl` / `crawl_walk`）。
///
/// 只在「正在走」时给强制接管补急停：抢 RoamerX owner 的瞬间狗还按上一帧速度走，
/// 是最危险的情况（残留任务 / 遥控器正压着时常见）。
fn is_moving(motion_status: Option<&str>) -> bool {
    matches!(motion_status, Some("walk" | "crawl" | "crawl_walk"))
}

/// 本体动作指令（走智航 1302）
///
/// `id` 是下发给本体的动作机码（不是 1302 的 `cmd` 码值，码值在设备客户端
/// `client/src/zhpro/teleop.rs::BodyCommand` 里按协议文档映射），`label` 用于审计
/// 日志与前端提示。
///
/// 协议 1302 的枚举里没有「位姿复位」，所以不再对外暴露这个动作
/// （以前下发的字符串 `reset_pose` 本体根本不认）。
const BODY_ACTIONS: [(&str, &str); 13] = [
    ("stand_up", "站立"),
    ("lie_down", "卧倒"),
    // 1302 cmd=13：锁定（驻车）。2026-12-23 `.236` 实测：1315 回读 `motion_status=locked`，
    // `estop.software` 不变（不是急停）；解锁走「站立」（cmd=10）
    ("lock", "锁定"),
    // 1302 cmd=19：步态行走（1315 报 `gait`）。实测「站立」已能解锁，本命令备用
    ("gait_walk", "步态行走"),
    ("emergency_stop", "急停"),
    // 1302 cmd=1：清 `estop.software`。软件急停没解除时，本体会把运动/导航指令全部拒掉，
    // 而现场（X30-Pro）没有物理急停按钮，只能靠这条命令解除。
    ("clear_emergency_stop", "解除急停"),
    ("light_on", "开灯"),
    ("light_off", "关灯"),
    // 模式切换（1302 cmd 60/61/62）：1304 摇杆的 lx/ly 只在通用模式下生效，
    // 设备卡在原地模式时用它们手动纠正；接管时客户端也会自动切通用模式。
    ("generic_mode", "通用模式"),
    ("in_place_mode", "原地模式"),
    ("navigation_mode", "导航模式"),
    // 1302 cmd=110/111：避障开关。感知降级（12608 相机无图 / 13382 检测延迟）时，
    // 规划器会一直报「无有效绕障轨迹，终点附近有障碍物，等待中（13380）」
    ("avoid_on", "避障开启"),
    ("avoid_off", "避障关闭"),
];

/// 允许通过 `/command` 下发的业务指令
const BUSINESS_COMMANDS: [&str; 15] = [
    "开始巡检",
    "暂停任务",
    "继续任务",
    "召回充电",
    "同步地图",
    "重新定位",
    "远程接管",
    "释放接管",
    // 「下发地图」：把中台编辑后的地图包写回本体并重新载图（见 handlers::maps::apply_push_map）
    "下发地图",
    // 「本体重连」：让设备客户端退出并由 systemd 重建到本体的连接。
    // 它是运维手段（链路/会话半死时用），不改本体任何状态。
    "本体重连",
    // 「重启算法服务」：在运控机 `.1` 上 `robot-launch restart dog_task`。
    // 「强制接管也拿不回控制权」时的最后一步（密码 ssh，见 body_restart）。
    "重启算法服务",
    // 「同步媒体」：把板端 `/media/media-data/picture` 里的航点 AI 存证图
    // 逐张回传中台「媒体资源」（见 handlers::media::ingest_media）。
    // 参数（`pictureDir` / `frames`）由中台按「参数配置」页组装，这里原样透传给客户端。
    "同步媒体",
    // 「呼叫」/「停止呼叫」：任务详情页的人工喊话（平台 → 客户端 → 板端 `/api/speak/call`）。
    // 参数 `text` / `loop` / `seconds` 由 `handlers::tasks::call_task` 组装；
    // 它不属于任何计划，不去重（同一句话可以再喊一遍）。
    "呼叫",
    "停止呼叫",
    // 「回传录像」：把板端 `RECORD_DIR` 里攒着的巡检录像按需回传平台
    // （2026-11-25 起录像**不再自动回传**，任务终态/客户端启动都只留在板端）。
    // 与「同步媒体」同一套进度/结论回执（`command_progress` / `command_result`）。
    "回传录像",
];

fn invalid(message: impl Into<String>) -> AppError {
    AppError::BadRequest(message.into())
}

/// 接管人标识
///
/// 鉴权中间件没有把用户名透传到 handler，这里退化为设备维度标识，
/// 但必须和 `/devices/{id}/command` 的「远程接管」写成同一个值，
/// 否则两边会互相判定为「已被他人接管」。
pub(crate) fn operator_id(device: &Device) -> String {
    format!("operator@{}", device.device_id)
}

/// 解析当前登录人，作为接管 holder
async fn current_operator(state: &AppState, device: &Device) -> String {
    // 业务服务的鉴权中间件已把 token 校验前置，这里取不到用户名时退化为设备维度标识，
    // 保证「同一台设备同一时间只有一个接管者」这条不变量成立。
    let _ = state;
    operator_id(device)
}

/// 本体健康门禁：与客户端 `RobotState::motion_block_reason` 对齐。
///
/// 纯模拟设备没有本体，跳过这层校验（前端联调用）。
///
/// `allow_ctrl_preempt` 专门对应「遥控器关了但本体还在报 `ctrl_source = 3`」：
/// 运维确认遥控器已断电后可强制接管（`teleop_force`），这里放行这一条门禁，
/// 其余（离线 / `sdk_node` / 急停）一条不少。
pub(crate) fn ensure_ready(device: &Device) -> Result<(), AppError> {
    ensure_ready_with(device, device.teleop_force)
}

fn ensure_ready_with(device: &Device, allow_ctrl_preempt: bool) -> Result<(), AppError> {
    if device.status == "离线" {
        return Err(invalid("设备离线，无法远程控制"));
    }
    if device.run_mode.as_deref() == Some("sim") {
        return Ok(());
    }
    if !device.body_online {
        return Err(invalid(
            "本体未连接（body_online=false，1315 状态超时），无法远程控制",
        ));
    }
    if device.sdk_node_available == Some(false) {
        return Err(invalid(
            "本体 SDK 节点未就绪（sdk_node=false），请等待初始化或重启本体算法节点",
        ));
    }
    if device.estop_software == Some(true) {
        return Err(invalid("本体软件急停已触发，请先点「解除急停」"));
    }
    if device.ctrl_source == 3 && !allow_ctrl_preempt {
        return Err(invalid(
            "本体控制权不在平台（1315 ctrl_source=3）：可能是物理遥控器 / 第三方 App，\
             也可能是本体内部残留任务占着导航能力。确认遥控器已断电后可用「强制接管」\
             只放行摇杆；若是本体残留任务，任务/导航类指令请先在官方 App 取消任务，\
             或到运控机 .1 执行 robot-launch restart dog_task（不动 motion_control，腿不掉力）",
        ));
    }
    Ok(())
}

fn ensure_holding(device: &Device, operator: &str) -> Result<(), AppError> {
    ensure_ready(device)?;
    let Some(holder) = device.teleop_holder.as_deref() else {
        return Err(invalid("尚未接管，请先点击「远程接管」"));
    };
    if holder != operator {
        return Err(invalid(format!("设备已被 {holder} 接管，请先释放")));
    }
    if is_teleop_expired(device) {
        return Err(invalid("接管已超时，请重新接管"));
    }
    Ok(())
}

/// 判断接管是否已超时（`teleop_at` 距今超过阈值）
///
/// 外部（如任务下发）也要判断接管态，不能让「接管中」的设备去跑自动任务。
pub(crate) fn teleop_expired(at: Option<&str>) -> bool {
    let Some(at) = at else {
        return true;
    };
    match parse_time(at) {
        Some(at_secs) => now_secs() - at_secs > TELEOP_IDLE_TIMEOUT_SECS,
        // 时间解析不了就当作已超时，宁可让用户重新接管也不放开控制
        None => true,
    }
}

fn is_teleop_expired(device: &Device) -> bool {
    let Some(at) = device.teleop_at.as_deref() else {
        return true;
    };
    match parse_time(at) {
        Some(at_secs) => now_secs() - at_secs > TELEOP_IDLE_TIMEOUT_SECS,
        // 时间解析不了就当作已超时，宁可让用户重新接管也不放开控制
        None => true,
    }
}

fn now_secs() -> i64 {
    // 统一走 db::now() 的字符串形态，避免两套时间来源
    parse_time(&now()).unwrap_or(0)
}

/// 解析 `YYYY-MM-DD HH:MM:SS` 形态的时间戳为秒
fn parse_time(text: &str) -> Option<i64> {
    use chrono::{NaiveDateTime, TimeZone, Utc};
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok()?;
    let local = chrono::Local.from_local_datetime(&naive).single()?;
    Some(local.with_timezone(&Utc).timestamp())
}

async fn load_device(state: &AppState, id: i64) -> Result<Device, AppError> {
    let sql = format!("{} WHERE d.id = ?1", super::devices::DEVICE_SELECT);
    sqlx::query_as::<_, Device>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("设备不存在".to_string()))
}

async fn write_teleop(
    state: &AppState,
    id: i64,
    holder: Option<&str>,
    force: bool,
) -> Result<(), AppError> {
    let stamp = now();
    sqlx::query(
        "UPDATE devices SET teleop_holder = ?1, teleop_at = ?2, teleop_force = ?3 WHERE id = ?4",
    )
    .bind(holder)
    .bind(holder.map(|_| stamp.clone()))
    .bind(if holder.is_some() && force { 1 } else { 0 })
    .bind(id)
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn log_event(
    state: &AppState,
    device: &Device,
    title: String,
    description: String,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('teleop', ?1, ?2, ?3, NULL, ?4)",
    )
    .bind(title)
    .bind(description)
    .bind(device.id)
    .bind(now())
    .execute(&state.db)
    .await?;
    Ok(())
}

/// POST /api/devices/{id}/teleop/take —— 接管
///
/// 可选 body `{"force": true}`：遥控器断电后本体仍报 `ctrl_source = 3` 时，
/// 运维二次确认后可强制接管（落库 `teleop_force`，并告知客户端跳过这条门禁）。
///
/// 强制接管是「一键」的，但要能说清到底成没成：
///
/// 1. 本体还在走（`motion_status = walk/crawl_walk`）时先补一脚急停——
///    否则抢控制权的瞬间狗会按上一帧速度继续跑。急停是**锁定**的，
///    停着的时候不发（不然接管完还得先点「解除急停」）；
/// 2. 下发带 `requestId` 的「远程接管」，等客户端回报 `1204` 的真实结果：
///    `bodyControl.ok=false` + `owner` 就是「本体没把控制权交出来」，
///    比只回一个 `wsDelivered=true` 有用得多。
pub async fn take_over(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Option<Json<serde_json::Value>>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let device = load_device(&state, id).await?;
    let force = body
        .as_ref()
        .and_then(|Json(value)| value.get("force"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    // 接管同样要求本体健康：sdk_node 未就绪时拿到 1204 也动不了，
    // 提前给出可读原因，避免页面上“已接管但摇杆没反应”。
    ensure_ready_with(&device, device.teleop_force || force)?;
    let operator = current_operator(&state, &device).await;

    if let Some(holder) = device.teleop_holder.as_deref()
        && holder != operator
        && !is_teleop_expired(&device)
    {
        return Err(invalid(format!("设备已被 {holder} 接管")));
    }

    // 只在真的越过了 `ctrl_source = 3` 时才保留强制标记；常规路径必须清零，
    // 否则一次强制接管会让这台设备以后永久免疫遥控器抢占检测。
    let force = force && device.ctrl_source == 3;

    // 强制接管的安全前置：本体在走就先急停。
    let stop_first = force && is_moving(device.motion_status.as_deref());
    if stop_first {
        let stopped = gateway::send_command_to_device(
            &state.device_connections,
            &device.device_id,
            "急停",
            Some(json!({ "action": "emergency_stop" })),
        )
        .await;
        log_event(
            &state,
            &device,
            "强制接管前自动急停".to_string(),
            format!(
                "本体 motion_status={} 仍在移动，已先下发急停（1302 cmd=0，wsDelivered={stopped}）。\
                 急停在固件上是锁定的：摇杆前请先「解除急停」；若本体卡在残留任务，\
                 下一次下发会按本体内上报的任务号自动清理（清不掉请在官方 App 里取消）",
                device.motion_status.as_deref().unwrap_or("unknown")
            ),
        )
        .await?;
    }

    write_teleop(&state, id, Some(&operator), force).await?;
    log_event(
        &state,
        &device,
        format!("{} 接管 {}", operator, device.device_id),
        if force {
            format!(
                "远程接管已建立（强制接管：本体仍报 ctrl_source={}，已跳过遥控器抢占门禁）",
                device.ctrl_source
            )
        } else {
            "远程接管已建立，可下发摇杆与动作指令".to_string()
        },
    )
    .await?;

    // 通知客户端让本体交出控制权；`force` 让客户端也跳过 ctrl_source 门禁，
    // 否则 1304 摇杆会被客户端的门禁拦下（服务端放行也没用）。
    //
    // `requestId` 必须登记在发送**之前**：客户端的回执可能比登记先到。
    let request_id = takeover_request_id(&device.device_id);
    let result_rx = gateway::expect_command_result(&state.command_results, &request_id).await;
    let delivered = gateway::send_command_to_device(
        &state.device_connections,
        &device.device_id,
        "远程接管",
        Some(json!({
            "operator": operator,
            "force": force,
            "requestId": request_id,
        })),
    )
    .await;
    if !delivered {
        gateway::cancel_command_result(&state.command_results, &request_id).await;
    }

    // 只有真送进设备连接才等回执；设备离线时 `wsDelivered=false` 已经说明问题。
    let (body_control, body_control_error) = if delivered {
        match gateway::wait_command_result(
            &state.command_results,
            &request_id,
            result_rx,
            TAKEOVER_RESULT_TIMEOUT,
        )
        .await
        {
            Ok(result) => {
                let control = result
                    .data
                    .as_ref()
                    .and_then(|data| data.get("bodyControl"));
                if !result.ok {
                    warn!(
                        "device {} 远程接管未取得本体控制权: {}",
                        device.device_id, result.message
                    );
                    log_event(
                        &state,
                        &device,
                        "远程接管未取得本体控制权".to_string(),
                        format!(
                            "{}{}。若本体仍报 ctrl_source=3 / 13897 capability busy，\
                             请先取消本体残留任务或到 .1 执行 robot-launch restart dog_task",
                            result.message,
                            control
                                .and_then(|control| control.get("owner"))
                                .map(|owner| format!("（当前 owner={owner}）"))
                                .unwrap_or_default()
                        ),
                    )
                    .await?;
                }
                (
                    Some(json!({
                        "ok": result.ok,
                        "message": result.message,
                        "owner": control.and_then(|control| control.get("owner")).cloned(),
                        "status": control.and_then(|control| control.get("status")).cloned(),
                    })),
                    None,
                )
            }
            Err(error) => {
                warn!(
                    "device {} 远程接管未回报 1204 结果: {error}",
                    device.device_id
                );
                (None, Some(error))
            }
        }
    } else {
        (None, None)
    };

    info!(
        "device {} teleop taken over by {} (force={force}, stopFirst={stop_first}, \
         bodyControl={body_control:?})",
        device.device_id, operator
    );
    Ok(ApiResponse::ok(json!({
        "deviceId": device.device_id,
        "holder": operator,
        "expiresInSec": TELEOP_IDLE_TIMEOUT_SECS,
        "wsDelivered": delivered,
        "forced": force,
        "ctrlSource": device.ctrl_source,
        "stoppedFirst": stop_first,
        // `null` 表示设备没有回报（老客户端 / 超时），看 `bodyControlError`
        "bodyControl": body_control,
        "bodyControlError": body_control_error,
    })))
}

/// POST /api/devices/{id}/teleop/release —— 释放接管
pub async fn release(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let device = load_device(&state, id).await?;
    let operator = current_operator(&state, &device).await;
    if device.teleop_holder.is_none() {
        return Ok(ApiResponse::ok(json!({
            "deviceId": device.device_id,
            "released": false,
            "note": "设备当前无人接管",
        })));
    }

    write_teleop(&state, id, None, false).await?;
    log_event(
        &state,
        &device,
        format!("{} 释放 {}", operator, device.device_id),
        "远程接管已释放".to_string(),
    )
    .await?;

    // 释放时先补一帧停车，避免摇杆还压着时设备继续动
    let _ = gateway::send_teleop_to_device(
        &state.device_connections,
        &device.device_id,
        &TeleopRequest {
            forward: 0.0,
            strafe: 0.0,
            turn: 0.0,
            speed: None,
        },
    )
    .await;
    let delivered = gateway::send_command_to_device(
        &state.device_connections,
        &device.device_id,
        "释放接管",
        None,
    )
    .await;

    info!(
        "device {} teleop released by {}",
        device.device_id, operator
    );
    Ok(ApiResponse::ok(json!({
        "deviceId": device.device_id,
        "released": true,
        "wsDelivered": delivered,
    })))
}

/// POST /api/devices/{id}/teleop/ping —— 保活，刷新接管时间
pub async fn keepalive(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let device = load_device(&state, id).await?;
    let operator = current_operator(&state, &device).await;
    ensure_holding(&device, &operator)?;
    // 保活只刷新时间，保留原有的强制接管标记（否则强制接管会在 2 分钟后自动失效）
    write_teleop(&state, id, Some(&operator), device.teleop_force).await?;
    Ok(ApiResponse::ok(json!({
        "deviceId": device.device_id,
        "expiresInSec": TELEOP_IDLE_TIMEOUT_SECS,
    })))
}

/// POST /api/devices/{id}/teleop —— 下发摇杆
pub async fn send_teleop(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(payload): Json<TeleopRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let device = load_device(&state, id).await?;
    let operator = current_operator(&state, &device).await;
    ensure_holding(&device, &operator)?;

    let axes = payload.clamped();
    write_teleop(&state, id, Some(&operator), device.teleop_force).await?;

    let delivered =
        gateway::send_teleop_to_device(&state.device_connections, &device.device_id, &axes).await;

    if !delivered {
        warn!("device {} not connected, teleop dropped", device.device_id);
    }

    Ok(ApiResponse::ok(json!({
        "deviceId": device.device_id,
        "forward": axes.forward,
        "strafe": axes.strafe,
        "turn": axes.turn,
        "speed": axes.speed_ratio(),
        "stopped": axes.is_stop(),
        "wsDelivered": delivered,
    })))
}

/// 1302 的「急停 / 解除急停」在固件上**没有 1303 回执**，只能靠 1315 的
/// `estop.software` 回读确认。
///
/// 现场踩过：点「解除急停」平台回 `wsDelivered=true`（命令确实进了设备连接），
/// 本体却一直报 `estop.software=true`，页面继续拦遥控与任务，看起来像按钮没反应。
/// 所以下发后开一个后台校验：窗口内回读到的值不是期望值，就落一条告警 + 事件。
const ESTOP_VERIFY_TIMEOUT_SECS: u64 = 20;

/// 急停回读校验：每秒看一眼 `devices.estop_software`，直到到期望值或超时。
///
/// `expect_engaged = true` 对应「急停」，`false` 对应「解除急停」。
/// 用后台任务而不是同步等待：设备心跳是 10s 一次，同步等 20s 会把 HTTP 请求拖死。
fn spawn_estop_readback_check(
    db: sqlx::SqlitePool,
    device_pk: i64,
    device_code: String,
    expect_engaged: bool,
) {
    tokio::spawn(async move {
        let label = if expect_engaged {
            "急停"
        } else {
            "解除急停"
        };
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(ESTOP_VERIFY_TIMEOUT_SECS);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let current: Option<Option<i64>> =
                sqlx::query_scalar("SELECT estop_software FROM devices WHERE id = ?1")
                    .bind(device_pk)
                    .fetch_optional(&db)
                    .await
                    .ok()
                    .flatten();
            // 设备被删 / 库已关闭：没有可校验的对象，安静退出
            let Some(current) = current else { return };
            if let Some(value) = current
                && (value != 0) == expect_engaged
            {
                info!(
                    "设备 {device_code}「{label}」回读确认: estop.software={}",
                    value != 0
                );
                return;
            }
            if std::time::Instant::now() < deadline {
                continue;
            }

            let expect = if expect_engaged { "true" } else { "false" };
            match current {
                // 客户端还没上报这个字段（老客户端）：没法校验，只留日志
                None => info!(
                    "设备 {device_code}「{label}」回读超时：客户端未上报 estop_software，无法校验"
                ),
                Some(value) => {
                    warn!(
                        "设备 {device_code}「{label}」已下发，但 {ESTOP_VERIFY_TIMEOUT_SECS}s 内\
                         本体回读仍是 estop.software={}（期望 {expect}）：1302 可能没被执行",
                        value != 0
                    );
                    let timestamp = now();
                    let content = format!(
                        "设备 {device_code}「{label}」已送达设备连接，但 {ESTOP_VERIFY_TIMEOUT_SECS} 秒内\
                         本体回读没有变成 estop.software={expect}（仍为 {}）：1302 没有被执行。\
                         急停位锁在 .1 的 dog_task 里：请先到运控机 .1 执行 \
                         `robot-launch restart dog_task`（不动 motion_control，腿不掉力；\
                         现场 2026-11-14 实测 20 秒内恢复）；无效再按 deploy/robodog-body.md §4.5 \
                         停栈、清 /dev/shm 重起，或整机重启",
                        value != 0
                    );
                    let _ = sqlx::query(
                        "INSERT INTO alerts (alert_code, level, content, device_id, park_id,
                            status, occurred_at, created_at)
                         VALUES (?1, '警告', ?2, ?3,
                            (SELECT park_id FROM devices WHERE id = ?3), '未处理', ?4, ?4)",
                    )
                    .bind(format!(
                        "AL-ESTOP-{}-{}",
                        device_code,
                        chrono::Local::now().format("%Y%m%d%H%M%S")
                    ))
                    .bind(&content)
                    .bind(device_pk)
                    .bind(&timestamp)
                    .execute(&db)
                    .await;
                    let _ = sqlx::query(
                        "INSERT INTO task_events (event_type, title, description, device_id,
                            task_id, created_at)
                         VALUES ('device_event', '本体动作未生效', ?1, ?2, NULL, ?3)",
                    )
                    .bind(&content)
                    .bind(device_pk)
                    .bind(&timestamp)
                    .execute(&db)
                    .await;
                    return;
                }
            }
        }
    });
}

/// POST /api/devices/{id}/action —— 本体动作（站立/卧倒/急停/灯光/复位）
///
/// 急停是唯一不要求接管态的动作。
pub async fn send_action(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let action = payload["action"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("缺少 action 字段"))?;

    let device = load_device(&state, id).await?;
    let (code, label) = BODY_ACTIONS
        .iter()
        .find(|(code, _)| *code == action)
        .copied()
        .ok_or_else(|| invalid(format!("不支持的动作 {action}")))?;

    // 恢复类动作不受接管态约束：
    // - 急停：任何人在任何状态下都该能停车；
    // - 解除急停 / 避障开关：接管会把本体切到 1302 cmd=60 通用（手动）模式，
    //   而手动模式下 `5000` 会被回 13897，所以这几个按钮必须能在非接管态点。
    if !matches!(
        code,
        "emergency_stop" | "clear_emergency_stop" | "avoid_on" | "avoid_off"
    ) {
        let operator = current_operator(&state, &device).await;
        ensure_holding(&device, &operator)?;
    }

    let delivered = gateway::send_command_to_device(
        &state.device_connections,
        &device.device_id,
        label,
        Some(json!({ "action": code })),
    )
    .await;

    log_event(
        &state,
        &device,
        format!("{} 下发动作：{label}", device.device_id),
        format!("wsDelivered={delivered}"),
    )
    .await?;

    // 急停 / 解除急停没有 1303 回执，下发完开一个回读校验，把「平台说成功、本体没动」
    // 这种情况变成一条告警，而不是让运维自己盯控制源 / 急停字段猜。
    if delivered {
        let expect_engaged = match code {
            "emergency_stop" => Some(true),
            "clear_emergency_stop" => Some(false),
            _ => None,
        };
        if let Some(expect_engaged) = expect_engaged {
            spawn_estop_readback_check(
                state.db.clone(),
                id,
                device.device_id.clone(),
                expect_engaged,
            );
        }
    }

    let mut body = json!({
        "deviceId": device.device_id,
        "action": code,
        "label": label,
        "wsDelivered": delivered,
    });
    if matches!(code, "emergency_stop" | "clear_emergency_stop") {
        // 前端据此提示「已下发，20 秒内自动校验本体回读」，而不是直接报成功
        body["verify"] = json!({
            "field": "estopSoftware",
            "expect": code == "emergency_stop",
            "timeoutSec": ESTOP_VERIFY_TIMEOUT_SECS,
        });
    }

    Ok(ApiResponse::ok(body))
}

/// 校验并规整业务指令名，供 `/command` 复用
pub fn normalize_command(command: &str) -> Result<&'static str, AppError> {
    BUSINESS_COMMANDS
        .iter()
        .find(|known| **known == command)
        .copied()
        .ok_or_else(|| invalid(format!("不支持的指令 {command}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device_with(holder: Option<&str>, at: Option<&str>) -> Device {
        Device {
            id: 1,
            device_id: "RD-001".to_string(),
            model: None,
            park_id: None,
            park_name: None,
            zone_id: None,
            zone_name: None,
            status: "在线待命".to_string(),
            battery: 80,
            signal: 0,
            signal_source: None,
            temperature: 30.0,
            runtime_minutes: 0,
            odometer: 0.0,
            position: None,
            heading: None,
            current_task_name: None,
            last_heartbeat: None,
            firmware: None,
            device_ip: None,
            teleop_holder: holder.map(str::to_string),
            teleop_at: at.map(str::to_string),
            teleop_force: false,
            body_online: true,
            run_mode: None,
            charging: false,
            robot_mode: None,
            loc_status: 255,
            active_map_id: None,
            map_version_id: None,
            ctrl_source: 0,
            ctrl_owner: None,
            ctrl_preempt: false,
            motion_status: None,
            estop_software: None,
            sdk_node_available: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn rejects_when_not_taken_over() {
        let device = device_with(None, None);
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    #[test]
    fn rejects_offline_device() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.status = "离线".to_string();
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    #[test]
    fn rejects_other_holder() {
        let device = device_with(Some("someone-else"), Some(&now()));
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    #[test]
    fn accepts_fresh_holder() {
        let device = device_with(Some("operator@RD-001"), Some(&now()));
        assert!(ensure_holding(&device, "operator@RD-001").is_ok());
    }

    #[test]
    fn rejects_when_body_offline() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.body_online = false;
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    #[test]
    fn rejects_when_sdk_node_not_ready() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.sdk_node_available = Some(false);
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    #[test]
    fn rejects_when_software_estop_active() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.estop_software = Some(true);
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    #[test]
    fn rejects_when_control_seized_by_remote() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.ctrl_source = 3;
        assert!(ensure_holding(&device, "operator@RD-001").is_err());
    }

    /// 遥控器断电、本体还报 `ctrl_source = 3` 时，强制接管必须能放行摇杆
    #[test]
    fn force_takeover_bypasses_remote_preempt() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.ctrl_source = 3;
        device.teleop_force = true;
        assert!(ensure_holding(&device, "operator@RD-001").is_ok());
    }

    /// 强制接管只能跳过 ctrl_source，其余健康门禁必须照旧生效
    #[test]
    fn force_takeover_still_checks_other_gates() {
        let mut device = device_with(Some("operator@RD-001"), Some(&now()));
        device.ctrl_source = 3;
        device.teleop_force = true;

        let mut estop = device.clone();
        estop.estop_software = Some(true);
        assert!(ensure_holding(&estop, "operator@RD-001").is_err());

        let mut offline = device.clone();
        offline.body_online = false;
        assert!(ensure_holding(&offline, "operator@RD-001").is_err());

        let mut no_sdk = device.clone();
        no_sdk.sdk_node_available = Some(false);
        assert!(ensure_holding(&no_sdk, "operator@RD-001").is_err());
    }

    /// 只有「本体正在走」才补急停：`1315 motion_status` 的移动态。
    ///
    /// 急停在固件上是锁定的（`estop.software=true`，要 1302 cmd=1 才解除），
    /// 停着的时候自动发会把「本来能动的接管」变成「还得先点解除急停」。
    #[test]
    fn only_moving_bodies_need_a_safety_stop() {
        for moving in ["walk", "crawl", "crawl_walk"] {
            assert!(is_moving(Some(moving)), "{moving} 应算移动");
        }
        for still in ["stand_up", "balance_stand", "lie_down", "unknown"] {
            assert!(!is_moving(Some(still)), "{still} 不该自动急停");
        }
        assert!(!is_moving(None), "没上报运动状态时也不要自动急停");
    }

    /// 接管请求号必须唯一：同一台设备连续两次强制接管不能共用一个 `requestId`
    #[test]
    fn takeover_request_ids_are_unique() {
        let first = takeover_request_id("RD-001");
        let second = takeover_request_id("RD-001");
        assert_ne!(first, second);
        assert!(first.starts_with("teleop-RD-001-"));
    }

    #[test]
    fn clamps_axes_into_range() {
        let req = TeleopRequest {
            forward: 3.0,
            strafe: -9.0,
            turn: 0.5,
            speed: Some(5.0),
        }
        .clamped();
        assert_eq!(req.forward, 1.0);
        assert_eq!(req.strafe, -1.0);
        assert_eq!(req.turn, 0.5);
        assert_eq!(req.speed_ratio(), 1.0);
    }

    #[test]
    fn speed_defaults_and_floor() {
        let slow = TeleopRequest {
            forward: 0.0,
            strafe: 0.0,
            turn: 0.0,
            speed: Some(0.0),
        };
        assert_eq!(slow.speed_ratio(), 0.1);
        let default = TeleopRequest {
            forward: 1.0,
            strafe: 0.0,
            turn: 0.0,
            speed: None,
        };
        assert_eq!(default.speed_ratio(), 1.0);
    }

    #[test]
    fn detects_stop() {
        assert!(
            TeleopRequest {
                forward: 0.0,
                strafe: 0.0,
                turn: 0.0,
                speed: None,
            }
            .is_stop()
        );
        assert!(
            !TeleopRequest {
                forward: 0.1,
                strafe: 0.0,
                turn: 0.0,
                speed: None,
            }
            .is_stop()
        );
    }

    #[test]
    fn rejects_unknown_business_command() {
        assert!(normalize_command("起飞").is_err());
        assert_eq!(normalize_command("开始巡检").unwrap(), "开始巡检");
    }

    /// 录像不再自动回传（2026-11-25）：平台必须能下发「回传录像」，
    /// 否则板端攺的 mp4 永远上不来（任务终态/客户端启动都不再上传）。
    #[test]
    fn allows_record_sync_command_only_by_its_canonical_name() {
        assert_eq!(normalize_command("回传录像").unwrap(), "回传录像");
        assert!(normalize_command("回传视频").is_err());
        assert!(normalize_command("同步录像").is_err());
    }

    /// 协议 1302 里没有「位姿复位」，这个动作不应该再被受理
    #[test]
    fn drops_unsupported_body_action() {
        assert!(!BODY_ACTIONS.iter().any(|(code, _)| *code == "reset_pose"));
        assert!(BODY_ACTIONS.iter().any(|(code, _)| *code == "stand_up"));
    }

    /// `1302 cmd=13` 锁定 / `cmd=19` 步态行走：协议枚举里有，先做成手动按钮供现场实测
    #[test]
    fn exposes_lock_action() {
        assert!(BODY_ACTIONS.contains(&("lock", "锁定")));
        assert!(BODY_ACTIONS.contains(&("gait_walk", "步态行走")));
    }
}
