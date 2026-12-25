//! 业务服务下行消息处理：按消息类型分发到各业务分支。

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::ai_patrol::AiStart;
use crate::actions::lights::PointLights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::media::agent_relay;
use crate::media::phone_relay::PhoneRelay;
use crate::net::wire::WsMessage;
use crate::task::report::clear_teleop_blocked;
use crate::task::report::notify_teleop_blocked;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::RouteRunner;
use crate::zhpro::teleop::SharedTeleop;
use agent_relay::AgentRelay;
use robodog_device_client::core::config::Config;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::debug;
use tracing::error;
use tracing::info;
use tracing::warn;

mod command;
mod control;
mod task;

pub(crate) use task::BUSY_MARKER;

/// `task_dispatch` 的串行化门闩
///
/// 下发链路可能要走 `4030` 全量重定位（10~60s）：如果内联在业务 WS 的主读循环
/// 里 `await`，那段时间平台下发的心跳、摇杆、取消 / 暂停全部排在队列里（心跳超时
/// 90s，不会误判离线，但「点了取消要等这轮重定位跑完」现场很难解释）。
/// 所以下发本身抛到后台，但**两条下发不能交叉**（快速点两次「开始执行」会各发一条
/// `5000`，后一条被回 13897，还会互相顶替），用一把全局锁串起来。
///
/// 下发途中的「取消」由 `RobotState::cancel_while_dispatching` 兜住（后台下发里
/// `local_runner` 还是上一轮或空，`Control::Cancel` 会丢）。
fn dispatch_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 「长任务」指令：在 4G 上要跑几十秒到几分钟的那几条。
///
/// 共同点：要下载 / 上传几十 MB、或写本体文件 + 重新载图（4030 单次上限 60s）。
/// 以前它们都内联在业务 WS 主读循环里 `await`：这期间心跳停发（平台 90s 判离线）、
/// 平台下发的后续指令全排在 WS 缓冲里等着。2026-12-14 `.236` 现场就是这么坏的：
/// 「同步地图」连跑三轮（14:28~14:38）把 5 条「下发地图」攒到一起，等主循环回来
/// 逐条处理时，先发出去的那几条在业务平台的回执等待早已超时，中台只看到
/// 「地图已送达设备，但未能确认执行结果：60 秒内未回报」。
fn is_long_command(command: &str) -> bool {
    matches!(command, "下发地图" | "同步地图" | "同步媒体")
}

/// 长任务串行门闩：同一时刻只允许一条长任务。
///
/// 不排队（`try_lock`）：三条「同步地图」排队跑下去既占满 4G 上行，又会让后来的
/// 请求拿到过期的结果；直接回「上一条还在执行」让人稍后重试更清楚。
fn long_command_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 处理业务服务下发消息
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_server_message(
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
    ai: &Arc<AiPatrol>,
    lights: &Arc<PointLights>,
    recorder: &Arc<Recorder>,
    speaker: &Arc<Speaker>,
    photographer: &Arc<Photographer>,
    thermal: &Arc<Thermal>,
    relay: &Arc<AgentRelay>,
    phone_relay: &Arc<PhoneRelay>,
) {
    match msg.msg_type.as_str() {
        "register_ack" => {
            if msg.payload["success"].as_bool().unwrap_or(false) {
                // 服务端在注册回执里下发设备绑定的园区；没绑也能用，只是地图会先不归属园区
                let park_id = msg.payload["parkId"].as_i64();
                *config.bound_park_id.lock().await = park_id;
                match park_id {
                    Some(park_id) => info!("设备注册成功: {}（园区 {park_id}）", config.device_id),
                    None => info!(
                        "设备注册成功: {}（未绑定园区：地图会先入库为设备地图，创建园区时再挑图绑定）",
                        config.device_id
                    ),
                }
                // 平台在回执里告诉「这台设备应该载哪张图」。客户端启动时手上可能
                // 没有任何目标（第一次装 / 留痕被清），看门狗就不知道该载哪张、只能干等
                // 第一次派单；有了这条，启动自检当场就能把图载好。
                let map_id = msg.payload["mapId"].as_str().unwrap_or_default();
                let map_dir = msg.payload["mapDir"].as_str().unwrap_or_default();
                if !map_id.trim().is_empty() || !map_dir.trim().is_empty() {
                    match state.lock().await.adopt_locate_target(map_id, map_dir) {
                        Some(target) => info!(
                            "平台下发定位目标图: {target}（mapId={map_id}）：定位看门狗会按它做启动自检"
                        ),
                        None => debug!("定位目标图已是 {map_id}/{map_dir} 或正在跑任务，不改目标"),
                    }
                }
                // 注册成功后立刻打个招呼：本机 Agent 真的连得上，平台才会把背包页的
                // 请求（模型目录 / 运行态 / AI 启停）转到这条连接上
                relay.announce(out_tx).await;
            } else {
                error!(
                    "设备注册失败: {}",
                    msg.payload["message"].as_str().unwrap_or("未知错误")
                );
            }
        }

        // ── 网页对讲（平台 ⇄ 浏览器音频，经本进程当「板端 UDP 对端」）──
        // 平台在浏览器连上 `/api/devices/{id}/audio/ws` 时下发 start；浏览器关页 / 断网 /
        // 被接管时下发 stop。音频帧双向都是 `phone_audio`（base64 的裸 PCM）。
        "phone_stream" => {
            let action = msg.payload["action"].as_str().unwrap_or("");
            match action {
                "start" if !config.ai_enabled => {
                    // 总开关（`--no-ai`）= 不代调板端 Agent：说清楚为什么连不上，
                    // 别让页面一直停在「等待板端接通」
                    crate::net::wire::send(
                        out_tx,
                        "phone_stream",
                        serde_json::json!({
                            "state": "error",
                            "error": "网页对讲已关闭（客户端 --no-ai / ROBODOG_AI_ENABLED=0）",
                        }),
                    )
                    .await;
                }
                "start" => {
                    // 重复 start（平台重连 / 页面刷新）不重建 socket，否则正在说话的那路会被掐断
                    let already = phone_relay.active().await;
                    match phone_relay.start().await {
                        Ok(local_port) => {
                            if already {
                                info!("对讲：已在通话中（本机 UDP {local_port}），忽略重复 start");
                            }
                            crate::net::wire::send(
                                out_tx,
                                "phone_stream",
                                serde_json::json!({
                                    "state": "started",
                                    "localPort": local_port,
                                    "codec": "pcm16",
                                    "rate": 16000,
                                }),
                            )
                            .await;
                        }
                        Err(error) => {
                            warn!("对讲：启动失败（{error}）");
                            crate::net::wire::send(
                                out_tx,
                                "phone_stream",
                                serde_json::json!({ "state": "error", "error": error }),
                            )
                            .await;
                        }
                    }
                }
                "stop" => {
                    let reason = msg.payload["reason"]
                        .as_str()
                        .unwrap_or("平台挂断")
                        .to_string();
                    phone_relay.stop(&reason).await;
                    crate::net::wire::send(
                        out_tx,
                        "phone_stream",
                        serde_json::json!({ "state": "stopped", "reason": reason }),
                    )
                    .await;
                }
                other => warn!("对讲：未知动作 {other}"),
            }
        }
        "phone_audio" => {
            let data = msg.payload["data"].as_str().unwrap_or("");
            if let Err(error) = phone_relay.push_uplink(data).await {
                warn!("对讲：上行音频被丢弃（{error}）");
            }
        }

        // 心跳回执：服务端在这里同步「强制接管」标记（客户端重启后本地标记会丢，
        // 不同步的话摇杆又会被 `ctrl_source = 3` 门禁拦下）
        "heartbeat_ack" => {
            if let Some(force) = msg.payload["teleopForce"].as_bool() {
                let mut guard = state.lock().await;
                if guard.teleop_force != force {
                    guard.teleop_force = force;
                    if force {
                        warn!("平台处于强制接管态：暂时忽略 ctrl_source 抢占门禁");
                    } else {
                        info!("平台已退出强制接管态：恢复遥控器抢占检测");
                    }
                }
            }
        }

        // 航点 AI 识别：平台已经按路线里的动作算好场景/类别/阈值/窗口秒数，
        // 这里只管在本机启停板端 Agent 并回传检出（服务端够不到板端 Agent）
        "ai_start" => match AiStart::from_value(&msg.payload) {
            Some(start) => ai.start(out_tx, start).await,
            None => warn!("ai_start 载荷缺少 windowId，忽略: {}", msg.payload),
        },

        // 背包页的请求（模型目录 / 运行态 / AI 启停）：本机代调 Agent 后回 agent_result
        "agent_request" => relay.on_request(out_tx, &msg.payload).await,

        // 平台关窗（任务终态 / 暂停 / 取消 / 已离开航点）：窗口任务自己停 Agent 并回报 ai_end。
        // 新平台会带 `scope` / `windowId`：只收那一个窗口（见 `stop_from_platform`），
        // 老平台不带就按 reason 认「已离开航点」= 航点窗口。
        "ai_stop" => {
            let reason = msg.payload["reason"].as_str().unwrap_or("平台关闭窗口");
            ai.stop_from_platform(
                reason,
                msg.payload["scope"].as_str(),
                msg.payload["windowId"].as_str(),
            )
            .await;
        }

        // 证据图已经进了企业微信群：删掉板端这一轮的存证
        // （`detect_jobs/<计划>/pt<航点>/` 里的画框 JPG + result.json）
        "ai_cleanup" => {
            let plan_id = msg.payload["planId"].as_str().unwrap_or("");
            let point_index = msg.payload["pointIndex"].as_i64().unwrap_or(-1);
            let reason = msg.payload["reason"].as_str().unwrap_or("平台已推送证据图");
            ai.cleanup_evidence(plan_id, point_index, reason).await;
        }

        // 事件回执：客户端发的 event 由服务端落库后回 ack，不需要额外处理
        "event_ack" => {}

        // 指令结果回执：业务平台确认收到 `command_result`，不需要额外处理
        "command_result_ack" => {}

        // 进度上报的逐条回执：客户端已经在本地合流上报，不需要逐条处理，
        // 也不能当「未处理的消息类型」打 WARN（任务执行时每 5s 一条会刷爆日志）
        "task_progress_ack" => {}

        "park_binding" => {
            // 控制台绑定 / 解绑园区后实时下发，无需重连
            let park_id = msg.payload["parkId"].as_i64();
            *config.bound_park_id.lock().await = park_id;
            match park_id {
                Some(park_id) => info!(
                    "园区绑定已更新: parkId={park_id} {}",
                    msg.payload["parkName"].as_str().unwrap_or("")
                ),
                None => warn!("园区绑定已解除，地图会先入库为设备地图，创建园区时再挑图绑定"),
            }
        }

        "task_dispatch" => {
            // 抛到后台：主读循环要能继续处理心跳 / 摇杆 / 平台的取消暂停，
            // 不能陪着重定位干等（见 [`dispatch_gate`]）
            //
            // 下发编号在**消息到达时**就领：后到的同一条任务下发要能立刻把还在
            // 慢段里的旧下发标成「已被顶替」，否则旧那一次的迟到收尾会盖掉新一次
            // （2026-12-16 `TK-1215-38`）。
            let task_code = msg.payload["taskCode"].as_str().unwrap_or("").to_string();
            let dispatch_gen = state.lock().await.next_dispatch_generation(&task_code);
            let config = config.clone();
            let out_tx = out_tx.clone();
            let state = state.clone();
            let active = active.clone();
            let zhpro = zhpro.clone();
            let local_runner = local_runner.clone();
            let local_mapping = local_mapping.clone();
            let ai = ai.clone();
            let lights = lights.clone();
            let recorder = recorder.clone();
            let speaker = speaker.clone();
            let photographer = photographer.clone();
            let thermal = thermal.clone();
            tokio::spawn(async move {
                let _gate = dispatch_gate().lock().await;
                task::dispatch(
                    &config,
                    msg,
                    &out_tx,
                    &state,
                    &active,
                    &zhpro,
                    &local_runner,
                    &local_mapping,
                    &ai,
                    &lights,
                    &recorder,
                    &speaker,
                    &photographer,
                    &thermal,
                    dispatch_gen,
                )
                .await
            });
        }

        "task_control" => {
            control::apply(
                msg,
                out_tx,
                state,
                active,
                local_runner,
                local_mapping,
                zhpro,
                ai,
                lights,
                recorder,
                speaker,
                photographer,
                thermal,
            )
            .await
        }

        "command" => {
            // 「下发地图」/「同步地图」/「同步媒体」要跑几十秒到几分钟：抛到后台，
            // 主读循环继续处理心跳 / 摇杆 / 取消暂停（否则平台会判离线、后续指令
            // 攒在 WS 缓冲里等它跑完，回执早就超时了 —— 见 [`is_long_command`]）。
            // 其余指令（急停 / 接管 / 本体动作）仍然内联，现场点一下要立刻生效。
            let command = msg.payload["command"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if is_long_command(&command) {
                let Ok(permit) = long_command_gate().try_lock() else {
                    warn!("指令 {command} 被拒绝: 上一条长任务还在执行");
                    command::finish_command(
                        out_tx,
                        &msg,
                        &command,
                        Err("上一条长任务（下发地图 / 同步地图 / 同步媒体）还在执行（4G 上传下载 / \
                             写本体文件），请等它结束后再试"
                            .to_string()),
                    )
                    .await;
                    return;
                };
                let config = config.clone();
                let out_tx = out_tx.clone();
                let state = state.clone();
                let active = active.clone();
                let zhpro = zhpro.clone();
                let local_runner = local_runner.clone();
                let local_mapping = local_mapping.clone();
                let teleop = teleop.clone();
                let body_reconnect = body_reconnect.clone();
                let recorder = recorder.clone();
                tokio::spawn(async move {
                    // 门闩跟着任务走：任务结束（含 panic）才释放
                    let _permit = permit;
                    command::handle(
                        &config,
                        msg,
                        &out_tx,
                        &state,
                        &active,
                        &zhpro,
                        &local_runner,
                        &local_mapping,
                        &teleop,
                        &body_reconnect,
                        &recorder,
                    )
                    .await;
                });
                return;
            }
            command::handle(
                config,
                msg,
                out_tx,
                state,
                active,
                zhpro,
                local_runner,
                local_mapping,
                teleop,
                body_reconnect,
                recorder,
            )
            .await
        }

        // 本体链路断开前客户端会上报一帧 `teleop_state`（holder=false），服务端回这个 ack；
        // 只是确认收到，不需要处理
        "teleop_state_ack" => {}

        "teleop" => {
            let Some(client) = zhpro.clone() else {
                return;
            };
            // 官方 App 的 JoystickOutboundGate：只有 ready + RoamerX 才放 1304。
            // 不满足时先补一帧停车，避免最后一帧非零摇杆继续生效。
            let teleop_block = {
                let guard = state.lock().await;
                let allow_preempt = guard.teleop_force;
                guard.motion_block_reason_with(true, allow_preempt)
            };
            if let Some(reason) = teleop_block {
                crate::zhpro::teleop::send_stop(&client).await;
                notify_teleop_blocked(state, out_tx, &reason).await;
                return;
            }
            // 门禁通过：清掉上次拒绝原因，下一次拒绝立刻重新上报
            clear_teleop_blocked(state).await;
            if let Err(e) = crate::zhpro::teleop::handle_teleop(&client, teleop, &msg.payload).await
            {
                warn!("遥控摇杆处理失败: {e}");
                notify_teleop_blocked(state, out_tx, &format!("接管失败：{e}")).await;
            }
        }

        "error" => {
            error!(
                "业务服务返回错误: {}",
                msg.payload["message"].as_str().unwrap_or("未知错误")
            );
        }

        // 服务端链路保活探针：WS 层已用 Ping/Pong 维持连接，这里忽略载荷
        "ping" => {}

        other => warn!("未处理的消息类型: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::is_long_command;

    /// 只有「几十秒到几分钟」的那几条才走后台 + 串行门闩。
    ///
    /// 急停 / 接管 / 本体动作仍然内联（现场点一下必须立刻生效）；「回传录像」
    /// 在更前面自己的分支里已经 `tokio::spawn` 了，不需要在这里再抛一次。
    #[test]
    fn long_commands_are_the_ones_that_take_minutes() {
        for command in ["下发地图", "同步地图", "同步媒体"] {
            assert!(is_long_command(command), "{command} 应该后台执行");
        }
        for command in [
            "开始巡检",
            "暂停任务",
            "继续任务",
            "解除急停",
            "远程接管",
            "释放接管",
            "呼叫",
            "回传录像",
        ] {
            assert!(!is_long_command(command), "{command} 不应被延后处理");
        }
    }
}
