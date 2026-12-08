//! 断链期间没送出的 `5002` / 终态后释放导航能力。

use super::code::*;
use super::failure::*;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use serde_json::json;
use std::time::Duration;
use tracing::{debug, info, warn};

/// 补发断链期间没送出去的 `5002`（登记见 [`crate::body::orphan`]），返回实际补发的条数。
///
/// 做两件事：
/// 1. 按**任务号**逐个 `5002`：本体上的任务号是 UUID、不会复用，补一条早就不在的
///    只会拿到 `13896 task not found`，不会误伤重连后新下发的任务；
/// 2. 有真的发出去的，再等一次 `idle`，让紧接着的 `5000` 不会因能力没释放被
///    `13897` 拒。
///
/// 补发失败的会重新登记，下一拍（定时重试 / 下次重连）再补。
pub async fn flush_pending_cancels(client: &ZhProClient, wait: Duration) -> usize {
    let pending = crate::body::orphan::take_all().await;
    flush_cancels(client, pending, wait, "链路恢复后补发").await
}

/// 定时补发（链路**没断**但 `5002` 没回执，见 [`crate::body::orphan`]）：
/// 只取等够 `after` 的那几条，别把刚登记的立刻重发一遍。
///
/// 2026-12-03 现场：暂停中的本体任务对 `5002` 不回 `5003`，以前只有「重连后补发」
/// 一个时机，那条任务就一直挂着占住导航能力，后面每条下发都被门禁拒掉。
pub(crate) async fn flush_due_cancels(
    client: &ZhProClient,
    after: Duration,
    wait: Duration,
) -> usize {
    let pending = crate::body::orphan::take_due(after).await;
    flush_cancels(client, pending, wait, "定时重试补发").await
}

/// 真正发 `5002` 的那一半（两个入口共用）
pub(super) async fn flush_cancels(
    client: &ZhProClient,
    pending: Vec<String>,
    wait: Duration,
    tag: &str,
) -> usize {
    if pending.is_empty() {
        return 0;
    }
    let mut sent = 0_usize;
    // 本体回了 `5003` 的那几条：**先别当收掉了**，后面要看 5009 是否真的回到 idle
    let mut sent_ids: Vec<String> = Vec::new();
    for task_id in &pending {
        match client
            .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => {
                sent += 1;
                sent_ids.push(task_id.clone());
                info!("{tag} 5002 取消本体任务 {task_id}");
            }
            Err(e) if is_task_not_found(&e) => {
                debug!("补 5002：本体上已没有任务 {task_id}（13896），视为已收尾");
            }
            Err(e) => {
                warn!("补发 5002 取消 {task_id} 失败: {e}（保留登记，下一拍再补）");
                crate::body::orphan::remember(task_id).await;
            }
        }
    }
    if sent > 0 && !wait_body_idle(client, wait).await {
        // ⚠️ `5003` 只代表「请求收下了」，不代表本体把任务收了：暂停中的任务常常只回
        // 回执、任务照旧挂在 `dog_task` 里（2026-12-08 `TK-1208-34`：暂停态任务挂了 8 分钟，
        // 平台每次下发都被拒成「本体正在执行上一轮任务」）。以前这里只 warn 一句就
        // 把登记丢了，于是那条残留任务再也没人补发 —— 这次按 idle 判：没回到 idle 就
        // 全部重新登记，下一拍（60s）继续补。
        for task_id in &sent_ids {
            crate::body::orphan::remember(task_id).await;
        }
        warn!(
            "补发 5002 后 {}s 内本体仍未回到 idle：{} 条任务号保留登记，下一拍再补\
             （长时间不释放需要重启算法服务 dog_task 或在官方 App 里取消那条任务）",
            wait.as_secs(),
            sent_ids.len()
        );
    }
    sent
}

/// 等本体导航能力回到 idle：`robot.task_state == idle` **且**没有 current / pending。
///
/// `pending_task` 也是「本体没空闲」：它是已受理、等旧任务停稳的任务。只看
/// `current_task` 会把「能力被 pending 占着」当成 idle，紧接着的 5000 就被回 13897。
///
/// 返回 `true` = 在 `max_wait` 内真的回到 idle；`false` = 超时（调用方决定要不要 WARN）。
pub async fn wait_body_idle(client: &ZhProClient, max_wait: Duration) -> bool {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let env = match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => env,
            _ => return false,
        };
        if env.head.msg_type != T_TASK_STATUS {
            continue;
        }
        let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if frame.robot_task_state == "idle" && frame.current.is_none() && frame.pending.is_none() {
            return true;
        }
    }
}

/// 终态后确认本体真的把导航能力放掉。
///
/// `task_state == "idle"` 说明本体自己收尾完了，什么都不用发；否则补一条 `5002`
/// （对已结束的任务，固件通常回 `13896 task not found`，视为已收尾），再等
/// `5009` 回到 idle。等不到只 WARN，不影响已经判定的任务终态——但日志里必须留下
/// 「本体没释放」，因为下一次 `5000` 会被 13897 拒，而且狗体尾巴灯会一直停在
/// 「任务 / SDK 控制」状态，物理遥控器接管不了。
///
/// 调用点是 5009 pump（所有任务类型都经过）和 [`RouteRunner`] 自己的终态收尾；
/// 两处对同一个 `task_id` 都是幂等的（第二条 5002 只会拿到 13896）。
pub async fn release_nav_capability(client: &ZhProClient, task_id: &str, task_state: &str) {
    if task_state.is_empty() || task_state == "idle" {
        return;
    }
    // 先给 dog_task 一个自己收尾的窗口（见 [`TERMINAL_SETTLE`]）：绝大多数任务
    // 几百毫秒内就回 idle 了，这时什么都不用发。
    if wait_body_idle(client, TERMINAL_SETTLE).await {
        return;
    }
    warn!(
        "任务 {task_id} 已终态，但 {}s 后本体 task_state 仍不是 idle（导航能力未释放）：\
         补 5002 收尾，避免下一条 5000 被 13897 拒 / 尾巴灯停在任务态",
        TERMINAL_SETTLE.as_secs()
    );
    match client
        .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
        .await
    {
        Ok(_) => info!("已 5002 收尾终态任务 {task_id}，等本体释放导航能力"),
        Err(e) if is_task_not_found(&e) => {
            debug!("终态任务 {task_id} 在本体上已不存在（13896），视为已收尾")
        }
        Err(e) => warn!("终态任务 {task_id} 的 5002 收尾失败: {e}"),
    }
    if !wait_body_idle(client, IDLE_WAIT).await {
        warn!(
            "终态任务 {task_id} 补 5002 后 {}s 内本体仍未回到 idle：下一条任务很可能被 \
             13897 拒；需要在本体取消残留任务，或到运控机 .1 执行 \
             robot-launch restart dog_task（不动 motion_control，腿不掉力）",
            IDLE_WAIT.as_secs()
        );
    }
}
