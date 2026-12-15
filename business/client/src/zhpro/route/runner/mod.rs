//! [`RouteRunner`]：建任务、跟 5009 推进、收尾。按执行形态拆成三个 impl 文件：
//! - `nav.rs`：导航形态（`5000 kind=2`，按段下发 goals）
//! - `patrol.rs`：巡检形态（`5000 kind=4`，本体自己跑 `nav_paths`）
//! - `body.rs`：本体状态查询 / 强制恢复 / 收尾清理

use super::code::*;
use super::failure::*;
use super::plan::*;
use super::watch::*;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use robodog_device_client::core::config::DispatchMode;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, warn};

mod body;
mod nav;
mod patrol;
/// 航点执行状态机
pub struct RouteRunner {
    client: Arc<ZhProClient>,
    plan: Mutex<Option<FlightPlan>>,
    /// 当前正在执行的智航导航任务 ID
    nav_task_id: Mutex<Option<String>>,
    /// 取消标记
    cancelled: AtomicBool,
    /// 暂停标记（客户端侧作业暂停）
    paused: AtomicBool,
    /// 是否真的在跑（`run()` 进入→返回之间）
    ///
    /// 业务侧的「忙碌门禁」（下发地图 / 继续任务）只认这个标记，不认
    /// `local_runner` 槽位是否为空：槽位在任务结束（正常完成 / 取消 / 下发失败）
    /// 之后可能还残留着上一轮的 runner（2026-11-19 现场 `0202222672400230`
    /// 下发地图连续 6 次报「设备正在执行任务」的根因）。
    running: AtomicBool,
    /// 本 runner 是不是被「同一 taskCode 的新一轮下发」顶替了。
    ///
    /// 与 [`Self::cancelled`] 分开是因为两者的**对外语义完全相反**：
    /// - 取消：平台在等一个结论，必须报「任务已取消」；
    /// - 顶替：平台已经把这条任务下成新的一轮了，旧一轮再报终态就是**撞车**——
    ///   2026-11-27 `TK-1127-22` 现场 17:12:30 旧 runner 报了一条「任务已取消」，
    ///   把平台任务翻成「异常」，紧接着新一轮的「执行中」上报全被终态不可回退
    ///   的守卫丢掉，平台从 17:12 到 17:16 一条进度都没有。
    superseded: AtomicBool,
    total: Mutex<usize>,
    completed: Mutex<usize>,
    skipped: Mutex<usize>,
    /// 本轮**失败的那个航点**（0 基路线下标，`None` = 不是航点作业失败）。
    ///
    /// 与 5009 上报的 `waypointIndex`（「最近到过」）分开：导航模式一段里有多个目标时，
    /// 狗到过 P3、在去 P4 的路上失败——终态上报带上 P4，平台才会套 P4 自己的 `onFail`
    /// （`跳过继续` / `重试 N 次`），否则会用 P3 的策略（即默认「终止」）把任务停在异常。
    /// 2026-12-09 `TK-1209-36` 现场（第 3 点起 2 个目标，P4 是段尾作业点）。
    failed_index: Mutex<Option<i64>>,
    /// 巡检路径名前缀（本体 `nav_paths/<前缀>-<task_code>`）
    patrol_path_prefix: Mutex<String>,
    /// 任务下发形态：巡检 `kind=4`（默认）/ 导航 `kind=2`（配置见 [`DispatchMode`]）
    mode: Mutex<DispatchMode>,
    /// 业务任务上下文（可选，`handlers/task.rs` 里装上）。
    ///
    /// 导航模式按段下发：段起点 / 是否最后一段 / 本体任务号都要在发 `5000` 前
    /// 写给 5009 pump——它才是驱动航点作业（AI / 灯光 / 录像 / 播报 / 拍照 / 测温）
    /// 的地方，没有这份映射就会把「段内第 0 个目标」当成「路线 P1」。
    active: Mutex<Option<crate::task::state::Shared<Option<crate::task::state::ActiveTask>>>>,
    /// 巡检任务返充电量阈值
    min_recharge_battery: Mutex<f64>,
    /// 本体可用电量（双电池取较低那节，%）。`None` = 未知 / 坏帧 / 过期，低电守卫不据此拒发
    battery_percent: Mutex<Option<i64>>,
    /// 执行中低电中断是否已经触发（见 [`Self::low_battery_abort`]）
    low_battery_tripped: AtomicBool,
    /// 连续读到「不高于阈值」的起点：持续 [`LOW_BATTERY_ABORT_GRACE`] 才动手
    low_battery_since: Mutex<Option<std::time::Instant>>,
    /// 触发那一刻的电量（%）：结论文案用它（之后读数可能变了 / 读不到了）
    low_battery_reading: Mutex<Option<i64>>,
    /// 执行中低电的判定窗（默认 [`LOW_BATTERY_ABORT_GRACE`]；回归用例可以调小）
    low_battery_grace: Mutex<Duration>,
    /// 正在「低电返航」：这一段 `5000` **不**报给 5009 pump（见 [`Self::navigate_home`]）
    quiet_return: AtomicBool,
    /// 本体链路监视（`true` = control / bulkdata 已断）
    ///
    /// 断链后重连会换一个新的 `ZhProClient`，本 runner 里的 `client` 就永久死了：
    /// 只能靠这个信号**立刻失败**，不能干等到 `180 s/点` 的预算用完（见 [`BODY_LINK_LOST`]）。
    body_down: tokio::sync::watch::Receiver<bool>,
    /// 起步看门狗的两个窗口：`(补暂停/恢复, 下结论)`，默认见 [`START_STALL_GRACE`] /
    /// [`START_STALL_TIMEOUT`]。联调 / 回归用例可以缩短，免得每个用例干等 60 s。
    start_watchdog: Mutex<(Duration, Duration)>,
    /// 最近一次段首控制权对齐的结果（`ensure_segment_control` 写、`run_navigation_segment` 读）。
    ///
    /// `Sent` = 补发过 `1204` / `1302`：`5001` 之后要复核 1315，没转成 `ctrl_source=3`
    /// 就把起步宽限从 60s 收到 15s（见 [`start_watchdog_for`]）。每段 5000 前都会重写。
    pub(super) segment_control: Mutex<SegmentControl>,
    /// 「航点进不去」的判定窗（默认 [`WAYPOINT_STALL_WINDOW`]）。联调 / 回归用例可以缩短，
    /// 免得每个用例要干等 90 s × 2（见 [`StallWatch`]）。
    waypoint_stall_window: Mutex<Duration>,
    /// 「5009 定位持续丢失」的判定窗（默认 [`LOCALIZATION_LOST_GRACE`]）。联调 / 回归用例
    /// 可以缩短，免得每个用例要干等 30 s。
    loc_lost_grace: Mutex<Duration>,
    /// 本体状态（心跳 / 5009 快照）：**可选**，只在 `handlers/task.rs` 里装上。
    ///
    /// 有了它，`wait_body_idle` 可以拿「最近一帧 5009 说本体 idle」当依据直接过，
    /// 不必为了等下一帧白花 0.5~1s（派单链路每一段都在「等一帧」时，加起来就是现场
    /// 看到的「点了开始执行、好久才动」）。没装就退回原来的等帧行为。
    state: Mutex<Option<crate::task::state::Shared<crate::task::state::RobotState>>>,
    /// 收到 `task_dispatch` 的时刻：只用来在日志里拆「下发耗时」
    dispatch_started: Mutex<Option<std::time::Instant>>,
    /// 起步不动 / 拿不到完整控制权时的强制恢复手段（`[body] force_control` / `auto_restart`）
    recovery: Mutex<Recovery>,
}

impl RouteRunner {
    pub fn new(client: Arc<ZhProClient>) -> Self {
        let body_down = client.body_link();
        Self {
            client,
            plan: Mutex::new(None),
            nav_task_id: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            running: AtomicBool::new(false),
            superseded: AtomicBool::new(false),
            total: Mutex::new(0),
            completed: Mutex::new(0),
            skipped: Mutex::new(0),
            failed_index: Mutex::new(None),
            patrol_path_prefix: Mutex::new("平台".to_string()),
            mode: Mutex::new(DispatchMode::default()),
            active: Mutex::new(None),
            min_recharge_battery: Mutex::new(25.0),
            battery_percent: Mutex::new(None),
            low_battery_tripped: AtomicBool::new(false),
            low_battery_since: Mutex::new(None),
            low_battery_reading: Mutex::new(None),
            low_battery_grace: Mutex::new(LOW_BATTERY_ABORT_GRACE),
            quiet_return: AtomicBool::new(false),
            body_down,
            start_watchdog: Mutex::new((START_STALL_GRACE, START_STALL_TIMEOUT)),
            segment_control: Mutex::new(SegmentControl::default()),
            waypoint_stall_window: Mutex::new(WAYPOINT_STALL_WINDOW),
            loc_lost_grace: Mutex::new(LOCALIZATION_LOST_GRACE),
            state: Mutex::new(None),
            dispatch_started: Mutex::new(None),
            recovery: Mutex::new(Recovery::default()),
        }
    }

    /// 接上强制恢复手段（`[body] force_control` / `auto_restart`）：
    /// 起步一直不动时先强制拿控制权，还不动就重启 `.1` 的 `dog_task` 并重发本段。
    pub async fn set_recovery(&self, recovery: Recovery) {
        *self.recovery.lock().await = recovery;
    }

    /// 从客户端配置组装强制恢复手段（`[body] force_control` / `auto_restart`）
    ///
    /// ⚠️ 重启这条只在**开关开着 + 真配了 `.1` 的凭据**时才接上：现场 2026-12 起厂商
    /// 不再提供 RK3588 运控机的账号密码，`body_restart_available()` 为假时 `restart` 是
    /// `None`，自动恢复阶梯不会再去试 ssh（那条只能等 45s 超时）。
    /// 残留任务改由下发门禁按 5009 上报的任务号清（`zhpro::route::clear_body_task`）。
    pub fn recovery_from_config(
        config: &robodog_device_client::core::config::Config,
        locate_timeout: Duration,
    ) -> Recovery {
        Recovery {
            force_control: config.body_force_control,
            restart: (config.body_auto_restart && config.body_restart_available())
                .then(|| crate::body::body_restart::RestartJob::from_config(config)),
            map_root: config.map_root.clone(),
            locate_timeout,
        }
    }

    /// 是不是允许「强制重启算法服务」：开关开着 + 配了 ssh（否则只按原逻辑报错）。
    pub(crate) async fn can_restart_body(&self) -> bool {
        self.recovery.lock().await.restart.is_some()
    }

    /// 接上本体状态（可选）：`wait_body_idle` 据此用最近的 5009 快照短路。
    pub async fn set_state(
        &self,
        state: crate::task::state::Shared<crate::task::state::RobotState>,
    ) {
        *self.state.lock().await = Some(state);
    }

    /// 接上业务任务上下文（可选）：导航模式按段下发时，段起点 / 最后一段标记 /
    /// 本体任务号都要实时写给 5009 pump（见 [`Self::mark_active_nav`]）。
    pub async fn set_active(
        &self,
        active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>>,
    ) {
        *self.active.lock().await = Some(active);
    }

    /// 设定任务下发形态（巡检 `kind=4` / 导航 `kind=2`），由 `[robot] task_mode` 决定。
    pub async fn set_mode(&self, mode: DispatchMode) {
        *self.mode.lock().await = mode;
    }

    /// 当前下发形态
    pub async fn mode(&self) -> DispatchMode {
        *self.mode.lock().await
    }

    /// 记下「收到 task_dispatch」的时刻，收尾时在日志里给出整段下发耗时。
    pub async fn set_dispatch_started(&self, at: std::time::Instant) {
        *self.dispatch_started.lock().await = Some(at);
    }

    /// 从收到 `task_dispatch` 到现在过了多少毫秒（没记就返回 `None`）
    pub(crate) async fn dispatch_elapsed_ms(&self) -> Option<u128> {
        self.dispatch_started
            .lock()
            .await
            .map(|at| at.elapsed().as_millis())
    }

    /// 改「起步看门狗」的两个窗口（联调 / 回归用；现场不需要动）。
    #[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
    pub async fn set_start_watchdog(&self, grace: Duration, timeout: Duration) {
        *self.start_watchdog.lock().await = (grace, timeout);
    }

    /// 改「航点进不去」的判定窗（联调 / 回归用；现场不需要动）。
    #[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
    pub async fn set_waypoint_stall_window(&self, window: Duration) {
        *self.waypoint_stall_window.lock().await = window;
    }

    /// 改「5009 定位持续丢失」的判定窗（联调 / 回归用；现场不需要动）。
    #[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
    pub async fn set_loc_lost_grace(&self, grace: Duration) {
        *self.loc_lost_grace.lock().await = grace;
    }

    /// 记下「本机刚补了一对 `5004` → `5006`」的时刻。
    ///
    /// 那一对会让 5009 冒一帧 `lifecycle=paused`：pump 直接按 `classify_stage` 翻就是
    /// 「任务已暂停」。现场会以为是谁按了暂停（2026-12-14 `TK-1208-34` 返程段
    /// 11:16:20 那条「进度更新 100% · 任务已暂停」）。按 **taskCode** 认领：导航模式
    /// 段与段之间 `taskCode` 不变、本体任务号每段都换，用任务号会漏标「段首就卡住」那一段。
    pub(crate) async fn mark_auto_nudge(&self) {
        let code = self
            .plan
            .lock()
            .await
            .as_ref()
            .map(|plan| plan.task_code.clone());
        let Some(code) = code else { return };
        let Some(active) = self.active.lock().await.clone() else {
            return;
        };
        let mut guard = active.lock().await;
        if let Some(task) = guard.as_mut()
            && task.task_code == code
        {
            task.nudging_since = Some(std::time::Instant::now());
        }
    }

    /// 本体链路是不是已经断了（断了就不要再等任何东西）
    pub(crate) fn body_link_lost(&self) -> bool {
        *self.body_down.borrow()
    }

    /// 本体可用电量（双电池取较低那节）。巡检下发前用它和 `min_recharge_battery` 比：
    /// 低于阈值时本体 ALG 会在起步阶段中断巡检，报的却是
    /// `origin pose unavailable for return-to-start`（因为起点位姿还没采），
    /// 现场完全看不出是电量问题，所以这里提前拦掉。
    ///
    /// ⚠️ 传 `None` 表示「读不到」（1315 坏帧 / 过期）：重连瞬间的 `power1=power2=0`
    /// 不是真的没电（见 `state::RobotState::battery_fresh`），拿它去拦会把整轮巡检误杀。
    pub async fn set_battery_percent(&self, percent: Option<i64>) {
        *self.battery_percent.lock().await = percent.filter(|value| *value > 0);
    }

    /// 执行中低电守卫：读到**可信**读数且持续 [`LOW_BATTERY_ABORT_GRACE`] 都不高于
    /// `min_recharge_battery`，就返回 `true`（只置位一次，之后一直为真）。
    ///
    /// 为什么需要它：下发前那道低电守卫（[`low_battery_check`]）只在**整条路线**开始前
    /// 判一次，跑起来以后电量继续掉就再没人看。而导航形态（`5000 kind=2`）的载荷里
    /// **没有** `min_recharge_battery` 字段（见 `payload::navigation_task_payload`），本体
    /// 只会按它自己的配置走 —— 现场就是「电量 20% 了还在跑，跑到自己趴下」。所以这里补一条
    /// 执行期守卫：低电就停掉当前任务并返航（见 `nav::RouteRunner::low_battery_return`）。
    ///
    /// ⚠️ **巡检形态（`kind=4`）不需要这条**：阈值随载荷交给了本体 ALG（`min_recharge_battery`），
    /// 它低于阈值会自己中断巡检回起点。客户端再去抢着 `5002` 反而会把它打断在半路
    /// （取消后狗就停在原地，不再返程）。
    ///
    /// 四条边界：
    /// - 只认**可信**读数（`RobotState::battery_fresh`）：重连后第一帧 `power1=power2=0`
    ///   不是没电（2026-11-27 18:10 的假低电告警就是它），未知一律不判；
    /// - `min_recharge_battery <= 0` = 关掉守卫（与下发前那道同一口径）；
    /// - 正在充电 / 已暂停不判：充电时本来就低，暂停是操作员明确要求「别动」；
    /// - 正在低电返航（`quiet_return`）不判：已经在回家路上，再中断就停在原地了。
    pub(crate) async fn low_battery_abort(&self) -> bool {
        // 返航段 / 暂停中不判：返航段已经在回家的路上（再中断就停在原地了），
        // 暂停是操作员明确要求「别动」。两者都要先于「已触发」判定——否则
        // 低电返航的那一段会被自己的触发标记当场打断。
        if self.quiet_return.load(Ordering::SeqCst) || self.is_paused() {
            return false;
        }
        if self.low_battery_tripped.load(Ordering::SeqCst) {
            return true;
        }
        let threshold = *self.min_recharge_battery.lock().await;
        if threshold <= 0.0 {
            return false;
        }
        // 没装状态源（纯模拟 / 部分回归）：不知道电量，不判
        let Some(state) = self.state.lock().await.clone() else {
            return false;
        };
        let reading = {
            let guard = state.lock().await;
            (guard.battery_fresh() && !guard.charging).then_some(guard.battery_min)
        };
        let Some(battery) = reading.filter(|value| *value > 0) else {
            // 读不到 / 充电中：从头计时（宁可晚 5 s，也不要拿坏帧掐任务）
            *self.low_battery_since.lock().await = None;
            return false;
        };
        if (battery as f64) > threshold {
            *self.low_battery_since.lock().await = None;
            return false;
        }
        let grace = *self.low_battery_grace.lock().await;
        let elapsed = {
            let mut since = self.low_battery_since.lock().await;
            since.get_or_insert_with(std::time::Instant::now).elapsed()
        };
        if elapsed < grace {
            debug!(
                "任务执行中电量 {battery}% 不高于阈值 {threshold:.0}%：已持续 {}ms，\
                 够 {}ms 才中断（挡坏帧 / 瞬时抖动）",
                elapsed.as_millis(),
                grace.as_millis()
            );
            return false;
        }
        if !self.low_battery_tripped.swap(true, Ordering::SeqCst) {
            *self.low_battery_reading.lock().await = Some(battery);
            warn!(
                "任务执行中电量 {battery}% 不高于阈值 {threshold:.0}%（min_recharge_battery，\
                 已持续 {}s）：停止当前任务并返航，剩余航点不再执行",
                elapsed.as_secs()
            );
        }
        true
    }

    /// 低电中断的结论文案（带 [`LOW_BATTERY_ABORT_MARKER`]）。
    ///
    /// 只写「低电 + 电量读数 + 阈值」，**不能**夹带「定位 / 急停 / 离线」这些词：
    /// 平台按文案分流（`is_untouchable_failure` / `is_localization_failure`），
    /// 混进定位类词会让低电失败被当成定位失效，按计划级预算自动重派 —— 正是要避免的。
    pub(crate) async fn low_battery_note(&self) -> String {
        let threshold = *self.min_recharge_battery.lock().await;
        match *self.low_battery_reading.lock().await {
            Some(battery) => format!(
                "{LOW_BATTERY_ABORT_MARKER}：本体可用电量 {battery}% 不高于任务低电阈值 \
                 {threshold:.0}%（min_recharge_battery，双电池取较低那节）"
            ),
            None => format!(
                "{LOW_BATTERY_ABORT_MARKER}：本体可用电量不高于任务低电阈值 {threshold:.0}%\
                 （min_recharge_battery）"
            ),
        }
    }

    /// 正在「低电返航」（这一段 `5000` 不报给 5009 pump，见 [`Self::navigate_home`]）
    pub(super) fn is_quiet_return(&self) -> bool {
        self.quiet_return.load(Ordering::SeqCst)
    }

    /// 改「执行中低电」的判定窗（联调 / 回归用；现场不需要动）。
    #[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
    pub async fn set_low_battery_grace(&self, grace: Duration) {
        *self.low_battery_grace.lock().await = grace;
    }

    /// 巡检相关参数：本体路径名前缀、返充电量阈值
    pub async fn set_patrol_options(&self, prefix: &str, min_recharge_battery: f64) {
        *self.patrol_path_prefix.lock().await = prefix.trim().to_string();
        *self.min_recharge_battery.lock().await = min_recharge_battery.clamp(0.0, 100.0);
    }

    /// 准备执行计划：总点数 = 路线点数（巡检由本体按 `nav_paths` 里的点执行，不做闭环补点）
    ///
    /// 断点续跑：`completed` 从起点下标开始，进度条 / 「已完成 n/N」直接体现
    /// 「前 N 个点已巡检」；`total` 始终是**整条路线**的点数（不是切片后的）。
    pub async fn prepare(&self, plan: FlightPlan) {
        let total = plan.waypoints.len();
        *self.total.lock().await = total;
        *self.completed.lock().await = plan.start_index.min(total);
        *self.skipped.lock().await = 0;
        *self.plan.lock().await = Some(plan);
        self.cancelled.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.superseded.store(false, Ordering::SeqCst);
    }

    /// 被「同一 taskCode 的新一轮下发」顶替：收尾时**不许**再上报终态、
    /// 也不许再动 AI / 灯光 / 播报 / 拍照的按 `taskCode` 共享的状态——
    /// 那些现在归新一轮了。
    pub fn mark_superseded(&self) {
        self.superseded.store(true, Ordering::SeqCst);
    }

    /// 是不是已被新一轮顶替（见 [`Self::mark_superseded`]）
    pub fn is_superseded(&self) -> bool {
        self.superseded.load(Ordering::SeqCst)
    }

    pub async fn progress(&self) -> (usize, usize) {
        (*self.completed.lock().await, *self.total.lock().await)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 是否处于暂停中（对外同步任务状态用：暂停时不能继续报「执行中」）
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// 当前导航任务 ID（对外同步 5009 状态用）
    pub async fn current_nav_task(&self) -> Option<String> {
        self.nav_task_id.lock().await.clone()
    }

    /// 本 runner 正在执行哪条业务任务（`handlers::control` 用它认领控制指令）。
    pub async fn task_code(&self) -> Option<String> {
        self.plan
            .lock()
            .await
            .as_ref()
            .map(|plan| plan.task_code.clone())
    }

    /// 处理业务侧控制
    pub async fn control(&self, control: Control) -> Result<(), String> {
        match control {
            Control::Cancel => {
                self.cancelled.store(true, Ordering::SeqCst);
                let current = self.current_nav_task().await;
                if let Some(task_id) = current {
                    // 5002 只保证受理，终态以 5009 为准。
                    // 本体上已经没有这个任务（已终态 / 固件不认这个 id）时目的已达到，不报错。
                    match self
                        .client
                        .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
                        .await
                    {
                        Ok(_) => {}
                        Err(e) if is_task_not_found(&e) => {
                            warn!("取消任务时本体报 task not found，视为已收尾: {e}");
                        }
                        Err(e) => {
                            // 链路断了：这条取消没送到本体，狗会继续跑。登记进补发队列，
                            // 链路重建后由 `body::finish_relink` 补（见 [`crate::body::orphan`]）。
                            if self.body_link_lost() {
                                crate::body::orphan::remember(&task_id).await;
                                warn!("取消导航任务失败: {e}（已登记，链路恢复后补发 5002）");
                            }
                            return Err(e);
                        }
                    }
                    *self.nav_task_id.lock().await = None;
                }
                Ok(())
            }
            Control::Pause => {
                self.paused.store(true, Ordering::SeqCst);
                if let Some(task_id) = self.current_nav_task().await {
                    self.client
                        .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
                        .await?;
                }
                Ok(())
            }
            Control::Resume => {
                self.paused.store(false, Ordering::SeqCst);
                if let Some(task_id) = self.current_nav_task().await {
                    self.client
                        .call(T_TASK_RESUME, json!({ "task_id": task_id }))
                        .await?;
                }
                Ok(())
            }
        }
    }

    /// 是否真的在执行中（`run()` 期间为 true）
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 标记执行中 / 已收尾
    ///
    /// 正常由 [`RouteRunner::run`] 自己置位与复位；单独暴露是为了让业务侧的
    /// 忙碌门禁在单元测试里能构造「跑着」和「跑完了」两种状态。
    pub fn mark_running(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
    }

    /// 执行整条航线（巡检 `5000 kind=4`）
    pub async fn run(&self) -> Result<ExecutionOutcome, String> {
        // 不管从哪条分支返回（未准备 / 低电 / 超时 / 取消 / 终态失败）都必须复位，
        // 否则「设备正在执行任务」会一直挂在那里，直到客户端重启。
        self.mark_running(true);
        // 本轮从零开始：失败点不能沿用上一轮的（同名任务「从断点继续 / 重新下发」很常见）
        *self.failed_index.lock().await = None;
        let outcome = self.run_prepared().await;
        self.mark_running(false);
        outcome
    }

    /// 本轮失败的那个航点（0 基路线下标）：终态上报把它带给平台（`failedIndex`）。
    ///
    /// `None` = 不是航点作业失败（取消 / 低电 / 断链 / 部署阶段），平台走老口径。
    pub(crate) async fn failed_index(&self) -> Option<i64> {
        *self.failed_index.lock().await
    }

    pub(crate) async fn run_prepared(&self) -> Result<ExecutionOutcome, String> {
        let plan = self
            .plan
            .lock()
            .await
            .clone()
            .ok_or_else(|| "未准备执行计划".to_string())?;
        let total = *self.total.lock().await;
        if self.mode().await.is_navigation() {
            return self.run_navigation(&plan, total).await;
        }
        self.run_patrol(&plan, total).await
    }

    /// 把当前导航段的参数写给 5009 pump（业务任务上下文还没建立时什么都不做）。
    ///
    /// `offset` 是**原始路线下标**的段起点（断点续跑已经含在里面），`final_segment`
    /// 决定这段的终态是「这一段跑完了」还是「整个业务任务结束」。发新 `5000` 前先清掉
    /// 旧的本体任务号：上一段终态帧可能还在 `recent_terminal_tasks` 里，留着会被当成
    /// 当前段的状态。
    pub(crate) async fn mark_active_nav(
        &self,
        plan: &FlightPlan,
        offset: i64,
        total: i64,
        final_segment: bool,
        return_trip: bool,
    ) {
        let Some(active) = self.active.lock().await.clone() else {
            return;
        };
        let mut guard = active.lock().await;
        let Some(task) = guard.as_mut() else {
            return;
        };
        if task.task_code != plan.task_code {
            return;
        }
        task.nav_mode = true;
        task.nav_offset = offset;
        task.nav_total = total.max(1);
        task.nav_final_segment = final_segment;
        task.nav_return_trip = return_trip;
        task.nav_task_id = None;
        // 新一段开始：不再「停在航点上」（见 `ActiveTask::holding_point`）
        task.holding_point = false;
    }

    /// 低电静默返航：只把「狗正在回起步点」写给业务上下文，**不动**段起点 / 进度。
    ///
    /// 两个目的：① 5 s 进度上报的文案与阶段变成「返回起步点」（否则一整段回程在平台
    /// 上都显示成「已完成 N/N 个航点」）；② 平台看到非点阶段（`patrol.returning`）会
    /// 把点级 AI 窗口收掉，不会把回程沿途的画面当成那个航点的目标。
    ///
    /// ⚠️ **不能**改成 [`Self::mark_active_nav`]：那个会把 `nav_offset` 改成最后一个
    /// 航点、并绑上返航段的本体任务号，平台就把「最后一个航点都到过了」记进
    /// `tasks.last_waypoint_index`，`resume_index` 变 NULL（补完电点「从断点继续」直接
    /// 400，还会被当成「返程失败」）。同样地，这里把 `nav_task_id` 清空：返航段的帧
    /// 一帧都不许进 pump 的进度换算，断点必须停在真正中断的那个点。
    pub(crate) async fn mark_returning_quietly(&self, plan: &FlightPlan) {
        let Some(active) = self.active.lock().await.clone() else {
            return;
        };
        let mut guard = active.lock().await;
        if let Some(task) = guard.as_mut()
            && task.task_code == plan.task_code
        {
            task.nav_return_trip = true;
            task.holding_point = false;
            task.nav_task_id = None;
            task.stage = Some("patrol.returning".to_string());
        }
    }

    /// 把新的本体任务号绑到业务任务上下文（5009 跟随的前提，见 `state::bind_nav_task`）。
    pub(crate) async fn bind_active_nav_task(&self, plan: &FlightPlan, task_id: &str) {
        let Some(active) = self.active.lock().await.clone() else {
            return;
        };
        let mut guard = active.lock().await;
        if let Some(task) = guard.as_mut()
            && task.task_code == plan.task_code
        {
            task.nav_task_id = Some(task_id.to_string());
        }
    }

    /// 暂停时原地等（业务侧点「暂停」= 客户端作业暂停 + 5004 暂停本体任务）
    pub(crate) async fn wait_while_paused(&self) {
        while self.paused.load(Ordering::SeqCst) && !self.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// 分片 sleep：取消 / **执行中低电**都尽快退出（不要睡满 300 s 的录像 / 停留，
    /// 电要留着返航）。低电判定见 [`Self::low_battery_abort`]。
    pub(crate) async fn sleep_checked(&self, duration: Duration) {
        let deadline = tokio::time::Instant::now() + duration;
        while tokio::time::Instant::now() < deadline
            && !self.is_cancelled()
            && !self.low_battery_abort().await
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}
