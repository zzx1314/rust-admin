//! 失败分类：定位失效 / 用户取消 / 能力忙 / 低电，以及给平台的结论文案。

use super::code::*;
use crate::zhpro::status::TaskSnapshot;

/// 结论里出现它 = 「本体受理了任务但底盘没被驱动」（不是跑得慢）。
///
/// 段循环拿它区分「这次失败要不要上强制手段」（重启算法服务 + 重发本段），
/// 文案本身见 [`nav_stall_message`]（现场 `grep 没驱动底盘` 能直接找到）。
pub(super) const NO_DRIVE_MARKER: &str = "没驱动底盘";

pub(crate) fn is_no_drive_failure(message: &str) -> bool {
    message.contains(NO_DRIVE_MARKER)
}

/// 这次失败要不要上「重启算法服务 + 重发本段」。
///
/// 三个条件同时成立才动手：
/// - 确实是「底盘没被驱动」（跑得慢 / 定位失效 / 被取消 / 断链都不算）；
/// - 这条任务还没重启过（**一条任务只重启一次**，别把狗反复重启）；
/// - 开关 / ssh 都齐了（`[body] auto_restart`）。
pub(super) fn should_restart_body(error: &str, already_restarted: bool, can_restart: bool) -> bool {
    can_restart && !already_restarted && is_no_drive_failure(error)
}

/// 这一帧是不是还在起步阶段（已受理 / 载图定位 / 采起点位姿）。
///
/// 只看 stage 不够：「已受理、等本体停稳」时 `current_task` 还是空的（在
/// `pending_task` 里），lifecycle 是 `pending`。
pub fn in_patrol_start_stage(lifecycle: &str, stage: &str) -> bool {
    lifecycle == "pending" || PATROL_START_STAGES.contains(&stage)
}

/// 5009 的定位状态是不是「已经丢了，需要重定位」：
/// `121` 重定位中 / `122` 定位丢失 / `203` 定位异常 / `210` 定位失败。
///
/// `0 Idle` / `1 Standby` / `120 MapLoading` 不算：刚起步载图时本来就在这些状态。
pub fn loc_status_lost(status: i64) -> bool {
    matches!(status, 121 | 122) || crate::zhpro::mapping::loc_status_fatal(status)
}

/// 这条错误是不是「定位类失败」（决定平台要不要自动重定位后从断点重派）。
pub fn is_localization_failure(message: &str) -> bool {
    if message.contains("低电") || message.contains("电量") {
        return false;
    }
    if message.contains("定位") || message.to_ascii_lowercase().contains("localiz") {
        return true;
    }
    LOCALIZATION_FAULT_CODES.iter().any(|code| {
        message.contains(&format!("code={code}")) || message.contains(&code.to_string())
    })
}

/// 这条失败是不是「人干的」：遥控器抢权 / 平台或 App 点取消。
///
/// ⚠️ 取消**绝不能**被改写成「定位失效」：一旦写上那个前缀，`is_localization_failure`
/// 又为真（它只要看到「定位」二字），`pump` 会打 `failureKind=localization`，平台就按
/// 计划级「定位重试」自动从断点重派——现场 2026-12-02 11:50 `TK-1127-21`：遥控器
/// （`client_id=6`）抢了 RoamerX 控制权 → 任务暂停 → 我们发 `5002` → 本体回
/// `task cancelled: task cancelled by user`；而最近 120s 里恰好擦了一下 `13120`
/// （定位精度差）告警，兜底回看就把它写成了「定位失效」，于是变成
/// 「抢权 → 取消 → 自动重派 → 再被抢权」的循环。
pub fn is_cancel_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    // 本体原文：`task cancelled: task cancelled by user`（见 `terminal_result`）
    (lower.contains("cancel") && (lower.contains("by user") || lower.contains("by remote")))
        || message.contains("用户取消")
        || message.contains("人为取消")
}

/// 终态失败的最终文案（含是否标「定位失效」）
///
/// 抽成纯函数是为了能单测四条边界：**取消**（原文返回，不打标）/ 文案里就能看出定位
/// （直接打标）/ 规划类故障优先于定位类告警码 / 只能靠回看故障码（`13120` 这种告警级，
/// 只在真的不是取消、也不是规划失败时才当证据）。
///
/// ⚠️ **规划类故障优先**（2026-12-28 `TK-1228-47` 现场）：P35 终点被障碍物占了，本体
/// 每 5s 刷 `13380 无有效绕障轨迹，终点附近有障碍物，等待中`，~2 分钟后 `13455 等待超时`
/// 放弃并让导航 abort（`robot reported Failed`）。同一 120s 窗口里还擦到了级别 1 的
/// `13381 定位延迟`（现场几乎每 20s 一条的告警噪声，`loc=100`）。老的兜底只看定位类码，
/// 于是把整条失败写成「定位失效」→ `failureKind=localization` → 平台走计划级定位重试
/// （`locate_retries` 用完即停），该点配的航点异常策略（「跳过继续」）永远轮不到，任务
/// 停在异常。现在两类同时在窗口里时按条数取多的、平手取规划类；规划类的结论文案里
/// **不能出现「定位」二字或定位类码值**，否则 `is_localization_failure` 又会把它认回定位。
pub fn describe_terminal_failure(error: &str, fault_codes: &[i64]) -> String {
    if is_cancel_failure(error) {
        return error.to_string();
    }
    if is_localization_failure(error) {
        return format!("定位失效：{error}");
    }
    let planning_count = fault_codes
        .iter()
        .filter(|code| PLANNING_FAULT_CODES.contains(code))
        .count();
    let loc_count = fault_codes
        .iter()
        .filter(|code| LOCALIZATION_FAULT_CODES.contains(code))
        .count();
    if planning_count > 0 && planning_count >= loc_count {
        let codes = collect_codes(fault_codes, &PLANNING_FAULT_CODES);
        return format!(
            "航点进不去：{error}（本体故障码 {}，即「无有效绕障轨迹 / 全局规划失败-目标或起点被障碍物占据」，按该点的异常策略处理）",
            codes.join(" / ")
        );
    }
    let codes = collect_codes(fault_codes, &LOCALIZATION_FAULT_CODES);
    if codes.is_empty() {
        return error.to_string();
    }
    format!("定位失效：{error}（本体故障码 {}）", codes.join(" / "))
}

/// 窗口内命中 `whitelist` 的码值（去重、升序、转成文案用的字符串）
fn collect_codes(fault_codes: &[i64], whitelist: &[i64]) -> Vec<String> {
    let mut codes: Vec<i64> = fault_codes
        .iter()
        .copied()
        .filter(|code| whitelist.contains(code))
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes.into_iter().map(|code| code.to_string()).collect()
}

/// 错误串里是否为「能力忙」（13897）
pub fn is_capability_busy(error: &str) -> bool {
    error.contains(CODE_CAPABILITY_BUSY)
}

/// 能力忙重试预算用完时的失败文案。
///
/// ⚠️ **必须带 [`BUSY_MARKER`]**（"本体正在执行上一轮任务"）：服务端
/// `domain::waypoint::is_untouchable_failure` 认这个词，命中就**不套航点异常策略**。
/// 这里是「一条任务都没下发给本体」——狗还在原地（多半就是停车点），把它算成那个
/// 航点的作业失败会让 `跳过继续` 把整点作业跳掉：2026-12-04 10:48 `TK-1203-29`
/// 的 P1（停车点，带 AI 识别 / 播报 / 测温）就这样被跳过了，而且 10:59 又跳了一次。
///
/// 以前只写「本体上仍有未结束的任务，请先取消或重启本体」，平台一个白名单词都不命中，
/// 于是走了航点策略→跳过→`startIndex=1` 重派，现场看到的就是「自动重试后直接路过
/// 航点 1」。
pub(super) fn capability_busy_give_up(kind: &str, error: &str) -> String {
    format!(
        "{}（13897 能力忙，已等 {} 次 × {}s，本体上仍有未结束的任务）：{}失败: {error}",
        crate::handlers::BUSY_MARKER,
        BUSY_RETRIES,
        BUSY_BACKOFF.as_secs(),
        kind
    )
}

/// 错误串里是否为「任务不存在」（13896）
pub fn is_task_not_found(error: &str) -> bool {
    error.contains(CODE_TASK_NOT_FOUND)
}

/// 低电守卫的判定结果（见 [`low_battery_check`]）。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LowBattery {
    /// 放行：读数高于阈值，或守卫本身关了（阈值 ≤ 0）
    Pass,
    /// 读数未知 / 不可信：放行，但记一条 warn（交给本体 `min_recharge_battery` 兜底）
    Unknown,
    /// 真的不高于阈值：拒发，附一句人能看懂的话
    Reject(String),
}

/// 巡检下发前的低电判定（纯函数，便于回归）。
///
/// 现场事故（2026-11-27 18:10，告警 `AL-BAT-0202222672400230-20261127181011907`）：
/// 本体重连后的第一帧 1315 带 `power1=power2=0`（`ctrl_source=0`，BMS 还没出数），
/// 老代码把它当「电量 0%」直接拒发 —— 一次坏帧就把整轮巡检判成 `0/N（100%）` 异常。
/// 现在「未知 / 0」= 读不到，**不拦**：宁可让本体自己的 `min_recharge_battery`
/// 去兜底（它会中断并报 origin pose），也不要为一次坏帧白丢一整轮巡检。
pub(super) fn low_battery_check(battery: Option<i64>, threshold: f64) -> LowBattery {
    if threshold <= 0.0 {
        return LowBattery::Pass;
    }
    match battery {
        Some(battery) if battery > 0 && (battery as f64) <= threshold => {
            LowBattery::Reject(format!(
                "本体可用电量 {battery}% 不高于巡检阈值 {threshold:.0}%（min_recharge_battery）：\
                 本体低电保护会在起步阶段中断巡检，并报成 “origin pose unavailable for \
                 return-to-start”。请先充电到 {:.0}% 以上，或调低 --min-recharge-battery",
                threshold + 10.0
            ))
        }
        Some(battery) if battery <= 0 => LowBattery::Unknown,
        Some(_) => LowBattery::Pass,
        None => LowBattery::Unknown,
    }
}

/// 把巡检任务终态里的「本体原话」翻成能操作的提示。
///
/// 现场踩过的两条：
/// - `origin pose unavailable for return-to-start`：**绝大多数是低电保护**在起步阶段中断巡检
///   （`min_recharge_battery` ≥ 当前电量），因为起点位姿是任务第 2 步才采的，还没采就中断；
///   其次才是定位没收敛/地图没载好。
/// - `capture_image(/capture_image): service not ready`（14005）：上装拍照服务没起，
///   拍照会失败但巡检本身还能继续。
pub(super) fn explain_patrol_error(raw: &str, threshold: f64, battery: Option<i64>) -> String {
    if raw.contains("origin pose unavailable") {
        let measured = match battery {
            Some(battery) => format!("{battery}%"),
            None => "未知（读数缺失 / 坏帧，未用来判低电）".to_string(),
        };
        return format!(
            "本体拒绝返回起点（origin pose 缺失）：最常见原因是**低电保护**在起步阶段中断巡检——\
             本体读到的电量 {measured} 与巡检阈值 {threshold:.0}%（min_recharge_battery）比较；\
             其次可能是定位未收敛或地图未载好。请先充电或调低 --min-recharge-battery。本体原话: {raw}"
        );
    }
    if raw.contains("service not ready") && raw.contains("capture_image") {
        return format!(
            "上装拍照服务未就绪（payload /capture_image）：到点拍照会记为失败，但不影响导航与\
             整体成功；需要拍照时先在本体启动上装/感知服务。本体原话: {raw}"
        );
    }
    raw.to_string()
}

pub(super) fn terminal_result(task: &TaskSnapshot) -> Result<(), String> {
    match task.lifecycle.as_str() {
        "success" => Ok(()),
        "cancelled" => Err(format!(
            "导航被取消: {}",
            task.stop_reason.clone().unwrap_or_default()
        )),
        _ => Err(format!(
            "导航失败: {}",
            task.error_message
                .clone()
                .or_else(|| task.stop_reason.clone())
                .unwrap_or_else(|| task.stage.clone())
        )),
    }
}
