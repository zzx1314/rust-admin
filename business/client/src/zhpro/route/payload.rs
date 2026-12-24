//! 5000 / 4024 / 4028 的报文字段（巡检 `kind=4` 与导航 `kind=2`）。

use super::code::*;
use super::plan::*;
use super::stall::*;
use crate::zhpro::protocol::*;
use serde_json::{Value, json};

/// 巡检任务（`5000 kind=4`）载荷。
///
/// 字段以 2026-11-14 抓到的官方 App 原文为准（手机 → 网关 `192.168.234.8`）：
///
/// ```json
/// {"kind":4,"name":"2026_11_14_13_35_50","schedule":0,
///  "execute_at":"2026-11-14 13:36:29","priority":0,"record":true,
///  "params":{"map_id":"2026_11_10_16_15_06","map_type":0,"end_task":1,
///            "min_recharge_battery":25.0,
///            "speed_limit":{"vx":0.5,"vy":0.0,"vz":1.5},
///            "path_id":"自定义路径1"}}
/// ```
///
/// 与 `kind=2` 的关键差别：**请求里不带任何坐标**，航点/到点动作全部来自本体
/// `nav_paths/<path_id>` 文件（见 [`add_nav_path_payload`]）；`map_id` 是本体**目录名**；
/// `map_type` 走巡检自己的枚举（`0`=2D 栅格 / `1`=路网）；`end_task` 是数字；
/// `execute_at` 是**本地时间字符串**（不是毫秒）。
pub(crate) fn patrol_task_payload(
    plan: &FlightPlan,
    map_id: &str,
    path_id: &str,
    min_recharge_battery: f64,
) -> Value {
    json!({
        "kind": TaskKind::Patrol.code(),
        "name": plan.task_name,
        "schedule": 0,
        "execute_at": local_timestamp(),
        "priority": 0,
        // 与官方一致：巡检要落 5010/5011 记录
        "record": true,
        "params": {
            "map_id": map_id,
            // 巡检枚举：0 = 2D 栅格、1 = 路网（不是 kind=2 的 1/3！）
            "map_type": patrol_map_type(plan),
            "end_task": patrol_end_task(plan),
            "min_recharge_battery": min_recharge_battery,
            // 巡检只有一个整任务 `speed_limit`（路径文件里没航段速度）：有航段速度就取最慢那段
            "speed_limit": { "vx": speed_vx(plan.patrol_speed()), "vy": 0.0, "vz": YAW_LIMIT },
            "path_id": path_id
        }
    })
}

/// 导航任务（`5000 kind=2`）载荷：一段有序目标点 + 地图 / 定位 / 速度 / 容差。
///
/// 字段依据协议 §2.5.1.4（`business/docs/zhihang-pro-api-v1.0.3.txt`）：
///
/// - `map_path`：本体上的**地图路径**（不是目录名，也不是业务地图 ID）；
/// - `need_locate`：`true` = 载图并等定位收敛；`false` = 复用当前已加载地图的定位。
///   派单链路已经 `ensure_localized` 过（「这张图 + 100」）才到这里，所以一律 `false`
///   ——再让本体载一次图白花 10~30s，还会把位姿重置掉；
/// - `map_type` / `goal_type`：必须是 `1`（2D 栅格）或 `3`（Route 路网），且两者一致；
///   业务载荷偶尔透传 `0`，这里统一归一化（`2` 是 3D 预留，固件不支持）；
/// - `speed_limit.vz` 是**角速度上限**：0 = 不允许转向，需要拐弯的航点会规划失败；
/// - 没有电子围栏时**不下发** `fence_path`：空串会被固件当成非法路径（回「导航指令非法」）。
pub(crate) fn navigation_task_payload(
    plan: &FlightPlan,
    points: &[Waypoint],
    need_locate: bool,
    speed: f64,
) -> Value {
    let map_type = if plan.map_type == 3 { 3 } else { 1 };
    let goals: Vec<Pose> = points.iter().map(Waypoint::pose).collect();
    let name = match points {
        [] => plan.task_name.clone(),
        [only] => format!("{} · 前往 {}", plan.task_name, only.name),
        [first, .., last] => format!(
            "{} · {} 个航点（{} → {}）",
            plan.task_name,
            points.len(),
            first.name,
            last.name
        ),
    };
    let mut params = json!({
        "map_path": plan.resolve_map_path(robodog_device_client::core::config::DEFAULT_MAP_ROOT),
        "need_locate": need_locate,
        "map_type": map_type,
        "goal_type": map_type,
        "goals": goals,
        "speed_limit": { "vx": speed_vx(speed), "vy": 0.0, "vz": YAW_LIMIT },
        "goal_tolerance": {
            "x": NAV_GOAL_TOLERANCE,
            "y": NAV_GOAL_TOLERANCE,
            "theta": NAV_GOAL_TOLERANCE
        }
    });
    if let Some(fence) = plan
        .fence_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        // 有围栏才带：空串会被固件当成非法路径（实测回“导航指令非法”）
        params["fence_path"] = json!(fence);
    }
    json!({
        "kind": TaskKind::Navigation.code(),
        "name": name,
        "schedule": 0,
        // 协议示例就是毫秒时间戳的字符串（与巡检的本地时间字符串不同）
        "execute_at": now_ms().to_string(),
        "priority": 0,
        // 导航任务不落 5010/5011 巡检记录（`record` 只对巡检有效）
        "record": false,
        "params": params
    })
}

/// `4024 add_nav_path` 载荷：`data.add_nav_path = [map_id, path_id, points, forbidden_zones]`
///
/// `points` 是 `[点名, {position, orientation, properties:{type, tasks}}]`，
/// `properties.type` = `0` 途径点 / `1` 作业点，`tasks` = `[0 等待(固定 2 s) / 1 拍照]`。
pub(crate) fn add_nav_path_payload(
    map_id: &str,
    path_id: &str,
    points: &[Waypoint],
    ai_parallel: bool,
) -> Value {
    json!({
        "add_nav_path": [map_id, path_id, nav_path_points(points, ai_parallel), []]
    })
}

/// `4028 modify_nav_path` 载荷：`[map_id, old_path, new_path, points, forbidden_zones]`
pub(crate) fn modify_nav_path_payload(
    map_id: &str,
    old_path: &str,
    new_path: &str,
    points: &[Waypoint],
    ai_parallel: bool,
) -> Value {
    json!({
        "modify_nav_path": [map_id, old_path, new_path, nav_path_points(points, ai_parallel), []]
    })
}

pub(super) fn nav_path_points(points: &[Waypoint], ai_parallel: bool) -> Vec<Value> {
    points
        .iter()
        .map(|point| {
            let pose = point.pose();
            let (kind, tasks) = point_path_tasks(point, ai_parallel);
            json!([
                point.name,
                {
                    "position": { "x": pose.position.x, "y": pose.position.y, "z": 0.0 },
                    "orientation": {
                        "x": pose.orientation.x,
                        "y": pose.orientation.y,
                        "z": pose.orientation.z,
                        "w": pose.orientation.w
                    },
                    "properties": { "type": kind, "tasks": tasks }
                }
            ])
        })
        .collect()
}

/// 航点 → 本体路径点的 `(properties.type, properties.tasks)`。
///
/// - `type`：有停留/拍照/其它动作 → `1`（作业点），否则 `0`（途径点）；
/// - `tasks`：协议只认 `0`（等待，**固定 2 s**）/ `1`（拍照），可重复；
///   途径点即使写了 `tasks` 也会被忽略，所以这里对 `type=0` 直接给空数组。
/// - 平台配的 `dwell`（秒）靠**重复 `0`** 表达：`dwell=6 → [0,0,0]`，粒度 2 s。
pub(super) fn point_path_tasks(point: &Waypoint, ai_parallel: bool) -> (u8, Vec<u8>) {
    if !point.has_on_point_work() {
        return (0, Vec::new());
    }
    let mut tasks = Vec::new();
    // 录像点必须让狗留在点上：本体只有「固定 2 s 的等待任务」，所以按
    // 「停留时长」和「录制时长」里更长的那个展开。只配了录像没配停留时，
    // 不这么做就是「到点拍张照就走」，板端只录到 1~2 秒。
    // 一个点配了多个「AI 识别」动作时，**老板端**（单模型）要按动作数拉长，
    // 否则后面的模型一帧都跑不到；能同时识别（新板端）就不用拉长。
    // 公式与平台 / 导航模式同一份：`actions::ai_patrol::node_hold_secs`。
    let record = point.record_seconds().map(u64::from).unwrap_or(0);
    let actions = point.ai_action_count();
    let hold = if actions > 1 && ai_parallel {
        (point.dwell.max(0) as u64).max(record) as i64
    } else {
        crate::actions::ai_patrol::node_hold_secs(point.dwell, record, actions) as i64
    };
    let waits = wait_task_count(hold);
    if waits > 0 {
        tasks.extend(std::iter::repeat_n(0, waits)); // 等待（本体每次固定 2 s）
    }
    if point.wants_photo() {
        tasks.push(1); // 拍照（调 /capture_image）
    }
    (1, tasks)
}

/// 巡检的 `map_type` 枚举：`0` = 2D 栅格、`1` = 路网（`plan.map_type` 里 `3` 才是路网）
pub(super) fn patrol_map_type(plan: &FlightPlan) -> u32 {
    if plan.map_type == 3 { 1 } else { 0 }
}

/// 巡检的 `end_task` 数字枚举：`0` = 原地 / `1` = 返回起点 / `2` = 返回充电点
///
/// 闭环航线且**没显式指定**结束动作时，按「返回起点」下发（与旧 `kind=2` 的闭环语义一致）。
/// 任务里配了结束动作（载荷带 `endTaskMode`，含显式「原地」）就不再走这条兜底。
pub(super) fn patrol_end_task(plan: &FlightPlan) -> u32 {
    match plan.end_task() {
        EndTask::ReturnToStart => 1,
        EndTask::ReturnToCharge => 2,
        // 显式「原地」：不能掉进下面的闭环兜底，否则用户设了不返航还是照返
        EndTask::None if plan.end_task_explicit => 0,
        EndTask::None if plan.loop_mode == "闭环" => 1,
        EndTask::None => 0,
    }
}

/// 跑完是不是要回起点（显式「返回起点」，或闭环且没显式指定结束动作）。
///
/// 导航模式用它决定「最后一段路线」算不算业务终态：要回起点时它后面还会再发
/// 一段返程导航，5009 pump 必须继续跟着（否则会提前清 `active` / 收动作）。
pub(super) fn ends_at_start(plan: &FlightPlan) -> bool {
    match plan.end_task() {
        EndTask::ReturnToStart => true,
        EndTask::ReturnToCharge => false,
        EndTask::None => !plan.end_task_explicit && plan.loop_mode == "闭环",
    }
}

/// 官方 `execute_at` 用的是**本地时间字符串**（`YYYY-MM-DD HH:MM:SS`），不是毫秒时间戳
pub(super) fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 航线没配速度时给一个可跑的值（0 会让本体拒任务）
pub(super) fn speed_vx(speed: f64) -> f64 {
    if speed > 0.0 {
        speed
    } else {
        DEFAULT_SPEED_LIMIT
    }
}
