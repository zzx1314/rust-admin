//! 断链时**没送出去**的「取消本体任务」（`5002`）登记簿。
//!
//! 现场 2026-11-27 `TK-1127-22`：17:14:03 遥控器（`client_id=4`）抢走 RoamerX 控制权，
//! 本体随即把我们踢下线，重连后**换了一个新的 `ZhProClient`**；而 17:12 那条还在跑的
//! `RouteRunner` 握着旧 client（通道永久关闭），它的 `5002` 只能报
//! `取消导航任务失败: control 通道已关闭`。结果：平台 17:18:46 判「巡检任务超时」，
//! 狗到 17:22:23 还在跑那条任务（最后是新 runner 也超时才把它取消掉）。
//!
//! 所以取消失败**不能只打一条 warn**：把本体任务号记在这里，等链路重建
//! （`body::finish_relink`）后由 `crate::zhpro::route::flush_pending_cancels` 补发。
//!
//! ⚠️ **只等重连是不够的**（2026-12-03 `TK-1203-30` 现场）：那次链路一直是通的，
//! `5002` 只是**本体没有回 `5003`**（暂停中的任务不显式回执），登记簿永远等不到
//! 「重连」这个时机。于是「垃圾溢出、路上垃圾-广汇二期-标注」（`TK-1202-26`）那条
//! 任务是**暂停态**留在本体上的，`task_state=paused` ≠ idle，后面每一条新下发都被
//! 客户端门禁拒成「本体正在执行上一轮任务」，连点 5 次全被拒、还把熔断计数刷满了。
//!
//! 现在两个补发时机：
//! - 链路重建时 [`take_all`] → `flush_pending_cancels`（老行为，立刻补）；
//! - **每隔 [`RETRY_INTERVAL`] 的定时重试** [`take_due`] → `flush_due_cancels`
//!   （[`spawn_retry`]，链路没断也要补，这是 2026-12-03 那次真正缺的那一半）。
//!
//! 三条边界：
//! - **按任务号补发，不按「当前任务」补发**：本体任务号是 UUID、不会复用，补一条早就不在
//!   的只会拿到 `13896 task not found`，绝不会误伤重连后新下发的任务；
//! - 登记簿只在内存里（进程重启就没了）：那时旧 `5002` 最多让狗多跑一小会儿，
//!   重启本身已经打断了本地 runner，狗体上的残留任务由人工「取消」处理；
//! - 补发**永不放弃**（除非本体回「任务不存在」）：那条任务一直挂着就会一直堵住下发。
//!
//! 客户端一台机器只连一个本体，所以进程内一份就够，不需要挂到 `BodyContext` 上
//! （`RouteRunner` 拿不到 `BodyContext`，挂上去就得为它新开一条穿透到 `route.rs` 的引用）。

use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;
use tokio::sync::Mutex;
use tracing::info;
use tracing::warn;

/// 最多记这么多条：现场不会有几十条任务同时断链，超过就是有东西在刷错误
const PENDING_LIMIT: usize = 32;

/// 自动补发的间隔：一次 `5002` 没回执后，过这么久再试
///
/// 太短会让本体反复收到同一发取消（它自己改成 idle 也要几百毫秒），
/// 太长又会让「孤儿任务堵住下发」这件事持续好几分钟——现场经验是 1 分钟一个节拍。
pub(crate) const RETRY_INTERVAL: Duration = Duration::from_secs(60);

/// 登记簿里的一条
#[derive(Debug, Clone)]
struct Entry {
    task_id: String,
    /// 最近一次尝试（登记 / 上次补发）的时刻，[`take_due`] 按它判到期
    at: Instant,
}

impl Entry {
    fn new(task_id: impl Into<String>, at: Instant) -> Self {
        Self {
            task_id: task_id.into(),
            at,
        }
    }
}

/// 进程内唯一一份
fn pending() -> &'static Mutex<Vec<Entry>> {
    static PENDING: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(Vec::new()))
}

/// 把一条任务号塞进登记簿（去重；满了丢最老的）
async fn push(task_id: &str, at: Instant) {
    let task_id = task_id.trim();
    if task_id.is_empty() {
        return;
    }
    let mut guard = pending().lock().await;
    if let Some(entry) = guard.iter_mut().find(|entry| entry.task_id == task_id) {
        // 重新登记 = 上一次补发也没成功：刷新时刻，下一拍再试
        entry.at = at;
        return;
    }
    if guard.len() >= PENDING_LIMIT {
        // 极端情况下丢最老的一条：宁可少补一次，也不要无界增长
        let dropped = guard.remove(0);
        warn!(
            "待补发 5002 的任务号已满 {PENDING_LIMIT} 条，丢弃最老的 {}",
            dropped.task_id
        );
    }
    guard.push(Entry::new(task_id, at));
}

/// 登记一条「要补发 5002」的本体任务号（重复登记自动去重）
pub async fn remember(task_id: &str) {
    push(task_id, Instant::now()).await;
}

/// 取走全部待补发的任务号（**取走即清空**：补发失败的一方负责重新登记）
pub async fn take_all() -> Vec<String> {
    let mut guard = pending().lock().await;
    std::mem::take(&mut *guard)
        .into_iter()
        .map(|entry| entry.task_id)
        .collect()
}

/// 取走**已经等够 `after` 的**任务号（补发失败的一方负责重新登记）
///
/// 与 [`take_all`] 的区别就是那个时间条件：链路重建时立刻补，定时重试按节拍补。
pub(crate) async fn take_due(after: Duration) -> Vec<String> {
    let now = Instant::now();
    let mut guard = pending().lock().await;
    let mut due = Vec::new();
    guard.retain(|entry| {
        if now.saturating_duration_since(entry.at) >= after {
            due.push(entry.task_id.clone());
            false
        } else {
            true
        }
    });
    due
}

/// 还有多少条等着补发
pub async fn len() -> usize {
    pending().lock().await.len()
}

/// 某个任务号是不是还等着补发（回归用例用：只查不取，不干扰并发跑的用例）
#[cfg(test)]
pub(crate) async fn is_remembered(task_id: &str) -> bool {
    pending()
        .lock()
        .await
        .iter()
        .any(|entry| entry.task_id == task_id)
}

/// 起一个定时补发的后台循环（每条本体链路一个，随链路一起 abort）
///
/// 为什么必须有它：链路**通着**的时候也会丢 5002（本体对暂停中的任务不回 `5003`，
/// 见模块头那段 2026-12-03 现场）。以前只有「重连后补发」一个时机，那条任务就一直挂在
/// 本体上占着导航能力，直到它自己失败为止。
///
/// 失败只 `warn` 并继续下一拍，不退出循环：这条循环本身不该成为故障点。
pub(crate) fn spawn_retry(
    client: std::sync::Arc<crate::zhpro::client::ZhProClient>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(RETRY_INTERVAL);
        // 卡顿（断链重连 / 休眠）后不要连着补好几拍
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // 第一拍立即返回：刚登记的那条没必要马上重发
            ticker.tick().await;
            if len().await == 0 {
                continue;
            }
            let sent = crate::zhpro::route::flush_due_cancels(
                &client,
                RETRY_INTERVAL,
                crate::zhpro::route::IDLE_WAIT,
            )
            .await;
            if sent > 0 {
                info!("待补发的 5002 已送出 {sent} 条（定时重试），等本体释放导航能力");
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 登记簿是进程级单例，cargo 默认并发跑测试：不加这把锁几个用例会互相污染
    fn test_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    async fn reset() {
        pending().lock().await.clear();
    }

    /// 刚登记的不能立刻被定时重试取走（否则第一拍就会重发一遍）
    #[tokio::test]
    async fn fresh_entries_are_not_due_yet() {
        let _guard = test_lock().lock().await;
        reset().await;
        remember("body-task-1").await;
        assert!(take_due(RETRY_INTERVAL).await.is_empty());
        assert_eq!(len().await, 1, "没到期的一条要留在登记簿里");
    }

    /// 够时间了才取走，并且取走即清空
    #[tokio::test]
    async fn entries_become_due_after_the_interval() {
        let _guard = test_lock().lock().await;
        reset().await;
        push("body-task-2", Instant::now() - RETRY_INTERVAL).await;
        assert_eq!(take_due(RETRY_INTERVAL).await, vec!["body-task-2"]);
        assert_eq!(len().await, 0);
        assert!(take_due(RETRY_INTERVAL).await.is_empty());
    }

    /// 只有到期的那几条被取走，没到期的不受影响
    #[tokio::test]
    async fn only_due_entries_are_taken() {
        let _guard = test_lock().lock().await;
        reset().await;
        push("old", Instant::now() - RETRY_INTERVAL * 2).await;
        remember("new").await;
        assert_eq!(take_due(RETRY_INTERVAL).await, vec!["old"]);
        assert_eq!(len().await, 1);
    }

    /// 重复登记（上一次补发也没成功）只刷新时刻，不新增一条
    #[tokio::test]
    async fn remembering_again_just_refreshes_the_clock() {
        let _guard = test_lock().lock().await;
        reset().await;
        push("body-task-3", Instant::now() - RETRY_INTERVAL * 2).await;
        remember("body-task-3").await;
        assert_eq!(len().await, 1);
        assert!(
            take_due(RETRY_INTERVAL).await.is_empty(),
            "刚重新登记的这条要再等一个节拍"
        );
    }

    /// 空任务号不登记（门禁 / 取消路径都可能给空串）
    #[tokio::test]
    async fn blank_ids_are_ignored() {
        let _guard = test_lock().lock().await;
        reset().await;
        remember("   ").await;
        assert_eq!(len().await, 0);
    }

    /// `5002` 回了 `5003` 但本体没回到 idle：任务号必须留在登记簿里继续补。
    ///
    /// 2026-12-08 `TK-1208-34` 现场就是这个形状：暂停态任务只回回执、任务照旧挂在
    /// `dog_task` 里，以前「`Ok` 就出队」让这条残留任务再也没人补发 —— 之后每次下发都
    /// 被门禁拒成「本体正在执行上一轮任务」，狗一厘米没动。
    #[tokio::test]
    async fn a_cancel_the_body_did_not_act_on_stays_in_the_registry() {
        let _guard = test_lock().lock().await;
        reset().await;
        let host = crate::body::mock_body::start(0, Duration::from_millis(50), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = crate::zhpro::client::ZhProClient::connect(&host)
            .await
            .expect("连接假本体失败");
        remember("body-task-stuck").await;
        // `wait = ZERO` = 立刻判定「本体还没回到 idle」（复刻暂停任务只回 5003 不释放）
        let sent = crate::zhpro::route::flush_pending_cancels(&client, Duration::ZERO).await;
        assert_eq!(sent, 1, "5002 还是要发出去");
        assert!(
            is_remembered("body-task-stuck").await,
            "本体没回到 idle 就不能出队，否则这条残留任务再也没人补发"
        );
        reset().await;
    }

    /// 对照：本体真的收掉了（5009 回到 idle）就不该再挂着 —— 否则每一条补发都会
    /// 变成永久的 60s 噪声。
    #[tokio::test]
    async fn a_cancel_the_body_acted_on_leaves_the_registry() {
        let _guard = test_lock().lock().await;
        reset().await;
        let host = crate::body::mock_body::start(0, Duration::from_millis(50), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = crate::zhpro::client::ZhProClient::connect(&host)
            .await
            .expect("连接假本体失败");
        remember("body-task-gone").await;
        let sent =
            crate::zhpro::route::flush_pending_cancels(&client, crate::zhpro::route::IDLE_WAIT)
                .await;
        assert_eq!(sent, 1);
        assert!(
            !is_remembered("body-task-gone").await,
            "本体已经 idle，再补发就是白噪声"
        );
        reset().await;
    }
}
