//! 导航形态（`5000 kind=2`）：按「到点有作业」切段，一段一条导航任务。

use super::super::code::*;
use super::super::failure::*;
use super::super::payload::*;
use super::super::plan::*;
use super::super::stall::*;
use super::super::timeout::*;
use super::super::watch::*;
use super::RouteRunner;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use tracing::{debug, info, warn};

/// 起步位姿最多等这么久（`1401` 现场约 2 Hz；刚重定位收敛时要先过
/// `POSE_READY_SETTLE`(1 s) 的稳定窗，再加一帧正常位姿，通常 1~1.5 s 到）
const DEPARTURE_POSE_WAIT: Duration = Duration::from_millis(2500);
/// 等起步位姿的轮询间隔
const DEPARTURE_POSE_POLL: Duration = Duration::from_millis(100);

/// 到点停留期「溜车」判据：1315 `speed` 模长（m/s）连续这么久就算在滑
///
/// 2026-12-17 `TK-1217-40`：到点停在坡上往下滑了约 2 m。静止时 1315 `speed` 是 0.005
/// 这种噪声，0.15 m/s 能滤掉噪声、又能在滑到 0.5 m 之前抓到。
const SLIP_SPEED_MPS: f64 = 0.15;
/// 连续多少帧 1315 报在动才算溜车（1315 是 1Hz；单帧噪声不算）
const SLIP_FRAMES: u32 = 3;
/// 或：`mile_data` 相对停留起点涨这么多（米）也算溜车（不等速度连续帧）
const SLIP_DISTANCE_METERS: f64 = 0.3;
/// 锁定指令下发失败时的重试间隔（不每 200ms 重发）
const SLIP_LOCK_RETRY: Duration = Duration::from_secs(3);
/// 解锁（`1302 cmd=10` 站立）后等 1315 离开 `locked` 的上限（实测 1s 内 `walk`）
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(10);

impl RouteRunner {
    /// 起步卡住时补一对 `5004` → `5006`：等价现场人工在平台上点「暂停 → 继续」。
    ///
    /// 现场 2026-12 实测：`5000` 被本体受理（`5001` 给了 task_id）、定位也收敛了，
    /// 但狗就是不动、尾巴灯停在普通遥控色；手动点一次暂停再继续，本体立刻重新驱动当前任务。
    /// 两条都是 best-effort：失败只记日志，结论由 [`START_STALL_TIMEOUT`] 兜。
    pub(crate) async fn nudge_stalled_start(client: &ZhProClient, task_id: &str) {
        match client
            .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => debug!("起步卡住：已发 5004 暂停 {task_id}"),
            // 本体已经不认识这条任务了（已终态 / 固件不认这个 id）：继续往下走，
            // 5006 会回 13896，反正 START_STALL_TIMEOUT 会给结论。
            Err(e) => warn!("起步卡住，暂停（5004）没送出去: {e}"),
        }
        tokio::time::sleep(START_NUDGE_GAP).await;
        match client
            .call(T_TASK_RESUME, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => info!("起步卡住：已发 5006 恢复 {task_id}，等本体重新驱动底盘"),
            Err(e) => warn!("起步卡住，恢复（5006）没送出去: {e}"),
        }
    }

    /// 导航模式（`5000 kind=2`）执行整条航线：按段下发有序目标点，到点作业由 5009 pump 驱动。
    ///
    /// 与巡检的三点区别：
    /// 1. 不需要 `4024/4028`（坐标直接写在 `params.goals` 里）；
    /// 2. 一条导航任务到齐目标点就结束，所以只有「段尾」的点能停住做作业；段与段之间
    ///    由客户端在这里按停留时长压节奏（`hold_at_point`）；
    /// 3. 返程不再由本体的 `end_task` 处理：返充走 `5014`，返起点再发一段单目标导航
    ///    （`nav_return_trip` 让 pump 不把起点航点的作业重跑一遍）。
    pub(crate) async fn run_navigation(
        &self,
        plan: &FlightPlan,
        total: usize,
    ) -> Result<ExecutionOutcome, String> {
        // 断点续跑：只跑断点之后的航点，`offset` 是它们到原始下标的偏移。
        let Some(offset) = plan.resume_offset() else {
            return Ok(self
                .outcome(
                    false,
                    format!(
                        "断点位置 P{} 超出航点数（共 {total} 个）：请从起点重跑",
                        plan.start_index + 1
                    ),
                    total,
                )
                .await);
        };
        let points: Vec<Waypoint> = plan.waypoints.iter().skip(offset).cloned().collect();
        if points.is_empty() {
            return Ok(self.outcome(false, "航线没有航点".to_string(), total).await);
        }
        if offset > 0 {
            info!(
                "断点续跑（导航模式）：跳过前 {offset} 个航点，从 P{} 开始（本轮 {} 个点，共 {total} 个）",
                offset + 1,
                points.len()
            );
        }

        // 低电守卫 / 断链守卫与巡检完全一致（理由见 `run_patrol`）
        let threshold = *self.min_recharge_battery.lock().await;
        let battery = *self.battery_percent.lock().await;
        match low_battery_check(battery, threshold) {
            LowBattery::Reject(message) => {
                warn!("导航任务拒绝下发: {message}");
                return Ok(self.outcome(false, message, total).await);
            }
            LowBattery::Unknown => warn!(
                "导航任务 {}：本体可用电量未知（坏帧 / 过期），跳过低电守卫，\
                 由本体 min_recharge_battery 兜底",
                plan.task_code
            ),
            LowBattery::Pass => {}
        }
        if self.body_link_lost() {
            warn!("导航任务 {} 拒绝下发: 本体链路已断", plan.task_code);
            return Err(BODY_LINK_LOST.to_string());
        }

        // `4044/5000` 都在 4000~5999 非白名单区间，没控制权网关不转发。
        // 定位与导航模式由派单链路（`body::locate::ensure_localized`）先做好，
        // 这里**不再**补 `1302 cmd=62`（切模式会重置刚收敛的定位，见 `run_patrol`）。
        if let Err(e) = self.client.ensure_control().await {
            warn!("取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
        }
        self.apply_avoid_level(plan.avoid_level).await;

        // 每一段 `5000 kind=2` 只能带一个 `speed_limit`：按「到达每个航点的航段速度」切段，
        // 配了航段速度就用航段速度，没配才用全局兜底（`arrival_speed`）。
        let goal_speeds: Vec<f64> = (0..points.len())
            .map(|local| plan.arrival_speed(offset + local))
            .collect();
        let segments = plan_segments(&points, &goal_speeds);
        // 结束后是不是要回起点（显式「返回起点」或闭环兜底）。
        // ⚠️ 不管要不要返程，**路线各段的终态都不是业务终态**：段尾航点还要按
        // dwell / recordSeconds 停住做作业（AI / 拍照 / 录像 / 播报 / 灯光 / 测温），
        // 提前当终态处理会把它们当场收掉。业务终态统一由 runner 收尾上报
        // （handler 里 `report_progress(已完成/异常)` + `finish_*` 收口）；
        // 只有返程段（`navigate_back_to_start`）才标 `final=true`。
        let return_to_start = ends_at_start(plan);
        // 本轮起步时站的位姿：只用于「第一段预算的进入腿」，以及新一轮（`startIndex=0`）
        // 落盘成「整条任务最初起步的位置」。
        //
        // **不管要不要返起点都要等它**（最多 `DEPARTURE_POSE_WAIT`，通常缓存命中 0ms）：
        // 路线里没有「起步点」这个点，不算它的话「起点离 P1 很远」的第一段永远只拿到
        // `180 s` 的地板（2026-12-10 `TK-1208-34`：段预算先到期，狗还在半路就被判超时，
        // 平台按「跳过继续」把 P1 整个跳掉）。
        let current = self.departure_pose(DEPARTURE_POSE_WAIT).await;
        let departure_start = current
            .as_ref()
            .map(|pose| Waypoint::at_pose("起步点", pose));
        // 「返回起点」的目标：**整条任务最初起步的位置**，不是「重派那一刻站的异常点」。
        //
        // - 新一轮（`startIndex = 0`）：就是本轮此刻站的位姿，顺手记到本地；
        // - 断点续跑 / 自动重派（`startIndex > 0`）：狗此刻站在**异常航点 / 起点被跳过**
        //   的位置，拿它当返程目标就会「回到异常点」（2026-12 现场反馈）。所以沿用
        //   首轮留下的那一份（`task/start_pose.rs`）。
        //
        // ⚠️ `departure_start`（第一段进入腿）仍用 `current`：段预算算的是「从现在这个
        // 位置到本段目标」的腿，不是从最初的起点绕回去。
        let departure = if plan.start_index == 0 {
            if let Some(pose) = current {
                crate::task::start_pose::remember(&plan.task_code, &plan.robot_map_dir(), pose);
            }
            current
        } else {
            match crate::task::start_pose::recall(&plan.task_code, &plan.robot_map_dir()) {
                Some(pose) => {
                    info!(
                        "断点续跑（从 P{} 开始）：返回起点沿用整条任务最初起步的位置 \
                         x={:.2} y={:.2} yaw={:.0}°（本轮此刻在 {:?}，不拿它当返程目标）",
                        plan.start_index + 1,
                        pose.position.x,
                        pose.position.y,
                        pose.yaw().to_degrees(),
                        current.map(|p| (p.position.x, p.position.y)),
                    );
                    Some(pose)
                }
                None => {
                    warn!(
                        "断点续跑（从 P{} 开始）但没找到最初的起步位姿（老记录 / 换了地图）：\
                         返回起点只能退回本轮起步点",
                        plan.start_index + 1
                    );
                    current
                }
            }
        };
        info!(
            "航线执行计划（导航模式 5000 kind=2）: {} 个航点 → {} 段导航任务\
             （本体同一时刻只允许一个导航任务）{}",
            points.len(),
            segments.len(),
            if return_to_start {
                "，结束后返回起点"
            } else {
                ""
            }
        );
        // 先标成导航模式：第一段的 5000 之前 pump 就可能收到帧
        self.mark_active_nav(plan, offset as i64, total as i64, false, false)
            .await;

        for (seg_index, range) in segments.iter().enumerate() {
            self.wait_while_paused().await;
            if self.is_cancelled() {
                return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
            }
            // 段与段之间也要看一眼电量：路线上常有 300s 级的停留（AI / 录像 /
            // 播报），上一段起步时满电、走到这里可能已经低于阈值了。段**内**的判定在
            // `create_navigation_task` 的 5009 循环里（每帧一次）。
            if self.low_battery_abort().await {
                // 断点 = 这一段还没开始跑的起点（已完成的段不重跑）
                *self.failed_index.lock().await =
                    Some((offset + range.start).min(total.saturating_sub(1)) as i64);
                return Ok(self.low_battery_return(plan, total, departure).await);
            }
            if self.body_link_lost() {
                return Err(BODY_LINK_LOST.to_string());
            }
            let seg_points = &points[range.clone()];
            let absolute_start = offset + range.start;
            // 进入本段的那条腿（上一个航点 → 本段第一个目标）：段预算要算它，但
            // **不能**算它的作业（那个点的停留 / 拍照 / AI 已经在上一段做完了）。
            // 不传的话「一段一个目标」永远只拿到 180 s 的下界，见
            // [`patrol_timeout_secs_from`]。
            //
            // 全量起步的第一段没有「上一个航点」：用**起步位姿**当进入腿。
            let entry = segment_entry(&plan.waypoints, absolute_start, departure_start.as_ref());
            // 派单链路已经 `ensure_localized`（「这张图 + 100」）才走到这里：
            // 再让本体载一次图白花 10~30s、还会重置位姿，所以 `need_locate=false`。
            // `final_segment=false`：路线段的终态只代表「这一段跑完了」，后面还有段尾作业，
            // 或者还要返程。
            self.mark_active_nav(plan, absolute_start as i64, total as i64, false, false)
                .await;
            info!(
                "执行导航段 {}/{}: 第 {}-{} 点（{} 个目标，need_locate=false）",
                seg_index + 1,
                segments.len(),
                range.start + offset + 1,
                range.end + offset,
                seg_points.len(),
            );
            // 段与段之间本体会把控制权交回 APP（`ctrl_source` 3 → 1）。下一个 5000 到
            // 之前如果还没回到「本体内部任务」，底盘就不会执行算法指令，任务会一直停在
            // `navigating` 上不动（2026-12-03 `TK-1203-30` 第 10 点就是这样）。所以每段
            // 下发前先把控制权对齐一次（本地标记失效时重发 `1204`）。
            //
            // 「底盘一直不动」→ 强制恢复阶梯（现场口径 2026-12-03）：
            // ① 段内看门狗已经补过「强制拿控制权 + 暂停→继续」；
            // ② 还不动 → 在这里重启 `.1` 的 `dog_task`、重新载图，然后**重发本段**；
            // ③ 一条任务只重启一次，再不动就按原逻辑报错（不把狗反复重启）。
            let mut body_restarted = false;
            let result = loop {
                self.ensure_segment_control().await;
                match self
                    .run_navigation_segment(plan, entry, seg_points, absolute_start, total, false)
                    .await
                {
                    Ok(()) => break Ok(()),
                    Err(e) => {
                        let can_restart = self.can_restart_body().await;
                        if !should_restart_body(&e, body_restarted, can_restart) {
                            break Err(e);
                        }
                        body_restarted = true;
                        warn!(
                            "导航段 {}/{} 起步一直不动，按现场口径上强制手段：重启算法服务后重发本段\
                             （{e}）",
                            seg_index + 1,
                            segments.len()
                        );
                        self.abort_task().await;
                        if self.is_cancelled() {
                            return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                        }
                        match self.restart_body_and_wait(plan).await {
                            Ok(note) => {
                                info!("强制恢复完成（{note}），重发本段");
                                continue;
                            }
                            Err(e2) => {
                                break Err(format!("{e}；自动重启算法服务也失败：{e2}"));
                            }
                        }
                    }
                }
            };
            match result {
                Ok(()) => {
                    *self.completed.lock().await = offset + range.end;
                    if self.is_cancelled() {
                        return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                    }
                    // 段尾有作业：狗已停在点上（导航任务结束），按停留 / 录像时长
                    // 压住节奏；pump 在这段时间里跑 AI / 拍照 / 录像 / 播报 / 灯光 / 测温。
                    // 下一段一开（`navigation.navigating`）或 runner 收尾时才收口。
                    if let Some(last) = seg_points.last() {
                        if let Err(e) = self.hold_at_point(last).await {
                            // 溜车驻车失败（锁了还在滑 / 解锁超时）：位姿已经不可信，不能
                            // 带着它去跑下一段。断点 = 当前这个点（补电 / 处理后重跑它）。
                            let held = absolute_start
                                .saturating_add(seg_points.len().saturating_sub(1))
                                .min(total.saturating_sub(1));
                            *self.failed_index.lock().await = Some(held as i64);
                            self.abort_task().await;
                            if self.is_cancelled() {
                                return Ok(self
                                    .outcome(false, "任务已取消".to_string(), total)
                                    .await);
                            }
                            let name = plan
                                .waypoints
                                .get(held)
                                .map(|point| point.name.as_str())
                                .unwrap_or("");
                            return Ok(self
                                .outcome(
                                    false,
                                    format!("航点 P{}「{name}」停留期溜车: {e}", held + 1),
                                    total,
                                )
                                .await);
                        }
                        if self.is_cancelled() {
                            return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                        }
                        // 停留期间（AI / 拍照 / 录像）电量掉到阈值以下：剩下的作业不做了，
                        // 电要留着回家（`hold_at_point` 每 200ms 看一眼，这里是收口）。
                        if self.low_battery_abort().await {
                            // 停留 / 作业被低电打断：这个点的作业没做完，断点停在这个点
                            // （而不是下一个点），补电后重跑它。
                            let held = absolute_start
                                .saturating_add(seg_points.len().saturating_sub(1))
                                .min(total.saturating_sub(1));
                            *self.failed_index.lock().await = Some(held as i64);
                            return Ok(self.low_battery_return(plan, total, departure).await);
                        }
                    }
                }
                Err(e) => {
                    self.abort_task().await;
                    if self.is_cancelled() {
                        return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                    }
                    // 低电中断：**不是**航点作业失败。报成「航点 P{n} 执行失败」的话，
                    // 平台会按那个点的 `跳过继续` 把整点作业静默跳掉（2026-12-04
                    // `TK-1203-29` 就是这么跳过 P1 的）；低电要的是「到此为止 + 返航」。
                    if e.contains(LOW_BATTERY_ABORT_MARKER) {
                        info!("导航段因低电中断（{e}）：停止当前任务并返航");
                        // 断点 = 本段第一个还没跑完的点：行进途中已经到过的目标由
                        // `create_navigation_task` 写进 `failed_index`（下一个目标），
                        // 一个都没到时退回本段起点（`absolute_start`）。
                        // ⚠️ 不能让低电静默返航段写 `failed_index`：返程目标用的是
                        // 最后一个航点的下标，会被当成「中断在第 N 个航点」。
                        let seg_last =
                            absolute_start.saturating_add(seg_points.len().saturating_sub(1));
                        let mut slot = self.failed_index.lock().await;
                        let valid = slot
                            .filter(|index| *index >= 0)
                            .map(|index| index as usize)
                            .filter(|index| {
                                *index >= absolute_start && *index <= seg_last && *index < total
                            });
                        *slot = Some(
                            valid.unwrap_or(absolute_start.min(total.saturating_sub(1))) as i64
                        );
                        drop(slot);
                        return Ok(self.low_battery_return(plan, total, departure).await);
                    }
                    // 失败点（0 基）：交给终态上报（`failedIndex`），平台据此套**这个点**的
                    // `onFail`。导航模式一段多个目标时，`waypointIndex` 只是「最近到过」
                    // 的那一点（2026-12-09 `TK-1209-36`：到过 P3、卡在 P4）；而还没到本段
                    // 第一个目标就失败时，失败点必须是**本段第一个目标**，不能拿段尾兜底
                    // （2026-12-15 `TK-1208-34`：P3+P4 同段，卡在去 P3 的路上却报 P4，
                    // P4 是最后一个点跳不掉，任务停在异常）。
                    let seg_last =
                        absolute_start.saturating_add(seg_points.len().saturating_sub(1));
                    let mut slot = self.failed_index.lock().await;
                    let failed_idx = slot
                        .filter(|index| *index >= 0)
                        .map(|index| index as usize)
                        .filter(|index| *index >= absolute_start && *index <= seg_last)
                        .unwrap_or(absolute_start)
                        .min(total.saturating_sub(1));
                    *slot = Some(failed_idx as i64);
                    drop(slot);
                    let name = plan
                        .waypoints
                        .get(failed_idx)
                        .map(|point| point.name.as_str())
                        .unwrap_or("");
                    // 位置写 **P{n}**（1 基原始下标，与路线编辑器 / 平台告警同一口径）：
                    // 航点名不跟着增删点重编号，只写名字时现场会把「第 2 个点」读成别的点
                    // （2026-12-04 `TK-1203-29`：三个点叫新航点 2 / 新航点 3 / 新航点 3）。
                    let failed_no = failed_idx + 1;
                    return Ok(self
                        .outcome(
                            false,
                            format!(
                                "航点 P{failed_no}「{name}」执行失败: {e}（导航模式 5000 kind=2，\
                                 第 {}/{} 点起 {} 个目标）",
                                range.start + offset + 1,
                                total,
                                seg_points.len()
                            ),
                            total,
                        )
                        .await);
                }
            }
        }

        if self.is_cancelled() {
            return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
        }

        // 结束动作：导航模式没有本体的 `end_task`，返程由客户端再发一段导航任务。
        match plan.end_task() {
            EndTask::ReturnToCharge => {
                info!("航线结束（导航模式），返回充电点");
                // 5014 的 `map_id` 是本体目录名，不是业务地图 ID
                if let Err(e) = self
                    .client
                    .call(
                        T_RETURN_TO_CHARGE,
                        json!({ "map_id": plan.robot_map_dir() }),
                    )
                    .await
                {
                    warn!("返回充电点失败: {e}");
                }
            }
            EndTask::ReturnToStart => {
                self.navigate_back_to_start(plan, &plan.waypoints, total, departure)
                    .await?;
            }
            // 闭环且没有显式结束动作：与巡检 `end_task=1` 的兑底一致，回起点。
            EndTask::None if return_to_start => {
                self.navigate_back_to_start(plan, &plan.waypoints, total, departure)
                    .await?;
            }
            EndTask::None => info!("航线结束（导航模式），原地待命"),
        }

        *self.nav_task_id.lock().await = None;
        Ok(self
            .outcome(true, "巡检完成（导航模式）".to_string(), total)
            .await)
    }

    /// 起步位姿（地图系）：没有可信位姿 / 没接状态源 → `None`（退回路线 P1）。
    ///
    /// 可信位姿 = 定位就绪（`loc_status == 100`）时收到的那一帧 `1401`，且之后本体
    /// 没再动过（见 `RobotState::standstill_pose`）。
    ///
    /// **刚重定位收敛时要等稳定窗 + 一帧真位姿**（[`DEPARTURE_POSE_WAIT`]，调用方按要不要真的
    /// 等传 `wait`）：`1401` 现场约 2 Hz；`RobotState` 在定位从非就绪回到 `100` 后先按
    /// `POSE_READY_SETTLE`(1 s) 挡掉本体还没复位完的旧位姿（2026-12-21 `TK-1208-34`：
    /// 第一帧报的是建图起点附近 `(-5.19, 2.61)`，真位姿 `(47.93, 121.80)` 下一帧才出来，
    /// 拿错的那帧任务结束就往建图起点开），这里等窗后第一帧到（通常 1~1.5 s）。
    /// 等不到才退回路线 P1（不再无限等：派单链路本来就在赶时间，且退回 P1 是可控的
    /// 旧行为，日志会写明）。
    ///
    /// `wait = 0` 时只读缓存：不返起点时它只用来算「起点→P1 多远」（第一段预算），
    /// 拿不到就退回 `180 s/点` 的地板，不值得为它拖慢派单。
    async fn departure_pose(&self, wait: Duration) -> Option<Pose> {
        let state = {
            let guard = self.state.lock().await;
            guard.clone()
        }?;
        let deadline = Instant::now() + wait;
        loop {
            let pose = {
                let guard = state.lock().await;
                guard.standstill_pose()
            };
            if let Some((pose, age)) = pose {
                info!(
                    "记下起步位姿（{:.0}s 前的 1401）x={:.2} y={:.2} yaw={:.0}°：\
                     第一段预算按它到 P1 的距离算，结束后「返回起点」也用它",
                    age.as_secs_f64(),
                    pose.position.x,
                    pose.position.y,
                    pose.yaw().to_degrees()
                );
                return Some(pose);
            }
            if Instant::now() >= deadline {
                // 只是参考点，拿不到就退回路线 P1（不无限等）
                debug!(
                    "没拿到可信的起步位姿（定位未收敛 / 载图期间推的 (0,0) 不算）：\
                     第一段预算退回 180 s 地板，结束后「返回起点」也退回路线 P1"
                );
                return None;
            }
            tokio::time::sleep(DEPARTURE_POSE_POLL).await;
        }
    }

    /// 返起点：再发一段单目标导航任务（正常结束后的收尾，等价
    /// [`Self::navigate_home`] 的 `report=true`）。
    ///
    /// ⚠️ **「起点」= 本体起步时站的那个点**（`departure`，起步前从 `1401` 实测的位姿），
    /// 与巡检 `end_task=1` 由本体 `capture_origin_pose` 采的起点位姿同一口径——
    /// 不是路线 P1 的坐标，也不是地图原点：狗可能是在别处（停车位 / 建图原点 / 断点）
    /// 起步的，回 P1 反而要多走一段。`departure` 拿不到（没推 `1401` / 拍完之后本体又
    /// 动过）才退回路线 P1，日志里写明用的是哪一种。
    ///
    /// 进度/上报仍按「最后一个航点」算（`nav_total` 做分母），并打上 `nav_return_trip`：
    /// 位姿、里程都还在，但**不能再跑一遍起点航点的作业**（AI / 拍照 / 录像 / 播报 /
    /// 灯光 / 测温）——巡检路线返程也一样不重跑作业。
    pub(crate) async fn navigate_back_to_start(
        &self,
        plan: &FlightPlan,
        route_points: &[Waypoint],
        total: usize,
        departure: Option<Pose>,
    ) -> Result<(), String> {
        self.navigate_home(plan, route_points, total, departure, true)
            .await
    }

    /// 返起点（[`Self::navigate_back_to_start`] 的本体，多一个 `report`）。
    ///
    /// `report=false` 是**执行中低电**用的：那一段 `5000` 不写 `active.nav_*`、不绑
    /// 本体任务号（[`Self::is_quiet_return`]），平台侧看到的进度停在中断那一刻。
    /// 为什么必须静默：返程帧里的 `waypointIndex` 是**最后一个航点**，平台
    /// `accept_waypoint_index` 对 `patrol.returning*` 放行前跳 →
    /// `tasks.last_waypoint_index` 被推到末尾 → `resume_index` 变 NULL，
    /// 「补完电从断点继续」直接 400（所有航点都走过了），也会把这次中断误当成
    /// 「返程失败」。断点必须留在**真正中断的那个点**上。
    pub(crate) async fn navigate_home(
        &self,
        plan: &FlightPlan,
        route_points: &[Waypoint],
        total: usize,
        departure: Option<Pose>,
        report: bool,
    ) -> Result<(), String> {
        let Some(first) = route_points.first().cloned() else {
            return Ok(());
        };
        let target = return_start_goal(&first, departure);
        match departure {
            Some(_) => info!(
                "{}（导航模式），返回起步点 x={:.2} y={:.2} yaw={:.0}°（目标「{}」，\
                 路线 P1「{}」在 x={:.2} y={:.2}，去那边是过去的旧行为）",
                if report {
                    "航线结束"
                } else {
                    "低电中断"
                },
                target.x,
                target.y,
                target.heading,
                target.name,
                first.name,
                first.x,
                first.y
            ),
            None => info!(
                "{}（导航模式），返回起点 {}（x={:.2} y={:.2}）：没收到可用的 1401 \
                 位姿，退回路线 P1",
                if report {
                    "航线结束"
                } else {
                    "低电中断"
                },
                first.name,
                first.x,
                first.y
            ),
        }
        if report {
            let last_index = (total.saturating_sub(1)) as i64;
            self.mark_active_nav(plan, last_index, total as i64, true, true)
                .await;
        } else {
            // 低电静默返航：只告诉平台「正在回起步点」（见 `mark_returning_quietly`）
            self.mark_returning_quietly(plan).await;
        }
        // 返程段也是 `5000 kind=2` 导航段，发之前必须和正段一样先对齐控制权。
        // 2026-12-14 `TK-1208-34` 现场：P3 到点后本体把控制权交回 APP
        // （`ctrl_source` 3 → 1、`mode=remote`），这里直接发「返回起步点」5000 ——
        // 本体受理了但 nav2 的 `cmd_vel` 全被丢掉，狗原地停了 60s，才被起步看门狗用
        // `1204 + 1302 cmd=62 + 5004/5006` 踢起来；平台进度里因此冒出一条
        // 「任务已暂停」（100%），现场看着像任务被谁暂停了。正段走
        // [`RouteRunner::ensure_segment_control`]（见 `run_navigation` 的段循环），
        // 返程段以前漏了这一发。
        self.ensure_segment_control().await;
        match self
            .run_navigation_segment(
                plan,
                route_points.last(),
                std::slice::from_ref(&target),
                // 返程段按**最后一个航点**算起（不是 `offset`）：进度早就是 `total`，
                // 回到起点再改一次没意义；更重要的是「航点 P{n} 进不去」那条判定
                // （[`waypoint_stall_reason`]）不能在返程上开火：平台那边
                // `resume_index` 已空、`is_return_stage` 也不套航点策略，
                // 报出来只会给现场一句「「跳过继续」会从 P…接着跑」的误导文案。
                total.saturating_sub(1),
                total,
                // 返程段**不记航点到达**：返程目标是起步位姿（不在 routeData.points 里），
                // 拿 `absolute_start = total - 1` 记账会把「回到停车点」算成「又到了最后一个
                // 航点」——进度直接跳到 99% / 断点落在第 N 个航点（现场 12-15 TK-1209-36：
                // 还没到第一个航点，低电返航到家后时间线写成「进度 37/38（99%）· 中断于第 38
                // 个航点」）。
                true,
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                self.abort_task().await;
                // 返程失败不改任务结论：航点都跑完了，只是没回起点（与巡检
                // `end_task=1` 失败一致），只记日志、留给平台看进度。
                warn!("返回起点失败（不影响已完成航点的结论）: {e}");
                Ok(())
            }
        }
    }

    /// 执行中低电：当前任务已经停下，按计划的结束动作**返航**，返回「异常」结论。
    ///
    /// 为什么是这里而不是平台：只有客户端看得到 1315 的实时电量与 5009 的本体任务，
    /// 平台要等心跳（10s 一次）而且还得再下发一条指令才能停狗（见 `business/README.md`
    /// 「低电量」一节：平台只负责告警 + 建单，不动任务）。
    ///
    /// 去向按计划的结束动作定：
    /// - `返回充电点` → `5014`（召回充电）——低电时这是最贴切的去处；
    /// - 其余（返回起点 / 闭环 / 原地待命）→ 再发一段单目标导航回**起步位姿**。
    ///   原地待命在低电场景下没意义（狗必须回到能补电的地方），所以不跟随它。
    ///
    /// 结论固定是「异常」（剩的航点没跑），文案带「低电」，平台据此**不自动重派**
    /// （`domain::waypoint::is_untouchable_failure`），并且保留断点——补完电可以
    /// 「从断点继续」。⚠️ 正文里**不能**拼进返航失败的原始错误串：里面可能带
    /// 「定位 / 急停」这类词，会把低电失败分流成定位失效 → 平台自动重派 → 狗合上电
    /// 又被派出去跑。
    pub(crate) async fn low_battery_return(
        &self,
        plan: &FlightPlan,
        total: usize,
        departure: Option<Pose>,
    ) -> ExecutionOutcome {
        let note = self.low_battery_note().await;
        let message = match plan.end_task() {
            EndTask::ReturnToCharge => {
                // 5014 的 `map_id` 是本体目录名（与正常结束那条同一口径）
                match self
                    .client
                    .call(
                        T_RETURN_TO_CHARGE,
                        json!({ "map_id": plan.robot_map_dir() }),
                    )
                    .await
                {
                    Ok(_) => {
                        info!("低电中断：已下发「返回充电点」（5014）");
                        format!("{note}；已停止当前任务并返回充电点，请补电后从断点继续")
                    }
                    Err(e) => {
                        warn!("低电返航：「返回充电点」（5014）没送出去: {e}");
                        format!("{note}；已停止当前任务，但「返回充电点」指令没送出去，请人工处理")
                    }
                }
            }
            _ => {
                // 静默返航：不报给 5009 pump，平台的断点才留在真中断的那个点上
                // （见 [`Self::navigate_home`]）
                self.quiet_return.store(true, Ordering::SeqCst);
                let result = self
                    .navigate_home(plan, &plan.waypoints, total, departure, false)
                    .await;
                self.quiet_return.store(false, Ordering::SeqCst);
                match result {
                    Ok(()) => {
                        info!("低电中断：已返航（返回起步点）");
                        format!("{note}；已停止当前任务并返航（返回起步点），请补电后从断点继续")
                    }
                    Err(e) => {
                        warn!("低电返航（返回起步点）失败: {e}");
                        format!("{note}；已停止当前任务，但返航（返回起步点）没走成，请人工处理")
                    }
                }
            }
        };
        self.outcome(false, message, total).await
    }

    /// 段尾停留：把「停留时长」与「录像时长」里更长的那个等完（与巡检路径点的
    /// `tasks` 展开同一口径：`dwell` 与 `recordSeconds` 取大）。
    ///
    /// 一个点配了多个「AI 识别」动作时还要按动作数拉长（板端单模型，几个模型
    /// 只能一窗接一窗地跑，每窗至少 `dwell/N + 8s`）——不停够的话第二个模型
    /// 一帧都跑不到，或者窗口刚开狗就走了（`stopped_early`，数量结论拿不到）。
    /// 公式与平台 `ai_patrol::parse::action_dwell_share` 一致，见
    /// [`crate::actions::ai_patrol::node_hold_secs`]。
    ///
    /// 停留期间还会盯**溜车**（见 [`Self::hold_with_slip_guard`]）：到点停在坡上
    /// 往下滑 → 触发 `1302 cmd=13` 锁定驻车，停留结束（含取消 / 低电）用「站立」解锁。
    pub(crate) async fn hold_at_point(&self, point: &Waypoint) -> Result<(), String> {
        let dwell = point.dwell.max(0) as u64;
        let record = point.record_seconds().map(u64::from).unwrap_or(0);
        let ai_actions = point.ai_action_count();
        // 板端能同时识别多个模型时，一个窗口就把这个点的全部模型跑完，
        // 停留还是 `max(dwell, record)`；老板端（单模型）才按动作数拉长。
        let active = self.active.lock().await.clone();
        let parallel = match active {
            Some(shared) => shared.lock().await.as_ref().is_some_and(|a| a.ai_parallel),
            None => false,
        };
        let hold = if ai_actions > 1 && parallel {
            dwell.max(record)
        } else {
            crate::actions::ai_patrol::node_hold_secs(point.dwell, record, ai_actions)
        };
        if hold == 0 {
            return Ok(());
        }
        info!(
            "导航段尾 {}：停留 {}s（dwell={dwell}s，录像={record}s，AI 动作={ai_actions} 个，\
             {}），到点作业在这一段里完成",
            point.name,
            hold,
            if parallel {
                "板端同时识别"
            } else {
                "逐模型依次识别"
            }
        );
        // 不能直接 `sleep`：停留期间也要能被「取消」与**执行中低电**打断。
        // 一段 300s 的录像点干等满分，电就留给路上趴下的狗了（见 `hold_with_slip_guard`）。
        // 同时盯溜车：到点停在坡上滑下去是 2026-12-17 `TK-1217-40` 的现场
        //（滑了 ~2 m，`progress` / 里程还在涨，看门狗当成「已经在走」）。
        self.hold_with_slip_guard(point, Duration::from_secs(hold))
            .await
    }

    /// 到点停留 + **溜车驻车守卫**。
    ///
    /// 停留期间狗本该一动不动；但现场 `ctrl_source` 没交回本体任务时（nav2 不再出
    /// `cmd_vel`、底盘也不主动驻车），坡上会顺坡往下溜。判据只用 1315（本固件不回
    /// `1303`，`5009` 那时已是段终态）：
    /// - `speed` 模长连续 [`SLIP_FRAMES`] 帧 ≥ [`SLIP_SPEED_MPS`]；
    /// - 或 `mile_data` 相对停留起点涨 ≥ [`SLIP_DISTANCE_METERS`]（里程恒 0 的固件
    ///   只有速度可用）。
    ///
    /// 命中 → 下发 `1302 cmd=13` 锁定驻车（实测 `motion_status=locked`、**不是急停**，
    /// `estop.software` 不变）；停留结束（正常结束 / 取消 / 低电 / 出错）一律用
    /// `1302 cmd=10` 站立解锁，并等 1315 真的离开 `locked` 才继续。
    ///
    /// 锁了之后还在滑（坡太陡 / 固件没锁住）→ 返回 `Err`，由调用方把断点留在当前点：
    /// 位姿已经不可信，不能带着它去跑下一段。
    async fn hold_with_slip_guard(
        &self,
        point: &Waypoint,
        hold: Duration,
    ) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + hold;
        let mut base_mile = self.body_odometer().await;
        let mut moving_frames = 0_u32;
        let mut locked = false;
        let mut last_lock_attempt: Option<tokio::time::Instant> = None;
        let mut failure: Option<String> = None;
        loop {
            if self.is_cancelled() || self.low_battery_abort().await {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let speed = self.body_speed_mps().await;
            let mile = self.body_odometer().await;
            // 里程基准：读数回落（本体重启 / 固件清零）就重设，不把负向跳变当位移
            if let (Some(base), Some(now)) = (base_mile, mile) {
                if now < base - 1.0 {
                    base_mile = Some(now);
                }
            } else if base_mile.is_none() {
                base_mile = mile;
            }
            let moved_by_mile = match (base_mile, mile) {
                (Some(base), Some(now)) => now - base >= SLIP_DISTANCE_METERS,
                _ => false,
            };
            if speed.is_some_and(|v| v >= SLIP_SPEED_MPS) {
                moving_frames = moving_frames.saturating_add(1);
            } else {
                moving_frames = 0;
            }
            let slipping = moved_by_mile || moving_frames >= SLIP_FRAMES;
            if slipping && !locked {
                let retry_ok = last_lock_attempt
                    .is_none_or(|at| at.elapsed() >= SLIP_LOCK_RETRY);
                if retry_ok {
                    last_lock_attempt = Some(tokio::time::Instant::now());
                    warn!(
                        "到点停留期溜车（{}，speed={:?} m/s，里程位移={:?} m，停留点 {}）：\
                         下发 1302 锁定（cmd=13）驻车",
                        if moved_by_mile {
                            "里程在涨"
                        } else {
                            "1315 speed 持续非零"
                        },
                        speed,
                        match (base_mile, mile) {
                            (Some(base), Some(now)) => Some(now - base),
                            _ => None,
                        },
                        point.name,
                    );
                    match crate::zhpro::teleop::send_auto_action(
                        &self.client,
                        crate::zhpro::teleop::BodyCommand::Lock,
                    )
                    .await
                    {
                        Ok(()) => {
                            locked = true;
                            moving_frames = 0;
                            base_mile = mile;
                        }
                        Err(e) => warn!("溜车驻车锁定（1302 cmd=13）下发失败: {e}"),
                    }
                }
            } else if slipping && locked {
                failure = Some(format!(
                    "到点停留期间溜车：已下发锁定（1302 cmd=13）仍在滑动\
                     （speed={speed:?} m/s，里程位移={:?} m，停留点 {}）",
                    match (base_mile, mile) {
                        (Some(base), Some(now)) => Some(now - base),
                        _ => None,
                    },
                    point.name,
                ));
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // 无论正常结束 / 取消 / 低电 / 出错：锁了就必须解锁，否则下一段 5000 会被
        // 锁着的本体拒掉（或原地不动），狗就被留在坡上了。
        let unlock_result = if locked {
            self.unlock_posture(point).await
        } else {
            Ok(())
        };
        match (failure, unlock_result) {
            (Some(e), Err(e2)) => Err(format!("{e}；解锁也失败：{e2}")),
            (Some(e), Ok(())) => Err(e),
            (None, Err(e)) => Err(e),
            (None, Ok(())) => Ok(()),
        }
    }

    /// 溜车驻车解锁：下发 `1302 cmd=10`（站立），并等 1315 离开 `locked`。
    ///
    /// 2026-12-23 `.236` 实测：`站立` → 0.2 s `stand_up` → 1 s 后 `walk`，摇杆可用。
    /// 本固件不回 `1303`，所以只能看 1315：超时仍在 `locked` 就返回 `Err`（不能
    /// 带着锁去发下一段 `5000`）。
    async fn unlock_posture(&self, point: &Waypoint) -> Result<(), String> {
        info!("到点驻车解锁（{}）：下发 1302 站立（cmd=10）", point.name);
        crate::zhpro::teleop::send_auto_action(
            &self.client,
            crate::zhpro::teleop::BodyCommand::StandUp,
        )
        .await
        .map_err(|e| format!("到点驻车解锁（1302 cmd=10 站立）下发失败: {e}"))?;
        let Some(state) = self.state.lock().await.clone() else {
            return Ok(());
        };
        let deadline = tokio::time::Instant::now() + UNLOCK_TIMEOUT;
        loop {
            let (fresh, motion) = {
                let guard = state.lock().await;
                (guard.body_status_fresh(), guard.motion_status.clone())
            };
            if !fresh {
                // 1315 过期：判不了，不拿它卡住任务（下一段 5000 自己会报）
                return Ok(());
            }
            if motion.as_deref() != Some("locked") {
                info!(
                    "到点驻车已解锁（{}）：1315 motion_status={}",
                    point.name,
                    motion.as_deref().unwrap_or("未知")
                );
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "到点驻车解锁失败：{}s 内 1315 仍报 motion_status=locked（已下发 1302 cmd=10 站立）",
                    UNLOCK_TIMEOUT.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// 下发一段导航任务（`5000 kind=2`）并跟到终态。
    ///
    /// `entry` 是「本段从哪个航点出发」（只参与预算里程，见 [`patrol_timeout_secs_from`]），
    /// `absolute_start` 是本段第一个目标点对应的**原始路线下标**（进度用），
    /// `total` 是整条路线的点数。
    pub(crate) async fn run_navigation_segment(
        &self,
        plan: &FlightPlan,
        entry: Option<&Waypoint>,
        points: &[Waypoint],
        absolute_start: usize,
        total: usize,
        return_trip: bool,
    ) -> Result<(), String> {
        // 本段速度：航段速度优先（到达本段第一个目标的那一段），返程段用 `returnLeg` 速度；
        // 都没配才用全局兜底 `speed_limit`。切段时已保证段内各目标到达速度一致。
        let speed = if return_trip {
            plan.return_speed()
        } else {
            plan.arrival_speed(absolute_start)
        };
        let data = navigation_task_payload(plan, points, false, speed);
        debug!(
            "5000 kind=2 载荷（第 {} 点起 {} 个目标，路线共 {total} 个，speed_limit.vx={speed}）: {data}",
            absolute_start + 1,
            points.len()
        );
        let round_points = points.len().max(1);
        let budget = Duration::from_secs(patrol_timeout_secs_from(
            entry,
            points,
            speed,
            round_points,
        ));
        debug!(
            "导航段超时预算 {}s（{} 个目标，含进入本段的那条腿）",
            budget.as_secs(),
            round_points
        );
        let mut busy_waits = 0_u32;
        loop {
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            if self.body_link_lost() {
                return Err(BODY_LINK_LOST.to_string());
            }
            // 执行中低电：这一段的 `5000` 还没发（或刚被拒）就先停下来，
            // 别让它再白跑一整段（结论文案带 [`LOW_BATTERY_ABORT_MARKER`]）。
            if self.low_battery_abort().await {
                return Err(self.low_battery_note().await);
            }
            self.wait_body_idle(IDLE_WAIT).await;
            // 每次重新尝试本段都从「本段还没到过任何目标」起算：失败点由
            // `create_navigation_task` 按实际到达推进（见 [`segment_failed_target`]）。
            // 返程段不动它：低电静默返航前刚记下的断点（第一个没跑完的航点）不能被
            // 返航段清掉，否则平台算不出「从哪个点继续」。
            if !return_trip {
                *self.failed_index.lock().await = None;
            }
            let error = match self
                .create_navigation_task(
                    plan,
                    &data,
                    absolute_start,
                    total,
                    round_points,
                    budget,
                    return_trip,
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(e) => e,
            };
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            self.abort_task().await;
            if is_capability_busy(&error) {
                busy_waits += 1;
                if busy_waits > BUSY_RETRIES {
                    return Err(capability_busy_give_up("导航任务", &error));
                }
                warn!(
                    "本体能力忙（13897），{}s 后重试 {busy_waits}/{BUSY_RETRIES}",
                    BUSY_BACKOFF.as_secs()
                );
                // 13897 = 本体上还有一条任务没结束。厂商 2026-12 起不再提供 `.1` 凭据，
                // 「重启 dog_task」那条兜底没了：第一次重试就先按 5009 报的任务号清一次
                // （清不掉会进孤儿簿，60s 节拍继续补）。
                if busy_waits == 1 {
                    self.clear_residual_body_task().await;
                }
                tokio::time::sleep(BUSY_BACKOFF).await;
                // 与巡检同理：第一次只补控制权（切模式会重置刚收敛的定位），
                // 连续 2 次以上才怀疑本体停在通用模式。
                if busy_waits == 1 {
                    if let Err(e) = self.client.ensure_control().await {
                        warn!("重试前取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
                    }
                } else if let Err(e) =
                    crate::zhpro::teleop::enter_navigation_mode(&self.client).await
                {
                    warn!("连续能力忙，重试前切导航模式失败: {e}");
                }
                continue;
            }
            // 低电中断的文案要原样往上传：`run_navigation` 靠它决定「返航」而不是
            // 「报航点作业失败」（后者会被平台的「跳过继续」把整点作业跳掉）。
            if error.contains(LOW_BATTERY_ABORT_MARKER) {
                return Err(error);
            }
            return Err(format!(
                "导航任务失败: {error}（map={} 目标 {} 个，第 {} 点起）",
                plan.robot_map_dir(),
                points.len(),
                absolute_start + 1
            ));
        }
    }

    /// 下发一次 `5000 kind=2` 并跟到终态。
    ///
    /// 进度取 `5009 detail.last_arrived_goal.index`（段内 0 基，加回段起点才是路线下标）；
    /// 导航的终态只是「这一段跑完了」，业务任务是否结束由外层继续发下一段决定。
    // 参数确实多，但每一项都是 `run_navigation_segment` 手上已经算好的本段上下文
    // （载荷 / 起点下标 / 总数 / 本段目标数 / 预算 / 是否返程）；拆成结构体只会让
    // 唯一的调用点多一层转手、看循环里的引用更难对读。与仓库里其它
    // `too_many_arguments` 的写法一致。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_navigation_task(
        &self,
        plan: &FlightPlan,
        data: &Value,
        absolute_start: usize,
        total: usize,
        round_points: usize,
        budget: Duration,
        return_trip: bool,
    ) -> Result<(), String> {
        let mut rx = self.client.subscribe();
        let reply = self.client.call(T_TASK_CREATE, data.clone()).await?;
        debug!("5001 应答（导航）: {reply}");
        let task_id = reply
            .get("task_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if task_id.is_empty() {
            return Err("导航任务未返回 task_id".to_string());
        }
        *self.nav_task_id.lock().await = Some(task_id.clone());
        // 5009 跟随（航点作业 / 段终态判定）要先有本体任务号。
        //
        // ⚠️ 低电返航段**不绑**（见 [`RouteRunner::navigate_home`]）：返程帧里的
        // `waypointIndex` 是**最后一个航点**，平台对 `patrol.returning*` 放行前跳，
        // 会把 `tasks.last_waypoint_index` 推到末尾，`resume_index` 变 NULL —— 充完电
        // 再点「从断点继续」就是 400「所有航点都走过了」。断点必须留在真中断的那个点。
        if !self.is_quiet_return() {
            self.bind_active_nav_task(plan, &task_id).await;
        }
        info!(
            "导航任务已受理: {task_id}（第 {} 点起，路线共 {total} 个航点）",
            absolute_start + 1
        );
        if let Some(elapsed) = self.dispatch_elapsed_ms().await {
            info!(
                "任务下发耗时：收到 task_dispatch → 本体受理 5000 共 {elapsed}ms（含等本体空闲）"
            );
        }

        // 暂停期间不计入超时预算（见 [`PauseClock`]）。
        let mut clock = PauseClock::new(budget);
        let mut accepted_at = tokio::time::Instant::now();
        // 段首补过 `1204` / `1302` 不等于本体真的接手了：这个固件不回 `1303`，效果只看
        // 1315；而真机 `ctrl_source=3` 是**导航任务被受理**那一刻才出现的。所以复核放在
        // 5001 之后：正常段 0.1~0.3s 就变 3，没变就是底盘没被驱动。
        //
        // 2026-12-14 `TK-1208-34` 11:15:19 返程段：`1204` 回了 `1205 client_id=4`、
        // `1302 cmd=62` 也发了，5000 受理后 1315 60s 一直是 `ctrl_source=1` /
        // `mode=remote`，狗原地停满一个 `START_STALL_GRACE`（60s）才被看门狗用
        // `1204 + 1302` 加一对 `5004 → 5006` 踢起来（那一对还让平台冒出一条
        // 「任务已暂停」，现场以为是谁按了暂停）。
        let (base_grace, base_timeout) = *self.start_watchdog.lock().await;
        let control = *self.segment_control.lock().await;
        if control.needs_confirm() {
            // 窗口只在「有可信 1315」时才有意义（`wait_ctrl_source_three` 读不到就算过）；
            // 同时不拖慢联调 / 回归里把看门狗调到毫秒级的用例。
            let confirm = SEGMENT_CONTROL_CONFIRM.min(base_grace);
            if !self.wait_ctrl_source_three(confirm).await {
                let (ctrl_source, robot_mode) = self.body_control().await;
                warn!(
                    "5000 已受理但 {}s 内控制权没回到本体任务（仍 {}，模式={:?}）：段首的 \
                     1204 / 1302 没被固件采纳，把起步宽限从 {}s 收到 {}s，等看门狗补\
                     「暂停 → 继续」（现场只有那一对能把它踢起来）",
                    confirm.as_secs_f64(),
                    describe_ctrl_source(ctrl_source),
                    robot_mode,
                    base_grace.as_secs(),
                    base_grace.min(CONTROL_UNALIGNED_GRACE).as_secs()
                );
            }
        }
        let (stall_grace, stall_timeout) = start_watchdog_for(base_grace, base_timeout, control);
        let mut started = false;
        // 「本体到底有没有往前走」：只判**起步**（一次都没动），不判中途停一下。
        // 基线里程在这里取（不是第一帧）：5001 受理到第一帧 5009 之间狗已经在走的不算卡。
        let mut motion = MotionWatch {
            baseline_odometer: self.body_odometer().await,
            ..Default::default()
        };
        let mut nudged = false;
        // 预算到期但本体还在走时已经延长过几次（见 [`should_extend_segment`]）
        let mut extensions = 0_u32;
        // 5009 持续报「重定位中 / 定位丢失 / 定位失败」的起点（见 [`LOCALIZATION_LOST_GRACE`]）
        let mut loc_lost_since: Option<tokio::time::Instant> = None;
        let loc_lost_grace = *self.loc_lost_grace.lock().await;
        // 给「没驱动底盘」的结论留证据（超时那一刻已经拿不到 frame 了）
        let mut seen_lifecycle = String::new();
        let mut seen_stage = String::new();
        let mut seen_progress: Option<f64> = None;
        // 本段内已经到过的最后一个目标（段内 0 基）：决定失败 / 卡住时该报哪个点。
        // `None` = 一个都没到，失败点就是本段第一个目标（不是段尾）。
        let mut arrived_in_segment: Option<i64> = None;
        // 「航点进不去」的判定窗 + 时钟（基线是本段开始要求它动，不是「上一次动」）
        let stall_window = *self.waypoint_stall_window.lock().await;
        let mut stall = StallWatch::new();
        let mut gate = crate::zhpro::status::SeqGate::default();
        loop {
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            // 执行中低电（每帧看一眼）：狗已经在路上，电量掉到阈值以下就当场中断，
            // 由 `run_navigation` 收尾成「低电中断 · 已返航」。判据见
            // [`RouteRunner::low_battery_abort`]（可信读数 + 持续 grace）。
            if self.low_battery_abort().await {
                return Err(self.low_battery_note().await);
            }
            if let Some(paused_for) = clock.sync(self.is_paused()) {
                accepted_at += paused_for;
                // 暂停期间狗本来就不该动，别把这段算进「这个点进不去」（[`StallWatch`]）
                stall.restart();
                // 定位看门狗的起算点一起后移：暂停期间不算「定位失效」
                if let Some(since) = loc_lost_since.as_mut() {
                    *since += paused_for;
                }
                info!(
                    "导航段暂停 {}s（累计 {}s，本轮预算 {}s）不计入超时，恢复后继续跟 5009",
                    paused_for.as_secs(),
                    clock.paused_total.as_secs(),
                    clock.budget.as_secs()
                );
            }
            if clock.expired() {
                // 一次都没往前走：这不是「跑得慢」（几百米的段也不会一厘米不动），
                // 而是底盘没被驱动。文案必须说清，否则现场只能看到一句「超时」。
                if !motion.moved() {
                    let (ctrl_source, robot_mode) = self.body_control().await;
                    return Err(nav_stall_message(
                        round_points,
                        budget,
                        &seen_lifecycle,
                        &seen_stage,
                        seen_progress,
                        ctrl_source,
                        robot_mode.as_deref(),
                    ));
                }
                // 还在走却把预算跑完了：多半是**预算估小了**（第一段拿不到起步位姿时只有
                // `180 s` 地板），不是该判死的时候 —— 延长，别让平台按「跳过继续」
                // 把这个航点的 AI / 拍照 / 播报静默跳掉。走到一半卡住（`still` 涨过窗口）
                // 不延长，照旧给超时。
                let still = self.body_still_for().await;
                if should_extend_segment(still, extensions) {
                    extensions += 1;
                    let extra = budget;
                    clock.extend(extra);
                    info!(
                        "导航段预算用完但本体还在走（1315 {}s 内动过，progress={:?}）：\
                         延长 {}s（第 {extensions}/{NAV_BUDGET_EXTENSIONS} 次，总预算 {}s），\
                         不按超时收尾",
                        still
                            .map(|still| still.as_secs().to_string())
                            .unwrap_or_default(),
                        seen_progress,
                        extra.as_secs(),
                        clock.budget.as_secs(),
                    );
                    continue;
                }
                return Err(nav_timeout_message(round_points, clock.budget));
            }
            let remaining = clock.remaining();
            let mut down = self.body_down.clone();
            let env = tokio::select! {
                () = wait_link_down(&mut down) => return Err(BODY_LINK_LOST.to_string()),
                result = tokio::time::timeout(remaining, rx.recv()) => match result {
                    Ok(Ok(env)) => env,
                    Ok(Err(_)) => return Err("推送通道关闭".to_string()),
                    // 暂停时用的是短轮询窗口，到点先回循环看是不是已经恢复 / 超时
                    Err(_) => continue,
                },
            };
            if env.head.msg_type != T_TASK_STATUS {
                continue;
            }
            let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
                continue;
            };
            let gate_result = gate.accept(&frame);
            if !gate_result.accepted {
                continue;
            }
            if gate_result.boot_changed {
                return Err("算法节点重启（boot_id 变化），本体任务已失效".to_string());
            }
            let Some(task) = frame.task_for(&task_id) else {
                continue;
            };
            // 到达**本段最后一个目标**：狗要在这点上做作业（`hold_at_point`）。
            // 接下来本体还会发 `navigation.settling` / `navigation.navigating` / 段终态，
            // 但那串 `navigating` 是段任务收尾、**狗没走**——告诉 5009 pump 别把点级
            // AI 窗口当成「已离开航点」，也别在停留期间把航段窗口打开
            // （2026-12-02 `TK-1202-28` 17:49：点窗开了 3 秒就被收）。
            if task.stage == "navigation.goal_arrived"
                && task
                    .detail_index
                    .is_some_and(|index| index >= 0 && index as usize + 1 >= round_points)
                && let Some(active) = self.active.lock().await.clone()
            {
                let mut guard = active.lock().await;
                if let Some(active) = guard.as_mut()
                    && active.task_code == plan.task_code
                {
                    active.holding_point = true;
                }
            }
            seen_lifecycle = task.lifecycle.clone();
            seen_stage = task.stage.clone();
            if task.progress.is_some() {
                seen_progress = task.progress;
            }
            // 「真的在走」的判据是 progress / 里程 / 到点下标，加上 1315 的「多久没动」
            // 在段内变小过（→ 又动了一次），不是阶段串：
            // 本体受理后第一帧就是 `lifecycle=running stage=navigation.navigating`，
            // 拿它当「已起步」就什么都看不出来（见 [`MotionWatch`]）。
            let still = self.body_still_for().await;
            let moved = motion.observe(
                task.progress,
                self.body_odometer().await,
                task.detail_index,
                still,
            );
            // 起步看门狗（精简版）：已受理但一直停在排队 / 载图定位，就当场给结论，
            // 不要对着一条没开始的任务等到 180s/点 的段预算用完（巡检那边会补
            // 5004→5006，导航段干脆直接报，减少与本体状态机的互相干扰）。
            let starting = task.lifecycle == "pending" || task.stage == "navigation.localizing";
            if starting && !started {
                // 暂停期间不判「受理了没开始」：狗本来就不该动
                if !clock.is_paused() {
                    let waited = accepted_at.elapsed();
                    if waited >= START_STALL_TIMEOUT {
                        return Err(format!(
                            "本体受理了导航任务但 {}s 都没开始执行（lifecycle={} stage={} \
                             task_state={}）：确认本体不在通用（手动）模式、没有残留任务/遥控器抢权",
                            waited.as_secs(),
                            task.lifecycle,
                            task.stage,
                            frame.robot_task_state
                        ));
                    }
                }
            } else if !starting && !started {
                started = true;
                info!(
                    "导航段起步：本体开始执行（{}，受理后 {}ms）",
                    task.stage,
                    accepted_at.elapsed().as_millis()
                );
            }
            // 定位丢失：本体在特征重复的长直道上经常不报错、只是挂着
            // `navigation.navigating` 反复规划（位姿早就不对了）。与巡检（`patrol.rs`）
            // 同一口径：持续 [`LOCALIZATION_LOST_GRACE`] 就主动收尾，平台按计划级
            // 「定位重试」从断点重派。
            //
            // 以前只有巡检形态有这条判决（导航是 2026-12-02 起的**默认**形态）：同样的
            // 现场在导航段只能等段预算到期，结论是「导航任务超时」/「本段底盘未被驱动」
            // ——文案不含「定位」，平台按**航点异常策略**处理，配了「跳过继续」就把整点
            // 作业静默跳掉，而巡检形态给的是「定位失效」+ 定位重试。
            //
            // 两种帧不判：
            // ① 起步（`pending` / `navigation.localizing`）：本体正在载图重定位，`121` 是过程；
            // ② 停在航点上做作业（`navigation.goal_arrived|settling|succeeded`）：狗本来就
            //    不该动，这时抖一下不代表这一段跑不下去。
            let at_point = crate::actions::ai_patrol::is_point_stage(&task.stage);
            if loc_status_lost(frame.loc_status) && !starting && !at_point {
                let since = *loc_lost_since.get_or_insert_with(tokio::time::Instant::now);
                // 暂停期间不算「定位失效」：那时本体位姿不动，重新载图反而会重置它
                if !clock.is_paused() && since.elapsed() > loc_lost_grace {
                    return Err(format!(
                        "定位失效：5009 定位状态 {}（{}）已持续 {}s，导航无法继续\
                         （第 {} 点起，本轮预算 {}s）。长直道 / 周围特征重复的路段常见；\
                         平台会按计划级「定位重试」从断点重新派单",
                        frame.loc_status,
                        crate::zhpro::mapping::describe_loc_status(frame.loc_status),
                        since.elapsed().as_secs(),
                        absolute_start + 1,
                        budget.as_secs()
                    ));
                }
            } else {
                loc_lost_since = None;
            }
            // 「受理了、5009 也说在跑，但底盘不动」：现场 2026-12-03 `TK-1203-30`
            // 第 10 点，本体停在 remote 模式、`ctrl_source=1`（APP/平板），nav2 的
            // cmd_vel 全被丢掉，狗在 P9 上一厘米没动，而客户端只能等满 180s 报「超时」。
            // 现在 grace 内一点没动 → 先对齐控制权、再补一次「暂停 → 继续」（现场人工
            // 验证过的解法）；还不动就当场给结论（文案带 ctrl_source / 模式 / progress）。
            //
            // 只在「该在走的阶段」判（[`is_travel_stage`]）：到点停留 / 段尾作业时狗本来就
            // 站着不动，拿它算「没驱动底盘」会打断真实作业（AI / 拍照 / 测温）。
            //
            // 看门狗的「卡住」有两个来源，任一成立就动手：
            // ① `ctrl_source` 已知且不是 3（3 = 本体内部任务）——老口径；
            // ② **1315 说它确实一直没动**（`still_for` ≥ grace）：一段一个目标时 `progress`
            //    可能整段是 `None`、`mile_data` 恒 0，光靠 ① 会漏掉「`ctrl_source=3` 但
            //    根本没驱动底盘」这一大类 —— 2026-12-10 `TK-1208-34` 起步点一动不动 3 分钟，
            //    看门狗整段沉默，最后只能等 180s 预算到期被判「没驱动底盘」→ 重启
            //    `dog_task`（现场看到「变蓝灯、直接趴下、约 1 分钟才站起来继续走」），
            //    而现场人工点一次「暂停 → 继续」立刻就走了。
            //
            // ② 要排除「本体自己在跑、只是规划器拒绝出轨迹」：那种情况故障码
            // （[`PLANNING_FAULT_CODES`]）每 5s 一条，补暂停/恢复不但没用，还会顺带切一次
            // 导航模式（重置已收敛的定位，可能白载一份 6.5~8.8 GB 的图）。
            // `moved` 可能是**溜车**造成的：控制权没交回本体任务时，车在坡上滑下去，
            // 5009 `progress` / 1315 里程照样在涨。所以只有控制权已对齐（或未知）时，
            // 才用 `!moved` 关掉「原地不动」分支；控制权没对齐时不管动没动都要进看门狗，
            // 否则会一直等到段预算到期，最后只报一句笼统的「导航任务超时」。
            if !starting && !task.is_terminal() && !clock.is_paused() {
                let (ctrl_source, robot_mode) = self.body_control().await;
                let control_unaligned = ctrl_source.is_some_and(|source| source != 3);
                // 段内一厘米没动多久（与「本段要求它动多久」取小，见 `body_still_for`）
                let stood_still_for = if moved {
                    None
                } else {
                    still.map(|still| still.min(accepted_at.elapsed()))
                };
                let stood_still = stood_still_for.is_some_and(|still| still >= stall_grace);
                let blocked = if stood_still && ctrl_source == Some(3) {
                    // 本体自己在跑、规划器却一直报规划类故障：那是「这个点进不去」
                    // （见 [`waypoint_stall_reason`]），不是底盘没被驱动
                    self.client
                        .recent_fault_codes(stall_grace)
                        .await
                        .iter()
                        .any(|code| PLANNING_FAULT_CODES.contains(code))
                } else {
                    false
                };
                let should_watch = is_travel_stage(&task.stage)
                    && (control_unaligned || (stood_still && !blocked));
                if should_watch {
                    let waited = accepted_at.elapsed();
                    if waited >= stall_timeout {
                        return Err(nav_stall_message(
                            round_points,
                            budget,
                            &task.lifecycle,
                            &task.stage,
                            task.progress,
                            ctrl_source,
                            robot_mode.as_deref(),
                        ));
                    }
                    if !nudged && waited >= stall_grace {
                        nudged = true;
                        warn!(
                            "导航段起步卡住：{}s 内{}（lifecycle={} stage={} \
                             progress={:?} {} 模式={:?}，1315 已 {}s 没动）：强制拿控制权，\
                             再补一次「暂停 → 继续」",
                            waited.as_secs(),
                            if control_unaligned {
                                "控制权没交回本体任务（即使有位移也可能是溜车）"
                            } else {
                                "底盘一点没动"
                            },
                            task.lifecycle,
                            task.stage,
                            task.progress,
                            describe_ctrl_source(ctrl_source),
                            robot_mode,
                            stood_still_for
                                .map(|still| still.as_secs().to_string())
                                .unwrap_or_else(|| "未知".to_string()),
                        );
                        self.mark_auto_nudge().await;
                        self.force_take_control().await;
                        Self::nudge_stalled_start(&self.client, &task_id).await;
                    }
                }
            }
            if !return_trip && let Some(index) = task.detail_index.filter(|index| *index >= 0) {
                // 段首有些固件（假本体也是）就把 `last_arrived_goal.index` 填成 0：
                // 只有下标 > 0 或阶段真的在航点上（`goal_arrived` / `settling` /
                // `succeeded`）才算「到过这个目标」。
                let arrived = index > 0 || crate::actions::ai_patrol::is_point_stage(&task.stage);
                if arrived {
                    let seg_index = index.min(round_points.saturating_sub(1) as i64);
                    arrived_in_segment =
                        Some(arrived_in_segment.map_or(seg_index, |prev| prev.max(seg_index)));
                    let done = absolute_start.saturating_add(seg_index as usize + 1);
                    let mut completed = self.completed.lock().await;
                    if done > *completed && done <= total {
                        *completed = done;
                    }
                    let target = segment_failed_target(
                        arrived_in_segment,
                        absolute_start,
                        round_points,
                        total,
                    );
                    *self.failed_index.lock().await = Some(target as i64);
                }
            }
            // 目标点被障碍物占了：本体停在原地反复报规划失败
            // （`13378 无有效绕障轨迹，机器人离障碍物太近，等待中` 就是它）。
            // 以前只能等段预算跑完再报一句「导航任务超时」，配了「跳过继续」的现场
            // 就只能看着狗干等（见 [`waypoint_stall_reason`]）。
            // 时钟基线是「本段开始要求它动」，而不是「上一次动」（见 [`StallWatch`]）。
            let unmoved = self.body_unmoved_for().await;
            stall.observe(&task.stage, unmoved, stall_window);
            if !clock.is_paused()
                && !task.is_terminal()
                && let Some(stalled_for) = stall.waiting(unmoved)
                && stalled_for >= stall_window
            {
                // 本段内已到过的最后一个目标 → 下一目标；一个都没到就是本段第一个目标
                // （见 [`segment_failed_target`]，不能拿段尾兜底）。
                let target =
                    segment_failed_target(arrived_in_segment, absolute_start, round_points, total);
                let faults = self.client.recent_fault_codes(stalled_for).await;
                if let Some(reason) =
                    waypoint_stall_reason(target, total, stall_window, stalled_for, &faults)
                {
                    // 第一次满窗先让一次：挡住路的往往是人 / 临时堆物，一会儿就走。
                    // 直接报「进不去」会让平台把整个航点的作业跳掉（2026-12-04 现场）。
                    if stall.excuse() {
                        warn!(
                            "导航段（第 {} 点起）：P{} 已经 {}s 没动、期间 {} 次规划失败，\
                             先给障碍物让开的机会（再等 {}s 才给「进不去」的结论）",
                            absolute_start + 1,
                            target + 1,
                            stalled_for.as_secs(),
                            faults.len(),
                            stall_window.as_secs()
                        );
                        continue;
                    }
                    warn!(
                        "导航段（第 {} 点起）判定航点 P{} 到不了: {reason}",
                        absolute_start + 1,
                        target + 1
                    );
                    // 精确记下「进不去的是哪个点」：段里可能有多个目标，拿段尾兜底会错
                    *self.failed_index.lock().await = Some(target as i64);
                    return Err(reason);
                }
            }
            if task.is_terminal() {
                let result = terminal_result(task);
                let result = match result {
                    Err(error) if is_cancel_failure(&error) => Err(error),
                    Err(error) if is_localization_failure(&error) => {
                        Err(format!("定位失效：{error}"))
                    }
                    Err(error) => {
                        let faults = self
                            .client
                            .recent_fault_codes(LOCALIZATION_FAULT_WINDOW)
                            .await;
                        Err(describe_terminal_failure(&error, &faults))
                    }
                    ok => ok,
                };
                if result.is_ok() {
                    *self.nav_task_id.lock().await = None;
                } else {
                    let target = segment_failed_target(
                        arrived_in_segment,
                        absolute_start,
                        round_points,
                        total,
                    );
                    *self.failed_index.lock().await = Some(target as i64);
                }
                return result;
            }
        }
    }
}
