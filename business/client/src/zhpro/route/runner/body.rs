//! 本体侧查询与强制恢复：空闲判定 / 里程 / 控制权 / 重启算法服务 / 收尾清理。

use super::super::cancel::*;
use super::super::code::*;
use super::super::failure::*;
use super::super::plan::*;
use super::super::timeout::*;
use super::super::watch::SegmentControl;
use super::RouteRunner;
use crate::zhpro::protocol::*;
use serde_json::{Value, json};
use std::time::Duration;
use tracing::{debug, info, warn};

/// 段首 `1204` 之后确认 `ctrl_source` 变 3 的窗口。
///
/// `5009` 是 500ms 周期；现场有 0.2s 就变 3 的，也有一直不动的（2026-12-09
/// `TK-1209-36` P16 → P17，60s 内都是 1）。1.2s 覆盖两帧，失败就补 `1302`。
const SEGMENT_CONTROL_SETTLE: Duration = Duration::from_millis(1200);
/// 上面那个窗口里的轮询间隔（与 5009 的周期对齐，省一点空转）
const SEGMENT_CONTROL_POLL: Duration = Duration::from_millis(200);

impl RouteRunner {
    pub(crate) async fn outcome(
        &self,
        success: bool,
        message: String,
        total: usize,
    ) -> ExecutionOutcome {
        ExecutionOutcome {
            success,
            message,
            completed_points: *self.completed.lock().await,
            total_points: total,
            skipped: *self.skipped.lock().await,
        }
    }

    /// 本体现是不是空闲（有状态源时用最近一帧 5009 快照判）
    ///
    /// 与 `wait_body_idle` 同一判据（`task_state=idle` 且没有 current / pending），
    /// 只差「不等下一帧」。快照超过 [`STATUS_FRESH`] 或没装状态源就返回 `false`，
    /// 调用方退回等帧的老行为。
    pub(crate) async fn body_idle_recent(&self) -> bool {
        let state = self.state.lock().await.clone();
        let Some(state) = state else {
            return false;
        };
        let guard = state.lock().await;
        let fresh = guard.status_fresh();
        let idle = guard.body_idle;
        drop(guard);
        fresh && idle
    }

    /// 本体累计里程（1315 `mile_data`）：导航段「到底有没有往前走」的硬指标。
    ///
    /// 没装状态源 / 1315 超过 [`crate::task::state::BODY_STATUS_FRESH`] 没更新就返回
    /// `None`（不判，绝不拿本地的 0 冒充「没动」）。
    pub(crate) async fn body_odometer(&self) -> Option<f64> {
        let state = self.state.lock().await.clone()?;
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            Some(guard.odometer)
        } else {
            None
        };
        drop(guard);
        value
    }

    /// 1315 瞬时线速度模长（m/s）：到点停留期「溜车」判据用。
    ///
    /// 没装状态源 / 1315 超过新鲜窗口没更新 / 该帧没带 `speed` → `None`（**不判**，
    /// 绝不拿本地 0 冒充「没在动」）。
    pub(crate) async fn body_speed_mps(&self) -> Option<f64> {
        let state = self.state.lock().await.clone()?;
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            guard.last_speed_mps
        } else {
            None
        };
        drop(guard);
        value
    }

    /// 本体「已经多久没动过」（1315 里程 / 速度刷新 `moved_at`，见 `RobotState::note_movement`）。
    ///
    /// 「前往某个航点却进不去」靠它：规划类故障 + **停在原地**才是「点到不了」，
    /// 在绕路 / 一直在走不算（见 [`waypoint_stall_reason`]）。
    ///
    /// `None` = 不知道：没装状态源 / 1315 过期 / 上电后本体一次都没动过（`moved_at` 是
    /// 拿第一帧做基准的）。一律**不判**，退回段预算与 [`final_point_stall_reason`] 的老行为。
    ///
    /// ⚠️ 不能只看 1315 `mile_data`：现场 `.246` 实测它恒为 0，`speed` 才是可靠的那个
    /// （`RobotState::note_movement` 已经把两种信号合在 `moved_at` 里）。
    pub(crate) async fn body_unmoved_for(&self) -> Option<Duration> {
        let state = self.state.lock().await.clone()?;
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            guard.moved_for()
        } else {
            None
        };
        drop(guard);
        value
    }

    /// 本体「已经多久没动过」：与 [`Self::body_unmoved_for`] 同一份 1315 数据，
    /// 但「起来之后一次都没动过」算**观测了这么久**（`Some`）而不是「不知道」（`None`）。
    ///
    /// 起步看门狗（[`super::nav`]）用它判「60s 里一厘米没动」：拿 `body_unmoved_for`
    /// 的话，客户端刚起来 / 刚重连（`moved_at` 还是 `None`）就永远判不出来。1315 过期
    /// 仍返回 `None`（现在真的不知道它在不在动）。
    pub(crate) async fn body_still_for(&self) -> Option<std::time::Duration> {
        let state = self.state.lock().await.clone()?;
        let guard = state.lock().await;
        let value = guard.still_for();
        drop(guard);
        value
    }

    /// 本体控制源（1315 `ctrl_source`）与机器模式（`mode`）。
    ///
    /// 本体自己在跑任务时报 `3`（见 `business/server/src/device/gateway/tasks.rs`），
    /// `1` = APP / 平板、`0` = 未知：这两种就“控制权不在本体的任务里”，底盘不会执行
    /// 算法指令（2026-12-03 `TK-1203-30` 第 10 点就是本体停在 `remote` + `ctrl_source=1`）。
    pub(crate) async fn body_control(&self) -> (Option<i64>, Option<String>) {
        let Some(state) = self.state.lock().await.clone() else {
            return (None, None);
        };
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            (guard.ctrl_source, guard.robot_mode.clone())
        } else {
            (None, None)
        };
        drop(guard);
        value
    }

    /// 导航段下发前把控制权对齐一次。
    ///
    /// 本体在段与段之间会把控制权交回 APP（`ctrl_source` 3 → 1）：下一个 `5000` 会被
    /// 受理，但如果本体没重新把控制权拿回算法手里，底盘就不执行 `cmd_vel`——任务会
    /// 停在 `navigation.navigating` 一动不动（2026-12-03 `TK-1203-30`）。本地“持有
    /// RoamerX”的标记是缓存：它认为还持有就不会重发 `1204`，所以这里只要看到
    /// `ctrl_source` 不是「本体内部任务」就把标记作废，让 `ensure_control` 真的发一次。
    ///
    /// 返回值同时写进 [`RouteRunner::segment_control`]：`Sent` = 补过 `1204` / `1302`，
    /// `5000` 受理后还要再看一眼 1315（真机是**受理那一刻**才变 3，发 5000 之前等不到）。
    pub(in crate::zhpro::route) async fn ensure_segment_control(&self) -> SegmentControl {
        let control = self.align_segment_control().await;
        *self.segment_control.lock().await = control;
        control
    }

    async fn align_segment_control(&self) -> SegmentControl {
        let (ctrl_source, robot_mode) = self.body_control().await;
        let needs_control = ctrl_source.is_some_and(|source| source != 3);
        if needs_control {
            warn!(
                "本段下发前 {}，模式={:?}：控制权不在本体的任务里，作废本地标记并重发 1204",
                describe_ctrl_source(ctrl_source),
                robot_mode
            );
            self.client.invalidate_control().await;
        }
        if let Err(e) = self.client.ensure_control().await {
            warn!("本段下发前取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
            return if needs_control {
                SegmentControl::Sent
            } else {
                SegmentControl::Ready
            };
        }
        if !needs_control {
            return SegmentControl::Ready;
        }
        // ⚠️ `1204` 回了 `1205 ok` **不等于** 1315 的 `ctrl_source` 会变 3：现场
        // 2026-12-09 `TK-1209-36` 15:17:21（P16 → P17 这一段）就是 1204 拿到了 owner，
        // 但 1315 一直报 `ctrl_source=1` / `mode=remote`，nav2 的 `cmd_vel` 全被丢，
        // 狗在 P16 停满 dwell 之后又原地等了 60s，直到起步看门狗补 `1302 cmd=62` 才走
        // （用户看到的是「10s 停留变成 30 多秒」）。这里先给 1204 一个 5009 周期的确认窗，
        // 没拉回 3 就当场补 `1302`，不再等 60s 看门狗。
        if self.wait_ctrl_source_three(SEGMENT_CONTROL_SETTLE).await {
            return SegmentControl::Ready;
        }
        let force = self.recovery.lock().await.force_control;
        if !force {
            warn!(
                "本段下发前 1204 没把控制权拉回 3（仍 {}，模式={:?}）：`force_control` 已关，                 不补 1302（底盘可能不动到起步看门狗）",
                describe_ctrl_source(ctrl_source),
                robot_mode
            );
            return SegmentControl::Sent;
        }
        warn!(
            "本段下发前 1204 没把控制权拉回 3（仍 {}，模式={:?}）：补发 1302 cmd=62 \
             （与起步看门狗同一条路，避免白等 60s）",
            describe_ctrl_source(ctrl_source),
            robot_mode
        );
        match crate::zhpro::teleop::enter_navigation_mode(&self.client).await {
            Ok(_) => info!("本段下发前已补发 1302 cmd=62（切导航模式）"),
            Err(e) => warn!("本段下发前补发 1302 cmd=62 失败（5000 仍可能不驱动底盘）: {e}"),
        }
        // 这个固件不回 `1303`，切模式到底生效没只看 1315；而真机 `ctrl_source=3`
        // 是「导航任务被受理」那一刻才出现的（2026-12-14 11:14:07 / 11:14:42 都是
        // 5000 之后 0.1~0.3s），所以这里**不能**再等——交给 `5001` 之后复核。
        SegmentControl::Sent
    }

    /// 等 1315 的 `ctrl_source` 变成 3（本体内部任务）最多 `grace`。
    ///
    /// `true` = 已经拉回 / 没有可信状态可判（没装状态源、1315 过期）；`false` =
    /// 状态一直说「控制权不在本体任务里」。
    ///
    /// 两个调用点：段首（`1204` 之后）与 `5000` 受理之后（`create_navigation_task`，
    /// 真机是受理那一刻才变 3）。
    pub(super) async fn wait_ctrl_source_three(&self, grace: Duration) -> bool {
        let Some(state) = self.state.lock().await.clone() else {
            return true;
        };
        let deadline = std::time::Instant::now() + grace;
        loop {
            let (fresh, source) = {
                let guard = state.lock().await;
                (guard.body_status_fresh(), guard.ctrl_source)
            };
            if !fresh {
                // 1315 过期：不知道现在是谁的控制权，宁可不动（补 1302 可能打断真在跑的任务）
                return true;
            }
            if source == Some(3) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(SEGMENT_CONTROL_POLL).await;
        }
    }

    /// 卡住时的**强制手段**（现场口径 2026-12-03）：重发 `1204` 拿 RoamerX 控制权，
    /// 按配置再补一发 `1302 cmd=62` 切导航模式（与「远程接管 → 开导航」同一条路）。
    ///
    /// 为什么不能只发 `1204`：现场第一次 `1204` 本体回了 `1205`（`client_id=3`），
    /// 但 1315 一直报 `ctrl_source=1` / `mode=remote`，nav2 的 `cmd_vel` 全被丢掉，
    /// 狗 60 s 一厘米没动；同一条路再走一遍（并切一次导航模式）才真的拿到控制权。
    /// 切模式的代价是定位上下文重置（要重新收敛 10~40 s），所以只在**已经卡住**时才做
    /// （`[body] force_control`，默认开）。
    pub(crate) async fn force_take_control(&self) {
        let force = self.recovery.lock().await.force_control;
        self.client.invalidate_control().await;
        if force {
            match crate::zhpro::teleop::enter_navigation_mode(&self.client).await {
                Ok(_) => info!("强制恢复：已重发 1204 + 1302 cmd=62（切导航模式）"),
                Err(e) => warn!("强制恢复：切导航模式失败（退回只重发 1204）: {e}"),
            }
            return;
        }
        if let Err(e) = self.client.ensure_control().await {
            warn!("强制恢复：重发 1204 失败: {e}");
        }
    }

    /// 强制手段都用完还不走：重启算法服务（`.1` 的 `dog_task`），再对齐定位。
    ///
    /// `robot-launch restart dog_task` 是「拿不到完整控制权」时的最后一步（不动
    /// `motion_control`、腿不掉力、会一并清掉卡死的急停 / 残留任务）。
    /// 重启完得看新节点的实际情况再发 `5000`：
    /// - `loc=0/1`（新 `dog_task` 手里没图）→ **必须重新载图**，直接发导航任务只会拿到
    ///   `localization not ready: not converged`（2026-12-03 18:17:43 就是这么挂的）；
    /// - `loc=100`（重启的是 `.1` 的 `dog_task`，`.234` 的定位节点根本没被动过，图还在
    ///   内存里、位姿还是收敛的）→ **不用再载图**，载一次就是一份 6.5~8.8 GB 的白花钱。
    ///
    /// 两种都交给 `ensure_localized` 判（它就是干这个的）。以前死等 `0/1`，于是「定位
    /// 一直没丢」这种更常见的情况必然白等 90 s 超时，还把一次成功的恢复写成
    /// 「自动重启算法服务也失败」，紧接着平台自动重发又多载一份图，把 `.234` 顶到 OOM
    /// （2026-12-04 17:42 `TK-1204-31`）。
    pub(crate) async fn restart_body_and_wait(&self, plan: &FlightPlan) -> Result<String, String> {
        use crate::body::locate::{LOCATE_READY_SETTLE, LOCATE_READY_TIMEOUT};
        let (job, map_root, locate_timeout) = {
            let guard = self.recovery.lock().await;
            (
                guard.restart.clone(),
                guard.map_root.clone(),
                guard.locate_timeout,
            )
        };
        let Some(job) = job else {
            return Err("未启用自动重启（[body] auto_restart 关着或没配 ssh）".to_string());
        };
        info!(
            "强制恢复：在 {} 执行 `{}`（只重启 dog_task，不动 motion_control）",
            job.target(),
            job.command()
        );
        let note = job.restart().await?;
        info!("强制恢复：{note}");
        // 等新节点起来：`0 Idle` / `1 Standby`（没载图，下面会载），或者 `100`（定位一直没丢）
        let loc = crate::zhpro::mapping::wait_body_ready_after_restart(
            &self.client,
            LOCATE_READY_TIMEOUT,
            LOCATE_READY_SETTLE,
        )
        .await
        .map_err(|e| format!("重启后等本体就绪失败: {e}"))?;
        if crate::zhpro::mapping::loc_status_ready(loc) {
            info!(
                "强制恢复：重启后定位仍然就绪（status={loc}，`.234` 的定位节点没被动过），\
                 不重新载图（省一份 6.5~8.8 GB）"
            );
        } else {
            info!("强制恢复：定位节点已就绪（status={loc}），重新载图");
        }
        let state = self.state.lock().await.clone();
        let Some(state) = state else {
            return Err("重启后无法重新载图（客户端没有接上本体状态）".to_string());
        };
        let map_path = plan.resolve_map_path(&map_root);
        let (status, loaded) = crate::body::locate::ensure_localized(
            &self.client,
            &state,
            &plan.map_id,
            &map_path,
            None,
            locate_timeout,
        )
        .await?;
        info!(
            "强制恢复：定位已对齐（loc={status}，本次{}），准备重发本段",
            if loaded {
                "载图重定位"
            } else {
                "未载图"
            }
        );
        Ok(note)
    }

    /// 等本体的导航能力回到 idle（`5009 robot.task_state`），最多 `max_wait`。
    ///
    /// 只发 5002 不够：固件受理后还要几百毫秒才把 `task_state` 改回 `idle`，
    /// 这期间发下一条 `5000` 依旧被回 13897——这就是「逐点下发从第 2 个点开始全 busy」
    /// 的直接原因。
    pub(crate) async fn wait_body_idle(&self, max_wait: Duration) {
        // 手上的 5009 已经说「本体空闲」就别再等下一帧（5000 前这一步每轮都要过）
        if self.body_idle_recent().await {
            debug!("本体已空闲（最近一帧 5009 快照），不必再等下一帧");
            return;
        }
        if !wait_body_idle(&self.client, max_wait).await {
            warn!("等待本体释放导航能力超时（{}s）", max_wait.as_secs());
        }
    }

    /// 本体上挂着一条**不是这一轮**的任务（`5009` 报的任务号）→ 按号清掉。
    ///
    /// 为什么需要它：厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录凭据，
    /// `13897 capability busy` 时已经**没有**「重启 `dog_task`」这条兜底了，只剩协议：
    /// `5009` 的 `current_task.task_id` 就是那条残留任务的号，按号发
    /// `5002` / `5004` / `5006`（见 [`crate::zhpro::route::clear_body_task`]）。
    ///
    /// 返回 `true` = 本体现在空闲了。`false` 的三种情形：没有可信快照、本来空闲、
    /// 或者那条任务就是我们自己这一轮的（`abort_task` 已经在收它）。
    pub(crate) async fn clear_residual_body_task(&self) -> bool {
        let Some(state) = self.state.lock().await.clone() else {
            return false;
        };
        let (idle, busy, fresh) = {
            let guard = state.lock().await;
            (
                guard.body_idle,
                guard.busy_body_task(),
                guard.status_fresh(),
            )
        };
        if idle || !fresh {
            return false;
        }
        let Some((task_id, name)) = busy else {
            return false;
        };
        // 我们自己这条由 `abort_task` 负责（它等 idle / 登记孤儿簿）；别重复发
        if self.nav_task_id.lock().await.as_deref() == Some(task_id.as_str()) {
            return false;
        }
        if !crate::zhpro::route::clear_foreign_task_enabled() {
            return false;
        }
        info!(
            "本体上仍有残留任务 {task_id}（{name}）占着导航能力：按 5009 上报的任务号清理\
             （厂商不再提供 .1 凭据，不能靠重启 dog_task）"
        );
        crate::zhpro::route::clear_body_task(&self.client, &task_id, CLEAR_STEP_WAIT).await
    }

    /// 失败 / 取消后把当前导航任务收尾，并**等本体真的释放导航能力**再继续。
    pub(crate) async fn abort_task(&self) {
        let task_id = self.nav_task_id.lock().await.take();
        let Some(task_id) = task_id else {
            return;
        };
        // `send_failed` = 这条 5002 没送到（链路断了）：别等 idle，已经登记过了
        // `task_gone` = 本体说任务不存在（13896）：后面的 idle 只当礼节，不用再登记它
        let mut send_failed = false;
        let mut task_gone = false;
        match self
            .client
            .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => info!("已 5002 取消导航任务 {task_id}，等本体释放导航能力"),
            Err(e) if is_task_not_found(&e) => {
                task_gone = true;
                debug!("取消导航任务时本体报 task not found，视为已收尾: {e}");
            }
            Err(e) => {
                send_failed = true;
                // 链路断了（断链后重连换了新 client，本 runner 的通道永久关闭）：
                // 这条 5002 没送到本体，狗会继续跑这条任务。只打 warn 就等于
                // 「平台判异常、狗还在跑」（2026-11-27 `TK-1127-22`）。
                // 登记下来，`body::finish_relink` 拿到新链路后补发（按任务号，误伤不了新任务）。
                crate::body::orphan::remember(&task_id).await;
                warn!("取消导航任务失败: {e}（已登记任务号，本体链路恢复后补发 5002）");
            }
        }
        // 链路已断就不要再等 15s 的 idle（旧广播不会再有人写）
        if self.body_link_lost() || send_failed {
            return;
        }
        if !wait_body_idle(&self.client, IDLE_WAIT).await && !task_gone {
            // ⚠️ `5003` 只代表「请求收下了」，不代表本体把任务收了：暂停中的任务常常
            // 只回回执、任务照旧挂在 `dog_task` 里（2026-12-08 `TK-1208-34`：暂停态任务
            // 占着导航能力，之后每次下发都被拒成「本体正在执行上一轮任务」，狗一厘米没动）。
            // 以前这里只 warn 一句，那条残留任务就再也没人补发了。
            crate::body::orphan::remember(&task_id).await;
            warn!(
                "5002 取消 {task_id} 后 {}s 内本体仍未回到 idle：任务号保留在登记簿，\
                 按 60s 节拍继续补发；下发门禁还会按 5009 上报的任务号再清一次\
                 （厂商已不提供 .1 登录凭据：仍不释放只能人工在官方 App 取消或现场重启本体）",
                IDLE_WAIT.as_secs()
            );
        }
    }

    pub(crate) async fn apply_avoid_level(&self, level: u32) {
        let reply = self
            .client
            .call(T_SET_AVOID_LEVEL, json!({ "level": level }))
            .await;
        match reply {
            Ok(data) => {
                let effective = data
                    .get("effective_level")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                let reason = data
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if effective != u64::from(level) {
                    warn!("避障等级未完全生效: 请求 {level}, 实际 {effective} ({reason})");
                } else {
                    info!("导航避障等级已设置: {effective}");
                }
            }
            Err(e) => warn!("设置避障等级失败: {e}"),
        }
    }
}
