//! 执行期的几个计时器：暂停时钟、运动看门狗、起步看门狗、强制恢复手段。

use super::code::*;
use std::time::Duration;

/// 「起步不动 / 拿不到完整控制权」时的强制恢复手段（现场口径 2026-12-03）。
///
/// 顺序就是强度：先 `1204`（必要时 `1302 cmd=62` 切导航模式）→ 再补一次
/// 「暂停 → 继续」→ 还不动就重启 `.1` 的 `dog_task` 并重发本段。
/// 配置见 `[body] force_control` / `[body] auto_restart`。
pub struct Recovery {
    /// 卡住时除了 `1204` 再补一发切导航模式（`1302 cmd=62`）
    pub force_control: bool,
    /// 还不动就重启算法服务并重发本段（`None` = 关掉 / 没配 ssh）
    pub restart: Option<crate::body::body_restart::RestartJob>,
    /// 重启后重载图用的 `map_root`（`plan.resolve_map_path` 要用）
    pub map_root: String,
    /// 重启后单次载图重定位等收敛的上限（计划级 `locateTimeoutSecs`）
    pub locate_timeout: Duration,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            force_control: true,
            restart: None,
            map_root: String::new(),
            locate_timeout: Duration::from_secs(60),
        }
    }
}

/// 导航段「这一段到底有没有往前走」的判据。
///
/// 只判**起步**（一次都没动），不判中途停一下（让行 / 绕障 / 等路径都可能是正常的）：
/// 四个信号任一成立就算真的在走——
/// ⚠️ `moved=true` 只说明**车在动**，不说明控制权在本体任务里（下坡溜车、被别的
/// 控制端开走都会让 progress / 里程涨）。消费方判「控制权没交回本体任务」时不能拿
/// `moved` 挡住看门狗（见 2026-12-17 `TK-1217-40`）。
///
/// 1. 5009 `progress` 涨够 [`NAV_MOVED_PROGRESS`] 点；
/// 2. 1315 累计里程涨够 [`NAV_MOVED_METERS`] 米；
/// 3. 5009 的到点下标前进到 **1 个以上**目标（`detail.last_arrived_goal.index >= 1`）；
/// 4. 1315 的「多久没动」在段内**变小过**（= 这期间又动了一次，见
///    `RobotState::still_for`）。
///
/// 下标 0 不算：那是「第 1 个目标到达」，单目标段就是收尾那一刻；而且有的固件 /
/// 假本体把 `last_arrived_goal.index` 一开始就填成 0，拿它当「走过了」会把卡住的段
/// 直接放行。
///
/// ⚠️ 第 4 个信号是 2026-12-10 现场补的：导航段一段只有一个目标时，`progress` 整段是
/// `None`（到取消那帧才有数）、`mile_data` 在这台固件**恒为 0**、`detail_index` 到点前
/// 一直是空。三个信号全哑，一条**正在正常行走**的长第一腿与「受理了没驱动底盘」在
/// 客户端眼里一模一样（`TK-1208-34`：180s 后判「没驱动底盘」→ 重启 `dog_task`）。
/// 1315 的 `speed` 是 1Hz 瞬时值，真在走就一定非零。
#[derive(Debug, Default)]
pub(super) struct MotionWatch {
    pub(super) baseline_progress: Option<f64>,
    pub(super) baseline_odometer: Option<f64>,
    /// 上一帧的「本体多久没动」（`still_for`）：变小说明这期间又发生了一次移动
    pub(super) last_still: Option<Duration>,
    pub(super) moved: bool,
}

impl MotionWatch {
    /// 喂一帧信号，返回「现在能确认它真的在走吗」。
    ///
    /// `still` 由调用方从 1315 合成（`RouteRunner::body_still_for`）：从「上次移动」
    /// 或「拿到第一帧 1315」算起的时长。
    ///
    /// ⚠️ **只在它「变小」时才算在走**，不能拿「很小」当在走：有人刚把狗开到停车位
    /// 就派单，`still` 一开始就是几秒，然后一直变大（狗其实卡住了）。「变小」才意味着
    /// 段内真的又动了一次。
    pub(super) fn observe(
        &mut self,
        progress: Option<f64>,
        odometer: Option<f64>,
        arrived_index: Option<i64>,
        still: Option<Duration>,
    ) -> bool {
        if self.moved {
            return true;
        }
        if let Some(progress) = progress {
            match self.baseline_progress {
                None => self.baseline_progress = Some(progress),
                Some(base) if progress >= base + NAV_MOVED_PROGRESS => self.moved = true,
                _ => {}
            }
        }
        if let Some(odometer) = odometer {
            match self.baseline_odometer {
                None => self.baseline_odometer = Some(odometer),
                Some(base) if odometer >= base + NAV_MOVED_METERS => self.moved = true,
                _ => {}
            }
        }
        if arrived_index.is_some_and(|index| index >= 1) {
            self.moved = true;
        }
        if let Some(still) = still {
            if self.last_still.is_some_and(|last| still < last) {
                self.moved = true;
            }
            self.last_still = Some(still);
        }
        self.moved
    }

    pub(super) fn moved(&self) -> bool {
        self.moved
    }
}

/// 5009 跟随循环的「预算时钟」：**暂停期间不计时**。
///
/// 现场背景（2026-12-02 `TK-1127-21`）：巡检员 16:05:45 点「暂停」，本体也确实停在
/// `navigation.paused`（5009 一路报「任务已暂停」），但导航段的 180 s 预算是纯墙钟
/// （`Instant::now() + budget`），暂停满 180 s 照样判「导航任务超时」→ 客户端 `5002`
/// 收尾并上报「异常」→ 平台把「已暂停 → 异常」当成一次普通失败，按航点异常策略
/// 20 s 后自动重派，狗在巡检员按着暂停的情况下又跑了起来（16:09:05 那条 `5000`）。
///
/// 暂停是**人工意图**，不是「跑得慢」，所以暂停时长必须从预算里扣掉；配套地，
/// 暂停期间也**不判**任何看门狗（起步卡住 / pending 排队 / 终点卡死 / 定位丢失），
/// 否则「起步卡住」的 5004→5006 补救会替操作员把暂停解开。
pub(super) struct PauseClock {
    pub(super) budget: Duration,
    pub(super) deadline: tokio::time::Instant,
    pub(super) paused_at: Option<tokio::time::Instant>,
    pub(super) paused_total: Duration,
}

/// 暂停期间收帧的轮询粒度：不判超时，但要定期醒来看一眼是否已恢复 / 取消。
pub(super) const PAUSED_POLL: Duration = Duration::from_secs(2);

impl PauseClock {
    pub(super) fn new(budget: Duration) -> Self {
        Self {
            budget,
            deadline: tokio::time::Instant::now() + budget,
            paused_at: None,
            paused_total: Duration::ZERO,
        }
    }

    /// 每轮循环开头调一次。进入暂停开始计时；**恢复**时返回这一段的暂停时长，
    /// 调用方拿它把自己的看门狗起点（`accepted_at` / `pending_since` …）一起后移。
    pub(super) fn sync(&mut self, paused: bool) -> Option<Duration> {
        match (paused, self.paused_at) {
            (true, None) => {
                self.paused_at = Some(tokio::time::Instant::now());
                None
            }
            (false, Some(at)) => {
                let paused_for = at.elapsed();
                self.paused_at = None;
                self.paused_total += paused_for;
                self.deadline += paused_for;
                Some(paused_for)
            }
            _ => None,
        }
    }

    pub(super) fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// 本轮等 5009 的上限：暂停时换成短轮询窗口（**永不判超时**）。
    pub(super) fn remaining(&self) -> Duration {
        if self.is_paused() {
            return PAUSED_POLL;
        }
        self.deadline
            .saturating_duration_since(tokio::time::Instant::now())
    }

    /// 预算是否真的用完：**暂停期间永远是 false**。
    pub(super) fn expired(&self) -> bool {
        !self.is_paused() && self.remaining().is_zero()
    }

    /// 预算估小了（狗还在走、只是没到）时延长：预算与截止时间一起后移。
    ///
    /// 调用方只在 [`should_extend_segment`] 成立时用：到期那一刻 1315 还说它在动。
    pub(super) fn extend(&mut self, extra: Duration) {
        self.budget += extra;
        self.deadline += extra;
    }
}

/// 段首「控制权对齐」做到了哪一步（`RouteRunner::ensure_segment_control` 的结果）。
///
/// 决定 `5000` 受理之后要不要再看一眼 1315：
/// - [`SegmentControl::Ready`]：下发前 `ctrl_source` 已经是 3，或者**根本读不到**可信状态
///   （老本体 / 没装状态源）——不去怀疑它，也不缩短起步宽限（「不知道 ≠ 有问题」）。
/// - [`SegmentControl::Sent`]：补发过 `1204` / `1302 cmd=62`。这时候「转没转过来」只能等
///   `5000` 受理后再看 1315（真机是受理那一刻才变 3），没变就是没驱动底盘。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SegmentControl {
    /// 已经在对的位置（或状态未知）
    #[default]
    Ready,
    /// 补发过 `1204` / `1302`，要在 `5001` 之后复核
    Sent,
}

impl SegmentControl {
    /// 需不需要在 `5001` 之后再看一眼 `ctrl_source`。
    pub(super) fn needs_confirm(self) -> bool {
        matches!(self, Self::Sent)
    }
}

/// 起步看门狗的两个窗口：`(补暂停/恢复, 下结论)`。
///
/// 段首已经确认「控制权没交给本体任务」时收紧成 [`CONTROL_UNALIGNED_GRACE`] /
/// [`CONTROL_UNALIGNED_TIMEOUT`]（现场证据见 `SegmentControl`），否则不白等 60s。
/// 只收紧、不放大：联调 / 回归用例用 `set_start_watchdog` 调小的窗口照旧有效。
pub(super) fn start_watchdog_for(
    grace: Duration,
    timeout: Duration,
    control: SegmentControl,
) -> (Duration, Duration) {
    if control.needs_confirm() {
        (
            grace.min(CONTROL_UNALIGNED_GRACE),
            timeout.min(CONTROL_UNALIGNED_TIMEOUT),
        )
    } else {
        (grace, timeout)
    }
}

/// 段预算到期时该不该**延长**而不是判超时。
///
/// 只认「现在还在走」：1315 最近 [`NAV_STILL_MOVING_WINDOW`] 内报过移动（`still_for`）。
/// 走到一半卡住（人挡了 / 规划不出来）时 `still` 会涨过窗口，那时不延长——按原来的
/// 超时 / 「没驱动底盘」给结论。
///
/// 2026-12-10 15:59 现场（`TK-1208-34` 第二跑）：载图刚收敛、拿不到可信的起步位姿，
/// 第一段退回 `180 s` 地板，而这一腿实际要 ~360 s（取消那帧 `progress=50.1%`）——
/// 平台收到「超时」后按航点策略「跳过继续」把 P1 整个跳掉（AI / 拍照 / 播报一次没跑）。
/// 狗一直在走就不该按超时杀。
pub(super) fn should_extend_segment(still: Option<Duration>, extensions: u32) -> bool {
    extensions < NAV_BUDGET_EXTENSIONS && still.is_some_and(|still| still < NAV_STILL_MOVING_WINDOW)
}

/// 等本体链路断开（`true` = control / bulkdata 已断，旧 client 的通道永久关闭）。
///
/// `watch` 的发送端被丢弃也算断（旧 `ZhProClient` 被回收，再也不会有人写推送）。
pub(super) async fn wait_link_down(down: &mut tokio::sync::watch::Receiver<bool>) {
    if *down.borrow() {
        return;
    }
    while down.changed().await.is_ok() {
        if *down.borrow() {
            return;
        }
    }
}
