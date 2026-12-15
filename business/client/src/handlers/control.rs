//! 任务控制：暂停 / 继续 / 取消。

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::lights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::net::wire::WsMessage;
use crate::task::report::report_progress;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::task::state::clear_active_task;
use crate::task::state::clear_active_task_if;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::protocol::T_TASK_CANCEL;
use crate::zhpro::route::Control;
use crate::zhpro::route::RouteRunner;
use lights::PointLights;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::debug;
use tracing::info;
use tracing::warn;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply(
    msg: WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    active: &Shared<Option<ActiveTask>>,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
    local_mapping: &Shared<Option<Arc<MappingSession>>>,
    zhpro: &Option<Arc<ZhProClient>>,
    ai: &Arc<AiPatrol>,
    lights: &Arc<PointLights>,
    recorder: &Arc<Recorder>,
    speaker: &Arc<Speaker>,
    photographer: &Arc<Photographer>,
    thermal: &Arc<Thermal>,
) {
    let action = msg.payload["action"].as_str().unwrap_or("unknown");
    let task_code = msg.payload["taskCode"].as_str().unwrap_or("");
    let reason = msg.payload["reason"].as_str().unwrap_or("");
    info!(
        "任务控制: {task_code} → {action}{}",
        if reason.is_empty() {
            String::new()
        } else {
            format!("（{reason}）")
        }
    );
    let control = match action {
        "pause" => Some(Control::Pause),
        "resume" => Some(Control::Resume),
        "cancel" => Some(Control::Cancel),
        _ => None,
    };
    let Some(control) = control else {
        warn!("未知控制指令: {action}");
        return;
    };
    // 控制指令必须按 taskCode 认领本地任务：平台会对历史任务（停在异常 / 已取消）
    // 补发 cancel，以前不比对就落到当前 `local_runner` 上，把正在跑的返航/巡检
    // 当场 5002 取消（2026-12-15 `TK-1215-38` 返航时收到 `TK-1208-34` 的 cancel）。
    let runner = local_runner.lock().await.clone();
    let runner_task = match &runner {
        Some(runner) => runner.task_code().await,
        None => None,
    };
    let active_task = active
        .lock()
        .await
        .as_ref()
        .map(|task| task.task_code.clone());
    let runner_matches = runner.is_some() && matches_local_task(task_code, runner_task.as_deref());
    let active_matches =
        active_task.is_some() && matches_local_task(task_code, active_task.as_deref());
    if !runner_matches && !active_matches && action != "resume" {
        warn!(
            "任务 {task_code} 不是本地当前任务（运行中：{} / 上下文：{}），忽略 {action} 指令",
            runner_task.as_deref().unwrap_or("无"),
            active_task.as_deref().unwrap_or("无")
        );
    }
    // resume 只对「本地正在跑的任务」有意义：平台用「执行中」触发 resume 时，
    // 如果本地没有对应任务的执行上下文（客户端重启过 / 平台只发了 resume
    // 没发 task_dispatch），回一条假的「执行中」会让平台任务永久卡住。
    if action == "resume" {
        let has_context = active_matches || runner_matches || local_mapping.lock().await.is_some();
        if !has_context {
            warn!("任务 {task_code} 本地没有执行上下文，拒绝 resume");
            report_progress(
                out_tx,
                task_code,
                "异常",
                0,
                Some(
                    "本地没有该任务的执行上下文（任务未下发或客户端已重启），请从控制台重新下发"
                        .to_string(),
                ),
                None,
                None,
                None,
            )
            .await;
            return;
        }
    }
    // 取消：本地有 runner 就由它带走（它用自己手上的本体任务号发 `5002`）；
    // **runner 手上没有本体任务号**时退回平台带下来的那个号（见 [`cancel_body_task`]）：
    //  ① 下发被门禁拒掉时根本不会建 runner；
    //  ② 导航模式在「段与段之间」会 `mark_active_nav` 把 `nav_task_id` 清空，
    //     那一下取消就发不出去了。
    // 两种情况本体上都可能真的挂着一条任务，不补发就没人收得了它。
    let mut runner_nav_task: Option<String> = None;
    if runner_matches && let Some(runner) = runner {
        runner_nav_task = runner.current_nav_task().await;
        if let Err(e) = runner.control(control).await {
            warn!("任务控制失败: {e}");
        }
    }
    if control == Control::Cancel
        && runner_nav_task.is_none()
        && local_mapping.lock().await.is_none()
        && let Some(body_task_id) = cancel_body_task_id(&msg.payload)
        && let Some(client) = zhpro.clone()
    {
        info!("任务 {task_code}：本地没有执行上下文，按平台下发的本体任务号 {body_task_id} 取消");
        let code = task_code.to_string();
        // 收尾要等 5009 回到 idle（最多 `IDLE_WAIT`），不能堵在业务 WS 的主读循环里。
        tokio::spawn(async move { cancel_body_task(&client, &code, &body_task_id).await });
    }
    // 下发是**后台任务**（`handlers::dispatch_gate`）：那一段里 `local_runner` 还是上一轮的
    // 甚至还没有，上面那条 `Control::Cancel` 会落到别人头上。这里记一笔，由下发流程在
    // 「建 runner / 发 5000」之前自己收口（`RobotState::cancel_while_dispatching`）。
    if control == Control::Cancel && state.lock().await.cancel_during_dispatch(task_code) {
        warn!("任务 {task_code}：下发还在进行中，已记下取消（不会再发 5000）");
    }
    // 建图任务的取消走建图会话；航点动作（AI / 灯光 / 录像 / 播报 / 拍照 / 测温）
    // 是**全局单份**状态，只有取消的是「当前这条任务」时才能动——历史任务的
    // 取消指令落到这里会把正在跑的那条任务的识别窗口 / 播报 / 录像一起掐掉。
    let cleanup_matches = if active_task.is_some() {
        active_matches
    } else {
        runner_matches || task_code.is_empty()
    };
    if action == "cancel" && cleanup_matches {
        if let Some(session) = local_mapping.lock().await.take() {
            let saved = session.stop(Duration::from_secs(30)).await;
            match saved {
                Some(s) if s.success => {
                    info!("建图已停止并保存成功");
                }
                Some(s) => warn!("建图停止，保存失败: {}", s.message),
                None => warn!("建图停止，未收到 4001"),
            }
        }
        // 任务取消：识别窗口没有继续的意义（Agent 单路，别占着）
        ai.stop("任务已取消").await;
        // 灯光也是：取消后狗不再跑这条路线，灯必须当场收掉；
        // 同时标成已收尾，防止排队的「到点开灯」在取消后又把灯点亮。
        if task_code.is_empty() {
            lights.leave("任务已取消").await;
        } else {
            lights.finish_task(task_code, "任务已取消").await;
        }
        // 取消也是计划收尾：板端整个计划目录都不需要了（理由同终态那条）
        ai.finish_plan(task_code, "任务已取消").await;
        // 录像同理：取消后不该继续录（ffmpeg 空转到 `-t` 上限只是白占 SSD），
        // 已经录好的那段照样回传 —— 现场常常正是要回看「取消前发生了什么」。
        recorder.finish_task(task_code, "任务已取消").await;
        // 语音播报：取消后不能还在原地喊（循环播报的看门狗只是兜底）。
        speaker.finish_task(task_code, "任务已取消").await;
        // 照片：取消后不再抓拍，已拍到的照样回传（现场正是要回看取消前发生了什么）。
        photographer.finish_task(task_code, "任务已取消").await;
        // 红外测温：取消后不再测温（迟到的到点帧不许再读模组）
        thermal.finish_task(task_code, "任务已取消").await;
        // 只清自己那条：平台可能「先取消旧任务、再下发新任务」，取消的收尾
        // 晚到时把新任务的上下文清掉，平台就再也收不到这条新任务的进度了。
        if task_code.is_empty() {
            clear_active_task(active, state).await;
        } else {
            clear_active_task_if(active, state, task_code).await;
        }
    }
    let status = match control {
        Control::Pause => "已暂停",
        Control::Resume => "执行中",
        Control::Cancel => "异常",
    };
    report_progress(
        out_tx,
        task_code,
        status,
        0,
        Some(format!("任务控制: {action}")),
        None,
        None,
        None,
    )
    .await;
}

/// `task_code` 是不是本地这条任务（`task_code` 为空 = 老平台，按当前任务处理）。
fn matches_local_task(task_code: &str, local: Option<&str>) -> bool {
    if task_code.is_empty() {
        return true;
    }
    local == Some(task_code)
}

/// 平台在 `task_control` 里带下来的本体任务号（`robotTaskId` = `tasks.robot_task_id`）。
///
/// 老平台没有这个字段 → `None`，退回原行为（只有本地 runner 能发 `5002`）。
fn cancel_body_task_id(payload: &serde_json::Value) -> Option<String> {
    payload["robotTaskId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// 本地手上没有本体任务号时（没 runner / runner 在段与段之间把号清空了），
/// 按平台带下来的本体任务号直接 `5002` 收尾。
///
/// 2026-12-08 `TK-1208-34` 现场：任务停在 `paused`，平台点「异常」推来的 cancel 只经
/// `local_runner`，而被门禁拒掉的下发**根本不会建 runner**（`handlers/task/gates.rs`）——
/// 那发取消落到空处，本体上的任务一直占着导航能力，之后每次下发都被拒成
/// 「本体正在执行上一轮任务」，狗一厘米不动；登记簿里也没有它（`5002` 回了 `5003`，
/// 客户端以为收掉了）。
///
/// 所以两件事缺一不可：**发 5002**，并且**以 5009 回到 idle 为准**——回执收下不等于
/// 本体把任务收了（暂停中的任务常常只回 `5003`、任务照旧挂着）。没回到 idle 就登记进
/// [`crate::body::orphan`]，由 60s 节拍继续补发。
async fn cancel_body_task(client: &ZhProClient, task_code: &str, body_task_id: &str) {
    match client
        .call(
            T_TASK_CANCEL,
            serde_json::json!({ "task_id": body_task_id }),
        )
        .await
    {
        Ok(_) => info!(
            "任务 {task_code}：已按平台下发的本体任务号取消 {body_task_id}，等本体释放导航能力"
        ),
        Err(e) if crate::zhpro::route::is_task_not_found(&e) => {
            debug!("任务 {task_code}：本体上已经没有 {body_task_id}（13896），视为已收尾");
            return;
        }
        Err(e) => {
            warn!("任务 {task_code}：取消本体任务 {body_task_id} 失败: {e}（已登记，60s 后补发）");
            crate::body::orphan::remember(body_task_id).await;
            return;
        }
    }
    if !crate::zhpro::route::wait_body_idle(client, crate::zhpro::route::IDLE_WAIT).await {
        warn!(
            "任务 {task_code}：5002 已发出但本体还没回到 idle（{body_task_id} 仍挂在 \
             dog_task 里）：已登记，按 60s 节拍继续补发；长时间不释放需要重启算法服务 \
             （robot-launch restart dog_task）或在官方 App 里取消那条任务"
        );
        crate::body::orphan::remember(body_task_id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只有「取消 + 本地没有执行上下文 + 平台带了本体任务号」才走直发 5002。
    #[test]
    fn only_a_cancel_with_a_platform_body_task_id_is_used() {
        let payload = serde_json::json!({
            "taskCode": "TK-1",
            "action": "cancel",
            "robotTaskId": " body-task-1 ",
        });
        assert_eq!(
            cancel_body_task_id(&payload).as_deref(),
            Some("body-task-1")
        );

        // 老平台没有这个字段 / 空串：不发（否则会拿一个空 id 去撞本体）
        assert!(cancel_body_task_id(&serde_json::json!({ "action": "cancel" })).is_none());
        assert!(
            cancel_body_task_id(&serde_json::json!({ "robotTaskId": "   " })).is_none(),
            "空白任务号不能当任务号用"
        );
    }

    /// 历史任务的 cancel 不能认领到当前正在跑的 runner 上。
    #[test]
    fn control_only_targets_the_task_it_names() {
        assert!(matches_local_task("TK-1215-38", Some("TK-1215-38")));
        assert!(!matches_local_task("TK-1208-34", Some("TK-1215-38")));
        assert!(
            !matches_local_task("TK-1208-34", None),
            "本机没有这条任务时不能把控制落到别人头上"
        );
        assert!(
            matches_local_task("", Some("TK-1215-38")),
            "老平台不带 taskCode 时沿用老口径（当前任务）"
        );
        assert!(matches_local_task("", None));
    }

    /// 平台带下来的本体任务号真的会变成一帧 `5002`（不是只打日志）。
    #[tokio::test]
    async fn the_platform_body_task_id_is_sent_as_a_cancel_frame() {
        let (host, log) =
            crate::body::mock_body::start_with_log(0, Duration::from_millis(50), vec![], true)
                .await
                .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");

        cancel_body_task(&client, "TK-1", "body-task-from-platform").await;

        let events = log.lock().await.clone();
        assert!(
            events
                .iter()
                .any(|event| event == "5002:body-task-from-platform"),
            "必须把平台给的本体任务号原样发出去: {events:?}"
        );
        assert!(
            !crate::body::orphan::is_remembered("body-task-from-platform").await,
            "本体已经 idle，不该留下补发登记"
        );
    }
}
