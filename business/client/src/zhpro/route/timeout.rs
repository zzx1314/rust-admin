//! 巡检总超时预算与「超时 / 没驱动底盘」的文案。

use super::code::*;
use super::plan::*;
use std::time::Duration;

/// 本轮航线的总里程（米）：只算相邻航点直连，不含返程（返程由本体自己规划）
pub fn route_length(points: &[Waypoint]) -> f64 {
    points
        .windows(2)
        .map(|leg| (leg[1].x - leg[0].x).hypot(leg[1].y - leg[0].y))
        .sum()
}

/// 巡检一轮的总超时预算（秒）。
///
/// **下界仍是 `180 s/点`**（老行为，短航线一点不变），上界由航段几何与航点作业决定：
/// 长航段按 [`PATROL_EST_SPEED`] 估的行进时间会把它顶上去。
/// `points` 是**本轮**要走的点（断点续跑就是切片后的那几个），`round_points` 与之一致。
pub fn patrol_timeout_secs(points: &[Waypoint], speed_limit: f64, round_points: usize) -> u64 {
    patrol_timeout_secs_from(None, points, speed_limit, round_points)
}

/// 同 [`patrol_timeout_secs`]，但把「进入本轮/本段的那条腿」也算进里程。
///
/// 导航模式（`5000 kind=2`）是**按段**下发的：`points` 里只有本段的目标点，从上一个
/// 航点走到本段第一个目标的那段路不在其中。不补的话「一段一个目标」永远只拿到
/// `180 s/点` 的下界，与这一腿有多长无关 —— 2026-12-03 `TK-1203-30` 现场：
///
/// - P8→P9 直线 **114.4 m**、P9→P10 直线 **80.8 m**，两段的预算都是 180 s；
/// - P8→P9 实际跑了 ~145 s（0.79 m/s），只差 35 s 就要误判；
/// - P9→P10 按 [`PATROL_EST_SPEED`] 估要 202 s，正确预算 ≈351 s。
///
/// `entry` 是「从哪儿出发」（上一个航点），**只算里程、不算作业**：那个点的停留 /
/// 拍照 / AI 已经在上一段里做完了，算进来会把预算白抬一截。
pub fn patrol_timeout_secs_from(
    entry: Option<&Waypoint>,
    points: &[Waypoint],
    speed_limit: f64,
    round_points: usize,
) -> u64 {
    let speed = if speed_limit > 0.0 {
        speed_limit.min(PATROL_EST_SPEED)
    } else {
        PATROL_EST_SPEED
    };
    let distance = route_length(points)
        + match (entry, points.first()) {
            (Some(entry), Some(first)) => (first.x - entry.x).hypot(first.y - entry.y),
            _ => 0.0,
        };
    let travel = distance / speed;
    let mut work = 0.0_f64;
    for point in points {
        // 本体把「停留」拉长到至少录像时长（见 [`point_path_tasks`]），预算也要跟上
        let dwell = point
            .record_seconds()
            .map_or(point.dwell, |seconds| point.dwell.max(i64::from(seconds)))
            .max(0);
        work += dwell as f64;
        if point.has_on_point_work() {
            work += PATROL_POINT_OVERHEAD;
        }
    }
    let estimate = PATROL_FIXED_OVERHEAD + (travel + work) * (1.0 + PATROL_TIMEOUT_SLACK);
    let floor = 180.0 * round_points.max(1) as f64;
    estimate.max(floor).round() as u64
}

/// 「巡检任务超时」的文案：带上本轮点数和预算，现场一眼能看出是走慢了还是阈值不够。
pub(super) fn timeout_message(round_points: usize, budget: Duration) -> String {
    format!(
        "巡检任务超时（本轮 {round_points} 个航点，超时预算 {}s）",
        budget.as_secs()
    )
}

/// 「导航任务超时」的文案：按**本段**目标数说。
///
/// 以前用的是整条路线剩余的点数（`total - absolute_start`），现场看到的是
/// 「本轮 13 个目标，超时预算 180s」这种自相矛盾的话——预算是按本段的 1 个目标算的。
pub(super) fn nav_timeout_message(round_points: usize, budget: Duration) -> String {
    format!(
        "导航任务超时（本段 {round_points} 个目标，超时预算 {}s）",
        budget.as_secs()
    )
}

/// 「本体受理了导航任务，但底盘一步都没动」的结论文案。
///
/// 现场 2026-12-03 `TK-1203-30`：本体给了 `task_id`、5009 一路
/// `lifecycle=running stage=navigation.navigating`，狗在 P9 上一厘米都没动（`.234` 的
/// `base2map` 三分钟不变、取消时 `progress` 才 3.2%），180 s 后平台只看到一句
/// 「导航任务超时（本段 1 个目标，超时预算 180s）」——没人知道真正原因是本体停在
/// remote 模式、`ctrl_source=1`（APP/遥控器）占着控制权，nav2 的 `cmd_vel` 底盘全丢了。
///
/// 所以这条文案必须把「谁在控制 + 本体自己怎么说的」一起带上，并给出能照着做的下一步。
#[allow(clippy::too_many_arguments)]
pub(super) fn nav_stall_message(
    round_points: usize,
    budget: Duration,
    lifecycle: &str,
    stage: &str,
    progress: Option<f64>,
    ctrl_source: Option<i64>,
    robot_mode: Option<&str>,
) -> String {
    let progress = progress.map_or_else(|| "未知".to_string(), |value| format!("{value:.1}%"));
    let mode = robot_mode
        .map(|mode| format!("，模式={mode}"))
        .unwrap_or_default();
    format!(
        "本体受理了导航任务但一直没驱动底盘（本段 {round_points} 个目标，超时预算 {}s；\
         lifecycle={lifecycle} stage={stage} progress={progress} {}{mode}）：\
         这不是「跑得慢」——确认本体不在 remote（手动/遥控）模式、遥控器或平板 APP 没占着\
         控制权，必要时先点一次「暂停 → 继续」，仍不动再重启本体算法服务（.1 的 dog_task）",
        budget.as_secs(),
        describe_ctrl_source(ctrl_source),
    )
}

/// `ctrl_source` 的人话（0 未知 / 1 APP / 2 SDK / 3 本体内部任务）。
pub(super) fn describe_ctrl_source(source: Option<i64>) -> String {
    match source {
        Some(0) => "ctrl_source=0（未知，多半算法节点刚起来 / 刚重连）".to_string(),
        // `ctrl_source=1` 在**在线待命时也是 1**（`deploy/robodog-body.md` §4.7），所以这里
        // 不能写成「APP / 平板占着控制权」——2026-12-03 现场就是这句文案把人带到「APP 抢控制权」
        // 上了，真因是本体停在 `remote`（手动/遥控）模式，nav2 的 `cmd_vel` 被丢。
        Some(1) => {
            "ctrl_source=1（APP / 平板，或本体只是待命——要看 mode / 运动状态才分得清）".to_string()
        }
        Some(2) => "ctrl_source=2（SDK）".to_string(),
        Some(3) => "ctrl_source=3（本体内部任务，正常）".to_string(),
        Some(other) => format!("ctrl_source={other}"),
        None => "ctrl_source=未知".to_string(),
    }
}
