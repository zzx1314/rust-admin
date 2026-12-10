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
    // ⚠️ 网关的门禁：`.234` `gateway` 只处理 **RoamerX owner** 发来的 `4000~5999` 帧
    // （`ws_server.h`：`丢弃无 RoamerX 控制权消息 type=5002 client_id=1
    // owner=unset_or_other`），而且是**静默丢弃、不回 `5003`** —— 客户端只看得到
    // 「等待 5003 响应超时」，很容易当成链路断了。
    //
    // 2026-12-10 `TK-1210-37` 现场：16:23:16 平台点暂停（那时平台是 owner），
    // 16:28:23 官方 App（`client_id=2`）抢走控制权，之后 19 条补发的 `5002` 全被丢弃，
    // 那条暂停任务一直挂在 `dog_task` 里占着导航能力。
    //
    // 这里**不抢控制权**：后台补发是无人值守的，现场可能正是人拿着 App 在开狗
    // （发 `1204` 会把人手里的控制权抽走、狗当场停住）。只把原因说清楚，任务号继续登记；
    // 真正要取消的那两条路径（派单门禁 `clear_orphan_body_task` / 人工点「开始执行」）
    // 会先 `1204` 拿回控制权再清理。
    if let Some(owner) = client.external_control_owner().await {
        warn!(
            "补发 5002 暂不送达：RoamerX 控制权在 client_id={owner} 手里\n             （网关会丢弃非 owner 的取消帧）；任务号保留登记，下一次派单 / 远程接管时先 1204 再清理"
        );
        return 0;
    }
    // 没人在手（owner 已释放 / 未知）：补发前拿回控制权是安全的——网关对「无人持有」
    // 状态下的 `5002` 同样不转发，而这时不存在「从人手里抢控制权」的问题。
    if let Err(error) = client.ensure_control().await {
        warn!("补发 5002 前没拿到 RoamerX 控制权：{error}（任务号保留登记，下一拍再试）");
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
             （厂商已不提供 .1 登录凭据：先按 5009 上报的任务号清理，\
             仍不释放只能人工在官方 App 里取消或现场重启本体）",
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

/// 「清理本体残留任务」阶梯里，每一步之后等它释放的时长。
///
/// 比 [`IDLE_WAIT`] 短一档：阶梯最多要走三四步，等满 15s × 4 会把下发路径拖成 60s+，
/// 而一条能收掉的任务通常几百毫秒就回 idle 了。
pub const CLEAR_STEP_WAIT: Duration = Duration::from_secs(8);

/// 补 `5004` / `5006` 之后给本体状态机换拍的窗口
const TASK_STATE_SETTLE: Duration = Duration::from_millis(600);

/// 允许「按 5009 上报的任务号清残留任务」吗（`ROBODOG_CLEAR_FOREIGN_TASK`）。
///
/// 默认开：厂商 2026-12 起不再提供 `.1` 凭据后，这是残留任务**唯一**的自动清理通路
/// （`restart dog_task` 那条已经用不了）。关掉 = 退回老口径「只补自己登记过的任务号，
/// 其余只写进日志让人去官方 App 里取消」——排查时怀疑误伤人工任务就用它。
pub fn clear_foreign_task_enabled() -> bool {
    match std::env::var("ROBODOG_CLEAR_FOREIGN_TASK") {
        Ok(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
        Err(_) => true,
    }
}

/// 单发一条 `5002`：`Ok(true)` = 本体还在（请求被受理），`Ok(false)` = 本体上已经没有这条任务
async fn cancel_once(client: &ZhProClient, task_id: &str, tag: &str) -> Result<bool, String> {
    match client
        .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
        .await
    {
        Ok(_) => {
            info!("{tag}：5002 取消本体任务 {task_id}");
            Ok(true)
        }
        Err(e) if is_task_not_found(&e) => {
            debug!("{tag}：本体上已没有任务 {task_id}（13896），视为已收尾");
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// 按**本体 5009 上报的任务号**收掉一条残留任务（不是我们登记簿里的那种）。
///
/// 为什么需要它：厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录凭据，
/// 「`robot-launch restart dog_task`」那条兜底路现场已经**用不了**。而残留任务堵住
/// 导航能力（`13897 capability busy` / `task_state=paused`）时，只剩协议这一条路：
/// `5009` 的 `current_task.task_id` / `pending_task.task_id` 就是那条任务的号。
///
/// 阶梯（现场口径）：
/// 1. `5002` 取消；
/// 2. 还不走 → `5004` 让它显式进入 `paused` 再 `5002`（暂停态的任务对 `5002` 常常
///    **只回回执不动手**，见 `TK-1208-34`）；
/// 3. 还不走 → `5006` 恢复一下状态机再 `5002`。
///
/// 返回 `true` = 本体确认回到 idle。没成功就把任务号登记进孤儿簿
/// （[`crate::body::orphan`]），60s 节拍继续补——那条任务一直挂着，下一次下发还是会被拒。
///
/// ⚠️ 调用方必须先确认「这条任务不是我们自己正在跑的那条」：本函数不判归属，
/// 拿错号会把别人的任务（官方 App 正在跑的）取消掉。
pub async fn clear_body_task(client: &ZhProClient, task_id: &str, wait: Duration) -> bool {
    let task_id = task_id.trim();
    if task_id.is_empty() {
        return false;
    }
    // ① 先拿回 RoamerX 控制权：不是 owner 时网关会把 `5002` / `5004` / `5006`
    // **静默丢弃**（不回 `5003`，客户端只看到超时）。不先拿回来，下面三步全是白跑
    // （2026-12-10 `TK-1210-37`：官方 App 抢走控制权后 19 条 5002 全被丢弃）。
    if let Err(error) = client.ensure_control().await {
        warn!(
            "清理残留任务 {task_id} 前没拿回 RoamerX 控制权：{error}\n             （5002 / 5004 / 5006 可能被网关丢弃，仍按阶梯试一遍）"
        );
    }
    // ② 直接取消
    match cancel_once(client, task_id, "清理残留任务").await {
        Ok(false) => return true,
        Ok(true) => {
            if wait_body_idle(client, wait).await {
                return true;
            }
        }
        Err(e) => {
            // ⚠️ 以前这里直接 `return false`（只登记就完了）。可「没有回执」除了链路真断，
            // 更常见的是**被网关静默丢弃**（控制权在别的客户端手里 / owner 不存在）——
            // 那种情况下 `5004` / `5006` 把状态机换一拍同样能救回来，所以超时也要继续走阶梯。
            warn!("清理残留任务 {task_id} 的 5002 没送到: {e}（继续走暂停 / 恢复阶梯）");
            crate::body::orphan::remember(task_id).await;
        }
    }

    // ③ 暂停态的任务常常对 5002 只回回执：先让它显式进入 paused，再取消一次
    info!("清理残留任务 {task_id}：5002 后未回到 idle，补 5004 暂停再取消一次");
    if let Err(e) = client
        .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
        .await
    {
        debug!("清理残留任务 {task_id} 时 5004 没被受理: {e}（继续按 5002 重试）");
    }
    tokio::time::sleep(TASK_STATE_SETTLE).await;
    match cancel_once(client, task_id, "清理残留任务（5004 之后）").await {
        Ok(false) => return true,
        Ok(true) => {
            if wait_body_idle(client, wait).await {
                info!("残留任务 {task_id} 已按「暂停 → 取消」收掉，本体回到 idle");
                return true;
            }
        }
        Err(e) => debug!("清理残留任务 {task_id} 的第二条 5002 没送到: {e}"),
    }

    // ④ 还不动：用 5006 把状态机重新驱动一下，再取消
    warn!("残留任务 {task_id} 取消两次都不走：补 5006 恢复再取消（最后一次）");
    if let Err(e) = client
        .call(T_TASK_RESUME, json!({ "task_id": task_id }))
        .await
    {
        debug!("清理残留任务 {task_id} 时 5006 没被受理: {e}");
    }
    tokio::time::sleep(TASK_STATE_SETTLE).await;
    match cancel_once(client, task_id, "清理残留任务（5006 之后）").await {
        Ok(false) => return true,
        Ok(true) => {
            if wait_body_idle(client, wait).await {
                info!("残留任务 {task_id} 已按「恢复 → 取消」收掉，本体回到 idle");
                return true;
            }
        }
        Err(e) => debug!("清理残留任务 {task_id} 的第三条 5002 没送到: {e}"),
    }

    crate::body::orphan::remember(task_id).await;
    warn!(
        "残留任务 {task_id} 走完「取消 / 暂停+取消 / 恢复+取消」仍未释放：任务号留在登记簿，\
         60s 节拍继续补（厂商已不提供 .1 登录凭据，重启算法服务不能再当兜底；\
         长时间不释放只能人工在官方 App 里取消或现场重启本体）"
    );
    false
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
             13897 拒；先按 5009 上报的任务号自动清理（`zhpro::route::clear_body_task`），\
             仍不释放只能人工在官方 App 里取消或现场重启本体 \
             （厂商已不提供 .1 登录凭据，`robot-launch restart dog_task` 不再是常规手段）",
            IDLE_WAIT.as_secs()
        );
    }
}
