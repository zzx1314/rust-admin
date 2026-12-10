//! 下发门禁：本体连着吗 / 是不是同一条任务重复下发 / 本体还在忙吗 / 急停与抢权。
//!
//! 这一组全是「还没碰上下文」的判定：**被拒的下发绝不能改 `active` / `local_runner`**，
//! 否则会把正在跑的那一轮的上下文换掉，5009 不再跟随、平台看门狗再判一次异常
//! （现场看到的就是「报了异常，狗还在跑」）。

use crate::net::wire::WsMessage;
use crate::task::report::report_progress;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::task::state::clear_active_task_if;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::RouteRunner;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::info;
use tracing::warn;

/// `ctrl_source = 3` 的等待窗口与轮询步长（见 [`wait_only_ctrl_preempt`]）
const CTRL_PREEMPT_GRACE: Duration = Duration::from_secs(5);
const CTRL_PREEMPT_GRACE_STEP: Duration = Duration::from_millis(500);

/// 巡检下发前等一帧**可信**电量的窗口与步长（1315 是 1Hz，通常 1~2 帧就恢复）
const BATTERY_GRACE: Duration = Duration::from_secs(5);
const BATTERY_GRACE_STEP: Duration = Duration::from_millis(500);

/// 「本体还在执行上一轮任务」时上报给平台的文案前缀。
///
/// 服务端 `domain::waypoint::is_untouchable_failure` 认这个词：命中就**不按航点异常
/// 策略自动重派**——这条任务根本没下发，重派只会在上一轮身上再撞一次。
///
/// 下发门禁（本模块）与「段内 5000 一直回 13897、重试预算用完」
/// （`zhpro::route::capability_busy_give_up`）两处都要带：后者以前只写
/// 「本体上仍有未结束的任务」，平台认不出，把这次**下发级**失败当成第一点的作业失败，
/// 套了那个点的「跳过继续」——2026-12-04 10:48 `TK-1203-29` 就是这么把 P1（停车点，
/// 带 AI / 播报 / 测温）整点跳过的。
pub(crate) const BUSY_MARKER: &str = "本体正在执行上一轮任务";

/// 平台重复下发同一条任务的判定（见 [`super::dispatch`] 里的 ② 段）。
///
/// 「已经在跑」必须同时成立：`active` 里就是这条任务 + 本地 runner 还在槽位里。
/// 只比任务号会把「上一轮刚收尾、槽位还没清」当重复；只比槽位会把「另一条任务的
/// runner」当成本条。
fn is_duplicate_dispatch(
    running_code: Option<&str>,
    has_running_runner: bool,
    task_code: &str,
) -> bool {
    has_running_runner && running_code == Some(task_code)
}

/// 门禁拒单时给平台的文案。
///
/// 门禁原文是给**遥控页签**写的（「确认外部控制已断开后可点『强制接管』只放行摇杆」），
/// 但任务下发这条路没有 force 通道：服务端 `device::dispatch::device_block_reason` 与
/// 这里的 `motion_block_reason` 都只看 `ctrl_source`。照着点只会白折腾，所以补一句说清。
pub(super) fn refusal_note(reason: &str) -> String {
    if reason.contains("强制接管") {
        format!(
            "{reason}。注意：「强制接管」只放行摇杆，不会让任务下发通过门禁；本条未下发给本体。"
        )
    } else {
        format!("{reason}。本条未下发给本体。")
    }
}

/// 「本体上那条任务是什么」：写进拒单文案 / 日志的那一截
///
/// 现场 2026-12-03：日志里只有一句「本体正在执行上一轮任务」，而本体上挂的其实是
/// **一条已删计划**的任务（`拒圾溢出…`）——没任务名和任务号就只能去抓 5009 全帧。
fn describe_busy_task(busy: Option<&(String, String)>) -> String {
    match busy {
        Some((id, name)) if !name.trim().is_empty() => format!("（{name} · {id}）"),
        Some((id, _)) => format!("（{id}）"),
        None => String::new(),
    }
}

/// 本地此刻「有没有在跑」的两个来源：runner 槽位与 `active` 上下文
pub(super) struct Running {
    pub(super) has_runner: bool,
    /// runner 手上那条本体任务号（可能还没建出来）
    pub(super) nav_task: Option<String>,
    /// `active` 里那条任务的业务任务号
    pub(super) task_code: Option<String>,
}

impl Running {
    pub(super) async fn observe(
        local_runner: &Shared<Option<Arc<RouteRunner>>>,
        active: &Shared<Option<ActiveTask>>,
    ) -> Self {
        let (has_runner, nav_task) = match local_runner.lock().await.clone() {
            Some(runner) => (true, runner.current_nav_task().await),
            None => (false, None),
        };
        let task_code = active
            .lock()
            .await
            .as_ref()
            .map(|task| task.task_code.clone());
        Self {
            has_runner,
            nav_task,
            task_code,
        }
    }

    pub(super) fn is_duplicate(&self, task_code: &str) -> bool {
        is_duplicate_dispatch(self.task_code.as_deref(), self.has_runner, task_code)
    }

    /// ③ 本体还在忙（上一轮任务占着导航能力）：现在下发一定会被拒。
    ///
    /// 这时的 `ctrl_source=3` 是**我们自己那条任务**造成的（本体接手导航能力后就会报 3，
    /// 官方 App 也一样，见 `deploy/robodog-body.md` §7.5），既不是抢权也不是残留任务 ——
    /// 所以文案写「等上一轮结束」，并且**不能**让人去点「强制接管」（只放行摇杆，任务
    /// 下发这条路没有 force 通道）。
    ///
    /// 返回 `Some(detail)` = 拒绝下发，内容写进 [`BUSY_MARKER`] 后面的括号里。
    pub(super) async fn busy_detail(
        &self,
        client: &Arc<ZhProClient>,
        state: &Shared<RobotState>,
        local_mapping: &Shared<Option<Arc<MappingSession>>>,
        task_code: &str,
    ) -> Option<String> {
        let (body_idle, status_fresh, busy_task) = {
            let guard = state.lock().await;
            (
                guard.body_idle,
                guard.status_fresh(),
                guard.busy_body_task(),
            )
        };
        // ③-a 本体上挂着一条**孤儿任务**：本地既没有 runner 也没有 `active` 上下文
        //（计划被删 / 上一轮 5002 没送达 / 客户端重启过）。它占着导航能力，不先收掉的话
        // 下面那条门禁会把每一次下发都拒掉。能确定是我们自己留下的才动手，判定见
        // [`clear_orphan_body_task`]。
        let orphan_busy = status_fresh
            && !body_idle
            && self.nav_task.is_none()
            && self.task_code.is_none()
            && local_mapping.lock().await.is_none();
        let body_idle = if orphan_busy {
            clear_orphan_body_task(client, state, task_code, busy_task.as_ref()).await
        } else {
            body_idle
        };
        if self.nav_task.is_some() {
            return Some("本地仍有正在执行的本体任务".to_string());
        }
        (status_fresh && !body_idle).then(|| {
            format!(
                "5009 显示本体 task_state 非 idle{}",
                describe_busy_task(busy_task.as_ref())
            )
        })
    }
}

/// 本体上挂着一条**残留任务**：本地没有任何执行上下文，但它占着导航能力。
///
/// 分两步，安全的那一步先做：
///
/// 1. **先补发登记簿里的那几条**（[`crate::body::orphan`]）：那些任务号是客户端自己起的，
///    取消它们绝不会误伤「有人正在 APP 上跑的任务」；
/// 2. 还不空闲才按 **5009 上报的任务号**清（[`crate::zhpro::route::clear_body_task`]）。
///    这一步以前是**故意不做**的（怕误伤官方 App 正在跑的人工任务），现在必须做：
///    厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录凭据，
///    `robot-launch restart dog_task` 那条兜底路现场已经用不了——不按号清，
///    「点了开始执行没反应、一直报本体在忙」就再也没有自动通路了。
///    防误伤靠**调用方的前置条件**（`orphan_busy`：本地没有 runner、没有 `active`、
///    不在建图），加上开关 `ROBODOG_CLEAR_FOREIGN_TASK=0`。
///
/// 为什么需要这一步：链路**没断**也会丢 5002（本体对暂停中的任务不回 `5003`），
/// 那条任务就一直挂在那。以前只能等人工去点取消，而现场看到的是“点了开始执行没用、
/// 一直报本体在忙”（`TK-1203-30` 连点五次全被拒、还把熔断计数刷满了）。
async fn clear_orphan_body_task(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    task_code: &str,
    busy_task: Option<&(String, String)>,
) -> bool {
    let pending = crate::body::orphan::len().await;
    if pending > 0 {
        info!(
            "任务 {task_code} 下发前发现本体上残留任务{}（登记簿 {pending} 条待补发 5002）：先补发取消再继续",
            describe_busy_task(busy_task)
        );
        crate::zhpro::route::flush_pending_cancels(client, crate::zhpro::route::IDLE_WAIT).await;
    }
    let idle = {
        let guard = state.lock().await;
        guard.status_fresh() && guard.body_idle
    };
    if idle {
        return true;
    }
    // ② 登记簿里的号补完还是忙：按 5009 报的任务号清
    let Some((body_task_id, name)) = busy_task else {
        return false;
    };
    if !crate::zhpro::route::clear_foreign_task_enabled() {
        warn!(
            "任务 {task_code} 下发前本体仍被残留任务 {body_task_id}（{name}）占着，\
             但 `ROBODOG_CLEAR_FOREIGN_TASK` 关着：不下发 5002"
        );
        return false;
    }
    info!(
        "任务 {task_code} 下发前本体仍被残留任务 {body_task_id}（{name}）占着：\
         按 5009 上报的任务号清理（5002 / 暂停→取消 / 恢复→取消）"
    );
    let cleared = crate::zhpro::route::clear_body_task(
        client,
        body_task_id,
        crate::zhpro::route::CLEAR_STEP_WAIT,
    )
    .await;
    if !cleared {
        warn!("残留任务 {body_task_id}（{name}）清不掉：本次下发按「本体正在执行上一轮任务」拒绝");
        return false;
    }
    let guard = state.lock().await;
    guard.status_fresh() && guard.body_idle
}

/// 客户端刚启动 / 刚重连时，平台会立刻补发 pending 任务，而第一条 1315 可能还没到；
/// 先等最多 3s，避免把「初始化中」误判成「离线」（官方 App 在 sdk_node 未就绪时
/// 不会创建任务，这里同理在发 5000 之前统一拦掉）。
pub(super) async fn wait_body_status(state: &Shared<RobotState>) {
    if state.lock().await.body_status_fresh() {
        return;
    }
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if state.lock().await.body_status_fresh() {
            break;
        }
    }
}

/// `ctrl_source = 3` 常常只是「上一轮本体任务刚结束、导航能力还没交回来」的瞬时状态：
/// 官方 App 里任务被本体接手后也会报 `3`（见 `deploy/robodog-body.md` §7.5），
/// 而平台台账（心跳 10s 一次）可能还停在上一次的 `1/2`，于是「平台已经派单、
/// 客户端当场拒单」——现场看到的就是「任务下发后狗永远不进任务状态」。
///
/// 所以这里给一个短窗口（[`CTRL_PREEMPT_GRACE`]）等它回落，其余门禁照旧即时拒绝。
/// 真的被物理遥控器占着时也只是晚几秒拒，不会在 `ctrl_source=3` 期间下发任何东西。
pub(super) async fn wait_only_ctrl_preempt(state: &Shared<RobotState>) -> Option<String> {
    let mut block = state.lock().await.motion_block_reason(true);
    block.as_ref()?;
    let only_ctrl_preempt = |guard: &RobotState| {
        guard.ctrl_source == Some(3) && guard.motion_block_reason_with(true, true).is_none()
    };
    let started = std::time::Instant::now();
    while started.elapsed() < CTRL_PREEMPT_GRACE {
        if !only_ctrl_preempt(&*state.lock().await) {
            break;
        }
        tokio::time::sleep(CTRL_PREEMPT_GRACE_STEP).await;
        block = state.lock().await.motion_block_reason(true);
        if block.is_none() {
            info!("ctrl_source 已回落，任务继续下发");
            return None;
        }
    }
    block
}

/// 等一帧**可信**电量（`RobotState::battery_fresh`），最多 [`BATTERY_GRACE`]。
///
/// 巡检低电守卫只认可信读数：本体重连后的第一帧 1315 常常带 `power1 = power2 = 0`
/// （BMS / 算法节点还没出数，`ctrl_source` 同时是 0）。现场 2026-11-27 18:10 就是
/// 这一帧让平台落了「电量 0%」假告警；同一窗口内派单还会被低电守卫直接拒掉，
/// 任务 `0/N（100%）` 异常。这里先等几秒等它恢复正常；仍拿不到就返回 `None`，
/// 由 `RouteRunner` 跳过低电守卫、交给本体 `min_recharge_battery` 兜底。
pub(super) async fn wait_for_battery(state: &Shared<RobotState>) -> Option<i64> {
    let started = std::time::Instant::now();
    loop {
        {
            let guard = state.lock().await;
            if guard.battery_fresh() {
                return Some(guard.battery_min);
            }
        }
        if started.elapsed() >= BATTERY_GRACE {
            break;
        }
        tokio::time::sleep(BATTERY_GRACE_STEP).await;
    }
    let guard = state.lock().await;
    warn!(
        "巡检下发前 {}s 内没拿到可信电量（当前 {}% / 可用 {}%，known={}）：\
         跳过低电守卫，由本体 min_recharge_battery 兜底",
        BATTERY_GRACE.as_secs(),
        guard.battery,
        guard.battery_min,
        guard.battery_known
    );
    None
}

/// 下发途中收到取消：不再往下发 5000，按「任务已取消」收口。
///
/// 下发是后台任务（`handlers::dispatch_gate`），取消消息不会排队等它跑完，所以这一段
/// 的取消必须自己接住（`RobotState::cancel_while_dispatching`）—— 否则现场点取消后
/// 狗照样把这一轮跑起来，平台却已经显示异常。
pub(super) async fn abort_cancelled_dispatch(
    task_code: &str,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    active: &Shared<Option<ActiveTask>>,
) {
    info!("任务 {task_code}：下发途中收到取消，不再下发 5000（本轮未下发给本体）");
    report_progress(
        out_tx,
        task_code,
        "异常",
        0,
        Some("任务已取消（下发途中收到，尚未下发给本体）".to_string()),
        None,
        None,
        None,
    )
    .await;
    clear_active_task_if(active, state, task_code).await;
    state.lock().await.finish_dispatch(task_code);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一条任务 + runner 还在槽位里 = 平台重复下发，必须忽略
    /// （否则会把正在跑的那一轮的 `active` 换掉、再报一次「异常」）。
    #[test]
    fn same_task_with_a_live_runner_is_a_duplicate() {
        assert!(is_duplicate_dispatch(Some("TK-1"), true, "TK-1"));
    }

    /// 换了任务号、或 runner 已经收尾，都不是重复下发：
    /// 前者要按「上一轮还在忙」拒单，后者是正常的重新下发。
    #[test]
    fn another_task_or_a_finished_runner_is_not_a_duplicate() {
        assert!(!is_duplicate_dispatch(Some("TK-2"), true, "TK-1"));
        assert!(!is_duplicate_dispatch(Some("TK-1"), false, "TK-1"));
        assert!(!is_duplicate_dispatch(None, true, "TK-1"));
    }

    /// 门禁原文里提到「强制接管」时，文案必须说明它救不了任务下发
    /// —— 服务端与客户端的下发门禁都没有 force 通道。
    #[test]
    fn refusal_note_says_forced_takeover_does_not_unblock_dispatch() {
        let note = refusal_note(
            "本体控制权不在平台（ctrl_source=3）：…确认外部控制已断开后可点「强制接管」只放行摇杆",
        );
        assert!(
            note.contains("只放行摇杆，不会让任务下发通过门禁"),
            "{note}"
        );
        assert!(note.ends_with("本条未下发给本体。"), "{note}");
    }

    /// 其他门禁原因（急停 / sdk_node …）原样带出，只补「未下发」这句。
    #[test]
    fn refusal_note_keeps_other_reasons_intact() {
        let note = refusal_note("本体软件急停已触发，请先点「解除急停」");
        assert!(note.starts_with("本体软件急停已触发"), "{note}");
        assert!(note.ends_with("本条未下发给本体。"), "{note}");
    }

    /// 服务端 `waypoint::is_untouchable_failure` 靠这个词识别「不是任务的错」。
    #[test]
    fn busy_marker_is_the_word_the_platform_looks_for() {
        assert!(BUSY_MARKER.contains("正在执行上一轮任务"), "{BUSY_MARKER}");
    }

    /// 「本体忙」的文案要能直接看出本体上是哪条任务在占导航能力。
    ///
    /// 2026-12-03 现场：一条**已删计划**的暂停任务把后续下发全堵住，日志里只有的
    /// 「本体正在执行上一轮任务」这句，得去抓 5009 全帧才知道是谁。
    #[test]
    fn busy_detail_names_the_body_task() {
        let busy = (
            "d033a775-df33-4f32-be33-250799fa88f9".to_string(),
            "拒圾溢出、路上拒圾-广汇二期-标注 · 前往 新航点 3".to_string(),
        );
        let text = describe_busy_task(Some(&busy));
        assert!(text.contains("前往 新航点 3"), "{text}");
        assert!(text.contains("d033a775"), "{text}");
        // 只拿到任务号（旧版本体没给名字）也要能用
        let only_id = ("body-task-1".to_string(), String::new());
        assert_eq!(describe_busy_task(Some(&only_id)), "（body-task-1）");
        assert_eq!(describe_busy_task(None), "");
    }
}
