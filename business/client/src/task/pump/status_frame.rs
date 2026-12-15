//! 一帧 5009 快照的翻译：记账（[`record_snapshot`]）与业务进度 / 动作收口
//! （[`handle_status_frame`]）。

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::ai_patrol::ai_points_at;
use crate::actions::ai_patrol::is_arrival_stage;
use crate::actions::ai_patrol::is_point_stage;
use crate::actions::lights::PointLights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::net::wire::DeviceEventPayload;
use crate::net::wire::TaskProgressPayload;
use crate::net::wire::WsMessage;
use crate::net::wire::send;
use crate::task::report::ProgressReporter;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::status::StatusFrame;
use crate::zhpro::status::TaskMonitor;
use crate::zhpro::status::TaskSnapshot;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::sync::mpsc;

use tracing::info;

/// 把 5009 快照翻译成业务侧进度
/// 终态任务的收尾请求：本体还占着导航能力时，由 pump 在后台补 `5002` 并等 idle。
///
/// 不能在这里同步做：`5002 + 等 idle` 最长 15s，卡在 5009 处理链路上会让 1315
/// 心跳一起停摆（平台会把设备判离线）。所以只返回「要清谁」，由 [`spawn_zhpro_pump`]
/// 抛到后台任务里执行。
pub(crate) struct TerminalCleanup {
    pub(crate) task_id: String,
    pub(crate) task_state: String,
}

/// 一帧 5009 快照的记账：快照时刻、本体是否空闲、以及「载图留痕」的恢复。
///
/// 三个下游都靠它：`body::locate::ensure_localized` / `RouteRunner::wait_body_idle`
/// 用「最近一帧」代替「再等一帧」，`RobotState::seed_active_map` 用 `boot_id` 认回
/// 「本体载的还是上次那张图」（客户端重启后跳过无谓的全量重定位）。
///
/// 返回 `Some(地图)` = 本次把 `active_map` 恢复了（调用方打一行 info）。
pub(crate) async fn record_snapshot(
    state: &Shared<RobotState>,
    frame: &StatusFrame,
) -> Option<String> {
    // 与 `wait_body_idle` 同一判据：`task_state=idle` 且没有 current / pending
    let idle =
        frame.robot_task_state == "idle" && frame.current.is_none() && frame.pending.is_none();
    // 本体上挂着的那条任务（空闲时没有）：给「本体忙」拒单文案用，现场一眼看得出
    // 是谁占着导航能力（可能是**已删计划**留下的孤儿任务）。
    let body_task = frame
        .current
        .as_ref()
        .or(frame.pending.as_ref())
        .map(|task| (task.task_id.clone(), task.name.clone()));
    let mut guard = state.lock().await;
    guard.on_status_snapshot(idle, &frame.boot_id, frame.loc_status, body_task)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_status_frame(
    frame: &StatusFrame,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    active: &Shared<Option<ActiveTask>>,
    monitor: &Arc<Mutex<TaskMonitor>>,
    reporter: &mut ProgressReporter,
    ai: &Arc<AiPatrol>,
    lights: &Arc<PointLights>,
    recorder: &Arc<Recorder>,
    speaker: &Arc<Speaker>,
    photographer: &Arc<Photographer>,
    thermal: &Arc<Thermal>,
) -> Option<TerminalCleanup> {
    // 文档 §2.6.10 第 5 条：即时终态可能已经在 `current_task` 里被回收，只留在
    // `recent_terminal_tasks` 里（最多 3 条 / 约 30s）。两处都要识别，否则
    // 「已建链但终态帧丢了/断开重连期间到终态」时业务侧永远收不到终态，
    // 只能等看门狗把一条成功的任务判成「异常」。
    //
    // **只跟随已经用 5001 的 `task_id` 绑定过的那条任务**。以前 `nav_task_id` 为空时
    // 用 `task.task_type == "patrol"` 兜底，于是「刚下发、5000 还没回」的那几帧会把
    // `recent_terminal_tasks` 里上一轮的终态当成这条新任务的终态上报：
    // 平台立刻显示「已完成」，而狗还没起步；之后 runner 再报「执行中」也会被服务端
    // 的「终态不可回退」挡掉（`handle_task_progress`），整条任务在平台上就废了。
    // 5009 一定在 5001 之后才可能带这条任务，所以不需要任何兜底匹配。
    let bound_id = {
        let guard = active.lock().await;
        guard.as_ref().and_then(|a| a.nav_task_id.clone())
    };
    let bound_id = bound_id?;
    // `task_for` 依次查 current_task / pending_task / recent_terminal_tasks。
    // **pending_task 必须认**：文档 §2.6.10 里它是「已受理但等待旧任务停稳 / 资源释放」，
    // 这时底盘还没被驱动（尾巴灯还是非任务色），只查 current_task 会让平台完全
    // 看不到「任务卡在排队」，一直以为执行中。
    let task = frame.task_for(&bound_id).cloned()?;
    if task.task_id != bound_id {
        return None;
    }
    let pending = frame
        .current
        .as_ref()
        .is_none_or(|current| current.task_id != task.task_id)
        && frame
            .pending
            .as_ref()
            .is_some_and(|pending| pending.task_id == task.task_id);
    if pending {
        info!(
            "5009 任务在 pending_task（已受理、等旧任务停稳/资源释放，底盘未驱动）: id={} \
             name={} stage={} task_state={}",
            task.task_id, task.name, task.stage, frame.robot_task_state
        );
    }

    // 终态上报幂等：同一条任务同一个 lifecycle 只报一次。
    // 后面每一帧心跳都会带同一个终态（current_task 一次 + recent_terminal_tasks 多次），
    // 不去重就是每 500ms 往业务库推一条「已完成」。
    if task.is_terminal() && !monitor.lock().await.take_terminal(&task) {
        return None;
    }

    // 断点续跑：本体路径里只有断点之后的航点，`detail_index` 是**本轮**下标；
    // 导航模式（`5000 kind=2`）更细一层：每段是一条独立任务，`detail_index` 是**段内**下标。
    // 本地动作表（AI / 灯光 / 录像 / 播报 / 拍照）与平台侧的 `routeData.points` 都是
    // **原始**下标，这里按 `ActiveTask::route_index` 加回偏移（导航用段起点，
    // 巡检用断点偏移）。不加的话「段内第 0 个目标」会被当成路线 P1——
    // 该拍照的点没拍、该识别的点跑了别的动作表。
    // `index` = 「当前站在哪个航点」（导航模式下行进中就是本段起点）；
    // `leg_from` = 「**从哪个航点出发**」——航段窗口按它查动作表。
    //
    // 两者在导航模式的**段首**不是同一个值：`detail_index` 还是空的时候，
    // `index`（= 段起点）是「要去的地方」，而出发点是它的**上一个**航点；
    // 整条路线的第一段没有上一个 → 不开任何航段窗口。
    // 以前拿 `index` 当出发航点：第一段一发出 5000 就把 `legs[0]`（P1→P2）开起来了，
    // 狗还没到 P1 就开始「航段 1→2」识别，而 P1 的点级窗口到点后又被 `settling`
    // 当成「已离开」关掉——2026-12-02 `TK-1202-28` 现场「只有航段有告警、航点一条都没有」
    // 就是这两条叠出来的。
    let (
        start_index,
        nav_mode,
        nav_final_segment,
        nav_return_trip,
        nav_total,
        nav_offset,
        index,
        arrived,
        leg_from,
        holding_point,
    ) = {
        let guard = active.lock().await;
        match guard.as_ref() {
            Some(active_task) => {
                let index = match task.detail_index {
                    Some(index) => Some(active_task.route_index(index)),
                    None if active_task.nav_mode => Some(active_task.nav_offset),
                    None => None,
                };
                // 「最近**到过**的航点」（上报 `waypointIndex` / `pointIndex` 用）。
                //
                // 导航模式**段首** `detail_index` 还是空，`index`（= 本段目标点）是「要去的那
                // 一点」——**不能当到过上报**：平台把它记进 `tasks.last_waypoint_index`，
                // 于是「前往 P1 途中定位失败」被算成「P1 已经过了」，断点 / 自动重试直接
                // 从 P2 开始，P1 一次都没执行（2026-12-04 `TK-1203-29`：一个航点没跑，时间线
                // 却写着「从 P1 继续」，真正下发时又变成 `startIndex = 1`）。
                // 巡检（`kind=4`）行进中带的就是「刚离开的那个点」，这里对齐它：
                // 段首 = 出发的那个航点；返程段 = 最后一个航点（`nav_offset`）；
                // 整条路线第一段没有上一个 → 不知道（`None`，一个点都还没到过）。
                let arrived = match task.detail_index {
                    Some(index) => Some(active_task.route_index(index)),
                    None if active_task.nav_mode && active_task.nav_return_trip => {
                        Some(active_task.nav_offset)
                    }
                    None if active_task.nav_mode => {
                        (active_task.nav_offset > 0).then(|| active_task.nav_offset - 1)
                    }
                    None => None,
                };
                let leg_from = if !active_task.nav_mode {
                    // 巡检：`detail_index` 就是刚到的那个点，行进即「从它出发」
                    index
                } else if active_task.nav_return_trip {
                    // 返程段：从最后一个航点出发（`returnLeg` 的动作表下标就是它）
                    Some(active_task.nav_offset)
                } else {
                    match task.detail_index {
                        // 段内已经到过某个目标：从它出发
                        Some(_) => index,
                        // 段首：从上一个航点出发；第一段（`nav_offset == 0`）没有上一个
                        None => (active_task.nav_offset > 0).then(|| active_task.nav_offset - 1),
                    }
                };
                (
                    active_task.start_index,
                    active_task.nav_mode,
                    active_task.nav_final_segment,
                    active_task.nav_return_trip,
                    active_task.nav_total,
                    active_task.nav_offset,
                    index,
                    arrived,
                    leg_from,
                    // 停在航点上做作业（导航模式的 `hold_at_point`）：本体收尾期的
                    // `navigation.navigating` 帧不算「离开航点」
                    active_task.holding_point,
                )
            }
            None => (
                0,
                false,
                true,
                false,
                0,
                0,
                task.detail_index,
                task.detail_index,
                task.detail_index,
                false,
            ),
        }
    };
    // 导航模式的「中间段」终态：这一段跑完了，但业务任务还在继续（后面还有段）。
    // 5009 里这时只是本段任务的 `navigation.succeeded/failed`，不能当业务终态处理——
    // 否则会提前关 AI 窗口 / 收灯 / 停录像回传，平台也会把任务翻成「已完成」。
    let segment_end = nav_mode && task.is_terminal() && !nav_final_segment;
    // 中间段**失败 / 被本机取消**（低电中断会先发 5002 停掉当前段）不是「这一段跑完了」：
    // 真正的结论由 runner 以「异常」上报（带失败点 / 低电结论）。这里若照 `segment_end`
    // 继续报，会在时间线里写一条「执行中 · 航段完成」（2026-12-15 TK-1209-36：狗还没到
    // 第一个航点、低电返航时时间线就出现「航段完成」）。
    if segment_end && task.lifecycle != "success" {
        return None;
    }
    // 本机刚补了一对 `5004 → 5006`（起步卡住的看门狗）：接下来那一帧 `lifecycle=paused`
    // 是我们自己发出来的，不能报成「任务已暂停」（现场会以为是谁按了暂停）。
    let auto_nudging = {
        let guard = active.lock().await;
        guard.as_ref().is_some_and(|task| task.auto_nudging())
    };
    // 返程段（回起点）对外一律记成「返航中」，**不能**落到点阶段上：
    // 返程目标是起步位姿（或路线 P1），**不在 `routeData.points` 里**，而平台任务详情
    // 按 `robotStage` + `lastWaypointIndex` 算「航点停留倒计时」——落到
    // `navigation.goal_arrived / settling / succeeded` 就会在回到起点的那几秒显示
    // 「P{N} 剩余 Ns」，看起来像狗又在起点做了一遍作业；事件流也会写成
    // 「已到达航点 / 到达后收尾中 / 前往航点」。
    // 2026-12-14 `TK-1208-34` 现场：10:38:30 回到起点写「已到达航点」，10:38:33 又写
    // 「前往航点」（进度 100%）。返程到达本来就不跑任何航点作业
    // （下面 `if nav_return_trip { return None; }`），所以对外阶段必须是非点阶段。
    // 业务终态那几帧沿用原口径（停在点上 / 段终态 → `goal_arrived`；其余用本体原始阶段）。
    let reported_stage = if nav_return_trip && !task.is_terminal() {
        "patrol.returning".to_string()
    } else if auto_nudging && !task.is_terminal() {
        un_paused_stage(&task.stage)
    } else if segment_end || holding_point {
        "navigation.goal_arrived".to_string()
    } else {
        task.stage.clone()
    };
    // 板端能不能同时识别多个模型（runner 的 `hold_at_point` 据此决定停留时长）
    let ai_parallel = ai.is_parallel().await;
    {
        let mut guard = active.lock().await;
        if let Some(a) = guard.as_mut() {
            a.ai_parallel = ai_parallel;
            // 导航模式的本体任务号由 runner 按段写（`mark_active_nav` / `bind_active_nav_task`），
            // pump 不去改：段与段之间旧任务的终态帧还在 `recent_terminal_tasks` 里，
            // 拿它覆盖会把 5009 的跟随绑回上一段。
            if !a.nav_mode {
                a.nav_task_id = Some(task.task_id.clone());
            }
            // 段终态 / 停在航点上做作业：对外阶段一律记成 `navigation.goal_arrived`。
            // 5s 进度定时器也读这个字段——记成 `navigation.navigating`（本体收尾那串）的话，
            // 平台 `on_progress` 会当成「已离开航点」，把点级 AI 窗口关掉。
            // 返程段例外（`reported_stage` 已经是 `patrol.returning`）：回到起点时
            // `holding_point` 也可能为真，但那里没有航点作业，不能按点阶段报。
            a.stage = Some(reported_stage.clone());
            // 「最近到过的航点」只能用 `arrived`（`index` 在导航模式段首是「要去的那一点」）：
            // 5s 定时摘要把它当 `waypointIndex` 上报，赋值错了一样把平台骗成
            // 「已经离开 P1」。
            a.point_index = arrived;
        }
    }

    // 阶段 → 业务状态
    let (status, mut message) = if auto_nudging && !task.is_terminal() {
        // 起步卡住时本机自动补的「暂停 → 继续」：狗没有停，是那对 `5004` / `5006`
        // 让 5009 冒了一帧 paused。报「已暂停」会让现场以为有人动了这条任务
        // （2026-12-14 `TK-1208-34` 返程段 11:16:20 那条「进度更新 100% · 任务已暂停」）。
        ("执行中", "起步恢复中（本机自动）".to_string())
    } else if segment_end {
        ("执行中", "航段完成".to_string())
    } else if holding_point && !nav_return_trip {
        // 段尾停留期间本体还会发一串 `navigation.navigating`（段任务收尾、狗没走），
        // 以前这里走 `classify_stage` 写成「前往航点」，页面上看起来像停留没停够就走了。
        ("执行中", "航点停留".to_string())
    } else {
        classify_stage(&task)
    };
    // 返程段的消息：光靠 `classify_stage` 会把返程写「前往航点」（本体阶段是
    // `navigation.navigating`）/「已到达航点」，一条 100% 的「前往航点」看不出
    // 狗正在回起点。到位后（`navigation.goal_arrived` / 收尾帧 / runner 置的
    // `holding_point`）写「已返回起步点」——注意收尾那串 `navigation.navigating`
    // 也算到位（`holding_point` 还立着），否则会在「已返回」后面又冒一条「返回中」。
    if status == "执行中" && nav_return_trip {
        message = if holding_point || is_point_stage(&task.stage) {
            "已返回起步点".to_string()
        } else {
            "返回起步点".to_string()
        };
    }
    // 断点续跑时本体的百分比只覆盖**本轮**（切片后的）航点，直接上报会让进度条
    // 在「已完成 3/10 = 30%」和「本轮第 1/7 = 14%」之间来回跳。按偏移换算成
    // 整条路线的百分比，与 5s 定时摘要（`progress_pct(done, total)`）同一口径。
    // 导航模式同理：分母是整条路线（`nav_total`），不能拿段内 `detail_total`。
    let progress = match (arrived, task.detail_total) {
        (Some(absolute), _) if nav_mode && nav_total > 0 => {
            ((absolute + 1) * 100 / nav_total).clamp(0, 100)
        }
        // 导航模式**段首**（`detail_index` 还是空）：本体 5009 的 `progress` 是这一条
        // **独立导航任务**的百分比（每段一条 5000，段内目标数才是分母），不是整条路线。
        // 拿它当业务进度，平台就会在「起点 → P1」这段路上把整条路线按段内进度
        // 一路填满（`TaskLiveMap` 的 `doneCount = progress × 航点数`，看起来就是每个
        // 航点依次完成），到点后 `arrived` 变成 `Some(0)`、进度按 (0+1)/N 掉回 1/N，
        // 又全变回「未完成」（2026-12 现场）。这里只用「本段起点之前的点都跑完了」：
        // `nav_offset` 就是本段**第一个目标**的原始下标。
        (None, _) if nav_mode && nav_total > 0 => {
            (nav_offset.clamp(0, nav_total) * 100 / nav_total).clamp(0, 100)
        }
        (Some(absolute), Some(round_total)) if !nav_mode && start_index > 0 && round_total > 0 => {
            let total = round_total + start_index;
            ((absolute + 1) * 100 / total).clamp(0, 100)
        }
        _ => task
            .progress
            .map(|p| p.round() as i64)
            .or_else(|| arrived.map(|i| (i + 1) * 10))
            .unwrap_or(0),
    };

    // 定位类失败要打标：平台据此按计划级「定位重试」预算自动从断点重新派单。
    // 两个信号任一命中就算定位问题：5009 的定位状态（122 丢失 / 203、210 失败）与
    // 文案（本体原文可能带 localization / 定位）。
    let failure_kind = if status == "异常" {
        let loc_lost = crate::zhpro::route::loc_status_lost(frame.loc_status);
        (loc_lost || crate::zhpro::route::is_localization_failure(&message))
            .then(|| "localization".to_string())
    } else {
        None
    };
    let payload = TaskProgressPayload {
        task_code: {
            let guard = active.lock().await;
            guard
                .as_ref()
                .map(|a| a.task_code.clone())
                .unwrap_or_default()
        },
        status: status.to_string(),
        progress,
        point_index: arrived,
        waypoint_index: arrived,
        message: Some(message),
        failed_index: None,
        // 段终态在平台看来仍是「停在段尾航点」：`navigation.goal_arrived` 是
        // `is_point_stage`，平台据此保留 AI 窗口，等下一段起步（`navigation.navigating`）
        // 再收口；报 `navigation.succeeded` 会让它当场把窗口关掉（数量结论还没出）。
        // 段终态 + 「停在航点上做作业」都报 `navigation.goal_arrived`：
        // 平台按 `is_point_stage` 保留 AI 窗口；报 `navigation.succeeded` /
        // 收尾那串 `navigation.navigating` 会让它当场关窗（数量结论还没出）。
        // 返程段例外：`reported_stage` 是 `patrol.returning`（非点阶段），
        // 平台不会在回到起点时显示上一个航点的停留倒计时。
        stage: Some(reported_stage),
        robot_task_id: Some(task.task_id.clone()),
        total_points: None,
        failure_kind,
    };
    // 每次真正发出去的 payload 都打到日志：现场排查「平台显示的状态与本体不一致」时，
    // 先看这里上报了什么，再去对上面那条 5009 快照行，比猜更直接
    reporter.report(out_tx, &payload, "5009").await;

    // 航点 AI 识别：走到带「AI 识别」动作的航点就本地开识别窗口，终态时关窗。
    // 与服务端版本同一条规则（`patrol.point_arrived` / `patrol.waiting` + 该点有 AI 动作），
    // 只是把「谁去调 Agent」从公网平台换成了同机的客户端。
    // 识别失败只打日志，绝不影响巡检本身。
    if segment_end {
        // 导航模式路线段的终态：狗正停在段尾航点上，客户端还在压节奏
        // （`RouteRunner::hold_at_point`）—— AI / 录像 / 播报 / 灯光 / 拍照都要继续。
        // 下一段一开（`navigation.navigating`）才走「离开航点」收口；
        // 业务终态由 runner 收尾上报（handler 里 finish_* 收口）。
    } else if task.is_terminal() {
        ai.stop("任务终态").await;
        // 任务跑完了（成功 / 失败 / 取消都一样）：整个计划的板端存证都没用了。
        // 只靠「推过图就删这个航点」（`ai_cleanup`）清不干净——数量任务的检出不建单
        // 不推群、一个都没命中的航点只留一份 result.json，它们等不到 `ai_cleanup`。
        let plan_id = active
            .lock()
            .await
            .as_ref()
            .map(|task| task.task_code.clone());
        if let Some(plan_id) = plan_id {
            ai.finish_plan(&plan_id, "任务终态").await;
            // 灯光：跑完 / 失败 / 取消都要收（灯亮着没人管就是白耗电）；
            // `finish_task` 同时把这条任务标成已收尾，迟到的「到点开灯」不许再把灯点亮。
            lights.finish_task(&plan_id, "任务终态").await;
            // 录像：停掉航点 / 全程两路 ffmpeg，并把板端积压的 mp4 回传平台
            // （回传在后台跑，弱网下可能要几分钟；失败的文件留在板端等下一轮）。
            recorder.finish_task(&plan_id, "任务终态").await;
            // 语音播报：循环播报不能跟着狗回家，终态当场收口（板端看门狗只是兜底）。
            speaker.finish_task(&plan_id, "任务终态").await;
            // 航点照片：停拍 + 把板端积压的图回传平台（回传在后台跑，弱网下要几分钟）。
            photographer.finish_task(&plan_id, "任务终态").await;
            // 红外测温：没有积压要回传，只把本轮状态收掉（迟到的到点帧不再测温）
            thermal.finish_task(&plan_id, "任务终态").await;
        } else {
            lights.leave("任务终态").await;
            speaker.finish_task("", "任务终态").await;
            photographer.finish_task("", "任务终态").await;
            thermal.finish_task("", "任务终态").await;
        }
    } else {
        // 计划级自动开灯（`lightFill` / `lightLed`）：**全程开**，不跟航点动作。
        // 一旦 5009 里出现这条任务就开（不等第一个航点），离开航点也不关；
        // 5009 每 500ms 一帧，`PointLights` 按 `(taskCode, PLAN_LIGHT_INDEX)` 去重。
        if let Some(plan) = active.lock().await.as_ref().and_then(|task| {
            task.plan_lights.clone().map(|point| {
                (
                    task.task_code.clone(),
                    point,
                    task.light_night_only,
                    task.light_window.clone(),
                )
            })
        }) {
            let (task_code, point, night_only, window) = plan;
            let lights = lights.clone();
            tokio::spawn(async move {
                lights
                    .point_arrived(&task_code, &point, night_only, window.as_ref())
                    .await;
            });
        }
        if is_arrival_stage(&task.stage) {
            if nav_return_trip {
                // 返程到达起点：位姿 / 进度照报，但**起点航点的作业不重跑**
                // （与巡检 `end_task=1` 一致）。返程段自己的动作（returnLeg 的 AI /
                // 录像 / 播报 / 灯光）在「离开航点」那一帧已经开了，这里不再动。
                return None;
            }
            let current = active.lock().await.clone();
            if let (Some(current), Some(index)) = (current, index) {
                // 语音播报**必须排在到点分支的最前面**（2026-11-25 现场：狗在 P3 停住
                // 5 秒后还在喊）。它只做两件事：把上一段的航段播报收掉（`/api/speak/stop`）、
                // 起本点的航点播报（`/api/speak`），都是本机一次 HTTP POST，毫秒级；
                // 而排在它前面的「可见光拍照」是**同步 ffmpeg 抓图，现场 2.9s**（日志
                // `[photo] 航点 2/dogcam 抓拍 1 张（2.9s）`）—— 顺序反了，停播就晚 3 秒，
                // 加上板端/云端 TTS 把当前句子播完的尾巴，现场听到的就是「停了还在喊」。
                // **串行 await**（不像开灯那样 spawn）：与下面「离开航点停播 / 起步开播」
                // 必须严格有序，否则 stop 可能抢在 start 前面把新播报掐掉。
                // 航点动作的播报现在就播；**从这里出发的航段播报只记账**
                // （`Speaker::point_arrived` 里按 scope 分流），等狗真的起步再播——
                // 到点就播会让停留（AI 识别 / 拍照）先吃掉循环时长。
                speaker.point_arrived(&current.task_code, index).await;
                // 灯光：航点动作 / 计划灯现在开（AI 要亮着灯看，顺序反了前几帧还是黑的）。
                // 开灯放到后台——`POST /api/lights` 里有几次 GPIO shell 调用，不能让
                // 5009 处理链路等它。**航段灯例外**：`point_arrived` 收到 scope=leg 时
                // 只记账不开灯，等狗真的起步（下面「离开航点」）才点亮——到点后这个
                // 航点还要跑 AI 识别 / 拍照 / 停留，亮起来的补光灯会把画面和存证图污染。
                match current.light_at(index) {
                    Some(point) => {
                        let lights = lights.clone();
                        let task_code = current.task_code.clone();
                        let night_only = current.light_night_only;
                        let window = current.light_window.clone();
                        tokio::spawn(async move {
                            lights
                                .point_arrived(&task_code, &point, night_only, window.as_ref())
                                .await;
                        });
                    }
                    // 这个点没配灯：上一个点的灯别继续亮着（狗已经走了）
                    None => lights.leave("到达无灯光动作的航点").await,
                }
                // 航点录像：这个点配了「录像采集」就开录（`Recorder` 自己查路线配置，
                // 同一个点重复调用只起一次），离开航点时由下面那段收口。
                recorder.point_arrived(&current.task_code, index).await;
                // AI 识别必须**最早**开窗：狗在这个点只停「停留时长」那么久，
                // 抓拍（0.5~2s）和播报（asr 拉起可能 2s）排在前面会把可用帧吃掉。
                //
                // 但「到点」不等于「能开始算」：`patrol.point_arrived` 只是位置到了，
                // 本体还要原地转到路线里配的 `heading` 才进 `patrol.waiting`
                // （现场实测恒定 2~3s）。所以到点只让板端**预热**（模型 + 抓帧 +
                // 画框与转身重叠），`mark_settled`（下面的 `waiting` 帧）之后才开始
                // 计数/上报 —— 转身帧既无信息量又易误检（见 `AiPatrol::run_window`）。
                // 一个航点配了几个「AI 识别」就全部交给 `AiPatrol`：它按路线里的顺序
                // 逐个开窗（板端单模型，一窗跑完再开下一窗，见 `AiPatrol::advance`）。
                let points: Vec<_> = ai_points_at(&current.ai_points, index)
                    .into_iter()
                    .cloned()
                    .collect();
                if points.is_empty() {
                    // 这个点没有 AI 动作：上一个点的窗口别继续跑（画面已经变了）
                    ai.stop("到达无 AI 动作的航点").await;
                } else {
                    ai.point_arrived(out_tx, &current.task_code.clone(), &points)
                        .await;
                }
                if task.stage == "patrol.waiting" || task.stage == "navigation.goal_arrived" {
                    // 导航模式没有 `patrol.waiting`：`navigation.goal_arrived` 就表示
                    // 已经到了目标点且停稳（段尾航点会一直停到下一段下发），可以直接开始计数。
                    ai.mark_settled(&current.task_code, index).await;
                }
                // 航点拍照：这个点配了「可见光拍照」就抓一张（同步等：狗可能马上就走）
                photographer.point_arrived(&current.task_code, index).await;
                // 航点红外测温：这个点配了「红外测温」就读一次热成像模组（同步等，
                // 模组没上电最多 3s 超时）；超阈值由平台按 `event(thermal)` 建告警。
                thermal
                    .point_arrived(out_tx, &current.task_code, index)
                    .await;
            }
        } else if is_point_stage(&task.stage) {
            // 已经越过到点阶段（`photographing` / `point_completed`）但没等到
            // `patrol.waiting`：老本体 / `dwell=0` 的航点会这样，说明到点后的
            // 转身、对位已经做完（或者根本不做）—— AI 可以开始计数了。
            let current = active.lock().await.clone();
            if let Some(current) = current
                && let Some(index) = current.point_index
            {
                ai.mark_settled(&current.task_code, index).await;
            }
        } else if !is_point_stage(&task.stage) && !holding_point {
            // 狗真的离开航点了（前往下一点 / 返航 / 别的任务阶段）：窗口时长跟着停留时间走，
            // 收口交给这里，别让相机把路过的东西当成这个点的目标
            // 只收航点窗口：航段窗口就是在这一帧开始的（`leg_started`），
            // 用 `stop` 会把它一起掐掉、并清掉「已请求」让下一帧重复上报。
            ai.leave_point("已离开航点").await;
            // 语音播报同样排在最前面（与到点分支同一个理由）：停掉本点的航点播报、
            // 起步的航段播报开始。它只是本机一两次 HTTP POST，而下面的
            // `recorder.leave_point`（板端 `/api/record/stop` 要等 ffmpeg 写完 moov，
            // 最长 8s）和 `leg_started` 都可能要几百毫秒到几秒 —— 排在后面就是
            // 「狗起步走了，点上那几句还在喊」。
            speaker.leave_point("已离开航点").await;
            // 灯同一个道理：录像/识别已经结束，补光灯没必要一路亮到下一个点。
            // **计划灯除外**：它就是要全程亮着，这里关掉等于「离开第一个点就灭」；
            // **航段灯同理但要反过来看**：到点只记了账、没点亮，离开航点正是它开灯的
            // 时刻（`leave_point` 先把待开的航段灯点着，再按 scope 收航点灯）。
            let plan_lighting = active
                .lock()
                .await
                .as_ref()
                .is_some_and(|task| task.plan_lighting());
            if !plan_lighting {
                // 起步这一帧把两件事一起做（顺序不能反）：
                // 1) `leave_point`：先把到点时记下的航段灯点亮（狗真的起步了），
                //    再按 scope 收航点灯；
                // 2) `keep_alive`：这一段路上没有新的「到点」帧，板端看门狗（默认 900s）
                //    只认最近一次请求 → 按 `LIGHT_REFRESH_AFTER` 原地重发一次
                //    （航点灯已经关了 / 待开的航段灯还没点亮时什么都不发）。
                // **两个都放后台**：`POST /api/lights` 里有 GPIO 写 + `systemctl
                // start/stop`（LED 灯带第一次启动还要 pkill 老进程 + 两次 is-active，
                // 关灯要等 SIGINT 收尾），Agent 不可达时更要等满 5s，不能让 5009
                // 处理链路跟着卡；先后由 `PointLights` 的 gate（FIFO）保证。
                let lights = lights.clone();
                tokio::spawn(async move {
                    lights.leave_point("已离开航点").await;
                    lights.keep_alive().await;
                });
            }
            // 航点录像跟着「离开航点」收口；**航段录像在这里起步**——离开起点航点
            // 才是这一段真正开始（到点时只记了「站在哪个航点」，没开录：
            // 那时狗还在跑这个航点的作业，录下来大半是原地不动）。
            // 本段到下一个航点在 `point_arrived` 里收口。
            //
            // **`pending_task`（已受理、底盘未驱动）不算起步**：那时狗还在排队等上一条
            // 任务停稳 / 资源释放，起录只会录到静止画面，还会和上一条任务的录像
            // 同时写盘 / 抢 CPU。真正驱动起来（成为 `current_task`）之后再起。
            recorder.leave_point("已离开航点").await;
            if !pending
                && let Some(task_code) = active
                    .lock()
                    .await
                    .as_ref()
                    .map(|task| task.task_code.clone())
            {
                recorder.leg_started(&task_code).await;
            }
            // 航段「AI 识别」同样在**起步**这一帧开窗（与录像 / 播报 / 航段灯同一个时机）：
            // 到点不开——那时狗还在跑这个航点的作业（拍照 / 停留），窗口会被白白吃掉。
            // 页面收到的是 `ai_point`（scope=leg），平台据此把窗口绑到「这一段」上，
            // 到达下一个航点 / 终态 / 取消时收口（平台不会再拿「已离开航点」关它）。
            let leg_start = if pending {
                None
            } else {
                let guard = active.lock().await;
                guard.as_ref().and_then(|task| {
                    leg_from.and_then(|index| {
                        let legs: Vec<_> = task
                            .ai_legs
                            .iter()
                            .filter(|leg| leg.index == index)
                            .cloned()
                            .collect();
                        (!legs.is_empty()).then(|| (task.task_code.clone(), legs))
                    })
                })
            };
            if let Some((task_code, legs)) = leg_start {
                ai.leg_started(out_tx, &task_code, &legs).await;
            }
        }
    }

    // 离散事件（去重后只报一次）
    if monitor.lock().await.take_event(&task) {
        let event = DeviceEventPayload {
            event_type: "progress".to_string(),
            message: format!("{}: {}", task.last_event_type, task.stage),
            data: Some(json!({
                "taskId": task.task_id,
                "stage": task.stage,
                // 断点续跑时用加回偏移的原始下标，与事件里的「P{n}」对各
                "index": index,
                "total": task.detail_total,
            })),
        };
        send(
            out_tx,
            "event",
            serde_json::to_value(event).unwrap_or_default(),
        )
        .await;
    }

    // 终态：清空占用（导航中间段不算业务终态，只把导航能力还给下一段）
    if task.is_terminal() {
        // 现场对账最重要的一行：终态时本体到底把导航能力放掉了没有。
        // `task_state` 不是 idle 就是「本体还占着任务/SDK 控制」——下一单 5000 会回
        // 13897 capability busy，尾巴灯也会一直停在任务/SDK 控制色，物理遥控器进不来。
        let body = {
            let st = state.lock().await;
            (
                frame.robot_task_state.clone(),
                st.ctrl_source,
                st.robot_mode.clone(),
            )
        };
        if segment_end {
            // 中间段：**不能**清 `active`（业务任务还在跑，5009 还要继续跟随），
            // 但本体能力要还给下一段（下一段 5000 前 runner 也会等 idle）。
            info!(
                "导航分段完成: {}（本段 task_state={}，业务任务继续）",
                task.task_id,
                if body.0.is_empty() {
                    "—"
                } else {
                    body.0.as_str()
                }
            );
            if !body.0.is_empty() && body.0 != "idle" {
                return Some(TerminalCleanup {
                    task_id: task.task_id.clone(),
                    task_state: body.0.clone(),
                });
            }
            return None;
        }
        let mut guard = active.lock().await;
        if let Some(a) = guard.as_ref() {
            info!(
                "任务 {} [{}] 进入终态: {}（本体 task_state={} ctrl_source={} mode={}）",
                a.task_code,
                a.task_name,
                task.lifecycle,
                if body.0.is_empty() {
                    "—"
                } else {
                    body.0.as_str()
                },
                body.1
                    .map(|source| source.to_string())
                    .unwrap_or_else(|| "—".to_string()),
                body.2.as_deref().unwrap_or("—")
            );
        }
        // 收尾是异步的：期间可能已经换成了新下发的任务。只有 active 还绑着这条任务
        // 的 `task_id` 时才清，否则会把新任务的上下文一起清掉（平台就再看不到进度）。
        let ours = guard
            .as_ref()
            .and_then(|a| a.nav_task_id.as_deref())
            .is_some_and(|id| id == task.task_id);
        if ours {
            *guard = None;
        }
        drop(guard);
        if ours {
            state.lock().await.current_task = None;
        }
        // 本体还占着导航能力（典型是被 5004 暂停过 / 返航刚结束 / 任务被替换）：
        // 交给后台补 5002 再等 idle。不清的话下一条 5000 会被 13897 拒，
        // 狗体也会一直停在「任务 / SDK 控制」状态，物理遥控器接不回来。
        if !body.0.is_empty() && body.0 != "idle" && ours {
            return Some(TerminalCleanup {
                task_id: task.task_id.clone(),
                task_state: body.0.clone(),
            });
        }
    }
    None
}

/// 自动补「暂停 → 继续」那一帧的对外阶段：本体报 `*.paused`，但狗并没有停
/// （`5004` 是本机发的），按「在走」报，别让平台把它当成一次真暂停。
pub(crate) fn un_paused_stage(stage: &str) -> String {
    match stage {
        "navigation.paused" => "navigation.navigating".to_string(),
        "patrol.paused" => "patrol.navigating".to_string(),
        other => other.to_string(),
    }
}

/// 5009 `stage` → 业务任务状态
pub(crate) fn classify_stage(task: &TaskSnapshot) -> (&'static str, String) {
    if task.is_terminal() {
        return match task.lifecycle.as_str() {
            "success" => ("已完成", "任务完成".to_string()),
            "cancelled" => (
                "已暂停",
                task.stop_reason
                    .clone()
                    .unwrap_or_else(|| "任务被取消".to_string()),
            ),
            _ => (
                "异常",
                task.error_message
                    .clone()
                    .or_else(|| task.stop_reason.clone())
                    .unwrap_or_else(|| "任务失败".to_string()),
            ),
        };
    }
    if task.lifecycle == "paused" {
        return ("已暂停", "任务已暂停".to_string());
    }
    let message = match task.stage.as_str() {
        "mapping.preparing" => "建图准备中".to_string(),
        "mapping.running" => "建图中".to_string(),
        "mapping.saving" => "地图保存中".to_string(),
        "navigation.localizing" => "定位中".to_string(),
        "navigation.navigating" | "patrol.navigating" => "前往航点".to_string(),
        "navigation.goal_arrived" => "已到达航点".to_string(),
        // 本体到点后会把这条导航段收到 `succeeded`（`lifecycle` 可能还是 running）：
        // 它是 [`is_point_stage`] 的一员（狗还站在点上做作业），文案必须和
        // `goal_arrived` 同一口径。以前落到下面的 `other => other.to_string()`，
        // 事件流里会出现一行英文「navigation.succeeded」（2026-12-14 `TK-1208-34`）。
        "navigation.succeeded" => "已到达航点".to_string(),
        "navigation.settling" => "到达后收尾中".to_string(),
        "navigation.paused" => "任务已暂停".to_string(),
        "patrol.point_arrived" => "已到达航点".to_string(),
        "patrol.waiting" => "航点停留".to_string(),
        "patrol.photographing" => "拍照采集".to_string(),
        "patrol.point_completed" => "航点作业完成".to_string(),
        "patrol.returning" => "返航中".to_string(),
        "patrol.returning_to_charge" | "return_to_charge.navigating" => "返回充电点".to_string(),
        "patrol.recharging" | "return_to_charge.recharging" | "recharge.charging" => {
            "充电中".to_string()
        }
        other => other.to_string(),
    };
    ("执行中", message)
}
