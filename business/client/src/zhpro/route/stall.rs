//! 「航点进不去」判定：规划类故障 + 本体没动多久，够不够给结论。

use super::code::*;
use std::time::Duration;
use tracing::warn;

/// 停留秒数 → 需要重复几个「等待」动作（向上取整，因为粒度是 2 s）。
///
/// `0` 表示不停留；`1~2` → 1 个（实际 2 s）；`5~6` → 3 个（实际 6 s）。
pub(super) fn wait_task_count(dwell: i64) -> usize {
    if dwell <= 0 {
        return 0;
    }
    // 向上取整；`saturating_add` 防止 dwell 被填成 i64::MAX 时溢出
    let raw = dwell.saturating_add(WAIT_TASK_SECONDS - 1) / WAIT_TASK_SECONDS;
    let capped = raw.min(MAX_WAIT_TASKS);
    if raw > capped {
        warn!(
            "航点停留 {dwell}s 超过单点上限 {}s，按 {}s 下发",
            MAX_WAIT_TASKS * WAIT_TASK_SECONDS,
            MAX_WAIT_TASKS * WAIT_TASK_SECONDS
        );
    }
    capped as usize
}

/// 终点卡死判定：**只剩最后一个航点没到**、而本体在反复报规划类故障时，返回一句人能看懂的原因。
///
/// 现场背景（2026-11-14）：`endTaskMode = none`（原地待命）时最后一个航点就是停车位，
/// 终点离墙 0.3 m 本体就永远进不去——`13377 无有效绕障轨迹` / `13446 目标被障碍物占据`
/// 会一直重推，5009 却停在「前往 P{n}」，既不终态也不报错。以前只能等 180 s/点 的总超时
/// （5 个点 15 分钟），现场看起来就是「任务挂住了、灯也不灭」。
///
/// 只认「只剩最后一个点」：
/// - 中途点卡住时 `last_arrived` 更小，不归这条管——那是 [`waypoint_stall_reason`]
///   （90 s + 本体停住，任何点都适用）；
/// - 「返回起点 / 返回充电点」时最后一个点已经到过，不会误判。
pub fn final_point_stall_reason(
    total: usize,
    last_arrived: Option<i64>,
    elapsed: Duration,
    faults: &[i64],
) -> Option<String> {
    if total < 2 || elapsed < FINAL_POINT_STALL_WINDOW {
        return None;
    }
    // 0 基：已到达第 total-1 个点 = 只剩最后一个点没到
    if last_arrived != Some(total as i64 - 2) {
        return None;
    }
    let count = faults
        .iter()
        .filter(|code| PLANNING_FAULT_CODES.contains(code))
        .count();
    if count < FINAL_POINT_STALL_FAULTS {
        return None;
    }
    let codes = planning_fault_codes(faults);
    let codes: Vec<String> = codes.into_iter().map(|code| code.to_string()).collect();
    Some(format!(
        "终点（第 {total} 个航点）进不去：本体在「已到达 P{}」之后 {}s 内连续 {count} 次报规划失败\
         （code={}，即「无有效绕障轨迹 / 全局规划失败-目标被障碍物占据」）。\
         「原地待命」的停车位就是最后一个航点，它离障碍物太近（净空 <0.5 m 时规划器会直接放弃）\
         就会是这个现象。请把终点往空旷处挪 0.5 m 以上、或清走终点周围的障碍物后再下发；\
         本次已完成前 {} 个航点",
        total - 1,
        elapsed.as_secs(),
        codes.join(" / "),
        total - 1,
    ))
}

/// 这一帧是不是「本体该在往前走」的阶段。
///
/// 只认两种协议值（导航模式 `kind=2` / 巡检 `kind=4`）；到点 / 停留 / 作业
/// （`navigation.settling`、`patrol.waiting`、`patrol.point_arrived` …）期间狗本来就该
/// 一动不动，那段时间不能算「卡住」（见 [`StallWatch`]）。
pub(super) fn is_travel_stage(stage: &str) -> bool {
    matches!(stage, "navigation.navigating" | "patrol.navigating")
}

/// 「要求它为这个目标动起来」到现在的计时器，判「航点进不去」的基线。
///
/// 两件事必须一起做对（2026-12-04 现场：「有人挡了一下，几秒钟就跳到下一个航点」）：
///
/// 1. **基线不能是「上一次动」**。航点停留（`dwell` + AI 识别 / 拍照 / 录像）本来就一动不动，
///    段与段之间那几十秒会被算进「停住时长」：新一段刚下发就已经「停了 80 s」，
///    行人稍微挡一下（`13378` 每 5 s 重推一条，3 条只要 15 s）就够 90 s，客户端当场判
///    「P{n} 进不去」，平台随即按「跳过继续」把这个航点的整点作业跳掉——而那个人
///    一会儿就走开了。现在基线是「本段开始要求它动」的时刻（每次进入行进阶段重新起算），
///    与「本体多久没动」**取小**：真的在走就不算停，静止也只从该走的那一刻算。
/// 2. **第一次满窗先让一次**。规划器的原文就是 `13377` / `13378`「…等待中」，挡住路的
///    多半是人 / 临时堆物，一会儿就走。所以第一次满窗只记日志、时钟归零，第二次仍然
///    一动不动才给结论（见 [`waypoint_stall_reason`]）。走起来了就重新给一次机会。
#[derive(Debug)]
pub(super) struct StallWatch {
    /// 从「要求它为这个目标动」算起的时刻
    since: tokio::time::Instant,
    /// 上一帧是不是行进阶段（行进阶段的**第一次**帧要重新起算）
    traveling: bool,
    /// 这一轮「让一让」的机会已经用掉了
    pub(crate) excused: bool,
}

impl StallWatch {
    pub(super) fn new() -> Self {
        Self {
            since: tokio::time::Instant::now(),
            traveling: false,
            excused: false,
        }
    }

    /// 每帧调一次：阶段从「不是行进」（到点 / 停留 / 暂停 / 收尾）切到「行进」时重新起算。
    ///
    /// `unmoved` 是 1315 合成的「本体多久没动」：它掉到窗口以内说明狗又走起来了，
    /// 障碍物已经让开，下一次卡住重新给一次「让一让」的机会。
    pub(super) fn observe(&mut self, stage: &str, unmoved: Option<Duration>, window: Duration) {
        let traveling = is_travel_stage(stage);
        if traveling && !self.traveling {
            self.since = tokio::time::Instant::now();
        }
        self.traveling = traveling;
        if unmoved.is_some_and(|unmoved| unmoved < window) {
            self.excused = false;
        }
    }

    /// 「已经要求它为这个目标动多久」：与「本体多久没动」取小。
    ///
    /// `None` = 不知道本体动没动（没装状态源 / 1315 过期）→ 不判，退回段预算的老行为。
    pub(super) fn waiting(&self, unmoved: Option<Duration>) -> Option<Duration> {
        unmoved.map(|unmoved| unmoved.min(self.since.elapsed()))
    }

    /// 暂停恢复：暂停期间狗本来就不该动，那段时间不算「卡住」，重新起算。
    pub(super) fn restart(&mut self) {
        self.since = tokio::time::Instant::now();
        self.traveling = false;
    }

    /// 第一次满窗：放过这一轮、时钟归零。返回 `true` = 这一次让掉了；
    /// `false` = 已经让过了，该给结论了。
    pub(super) fn excuse(&mut self) -> bool {
        if self.excused {
            return false;
        }
        self.excused = true;
        self.since = tokio::time::Instant::now();
        true
    }
}

/// 故障码里属于「规划不出来」的那部分（排序去重，便于写进文案）。
pub(super) fn planning_fault_codes(faults: &[i64]) -> Vec<i64> {
    let mut codes: Vec<i64> = faults
        .iter()
        .copied()
        .filter(|code| PLANNING_FAULT_CODES.contains(code))
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

/// 「正在前往哪个航点」（0 基原始下标）：`last_arrived` 是**最近到过**的点，不是目标。
///
/// `waypointIndex` / 断点的语义都是「最近到过的航点」（见 `docs/agent-playbook.md` 里那段事故记录），
/// 所以「卡住的是哪个点」= 到过 + 1；一个点都还没到（`None` / 负值）时就是本轮起点
/// `origin`（断点续跑要按原始下标算，不能当 0）。
pub(super) fn stalled_target(last_arrived: Option<i64>, origin: usize, total: usize) -> usize {
    let target = match last_arrived.filter(|index| *index >= 0) {
        Some(index) => index as usize + 1,
        None => origin,
    };
    target.min(total.saturating_sub(1))
}

/// 本段内「进不去 / 失败」的那个目标（原始路线下标，0 基）。
///
/// `arrived_in_segment` 是**段内**已经到过的最后一个目标下标（0 基）；`None` =
/// 这一段还没到过任何目标（去本段第一个目标的路上就失败 / 卡住）。
///
/// ⚠️ 不能拿 `points.last()` 兜底：导航模式一段可以有多个目标（纯导航点 + 段尾作业点），
/// 还没到第一个目标就失败时，段尾那个点往往离得远、根本没问题（2026-12-15
/// `TK-1208-34`：P2 跳过之后从 P3 起，P3 + P4 同在一段，狗卡在去 P3 的路上，
/// 旧兜底却报 P4 失败 → 平台套 P4 的「跳过继续」发现它是最后一个点，任务停在异常，
/// 真正过不去的 P3 一次都没被跳过）。
pub(super) fn segment_failed_target(
    arrived_in_segment: Option<i64>,
    absolute_start: usize,
    round_points: usize,
    total: usize,
) -> usize {
    let seg_last = absolute_start
        .saturating_add(round_points.saturating_sub(1))
        .min(total.saturating_sub(1));
    match arrived_in_segment.filter(|index| *index >= 0) {
        Some(arrived) => absolute_start
            .saturating_add(arrived as usize + 1)
            .min(seg_last),
        None => absolute_start.min(seg_last),
    }
}

/// 中途航点「进不去」判定：本体**停在原地**、又反复报规划类故障时，返回一句人能看懂的原因。
///
/// 现场背景（2026-12）：狗在前往下一个航点的路上一直报
/// `13378 无有效绕障轨迹，机器人离障碍物太近，等待中（code=13378, 级别=1）`，5009 停在
/// 「前往 P{n}」，既不终态也不报错——**设计点位被障碍物 / 未知区占了**，规划器本来就
/// 走不到那里。以前只能等段预算（`180 s/点` 起）跑完才报一句「导航任务超时」，之后才
/// 轮到平台的航点异常策略；现场看到的却是「明明配了『跳过继续』，狗还是在那儿干等」。
///
/// 判定（三条同时满足）：
/// 1. 目标是**中途点**（`target + 1 < total`）——只剩最后一个点时归
///    [`final_point_stall_reason`] 管（那段文案讲的是「原地待命的停车位」）；
/// 2. 窗口（[`WAYPOINT_STALL_WINDOW`]，调用方可以缩短给回归用例用）这么多秒里
///    本体**一直没动**（1315 里程 / 速度，见 `RouteRunner::body_unmoved_for`）——
///    「在绕路 / 在走」不算，只有停住才是进不去。
///    ⚠️ 这个时长由 [`StallWatch`] 给：基线是「本段开始要求它为这个目标动」的时刻，
///    **不是**「上一次动」——否则上一个航点的停留 / 作业会被算进来（2026-12-04 现场：
///    新一段刚下发就已经「停了 80 s」，行人一挡就跳过整个航点）。
///    故障计数窗同样从这个基线起算（`recent_fault_codes(stalled_for)`）：
///    上一段挤过障碍时那几下告警不会被算进来，到点后一段正常停留（`dwell` / 录像）
///    也不会被误判成「这个点进不去」；
/// 3. 这段时间里规划类故障（[`PLANNING_FAULT_CODES`]，含 `13378`）
///    ≥ [`WAYPOINT_STALL_FAULTS`] 次。
///
/// ⚠️ 这里**只给结论、不自己跳点**：`onFail` 的消费方是平台
/// （`business/server/src/domain/waypoint.rs`），客户端一报「异常」，平台就按断点 + 策略
/// 重派（`startIndex`）：`跳过继续` 从下一个点跑、`重试 N 次` 从同一个点重跑。
/// 调用方还要先过 [`StallWatch::excuse`]：第一次满窗只让一次（临时障碍物一会儿就走），
/// 第二次仍不动才把这条文案交出去。
/// 所以文案里点名 `P{n}` 只是给人看的，平台认的是上报的 `waypointIndex`。
/// 文案里也不能出现「定位」「低电」「急停」这类词：那会被服务端当成定位类 / 不碰的
/// 失败，反而绕开了航点策略（见 `domain::waypoint::is_untouchable_failure`）。
pub fn waypoint_stall_reason(
    target: usize,
    total: usize,
    window: Duration,
    stalled_for: Duration,
    faults: &[i64],
) -> Option<String> {
    if total < 2 || target + 1 >= total || stalled_for < window {
        return None;
    }
    let count = faults
        .iter()
        .filter(|code| PLANNING_FAULT_CODES.contains(code))
        .count();
    if count < WAYPOINT_STALL_FAULTS {
        return None;
    }
    let codes = planning_fault_codes(faults);
    let codes: Vec<String> = codes.into_iter().map(|code| code.to_string()).collect();
    let no = target + 1;
    let next = no + 1;
    Some(format!(
        "航点 P{no} 进不去：本体已经停在原地 {}s 没动，期间连续 {count} 次报规划失败\
         （code={}，即「无有效绕障轨迹 / 离障碍物太近，等待中 / 目标被障碍物占据」）。\
         这个航点多半被障碍物或未知区占了，规划器本来就走不到那里——按该点的异常策略处理：\
         「跳过继续」会从 P{next} 接着跑，「重试 N 次」会从 P{no} 重跑；\
         也可以先把它挪到净空 ≥0.5 m 的空旷处再下发",
        stalled_for.as_secs(),
        codes.join(" / "),
    ))
}
