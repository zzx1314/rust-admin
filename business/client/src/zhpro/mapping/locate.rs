//! 载图定位（`4030` / `5009 loc_state`）：要不要载、载完怎么确认收敛。

use super::util::describe_loc_status;
use super::util::loc_status_idle;
use super::util::loc_status_ready;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use std::time::Duration;
use tracing::{debug, info, warn};

/// 4038/4039 获取机器人时间，用于校准本地与本体时钟差（故障排查与日志对账）
pub async fn robot_time_offset_ms(client: &ZhProClient) -> Result<i64, String> {
    let sent_at = now_ms();
    let data = client.call(T_ROBOT_TIME, serde_json::json!({})).await?;
    let robot_ms = data
        .get("timestamp_ms")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| "4039 未返回 timestamp_ms".to_string())?;
    Ok(robot_ms - sent_at)
}

/// `4031` 回执等待上限
///
/// 现场固件的 `4031` 经常比这更慢（甚至只靠 `5009 loc_state` 表达进度），所以这个
/// 窗口只用来区分「被明确拒绝」和「还在处理」，**不能拿来判失败**。
pub const LOCATE_ACK_WAIT: Duration = Duration::from_secs(3);

/// 4030/4031 载图并定位。
///
/// `initial_pose` 为 `None` 时下发**零四元数**（[`Pose::unspecified`]），由 SLAM 读取上一份
/// 位姿文件做完整重定位——协议 §2.4.1 里「不传 initial_pose」等价的就是这个。
///
/// ⚠️ 这里**不能**用 `Pose::default()` 兜底：`Default` 是单位四元数（`w = 1`），协议把它当
/// 「合法初始位姿 = 你在 (0,0) 朝 0°」，载完图机器人就被种在地图原点，巡检的起点位姿
/// （`capture_origin_pose`）也跟着变成原点，于是 `end_task=1` 返航会跑回地图原点。
///
/// 返回 `Ok(None)` 表示本体没在 [`LOCATE_ACK_WAIT`] 内回 `4031`（继续等 5009 即可），
/// `Ok(Some(data))` 表示 `4031` 已明确受理。
pub async fn load_map(
    client: &ZhProClient,
    map_path: &str,
    initial_pose: Option<Pose>,
) -> Result<Option<serde_json::Value>, String> {
    client
        .call_ack_optional(
            T_LOCATE,
            load_map_payload(map_path, initial_pose),
            LOCATE_ACK_WAIT,
        )
        .await
}

/// 4030 `op=1`（载图 + 定位）的载荷。
///
/// 单独抽出来是为了能直接回归「`initial_pose` 缺省时发的到底是什么」：
/// 必须是零四元数（[`Pose::unspecified`]），不能是 `Pose::default()` 的单位四元数。
pub fn load_map_payload(map_path: &str, initial_pose: Option<Pose>) -> serde_json::Value {
    serde_json::json!({
        "op": 1,
        "map_path": map_path,
        "initial_pose": initial_pose.unwrap_or_else(Pose::unspecified)
    })
}

/// 等定位节点重启完（`5009` 报 `0` / `1`）：之后才能发 `4030`
///
/// 节点刚起来时 `loc_state` 还是 `255`（未知）/ 根本不推帧，那时发 `4030` 会被网关丢掉
/// 或吃 `13897 capability busy`——现场表现就是「点了重新定位没反应」。
pub async fn wait_locate_ready(client: &ZhProClient, timeout: Duration) -> Result<i64, String> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = 255_i64;
    let mut gate = crate::zhpro::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等定位节点重启超时（{}s），当前状态：{}（status={last}）",
                timeout.as_secs(),
                describe_loc_status(last)
            ));
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => {
                if env.head.msg_type != T_TASK_STATUS {
                    continue;
                }
                let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
                    continue;
                };
                if !gate.accept(&frame).accepted {
                    continue;
                }
                last = frame.loc_status;
                if loc_status_idle(last) {
                    return Ok(last);
                }
            }
            Ok(Err(_)) => return Err("推送通道关闭，无法确认定位节点状态".to_string()),
            Err(_) => continue,
        }
    }
}

/// SLAM 已明确放弃本次定位（继续等待没有意义，需要人工介入）
pub fn loc_status_fatal(status: i64) -> bool {
    matches!(status, 203 | 210)
}

/// 读最近一帧 5009 的定位状态，最多等 `wait`
///
/// 用于起步前预检：先确认是否已经定位好，避免无谓地重载地图。
pub async fn latest_loc_status(client: &ZhProClient, wait: Duration) -> Option<i64> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + wait;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = crate::zhpro::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let Ok(Ok(env)) = tokio::time::timeout(remaining, rx.recv()).await else {
            return None;
        };
        if env.head.msg_type != T_TASK_STATUS {
            continue;
        }
        let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if !gate.accept(&frame).accepted {
            continue;
        }
        return Some(frame.loc_status);
    }
}

/// 切完导航模式（`1302 cmd=62`）之后确认**定位没被重置**：看 `grace` 窗口里的后续帧
///
/// 有些固件切模式会把已收敛的定位上下文清掉（`100` → `0/120/121`），而那些帧要等
/// 1~2 个快照节拍（`5009` 是 500ms）才到——只读「下一帧」看不出重置，所以这里看一整个
/// 窗口：
///
/// - 窗口内**出现过非 `100`** → 立刻返回那个状态（调用方据此退回全量载图重定位）；
/// - 一直是 `100` → 走满窗口返回 `100`（定位没被动过，不用白载一份地图）；
/// - 一帧都没等到 → `None`（没法确认，调用方按「没确认」处理）。
///
/// 这条判据是为了「人工驾驶留痕只切模式、不重载地图」：一次载图在 `robot_localization`
/// 里常驻 6.5~8.8 GB，不敢凭「我记得它没重置」就放过。
pub async fn loc_status_after_mode_switch(client: &ZhProClient, grace: Duration) -> Option<i64> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + grace;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = crate::zhpro::status::SeqGate::default();
    let mut last: Option<i64> = None;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return last;
        }
        let Ok(Ok(env)) = tokio::time::timeout(remaining, rx.recv()).await else {
            return last;
        };
        if env.head.msg_type != T_TASK_STATUS {
            continue;
        }
        let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if !gate.accept(&frame).accepted {
            continue;
        }
        last = Some(frame.loc_status);
        if !loc_status_ready(frame.loc_status) {
            // 被重置了，不用再等满窗口
            return last;
        }
    }
}

/// 重启 `.1` 的 `dog_task` 之后，等本体回到「可以发 `5000`」的状态
///
/// 两种结果都算就绪，返回那个 `loc_state.status`：
///
/// - `0 Idle` / `1 Standby`：定位节点活着、手上没图 → 调用方去载图；
/// - `100 Locating`：**定位一直没丢** —— `robot-launch restart dog_task` 在 `.1`，不碰 `.234`
///   的定位节点，图还在内存里、位姿还是收敛的 → 不用白载一份 6.5~8.8 GB。这一条要**连续
///   保持满 `settle`** 才算，免得把重启前的旧帧当成结果。
///
/// ⚠️ 以前只认 `0/1`，于是「定位没丢」这种（更常见的）情况必然白等 90 s 超时，还把一次
/// 成功的恢复写成「自动重启算法服务也失败」（2026-12-04 17:42 `TK-1204-31`：紧接着平台
/// 自动重发又触发一次全量重载，把 `.234` 顶到 OOM）。
///
/// `120/121`（本体自己在载图）继续等它出结论；其余状态也继续等，直到 `timeout`。
pub async fn wait_body_ready_after_restart(
    client: &ZhProClient,
    timeout: Duration,
    settle: Duration,
) -> Result<i64, String> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = 255_i64;
    let mut ready_since: Option<std::time::Instant> = None;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = crate::zhpro::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等本体回到可发任务的状态超时（{}s），当前状态：{}（status={last}）",
                timeout.as_secs(),
                describe_loc_status(last)
            ));
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => {
                if env.head.msg_type != T_TASK_STATUS {
                    continue;
                }
                let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
                    continue;
                };
                if !gate.accept(&frame).accepted {
                    continue;
                }
                last = frame.loc_status;
                if loc_status_idle(last) {
                    return Ok(last);
                }
                if !loc_status_ready(last) {
                    // 120/121（本体自己在载图）或 122/203/210：都不是「可以发 5000」的结论
                    ready_since = None;
                    continue;
                }
                let since = *ready_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= settle {
                    return Ok(last);
                }
            }
            Ok(Err(_)) => return Err("推送通道关闭，无法确认本体状态".to_string()),
            Err(_) => continue,
        }
    }
}

/// 等定位收敛到 `100 Locating`。
///
/// - 超时 → 返回超时错误（附最后一次状态的可读描述）
/// - SLAM 明确失败（`203 Error` / `210 Fail`）→ 立即返回，不再干等
pub async fn wait_localized(client: &ZhProClient, timeout: Duration) -> Result<i64, String> {
    wait_localized_inner(client, timeout, None).await
}

/// 「刚发完 `4030`，多久之内收到的 `100` 不能当真」。
///
/// 现场实测（2026-12-04 11:37:09，`TK-1203-29`）：`4030` 在 11:37:09.200 发出、
/// 11:37:09.246 收到 `4031`，但 `5009` 还会再推 1~2 帧**上一轮的** `100`
/// （11:37:09.600 就是），本体直到 11:37:11 才把状态改成 `0 → 120`（开始载图）。
/// 直接认那一帧 = 「以为收敛了」：立刻发 `5000` 却被回 `13897 capability busy`，
/// 随后真正的载图才把定位上下文重置，只能等看门狗再发一次 `4030`（那次花了 19s）。
pub const LOCATE_SETTLE_GRACE: Duration = Duration::from_secs(5);

/// 载图后「哪一帧 `100` 才算真的收敛」的判据。
///
/// 规则：看到过非 `100`（载图 / 重定位过程）之后的 `100` 立刻算数；从头到尾一直是
/// `100`（本体认为同图重载不用重算，状态根本没变）则要连续保持满 `grace` 才算——
/// 两种都会收敛，前者零额外等待，后者只多等 `grace`。
#[derive(Debug)]
pub(crate) struct LocateSettle {
    grace: Duration,
    /// 见过非 `100`（= 本体真的在载图 / 重定位）
    saw_pending: bool,
    /// 本轮连续 `100` 的起点
    ready_since: Option<std::time::Instant>,
}

impl LocateSettle {
    pub(crate) fn new(grace: Duration) -> Self {
        Self {
            grace,
            saw_pending: false,
            ready_since: None,
        }
    }

    /// 喂一帧状态，返回「这次收敛能不能当真」
    pub(crate) fn accept(&mut self, status: i64) -> bool {
        if !loc_status_ready(status) {
            self.saw_pending = true;
            self.ready_since = None;
            return false;
        }
        if self.saw_pending {
            return true;
        }
        let since = *self.ready_since.get_or_insert_with(std::time::Instant::now);
        since.elapsed() >= self.grace
    }
}

/// [`wait_localized`] 的「载图之后」版本：`4030` 刚发出去时本体可能还在上报上一轮的 `100`，
/// 那一帧不能当成收敛（见 [`LOCATE_SETTLE_GRACE`]）。
pub async fn wait_localized_after_load(
    client: &ZhProClient,
    timeout: Duration,
) -> Result<i64, String> {
    wait_localized_inner(
        client,
        timeout,
        Some(LocateSettle::new(LOCATE_SETTLE_GRACE)),
    )
    .await
}

async fn wait_localized_inner(
    client: &ZhProClient,
    timeout: Duration,
    mut settle: Option<LocateSettle>,
) -> Result<i64, String> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = 255_i64;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = crate::zhpro::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等待定位收敛超时（{}s），当前状态：{}（status={last}）",
                timeout.as_secs(),
                describe_loc_status(last)
            ));
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => {
                if env.head.msg_type != T_TASK_STATUS {
                    continue;
                }
                let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
                    continue;
                };
                if !gate.accept(&frame).accepted {
                    continue;
                }
                last = frame.loc_status;
                // `settle` 对非 `100` 只记账（见过载图过程），对 `100` 才判「能不能当真」
                let settled = settle.as_mut().is_none_or(|settle| settle.accept(last));
                if settled && loc_status_ready(last) {
                    return Ok(last);
                }
                if loc_status_ready(last) {
                    // 4030 之后的第一帧「100」可能还是上一轮的：继续看后面的帧
                    debug!(
                        "定位报 {last} 但还没见过载图过程（刚发完 4030，可能是上一轮的旧状态），\
                         继续等（宽限 {}s）",
                        LOCATE_SETTLE_GRACE.as_secs()
                    );
                }
                if loc_status_fatal(last) {
                    return Err(format!(
                        "SLAM 定位失败：{}（status={last}）",
                        describe_loc_status(last)
                    ));
                }
            }
            Ok(Err(_)) => return Err("推送通道关闭，无法确认定位状态".to_string()),
            // 本帧间隔内没有新状态：回循环顶部检查 deadline
            Err(_) => continue,
        }
    }
}

/// [`wait_localized`] 报的是否「SLAM 明确失败」（`203` / `210`）。
///
/// 与 `wait_localized` 里的错误文案同源，供调用方决定「要不要自动重试一次」：
/// 定位没收敛（超时 / `122`）值得重试，SLAM 自己宣告失败就不要再白等一轮。
pub fn is_fatal_locate_error(error: &str) -> bool {
    error.contains("SLAM 定位失败")
}

/// 载图 + 定位（4030），并等定位收敛。
///
/// `initial_pose` 为 `None` 时下发零四元数，由 SLAM 读取上一份位姿文件做完整重定位，
/// 适合「设备还在原位、只是没载图」；设备被搬动过时由平台显式给初始位姿。
///
/// 两个约束（都踩过）：
/// 1. `4030` 在 4000~5999 非白名单区间内，**必须先拿 RoamerX 控制权**，否则 gateway
///    直接不转发（以前表现为「等待 4031 响应超时」，本体那边却什么都没做）；
/// 2. `4031` 只是受理回执，真正的判据是 `5009 loc_state` 收敛到 100，因此回执慢/丢
///    不得判失败。
pub async fn relocalize(
    client: &ZhProClient,
    map_path: &str,
    initial_pose: Option<Pose>,
    timeout: Duration,
) -> Result<i64, String> {
    client.ensure_control().await?;
    match load_map(client, map_path, initial_pose).await? {
        Some(_) => info!("4030 已受理（4031 回执），等待定位收敛 map={map_path}"),
        None => warn!(
            "4030 未在 {}s 内收到 4031 回执，继续等 5009 定位状态 map={map_path}",
            LOCATE_ACK_WAIT.as_secs()
        ),
    }
    // ⚠️ 必须用 `wait_localized_after_load`：刚发完 4030 时本体往往还会再推一两帧
    // **上一轮的** `100`（现场实测 400ms 就有一帧），认了它就等于「以为收敛了」，
    // 接下来 5000 撞 13897、还得等看门狗再发一次 4030。详见 [`LOCATE_SETTLE_GRACE`]。
    wait_localized_after_load(client, timeout).await
}
