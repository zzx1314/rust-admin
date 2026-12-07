//! 远程指令：本体动作、地图操作与媒体同步。
//!
//! 指令按「要不要碰本体」分成三组，[`handle`] 里就是这三段的顺序：
//!
//! 1. **门禁之前**（[`reconnect`] / [`restart`] / [`call`] / [`sync_media`] /
//!    [`upload_recordings`]）：本体关机、链路断着、客户端正在重连时现场也要能用；
//! 2. **门禁之后、遥控分流之前**（[`sync_maps`]）：要连本体（走它的文件服务），
//!    但一个字节都不动底盘；
//! 3. **本体指令**（[`body_command`]）：ready / 急停 / 控制权 / 姿态门禁 →
//!    teleop 分流 → 任务与地图指令。
//!
//! 每个子模块的 `run(..)` 只收它真正要用的那几个依赖：别再为了「统一」把十一个
//! 依赖一路传下去（那样每个分支都看不出它到底碰了谁）。

use crate::actions::record::Recorder;
use crate::net::wire::DeviceEventPayload;
use crate::net::wire::WsMessage;
use crate::net::wire::send;
use crate::net::wire::send_command_result;
use crate::net::wire::send_command_result_with;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::RouteRunner;
use crate::zhpro::teleop::SharedTeleop;
use robodog_device_client::core::config::Config;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::info;
use tracing::warn;

mod body_command;
mod call;
mod gate;
mod locate;
mod push_map;
mod reconnect;
mod restart;
mod sync_maps;
mod sync_media;
mod upload_recordings;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle(
    config: &Config,
    msg: WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    active: &Shared<Option<ActiveTask>>,
    zhpro: &Option<Arc<ZhProClient>>,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
    local_mapping: &Shared<Option<Arc<MappingSession>>>,
    teleop: &SharedTeleop,
    body_reconnect: &mpsc::Sender<()>,
    recorder: &Arc<Recorder>,
) {
    let command = msg.payload["command"].as_str().unwrap_or("unknown");
    info!("收到远程指令: {command}");

    // ── 门禁之前：不碰本体（或能在本体断链时自救）的指令 ──
    //
    // 「本体重连」：进程内重建 control/bulkdata，不退出进程、业务 WebSocket 不断。
    // 本体已经断链（`zhpro` 为空）时正是它最该能用的时候。
    if command == "本体重连" {
        reconnect::run(out_tx, active, zhpro, local_mapping, teleop, body_reconnect).await;
        return;
    }
    // 「重启算法服务」：强制接管也拿不回控制权时的最后一步——在运控机 .1 上执行
    // `robot-launch restart dog_task`。本体卡死时 `zhpro` 可能还连着、但状态不可信，
    // 所以同样放在门禁之前。
    if command == "重启算法服务" {
        restart::run(config, &msg, out_tx, local_runner).await;
        return;
    }
    // 「呼叫」/「停止呼叫」：只跟同机的板端 Agent 说话，不碰本体。
    if matches!(command, "呼叫" | "停止呼叫") {
        call::run(config, &msg, out_tx, command).await;
        return;
    }
    // 「同步媒体」/「回传录像」：只动板子自己的磁盘与上行网络，不碰本体。
    if command == "同步媒体" {
        sync_media::run(config, &msg, out_tx, command).await;
        return;
    }
    if command == "回传录像" {
        upload_recordings::run(recorder, msg, out_tx).await;
        return;
    }

    // ── ready 门禁（对齐官方 App）：恢复类动作放行，运动 / 任务类先过门禁 ──
    if let Some(reason) = gate::blocked(&msg, state).await {
        warn!("指令 {command} 被拒绝: {reason}");
        // 门禁拒绝也必须回执，否则平台只能等到超时才知道没执行
        send_command_result(out_tx, &msg, command, &Err(reason.clone())).await;
        send_error_event(out_tx, format!("指令 {command} 被拒绝: {reason}")).await;
        return;
    }

    let Some(client) = zhpro.clone() else {
        warn!("未连接本体，忽略远程指令");
        send_command_result(
            out_tx,
            &msg,
            command,
            &Err("本体未连接（客户端正在重连或本体离线），指令未执行".to_string()),
        )
        .await;
        return;
    };

    // 「同步地图」：长任务（4012 拉列表 → 逐张从本体文件服务吞包 → 回传中台），
    // 要连本体但不动底盘；自己发 `command_progress` / `command_result` 回写中台审计。
    if command == "同步地图" {
        sync_maps::run(config, &msg, out_tx, &client).await;
        return;
    }

    // ── 本体指令：遥控类先交给 teleop 分流，其余是任务与地图指令 ──
    let result = match command {
        "下发地图" => {
            push_map::run(
                config,
                &client,
                &msg,
                out_tx,
                state,
                local_runner,
                local_mapping,
            )
            .await
        }
        _ => body_command::run(&client, &msg, command, state, local_runner, teleop).await,
    };
    // 「远程接管」额外带上 1204 的原文：平台要能区分「拿到控制权（owner=17）」与
    // 「本体拒绝了（status_code + 当前 owner）」，而不是只看到一句超时。
    let extra = body_command::result_extra(command, &msg, &client).await;
    send_command_result_with(out_tx, &msg, command, &result, extra).await;
    log_outcome(out_tx, command, &result).await;
}

/// 指令结果的统一收尾：先按 `requestId` 回执（平台据此把审计从 pending 推进到结论），
/// 再落一条本地日志；失败额外发一条设备事件，控制台才看得到「点了没反应」的原因。
///
/// 「呼叫 / 电话」这类**不碰本体**的指令直接用它，避免每个分支抄一遍这段。
pub(super) async fn finish_command(
    out_tx: &mpsc::Sender<WsMessage>,
    msg: &WsMessage,
    command: &str,
    result: Result<String, String>,
) {
    send_command_result(out_tx, msg, command, &result).await;
    log_outcome(out_tx, command, &result).await;
}

/// 只记日志 / 失败事件（回执已经按各自需要的 `extra` 发过了）
pub(super) async fn log_outcome(
    out_tx: &mpsc::Sender<WsMessage>,
    command: &str,
    result: &Result<String, String>,
) {
    match result {
        Ok(note) => info!("指令 {command} 执行: {note}"),
        Err(error) => send_error_event(out_tx, format!("指令 {command} 执行失败: {error}")).await,
    }
}

/// 设备事件：`event_type` 是 `info` / `warn` / `error` 之一
/// （控制台设备抽屉与中台审计都读它，纯日志平台看不到）
pub(super) async fn send_event(
    out_tx: &mpsc::Sender<WsMessage>,
    event_type: &str,
    message: String,
) {
    let event = DeviceEventPayload {
        event_type: event_type.to_string(),
        message,
        data: None,
    };
    send(
        out_tx,
        "event",
        serde_json::to_value(event).unwrap_or_default(),
    )
    .await;
}

/// 成功也要留一条设备事件：平台审计只知道「已下发」，真正做成了什么要看这里
pub(super) async fn send_info_event(out_tx: &mpsc::Sender<WsMessage>, message: String) {
    send_event(out_tx, "info", message).await;
}

/// 失败事件 + 一句 WARN：现场排查先看日志，控制台再看事件流
pub(super) async fn send_error_event(out_tx: &mpsc::Sender<WsMessage>, message: String) {
    warn!("{message}");
    send_event(out_tx, "error", message).await;
}
