//! 巡检形态（`5000 kind=4`）：先写本体 `nav_paths`，再下发一条巡检任务。

use super::super::code::*;
use super::super::failure::*;
use super::super::payload::*;
use super::super::plan::*;
use super::super::stall::*;
use super::super::timeout::*;
use super::super::watch::*;
use super::RouteRunner;
use crate::zhpro::protocol::*;
use serde_json::Value;
use std::time::Duration;
use tracing::{debug, info, warn};

impl RouteRunner {
    /// 巡检模式（`5000 kind=4`，与官方 App 一致）执行整条航线。
    ///
    /// 流程：切导航模式 → 设避障等级 → **把路线写成本体路径**（`4024`，已存在则 `4028`）
    /// → 下发一条巡检任务 → 跟 `5009 patrol.*` 到终态。
    /// 到点动作（停留/拍照）与返程都由本体 ALG 执行，客户端不再逐点作业。
    pub(crate) async fn run_patrol(
        &self,
        plan: &FlightPlan,
        total: usize,
    ) -> Result<ExecutionOutcome, String> {
        // 巡检只用原始航点：闭环/返程由 `end_task` 让本体处理，不再补回首点。
        //
        // 断点续跑：**只把断点之后的航点写进本体路径**（之前走过的点不再执行）。
        // `offset` 是本轮下标 → 原始下标的偏移，进度上报 / 终点卡死判定都要加回去。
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
                "断点续跑：跳过前 {offset} 个航点，从 P{} 开始（本体路径只写 {} 个点，共 {total} 个）",
                offset + 1,
                points.len()
            );
        }
        let map_id = plan.robot_map_dir();
        let path_id = format!(
            "{}-{}",
            self.patrol_path_prefix.lock().await.as_str(),
            plan.task_code
        );
        let min_battery = *self.min_recharge_battery.lock().await;

        // 0) 低电守卫：本体 ALG 的 `min_recharge_battery` 语义是「低于阈值就中断巡检回起点」，
        //    如果**起步时**就已经不高于阈值，它会先中断、再因为还没采到起点位姿而报
        //    `origin pose unavailable for return-to-start`——现场完全看不出是电量问题。
        //    这里提前拦掉，给一句人能看懂的话。
        //    ⚠️ 只认**可信**读数：坏帧 / 过期（`None`）不拦，交给本体兜底。
        let threshold = *self.min_recharge_battery.lock().await;
        let battery = *self.battery_percent.lock().await;
        match low_battery_check(battery, threshold) {
            LowBattery::Reject(message) => {
                warn!("巡检任务拒绝下发: {message}");
                return Ok(self.outcome(false, message, total).await);
            }
            LowBattery::Unknown => warn!(
                "巡检任务 {}：本体可用电量未知（坏帧 / 过期），跳过低电守卫，\
                 由本体 min_recharge_battery 兜底",
                plan.task_code
            ),
            LowBattery::Pass => {}
        }

        // 0) 链路已经死了就别装下发：断链后重连会换新的 `ZhProClient`，本 runner 的
        //    通道永久关闭（收不到 5009、发不出 5002）。再往下走只能等到预算用完，
        //    报一句假的「巡检任务超时」——见 [`BODY_LINK_LOST`]。
        if self.body_link_lost() {
            warn!("巡检任务 {} 拒绝下发: 本体链路已断", plan.task_code);
            return Err(BODY_LINK_LOST.to_string());
        }

        // 1) 控制权：4044/5000 都在 4000~5999 非白名单区间，没控制权网关不转发。
        //
        // ⛔ **这里不许再发 `1302 cmd=62`（切导航模式）**。派单链路已经在
        // `handlers/task.rs` 的定位守卫**之前**切过一次（官方顺序：`1204` →
        // `1302 cmd=62` → 选图定位 → 建任务，见 `business/README.md`「定位与「机器狗
        // 不在图上」」），而**切模式会把已经收敛的定位上下文重置掉**。以前在 4030
        // 收敛之后、4024/5000 之前又补了一次 cmd=62，现场表现就是：
        // 「下发后 5 s 内定位准确一次 → 1~2 s 后位姿飘走 → 再过半分钟才重新收敛、
        // 狗才开始动」——那半分钟就是被自己重置出来的全量重定位。
        // `ensure_control` 是幂等的（已持有直接返回），只补 1204 的缺失（网关会丢 5000）。
        if let Err(e) = self.client.ensure_control().await {
            warn!("取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
        }
        // 1) 避障等级：导航每次回到 STANDBY 会恢复为 40，任务启动后必须重设
        let stage = std::time::Instant::now();
        self.apply_avoid_level(plan.avoid_level).await;
        let avoid_ms = stage.elapsed().as_millis();

        // 2) 把航线写成本体路径（巡检任务的航点/动作全在路径文件里）
        let stage = std::time::Instant::now();
        self.ensure_nav_path(&map_id, &path_id, &points).await?;
        let path_ms = stage.elapsed().as_millis();
        if let Some(elapsed) = self.dispatch_elapsed_ms().await {
            // 现场「点了开始执行到狗动起来」的时间线：这一行给「收到任务 → 路径就绪」
            info!(
                "任务 {} 下发前置就绪：收到 task_dispatch 后 {elapsed}ms（避障等级 {avoid_ms}ms，写本体路径 {path_ms}ms）",
                plan.task_code
            );
        }

        // 3) 下发巡检任务并跟到终态（能力忙按 §13897 退避重试）
        let data = patrol_task_payload(plan, &map_id, &path_id, min_battery);
        debug!(
            "5000 kind=4 载荷（{total} 个航点，本轮 {} 个）: {data}",
            points.len()
        );
        let mut busy_waits = 0_u32;
        // 本轮超时预算：`180 s/点` 是**下界**，长航段按几何估出来的时间会把它顶上去
        // （见 [`patrol_timeout_secs`]）。不按几何算的话，一条 181 m 的航段就吃掉
        // 2 个点的全部预算，狗差 1 秒跑完也会被判「超时」。
        let round_points = total.saturating_sub(offset).max(1);
        let budget = Duration::from_secs(patrol_timeout_secs(
            &points,
            plan.patrol_speed(),
            round_points,
        ));
        info!(
            "巡检超时预算: {}s（本轮 {round_points} 个航点，总里程 {:.0} m，估速 {PATROL_EST_SPEED} m/s）",
            budget.as_secs(),
            route_length(&points)
        );
        loop {
            if self.is_cancelled() {
                return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
            }
            if self.body_link_lost() {
                return Err(BODY_LINK_LOST.to_string());
            }
            let stage = std::time::Instant::now();
            self.wait_body_idle(IDLE_WAIT).await;
            let idle_ms = stage.elapsed().as_millis();
            if let Some(elapsed) = self.dispatch_elapsed_ms().await {
                debug!(
                    "任务 {} 等本体空闲 {idle_ms}ms（到发 5000 前共 {elapsed}ms）",
                    plan.task_code
                );
            }
            let error = match self.create_patrol_task(&data, total, offset, budget).await {
                Ok(()) => {
                    info!(
                        "巡检任务完成: {path_id}（{total} 个航点，本轮从 P{} 开始）",
                        offset + 1
                    );
                    return Ok(self.outcome(true, "巡检完成".to_string(), total).await);
                }
                Err(e) => e,
            };
            if self.is_cancelled() {
                return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
            }
            self.abort_task().await;
            if is_capability_busy(&error) {
                busy_waits += 1;
                if busy_waits > BUSY_RETRIES {
                    return Ok(self
                        .outcome(false, capability_busy_give_up("巡检任务", &error), total)
                        .await);
                }
                warn!(
                    "本体能力忙（13897），{}s 后重试 {busy_waits}/{BUSY_RETRIES}",
                    BUSY_BACKOFF.as_secs()
                );
                // 13897 = 本体上还有一条任务没结束。厂商 2026-12 起不再提供 `.1` 凭据，
                // 「重启 dog_task」那条兜底没了：第一次重试就先按 5009 报的任务号清一次。
                if busy_waits == 1 {
                    self.clear_residual_body_task().await;
                }
                tokio::time::sleep(BUSY_BACKOFF).await;
                // ⛔ 第一次 13897 **不许**补 `1302 cmd=62`。
                //
                // 2026-12-01 `TK-1201-24` 现场：`4030` 刚在 11:46:05 收敛到
                // `100`，11:46:06 的 `5000` 被回 13897（本体上一轮刚收尾，导航能力
                // 还没释放）；重试前补的那发 cmd=62 在 11:46:11 把刚收敛的定位
                // 又重置成 `0`，11:46:12→11:46:31 白做一次全量重定位，狗 11:46:33
                // 才动——就是现场「定位准过一次 → 飘走 → 过半分钟才动」。
                //
                // 所以第一次重试只补控制权（1204），**不切模式**；连续 2 次以上
                // 才当作「本体可能停在通用（手动）模式」，那时才切回导航。
                if busy_waits == 1 {
                    info!(
                        "本体能力忙（13897）第 1 次重试：只补控制权，不切导航模式\
                         （切模式会重置刚收敛的定位）"
                    );
                    if let Err(e) = self.client.ensure_control().await {
                        warn!("重试前取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
                    }
                } else if let Err(e) =
                    crate::zhpro::teleop::enter_navigation_mode(&self.client).await
                {
                    // 连续 busy 才怀疑「本体停在通用（手动）模式」。
                    warn!("连续能力忙，重试前切导航模式失败: {e}");
                }
                continue;
            }
            return Ok(self
                .outcome(
                    false,
                    format!("巡检任务失败: {error}（path={path_id} map={map_id}）"),
                    total,
                )
                .await);
        }
    }

    /// 确保本体上存在这条巡检路径：先 `4024` 添加，失败（多半是已存在）再 `4028` 覆盖。
    pub(crate) async fn ensure_nav_path(
        &self,
        map_id: &str,
        path_id: &str,
        points: &[Waypoint],
    ) -> Result<(), String> {
        // 板端能不能同时识别多个模型：决定「一个点配了几个 AI 动作要不要把等待拉长」
        let ai_parallel = match self.active.lock().await.clone() {
            Some(shared) => shared.lock().await.as_ref().is_some_and(|a| a.ai_parallel),
            None => false,
        };
        let add = add_nav_path_payload(map_id, path_id, points, ai_parallel);
        match self.client.call(T_PATH_ADD, add).await {
            Ok(_) => {
                info!("已写入本体巡检路径: {path_id}（{} 个点）", points.len());
                Ok(())
            }
            Err(first) => {
                debug!("4024 添加路径失败（{first}），改用 4028 覆盖");
                let modify = modify_nav_path_payload(map_id, path_id, path_id, points, ai_parallel);
                match self.client.call(T_PATH_MODIFY, modify).await {
                    Ok(_) => {
                        info!("已覆盖本体巡检路径: {path_id}（{} 个点）", points.len());
                        Ok(())
                    }
                    Err(second) => Err(format!("写本体路径失败（4024: {first}；4028: {second}）")),
                }
            }
        }
    }

    /// 下发一次 `5000 kind=4` 并跟到终态。
    ///
    /// 进度取 `5009 detail.last_arrived_point.index`（巡检是**0-based**，到点即 `index+1`）；
    /// 其余（终态、boot_id 变化、取消）与导航模式一致。
    ///
    /// `total` 是**整条路线**的航点数，`offset` 是本轮起点（断点续跑）：本体回报的
    /// `detail_index` 是本轮下标，进度 / 终点判定都要加回 `offset` 才是原始下标。
    ///
    /// `budget` 是本轮的总超时（见 [`patrol_timeout_secs`]）。
    pub(crate) async fn create_patrol_task(
        &self,
        data: &Value,
        total: usize,
        offset: usize,
        budget: Duration,
    ) -> Result<(), String> {
        let mut rx = self.client.subscribe();
        let reply = self.client.call(T_TASK_CREATE, data.clone()).await?;
        debug!("5001 应答（巡检）: {reply}");
        let task_id = reply
            .get("task_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if task_id.is_empty() {
            return Err("巡检任务未返回 task_id".to_string());
        }
        *self.nav_task_id.lock().await = Some(task_id.clone());
        info!("巡检任务已受理: {task_id}（{total} 个航点，path 见 5000 载荷）");
        if let Some(elapsed) = self.dispatch_elapsed_ms().await {
            // 「点了开始执行 → 本体受理 5000」：这一段全在客户端 + 本体通信上，
            // 超过几秒就说明卡在了门禁 / 重定位 / 重试上（日志上看前面的分段）
            info!(
                "任务下发耗时：收到 task_dispatch → 本体受理 5000 共 {elapsed}ms（含等本体空闲）"
            );
        }

        // 预算的下界是 180 s/点（老行为），长航段由几何估出来顶上去；断点续跑只算剩下的点。
        let round_points = total.saturating_sub(offset).max(1);
        // 暂停期间不计入超时预算与各个看门狗（见 [`PauseClock`]）
        let mut clock = PauseClock::new(budget);
        let mut gate = crate::zhpro::status::SeqGate::default();
        // 任务被本体排进 `pending_task`（已受理、等旧任务停稳 / 释放资源）后多久
        // 还没真正驱动底盘就判失败。这不是「跑得慢」，是那条 5000 根本没生效：
        // 尾巴灯不会变成任务色，平台却一直显示执行中。
        let mut pending_since: Option<tokio::time::Instant> = None;
        // 5009 持续报「重定位中 / 定位丢失 / 定位失败」的起点（见 `LOCALIZATION_LOST_GRACE`）
        let mut loc_lost_since: Option<tokio::time::Instant> = None;
        // 起步看门狗：`5001` 已经给了 task_id，可本体一直没驱动底盘（见 [`START_STALL_GRACE`]）。
        // 现场验证过的解法就是这里自动补的那一对 `5004` / `5006`。
        let (stall_grace, stall_timeout) = *self.start_watchdog.lock().await;
        // 「航点进不去」的判定窗 + 时钟（本体在点上停留时 `moved_at` 也会停走，见 [`StallWatch`]）
        let stall_window = *self.waypoint_stall_window.lock().await;
        let mut stall = StallWatch::new();
        let mut accepted_at = tokio::time::Instant::now();
        // 见到过「已经起步」的 5009 帧（`patrol.navigating` 及之后）就再也不看这个看门狗
        let mut started = false;
        // 「暂停 / 恢复」一条任务只补一次
        let mut nudged = false;
        loop {
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            // 从暂停恢复：把这一段的时长从预算里扣掉，并把所有看门狗的起算点一起后移，
            // 否则「暂停 3 分钟」会被“排队超时 / 起步卡住 / 终点卡死”各自当成真的故障。
            if let Some(paused_for) = clock.sync(self.is_paused()) {
                accepted_at += paused_for;
                for since in [pending_since.as_mut(), loc_lost_since.as_mut()]
                    .into_iter()
                    .flatten()
                {
                    *since += paused_for;
                }
                // 「航点 / 终点进不去」的时钟直接重新起算：暂停期间不该动，别把这段算进去
                stall.restart();
                info!(
                    "巡检任务暂停 {}s（累计 {}s，本轮预算 {}s）不计入超时与看门狗，恢复后继续跟 5009",
                    paused_for.as_secs(),
                    clock.paused_total.as_secs(),
                    clock.budget.as_secs()
                );
            }
            if clock.expired() {
                return Err(timeout_message(round_points, budget));
            }
            let remaining = clock.remaining();
            // 等 5009，同时盯本体链路：断链后旧 client 的推送/发送都没了，
            // 与其干等满预算报假的「超时」，不如当场说清楚（见 [`BODY_LINK_LOST`]）。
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
            let found = frame.task_for(&task_id).cloned();
            // 起步看门狗（现场 2026-12：`5000` 受理了、狗就是不动，尾巴灯停在普通遥控色）：
            // 5009 里**根本没有这条任务**，或者它还停在
            // `pending` / `patrol.preparing|localizing|capturing_origin`，都算「没开始执行」。
            // 先自动补一对 `5004` / `5006`（等价人工点「暂停 → 继续」），补完还不动作结论。
            let stalling = found.as_ref().is_none_or(|task| {
                !task.is_terminal() && in_patrol_start_stage(&task.lifecycle, &task.stage)
            });
            if stalling && !started {
                // 暂停期间不判「受理了没开始」：
                // 一是不该判（狗本来就不该动），二是补的那对 5004 → 5006 会把操作员
                // 按下的暂停悄悄解开。
                if !clock.is_paused() {
                    let waited = accepted_at.elapsed();
                    let detail = match found.as_ref() {
                        Some(task) => {
                            format!("5009 lifecycle={} stage={}", task.lifecycle, task.stage)
                        }
                        None => "5009 里还没有这条任务".to_string(),
                    };
                    // 本体自己在重定位（121 / 状态不新鲜）时先别踢：那是在忙，不是没接上。
                    // 现场那次是「定位已经准确了狗还不动」，所以这一脚要踢的是这个状态。
                    let localizing = frame.loc_status == 121 || !frame.loc_fresh;
                    if !nudged && waited >= stall_grace && !localizing {
                        nudged = true;
                        warn!(
                            "巡检任务 {task_id} 已受理 {}s 但本体一直没驱动底盘（{detail}，\
                             task_state={} loc={}）：强制拿控制权，再补一次「暂停 / 恢复」\
                             （5004 → 5006，等价现场点「暂停 → 继续」）",
                            waited.as_secs(),
                            frame.robot_task_state,
                            frame.loc_status
                        );
                        self.mark_auto_nudge().await;
                        self.force_take_control().await;
                        Self::nudge_stalled_start(&self.client, &task_id).await;
                    } else if waited >= stall_timeout {
                        let nudge_note = if nudged {
                            "已自动补过一次「暂停 / 恢复」仍不驱动底盘"
                        } else {
                            "本体没有把这条任务接上"
                        };
                        return Err(format!(
                            "本体受理了巡检任务但 {}s 都没开始执行（{detail}，本体 task_state={} \
                             loc={}）：{nudge_note}。多半是本体停在\
                             普通遥控模式 / 导航能力被其它任务占着——先确认遥控器已断电、本体上\
                             没有残留任务；仍不行就在业务控制台点「重启算法服务」（只重启 .1 的 \
                             dog_task，腿不掉力）后重新下发",
                            waited.as_secs(),
                            frame.robot_task_state,
                            frame.loc_status
                        ));
                    }
                }
            } else if !stalling {
                // 已经起步（或在终态）：起步看门狗这一轮不再需要
                if !started && let Some(elapsed) = self.dispatch_elapsed_ms().await {
                    // 真正「狗开始动」的那一刻：现场反馈「从点击到动起来很久」就看这一行
                    info!(
                        "任务起步耗时：收到 task_dispatch → 本体开始执行共 {elapsed}ms（阶段={}）",
                        found
                            .as_ref()
                            .map(|task| task.stage.as_str())
                            .filter(|stage| !stage.is_empty())
                            .unwrap_or("-")
                    );
                }
                started = true;
            }
            let Some(task) = found.as_ref() else {
                continue;
            };
            // 只认「还在排队」：current_task 里已经是这条任务就不算 pending
            let pending = frame
                .current
                .as_ref()
                .is_none_or(|current| current.task_id != task_id)
                && frame
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.task_id == task_id);
            if pending {
                let since = *pending_since.get_or_insert_with(tokio::time::Instant::now);
                // 已经补过「暂停 / 恢复」就不再按 60s 判死：那一下可能真的把它从队列里踢出来，
                // 是否给结论交给起步看门狗（`START_STALL_TIMEOUT`）。
                // 暂停期间排队超时也不算：操作员按着暂停，本体本来就不会启动。
                if !clock.is_paused() && since.elapsed() > PENDING_TIMEOUT && !nudged {
                    return Err(format!(
                        "任务在 pending_task 排队超过 {}s 仍未启动（本体上还有一条没结束的任务 / \
                         导航能力没释放），任务未真正执行",
                        PENDING_TIMEOUT.as_secs()
                    ));
                }
            } else {
                pending_since = None;
            }
            // 巡检 `last_arrived_point.index` 从 0 开始；`point_completed` 时才算本点作业做完，
            // 这里用它推进度（至少到点就记 1，避免拍照失败时进度卡住）
            // 本体回报的是**本轮**下标（0 基）：加回断点偏移才是整条路线的进度
            let absolute = task
                .detail_index
                .filter(|index| *index >= 0)
                .map(|index| index + offset as i64);
            if let Some(index) = absolute {
                let done = (index + 1) as usize;
                let mut completed = self.completed.lock().await;
                if done > *completed && done <= total {
                    *completed = done;
                }
            }
            // 目标点被障碍物占了：本体停在原地反复报规划失败（`13377` / `13378` / `13446`）。
            // 中途中点一样会卡，不能只在「只剩最后一个点」时才管（见 [`waypoint_stall_reason`]）
            // ——现场配了「跳过继续」却一直干等，就是因为这里没有结论可上报。
            // 暂停期间狗本来就不动，不判；时钟基线是「进入行进阶段」，不是「上一次动」
            // （巡检在本体侧停留时 `moved_at` 也会停走，见 [`StallWatch`]）。
            let unmoved = self.body_unmoved_for().await;
            stall.observe(&task.stage, unmoved, stall_window);
            if !clock.is_paused()
                && !task.is_terminal()
                && let Some(stalled_for) = stall.waiting(unmoved)
                && stalled_for >= stall_window
            {
                let target = stalled_target(absolute, offset, total);
                let faults = self.client.recent_fault_codes(stalled_for).await;
                if let Some(reason) =
                    waypoint_stall_reason(target, total, stall_window, stalled_for, &faults)
                {
                    // 第一次满窗先让一次（临时障碍物一会儿就走，见 [`StallWatch`]）
                    if stall.excuse() {
                        warn!(
                            "巡检任务 {task_id}：P{} 已经 {}s 没动、期间 {} 次规划失败，\
                             先给障碍物让开的机会（再等 {}s 才给「进不去」的结论）",
                            target + 1,
                            stalled_for.as_secs(),
                            faults.len(),
                            stall_window.as_secs()
                        );
                        continue;
                    }
                    warn!(
                        "巡检任务 {task_id} 判定航点 P{} 到不了: {reason}",
                        target + 1
                    );
                    // 精确记下「进不去的是哪个点」：终态上报带给平台，套的是这个点的 `onFail`
                    *self.failed_index.lock().await = Some(target as i64);
                    return Err(reason);
                }
            }
            // 终点卡死：只剩最后一个航点没到，而本体在反复报「规划不出到目标的轨迹」。
            // 不能等 180 s/点 的总超时：那时现场已经对着「执行中」干等十几分钟了。
            // 计时同样走 [`StallWatch`]：到点后本体停留 / 作业那几十秒不算，
            // 从真的要求它往终点走的那一刻起算（否则停留一长，一被人挡就秒判）。
            if absolute.is_some()
                && total >= 2
                && absolute == Some(total as i64 - 2)
                // 暂停期间狗本来就不动，不算「终点进不去」
                && !clock.is_paused()
                && let Some(stalled_for) = stall.waiting(unmoved)
                && stalled_for >= FINAL_POINT_STALL_WINDOW
            {
                let faults = self.client.recent_fault_codes(stalled_for).await;
                if let Some(reason) =
                    final_point_stall_reason(total, absolute, stalled_for, &faults)
                {
                    warn!("巡检任务 {task_id} 判定终点不可达: {reason}");
                    *self.failed_index.lock().await = Some(total as i64 - 1);
                    return Err(reason);
                }
            }
            // 定位丢失：本体在特征重复的长直道上经常不报错、只是挂着「前往 Pn」
            // 反复规划（位姿已经漂了）。持续 [`LOCALIZATION_LOST_GRACE`] 就主动收尾，
            // 让平台按计划级「定位重试」预算从断点重派——否则只能等满 180 s/点 的总超时，
            // 现场看到的是「执行中」干等几十分钟。
            // 起步阶段（载图 / 重定位 / 采起点位姿）里的 121/122 不算「定位失效」：
            // 本体这会儿正在做全量重定位，本来就是「重定位中」（见 `PATROL_START_STAGES`）。
            let starting = in_patrol_start_stage(&task.lifecycle, &task.stage);
            let loc_lost = loc_status_lost(frame.loc_status) && !starting;
            if loc_lost {
                let since = *loc_lost_since.get_or_insert_with(tokio::time::Instant::now);
                // 暂停期间不算「定位失效」：那时本体位姿不动，重新载图反而会重置它
                if !clock.is_paused() && since.elapsed() > LOCALIZATION_LOST_GRACE {
                    return Err(format!(
                        "定位失效：5009 定位状态 {}（{}）已持续 {}s，巡检无法继续。\
                         长直道 / 周围特征重复的路段常见；平台会按计划级「定位重试」\
                         从断点重新派单",
                        frame.loc_status,
                        crate::zhpro::mapping::describe_loc_status(frame.loc_status),
                        since.elapsed().as_secs()
                    ));
                }
            } else {
                loc_lost_since = None;
            }
            if task.is_terminal() {
                let threshold = *self.min_recharge_battery.lock().await;
                let battery = *self.battery_percent.lock().await;
                // 终态后「本体有没有真的把导航能力放掉」由 5009 pump 统一兜
                // （`release_nav_capability`：不是 idle 就补 5002 + 等 idle）。
                // 这里只在成功时摘掉 task_id；失败路径保留它，让外层 `abort_task`
                // 能用真实 id 发 5002。
                let result =
                    terminal_result(task).map_err(|e| explain_patrol_error(&e, threshold, battery));
                let result = match result {
                    // 取消就是取消（遥控器抢权 / 人工取消）：**不**去回看故障码，更不能
                    // 打「定位失效」——否则平台会按计划级「定位重试」自动重派，变成
                    // 「抢权 → 取消 → 自动重派 → 再被抢权」的循环。
                    Err(error) if is_cancel_failure(&error) => Err(error),
                    // 文案已经能认出定位类失败：直接打标，平台按计划级预算从断点重派
                    Err(error) if is_localization_failure(&error) => {
                        Err(format!("定位失效：{error}"))
                    }
                    // 本体原文可能是英文 / 只给故障码：回头看一眼 4021 的码值。
                    // 长直道上先是反复报定位类故障，再以一句别的错误终止——只看
                    // `error_message` 会把它当成普通失败，白白错过自愈机会。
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
                } else if let Some(index) = absolute {
                    // 失败的是哪个点：行进中断 = 目标点（最近到过的 +1），到点作业中断 = 当前点。
                    // `waypointIndex` 只表示「最近到过」，单靠它套 `onFail` 会退到上一个点
                    // （与导航模式同一个问题，见 `RouteRunner::failed_index`）。
                    let failed = if is_travel_stage(&task.stage) {
                        index + 1
                    } else {
                        index
                    };
                    *self.failed_index.lock().await = Some(failed.clamp(0, total as i64 - 1));
                }
                return result;
            }
        }
    }
}
