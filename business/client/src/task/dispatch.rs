//! 业务服务下发载荷解析。
//!
//! 业务服务（`business/server`）的 `task_dispatch` 携带 `routeData`（前端三栏编辑器产出的
//! `points/legs/returnLeg`）。这里把它翻译成智航 Pro 可执行的 [`FlightPlan`]：
//!
//! ```text
//! routeData.points[]  → Waypoint（x/y 取地图坐标，heading 取到点机身偏航角，dwell 取停留）
//! routeData.loop      → 闭环则在末尾回到首点
//! task.executeMode    → 结束动作（返回起点 / 返回充电 / 原地）
//! payload.map         → 地图（mapId / mapPath / mapType）
//! ```

use crate::zhpro::route::{EndTask, FlightPlan, Waypoint, WaypointAction};
use serde_json::Value;

/// 业务任务下发中的地图信息
#[derive(Debug, Clone, Default)]
pub struct MapBinding {
    pub map_id: String,
    /// 服务端给出的本体目录名 / 路径（可能缺失，客户端会再用 4013 列表核对）
    pub map_path: String,
    /// 本体地图目录名（4013 `path` 最后一段）；`mapPath` 是路径时用它
    pub map_dir: String,
    /// 1 = 2D 栅格, 3 = Route 路网
    pub map_type: u32,
}

pub fn parse_map_binding(payload: &Value) -> MapBinding {
    let map = payload.get("map");
    MapBinding {
        map_id: map
            .and_then(|m| m.get("mapId"))
            .and_then(Value::as_str)
            .or_else(|| payload.get("mapId").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string(),
        map_path: map
            .and_then(|m| m.get("mapPath"))
            .and_then(Value::as_str)
            .or_else(|| payload.get("mapPath").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string(),
        map_dir: map
            .and_then(|m| m.get("mapDir"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                map.and_then(|m| m.get("mapPath"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default(),
        map_type: map
            .and_then(|m| m.get("mapType"))
            .and_then(Value::as_u64)
            .or_else(|| payload.get("mapType").and_then(Value::as_u64))
            .unwrap_or(1) as u32,
    }
}

/// 任务类型 → 智航执行方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskMode {
    /// 建图（走 5000 kind=1）
    Mapping,
    /// 巡检 / 导航（走航线执行引擎）
    Route,
    /// 返回充电点（走 5014）
    ReturnToCharge,
    /// 回充对桩（走 5000 kind=3）
    Recharge,
    /// 出桩（走 5000 kind=5）
    Undock,
}

impl TaskMode {
    pub fn parse(task_type: &str) -> Self {
        match task_type.trim() {
            "建图" | "地图构建" | "mapping" => TaskMode::Mapping,
            "回充" | "充电" | "recharge" => TaskMode::Recharge,
            "出桩" | "undock" => TaskMode::Undock,
            "返航" | "返回充电" | "return" => TaskMode::ReturnToCharge,
            _ => TaskMode::Route,
        }
    }
}

/// 把业务下发载荷解析成飞行计划；`route_data` 缺失时返回 None
pub fn parse_flight_plan(payload: &Value, map_root: &str) -> Option<FlightPlan> {
    let task_code = payload
        .get("taskCode")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let task_name = payload
        .get("taskName")
        .and_then(Value::as_str)
        .unwrap_or("未命名任务")
        .to_string();
    let route_data = payload.get("routeData")?;
    let points = route_data.get("points").and_then(Value::as_array)?;
    if points.is_empty() {
        return None;
    }

    let binding = parse_map_binding(payload);
    // 标记 `skip=true` 的航点不下发（平台下发前已剔除；这里再兜一层，
    // 别的调用方直接把带 skip 的 routeData 送进客户端时同样不写进本体路径）。
    // `legs[i]` 是「从 P_i 出发」那一段：源航点被跳过就一起删掉，
    // 与服务端 `domain::waypoint::strip_skipped_points` 同口径。
    let mut kept_flags = Vec::with_capacity(points.len());
    let mut waypoints: Vec<Waypoint> = Vec::with_capacity(points.len());
    for point in points {
        let mut kept = !point.get("skip").and_then(Value::as_bool).unwrap_or(false);
        if kept {
            let name = point
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("航点")
                .to_string();
            let x = point.get("x").and_then(Value::as_f64);
            let y = point.get("y").and_then(Value::as_f64);
            match (x, y) {
                (Some(x), Some(y)) => {
                    let actions = point
                        .get("actions")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .map(|action| WaypointAction {
                                    action_type: action
                                        .get("type")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    param: action
                                        .get("param")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    trigger: action
                                        .get("trigger")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    threshold: action
                                        .get("threshold")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    retry: action.get("retry").and_then(Value::as_i64).unwrap_or(1),
                                    record_seconds: action
                                        .get("recordSeconds")
                                        .and_then(Value::as_u64)
                                        .map(|value| value as u32),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    waypoints.push(Waypoint {
                        name,
                        x,
                        y,
                        dwell: point.get("dwell").and_then(Value::as_i64).unwrap_or(0),
                        heading: point.get("heading").and_then(Value::as_f64).unwrap_or(0.0),
                        actions,
                    });
                }
                _ => kept = false,
            }
        }
        kept_flags.push(kept);
    }
    if waypoints.is_empty() {
        return None;
    }

    // 航段速度（`legs[i].speed` 对齐「从 P_i 出发」的那一段）与返航段速度：
    // 配了就以航段速度为准（导航模式按段下发 5000 的 `speed_limit.vx`），
    // 没配 / <=0 才退回下面的全局 `speedLimit`（路线默认速度）。
    let leg_speeds: Vec<Option<f64>> = route_data
        .get("legs")
        .and_then(Value::as_array)
        .map(|legs| {
            legs.iter()
                .enumerate()
                .filter(|(index, _)| kept_flags.get(*index).copied().unwrap_or(true))
                .map(|(_, leg)| {
                    leg.get("speed")
                        .and_then(Value::as_f64)
                        .filter(|speed| *speed > 0.0)
                })
                .take(waypoints.len().saturating_sub(1))
                .collect()
        })
        .unwrap_or_default();
    let return_leg_speed = route_data
        .get("returnLeg")
        .and_then(|leg| leg.get("speed"))
        .and_then(Value::as_f64)
        .filter(|speed| *speed > 0.0);

    let loop_mode = route_data
        .get("loop")
        .and_then(Value::as_str)
        .unwrap_or("往返")
        .to_string();
    let speed = payload
        .get("speedLimit")
        .and_then(Value::as_f64)
        .or_else(|| {
            route_data
                .get("legs")
                .and_then(Value::as_array)
                .and_then(|legs| legs.iter().find_map(|l| l.get("speed")?.as_f64()))
        })
        .unwrap_or(1.2);
    let (end_task, end_task_explicit) = parse_end_task(payload);
    let avoid_level = payload
        .get("avoidLevel")
        .and_then(Value::as_u64)
        .unwrap_or(40) as u32;

    // 断点续跑起点：业务平台「从断点继续」时带 `startIndex`（0 基，routeData.points 下标）。
    // 越界不在这里夹：`RouteRunner::run_patrol` 会拒绝执行并把原因报回平台。
    let start_index = payload
        .get("startIndex")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0) as usize;
    let mut plan = FlightPlan {
        task_code,
        task_name,
        map_id: binding.map_id,
        map_path: binding.map_path,
        map_type: binding.map_type,
        waypoints,
        loop_mode,
        speed_limit: speed,
        leg_speeds,
        return_leg_speed,
        avoid_level,
        end_task: end_task.as_str().to_string(),
        end_task_explicit,
        // 官方 App 的 cruise_mode 是整条任务级开关，判据是「这张图有没有路网」。
        // 以前是从每条航段的「过渡方式（沿道路）」推，但那个字段没人下发、
        // 默认配置（`--road-network off`）也完全不看它，2026-11-26 已连同
        // 「避障等级」一起从路线编辑器移除。现在直接认服务端的地图类型
        // （`mapType=3` = 地图包带 road_count，见 server 的 `DispatchMap`）。
        road_network: binding.map_type == 3,
        fence_path: payload
            .get("fencePath")
            .and_then(Value::as_str)
            .or_else(|| route_data.get("fencePath").and_then(Value::as_str))
            .or_else(|| route_data.get("fence_path").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        start_index,
    };
    // mapPath 为空时按 map_root 推导一次，便于日志核对
    plan.map_path = plan.resolve_map_path(map_root);
    Some(plan)
}

/// 解析任务结束动作，返回 `(结束动作, 是否为任务级显式配置)`。
///
/// 优先级：`endTaskMode`（新版服务端，仅显式配置才带）> `endTask` > `executeMode` 文案。
/// 只有第一项能表达「显式原地」：老服务端对**所有**任务都发 `endTask: "none"`，客户端
/// 只能把它当成「没指定」再按闭环兜底返回起点，所以不能把 `none` 的语义挂在 `endTask` 上。
fn parse_end_task(payload: &Value) -> (EndTask, bool) {
    if let Some(value) = payload.get("endTaskMode").and_then(Value::as_str) {
        let value = value.trim();
        if !value.is_empty() {
            return (EndTask::parse(Some(value)), true);
        }
    }
    if let Some(value) = payload.get("endTask").and_then(Value::as_str)
        && !value.trim().is_empty()
    {
        let parsed = EndTask::parse(Some(value));
        if parsed != EndTask::None {
            return (parsed, true);
        }
    }
    // executeMode: 单次 / 循环 / 返航 / 返航充电 等前端枚举
    // 注意顺序：「返航充电」包含「返航」，必须先判充电，否则会被误判成返回起点。
    let mode = payload
        .get("executeMode")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if mode.contains("返充") || mode.contains("返回充电") || mode.contains("充电") {
        (EndTask::ReturnToCharge, true)
    } else if mode.contains("返航") || mode.contains("返回起点") {
        (EndTask::ReturnToStart, true)
    } else {
        (EndTask::None, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        json!({
            "taskCode": "TK-001",
            "taskName": "A区上午例行巡检",
            "taskType": "巡检",
            "executeMode": "返航充电",
            "map": { "mapId": "MAP-ZJ-01@v2.1", "mapType": 1 },
            "routeData": {
                "schemaVersion": 2,
                "loop": "闭环",
                "points": [
                    { "name": "起点", "x": 0.0, "y": 0.0, "dwell": 0, "heading": 0,
                      "must": true, "onFail": "跳过继续", "actions": [] },
                    { "name": "配电柜", "x": 5.0, "y": 2.0, "dwell": 15, "heading": 90,
                      "must": true, "onFail": "重试 2 次",
                      "actions": [{ "type": "可见光拍照", "param": "1080P" }] }
                ],
                "legs": [{ "mode": "沿道路", "speed": 1.5 }]
            }
        })
    }

    #[test]
    fn parses_plan_from_dispatch() {
        let plan = parse_flight_plan(&payload(), "/ota/alg_data/map").expect("plan");
        assert_eq!(plan.task_code, "TK-001");
        assert_eq!(plan.waypoints.len(), 2);
        assert_eq!(plan.waypoints[1].dwell, 15);
        assert!(plan.waypoints[1].wants_photo());
        assert_eq!(plan.loop_mode, "闭环");
        assert!((plan.speed_limit - 1.5).abs() < 1e-9);
        assert_eq!(plan.end_task(), EndTask::ReturnToCharge);
        assert!(plan.end_task_explicit, "显式配置才算 explicit");
        assert_eq!(
            plan.map_path,
            "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1"
        );
        // 闭环仅在航点数 > 2 时补回首点；本例 2 个点保持原样
        assert_eq!(plan.waypoints.len(), 2);
    }

    #[test]
    fn skipped_points_are_not_dispatched() {
        let mut value = payload();
        value["routeData"]["points"][1]["skip"] = json!(true);
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert_eq!(plan.waypoints.len(), 1);
        assert_eq!(plan.waypoints[0].name, "起点");

        // 全部跳过 = 没有可跑航点
        value["routeData"]["points"][0]["skip"] = json!(true);
        assert!(parse_flight_plan(&value, "/m").is_none());
    }

    /// 航段速度（`legs[i].speed`）优先于全局 `speedLimit`；跳过的点连同它出发的那段一起删。
    #[test]
    fn leg_speeds_take_priority_over_global_speed_limit() {
        let mut value = payload();
        value["speedLimit"] = json!(1.2);
        value["routeData"]["points"] = json!([
            { "name": "P1", "x": 0.0, "y": 0.0 },
            { "name": "P2", "x": 1.0, "y": 0.0 },
            { "name": "P3", "x": 2.0, "y": 0.0 }
        ]);
        value["routeData"]["legs"] = json!([
            { "speed": 0.6 },
            { "speed": 0.8 }
        ]);
        value["routeData"]["returnLeg"] = json!({ "speed": 0.5 });

        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert!(
            (plan.speed_limit - 1.2).abs() < 1e-9,
            "全局兜底速度还是 speedLimit"
        );
        assert_eq!(plan.leg_speeds, vec![Some(0.6), Some(0.8)]);
        assert_eq!(plan.return_leg_speed, Some(0.5));
        assert!(
            (plan.arrival_speed(1) - 0.6).abs() < 1e-9,
            "到达 P2 用 legs[0]"
        );
        assert!(
            (plan.arrival_speed(2) - 0.8).abs() < 1e-9,
            "到达 P3 用 legs[1]"
        );
        assert!((plan.return_speed() - 0.5).abs() < 1e-9);

        // P2 标记跳过：P2 出发的那一段（legs[1]）一起删掉，剩下 legs[0] 对 P1→P3
        value["routeData"]["points"][1]["skip"] = json!(true);
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert_eq!(plan.waypoints.len(), 2);
        assert_eq!(plan.leg_speeds, vec![Some(0.6)]);
    }

    #[test]
    fn road_network_follows_the_server_map_type() {
        // 路网与否只看服务端下发的地图类型（按地图包 road_count 算）；
        // 以前是从每条航段的「过渡方式」推，那个字段 2026-11-26 已从编辑器移除。
        let mut value = payload();
        value["map"]["mapType"] = json!(3);
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert!(plan.road_network, "服务端说这张图有路网才走路网");

        value["map"]["mapType"] = json!(1);
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert!(!plan.road_network, "2D 栅格图不该被航段文字强行推成路网");
    }

    #[test]
    fn task_level_none_overrides_closed_loop() {
        // 新版服务端：任务显式配了「原地」→ 载荷带 endTaskMode
        let mut value = payload();
        value["endTaskMode"] = json!("none");
        value["endTask"] = json!("none");
        value["routeData"]["loop"] = json!("闭环");
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert_eq!(plan.end_task(), EndTask::None);
        assert!(plan.end_task_explicit, "显式原地不能被闭环兜底");

        // 老服务端（没有 endTaskMode、endTask=none）→ 跟随路线，不算显式
        let mut value = payload();
        value["endTask"] = json!("none");
        value["executeMode"] = json!("周期任务");
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert_eq!(plan.end_task(), EndTask::None);
        assert!(!plan.end_task_explicit, "没配置就交给闭环兜底");
    }

    #[test]
    fn start_index_is_parsed_for_breakpoint_resume() {
        // 平台「从断点继续」：载荷带 startIndex = 断点航点下标（0 基）
        let mut value = payload();
        value["startIndex"] = json!(1);
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert_eq!(plan.start_index, 1);
        assert_eq!(plan.resume_offset(), Some(1));

        // 缺省 / 0 / 负数都按「从起点跑」，老平台不发这个字段行为不变
        for raw in [None, Some(json!(0)), Some(json!(-2))] {
            let mut value = payload();
            if let Some(raw) = raw {
                value["startIndex"] = raw;
            }
            let plan = parse_flight_plan(&value, "/m").expect("plan");
            assert_eq!(plan.start_index, 0, "缺省 = 从起点跑");
            assert_eq!(plan.resume_offset(), Some(0));
        }

        // 越界（断点 >= 航点数）不能静默夹到最后一个点：交给 runner 拒绝执行
        let mut value = payload();
        value["startIndex"] = json!(9);
        let plan = parse_flight_plan(&value, "/m").expect("plan");
        assert_eq!(plan.resume_offset(), None);
    }

    #[test]
    fn missing_route_data_returns_none() {
        let mut value = payload();
        value.as_object_mut().unwrap().remove("routeData");
        assert!(parse_flight_plan(&value, "/m").is_none());
    }

    #[test]
    fn task_mode_mapping() {
        assert_eq!(TaskMode::parse("建图"), TaskMode::Mapping);
        assert_eq!(TaskMode::parse("巡检"), TaskMode::Route);
        assert_eq!(TaskMode::parse("回充"), TaskMode::Recharge);
        assert_eq!(TaskMode::parse("出桩"), TaskMode::Undock);
        assert_eq!(TaskMode::parse("返航"), TaskMode::ReturnToCharge);
    }
}
