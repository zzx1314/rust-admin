use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Default, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteMetrics {
    pub point_count: i64,
    pub distance_m: f64,
    pub duration_s: i64,
    pub action_count: i64,
    pub battery_pct: i64,
    pub dwell_s: i64,
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

pub fn route_metrics(data: &Value, default_speed: f64) -> RouteMetrics {
    let points = data
        .get("points")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let legs = data
        .get("legs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let loop_mode = data.get("loop").and_then(Value::as_str).unwrap_or("闭环");

    // `points[].x/y` 是地图坐标系下的米（见 `crate::domain::coords`），直接做平面求和，
    // 不再乘任何「像素→米」的经验系数：旧口径的 `× 1.2` 与地图分辨率无关，
    // 会让里程和续航估算跟着画布缩放走。
    //
    // 速度与客户端同一口径：**航段速度优先**（`legs[i].speed` 是 P_i → P_{i+1} 那段，
    // 返程段用 `returnLeg.speed`），没配 / 非法值才退回默认速度。
    let default_speed = if default_speed > 0.1 {
        default_speed
    } else {
        1.2
    };
    let leg_speed = |index: usize| -> f64 {
        legs.get(index)
            .and_then(|leg| leg.get("speed"))
            .and_then(Value::as_f64)
            .filter(|speed| *speed > 0.1)
            .unwrap_or(default_speed)
    };
    let return_speed = data
        .get("returnLeg")
        .and_then(|leg| leg.get("speed"))
        .and_then(Value::as_f64)
        .filter(|speed| *speed > 0.1)
        .unwrap_or(default_speed);
    let mut meters = 0.0_f64;
    let mut travel_s = 0.0_f64;
    for (index, pair) in points.windows(2).enumerate() {
        let distance = (number(&pair[1], "x") - number(&pair[0], "x"))
            .hypot(number(&pair[1], "y") - number(&pair[0], "y"));
        meters += distance;
        travel_s += distance / leg_speed(index);
    }
    if loop_mode == "闭环" && points.len() > 2 {
        let first = &points[0];
        let last = &points[points.len() - 1];
        let distance = (number(last, "x") - number(first, "x"))
            .hypot(number(last, "y") - number(first, "y"));
        meters += distance;
        travel_s += distance / return_speed;
    }

    let dwell_s: i64 = points
        .iter()
        .map(|point| number(point, "dwell") as i64)
        .sum();
    let mut action_count: i64 = points
        .iter()
        .map(|point| {
            point
                .get("actions")
                .and_then(Value::as_array)
                .map_or(0, |actions| actions.len() as i64)
        })
        .sum();
    action_count += legs
        .iter()
        .map(|leg| {
            leg.get("actions")
                .and_then(Value::as_array)
                .map_or(0, |actions| actions.len() as i64)
        })
        .sum::<i64>();
    if let Some(actions) = data
        .get("returnLeg")
        .and_then(|leg| leg.get("actions"))
        .and_then(Value::as_array)
    {
        action_count += actions.len() as i64;
    }

    let move_s = travel_s.ceil() as i64;
    let duration_s = move_s + dwell_s + action_count * 3;
    let battery_pct = ((meters / 1000.0) * 8.0 + action_count as f64 * 0.4)
        .round()
        .clamp(0.0, 100.0) as i64;

    RouteMetrics {
        point_count: points.len() as i64,
        distance_m: (meters * 10.0).round() / 10.0,
        duration_s,
        action_count,
        battery_pct,
        dwell_s,
    }
}

/// 航点「到点朝向」的自动口径：`headingMode = "auto"`
///
/// 语义：到点后机身转到**朝下一个航点**的方向（最后一个点按返程 / 进站方向，见
/// [`auto_heading`]）。缺省（字段缺失 / 其它值）= 手动，历史路线行为完全不变。
pub const HEADING_AUTO: &str = "auto";

/// 航点的朝向模式；只有显式 `auto` 才算自动。
pub fn is_auto_heading(point: &Value) -> bool {
    point
        .get("headingMode")
        .and_then(Value::as_str)
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case(HEADING_AUTO))
}

/// 从 `from` 看向 `to` 的偏航角（度）：0° = 地图 +X，逆时针为正，归一化到 [0, 360)。
///
/// 与本体一致（`heading` → `Pose::new(x, y, heading.to_radians())`），保留 1 位小数。
pub fn bearing_degrees(from: &Value, to: &Value) -> f64 {
    let dx = number(to, "x") - number(from, "x");
    let dy = number(to, "y") - number(from, "y");
    ((dy.atan2(dx).to_degrees().rem_euclid(360.0)) * 10.0).round() / 10.0
}

/// 航点 `index` 在自动模式下应使用的偏航角（度）。
///
/// - 有下一个航点 → 面向下一个航点（巡检就是「顺着航线往前走」）；
/// - 闭环的最后一个点 → 面向首点（返航起点）；
/// - 开放路线（往返 / 单向）的最后一个点 → 没有「下一个」，保持进站方向（上一段）；
/// - 两个点重合（< 5 cm）→ `None`，保留原值（算出来的角度没有意义）。
pub fn auto_heading(points: &[Value], index: usize, closed_loop: bool) -> Option<f64> {
    let current = points.get(index)?;
    // 「跳过（不下发）」的航点不参与朝向计算：下一个 / 上一个都应落到真正会跑的点上，
    // 否则保存时算出的朝向会指向一个根本不下发的点。
    let next = ((index + 1)..points.len())
        .find(|&candidate| !crate::domain::waypoint::is_skipped(&points[candidate]));
    let prev = (0..index)
        .rev()
        .find(|&candidate| !crate::domain::waypoint::is_skipped(&points[candidate]));
    let first = (0..points.len())
        .find(|&candidate| !crate::domain::waypoint::is_skipped(&points[candidate]));
    let (from, to) = if let Some(next) = next {
        (current, &points[next])
    } else if closed_loop && let Some(first) = first && first != index {
        (current, &points[first])
    } else {
        (&points[prev?], current)
    };
    let dx = number(to, "x") - number(from, "x");
    let dy = number(to, "y") - number(from, "y");
    if dx.hypot(dy) < 0.05 {
        return None;
    }
    Some(bearing_degrees(from, to))
}

/// 把 `headingMode = auto` 的航点按几何关系重算 `heading`，返回被改写的下标。
///
/// 服务端在**保存路线 / 顺序优化 / 下发**三处都调它：
/// - 保存时让库里的 `heading` 与几何一致（导出 / 排查看到的就是实际下发值）；
/// - 顺序优化会重排航点，自动点必须跟着重算；
/// - 下发前再算一次是兜底：别的客户端 / 脚本写进来的路线也不会带着过期的角度跑。
pub fn apply_auto_headings(data: &mut Value) -> Vec<usize> {
    let closed_loop = data
        .get("loop")
        .and_then(Value::as_str)
        .unwrap_or("闭环")
        == "闭环";
    let points = data
        .get("points")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut changed = Vec::new();
    let Some(targets) = data.get_mut("points").and_then(Value::as_array_mut) else {
        return changed;
    };
    for (index, point) in targets.iter_mut().enumerate() {
        if !is_auto_heading(point) {
            continue;
        }
        let Some(heading) = auto_heading(&points, index, closed_loop) else {
            continue;
        };
        if point.get("heading").and_then(Value::as_f64) == Some(heading) {
            continue;
        }
        point["heading"] = serde_json::json!(heading);
        changed.push(index);
    }
    changed
}

pub fn nearest_neighbor_order(data: &Value) -> Option<Value> {
    let mut clone = data.clone();
    let points = clone.get_mut("points")?.as_array_mut()?;
    if points.len() < 3 {
        return None;
    }

    let mut remaining: Vec<Value> = points[1..].to_vec();
    let mut ordered: Vec<Value> = vec![points[0].clone()];
    while !remaining.is_empty() {
        let current = ordered.last().expect("ordered is not empty");
        let mut best_index = 0;
        let mut best_distance = f64::MAX;
        for (index, point) in remaining.iter().enumerate() {
            let distance = (number(point, "x") - number(current, "x"))
                .hypot(number(point, "y") - number(current, "y"));
            if distance < best_distance {
                best_distance = distance;
                best_index = index;
            }
        }
        ordered.push(remaining.remove(best_index));
    }

    *points = ordered;
    Some(clone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_route_has_zero_metrics() {
        let data = json!({
            "loop": "闭环",
            "points": [],
            "legs": [],
            "returnLeg": null
        });
        let metrics = route_metrics(&data, 1.2);
        assert_eq!(metrics.point_count, 0);
        assert_eq!(metrics.distance_m, 0.0);
        assert_eq!(metrics.duration_s, 0);
        assert_eq!(metrics.action_count, 0);
        assert_eq!(metrics.battery_pct, 0);
    }

    #[test]
    fn computes_distance_duration_and_actions() {
        let data = json!({
            "loop": "往返",
            "points": [
                {"x": 0, "y": 0, "dwell": 10, "actions": [{"type": "拍照"}]},
                {"x": 100, "y": 0, "dwell": 5, "actions": []}
            ],
            "legs": [
                {"actions": [{"type": "录像"}, {"type": "测温"}]}
            ],
            "returnLeg": null
        });
        let metrics = route_metrics(&data, 1.2);
        assert_eq!(metrics.point_count, 2);
        assert_eq!(metrics.distance_m, 100.0, "航点已是米制，不应再乘系数");
        assert_eq!(metrics.dwell_s, 15);
        assert_eq!(metrics.action_count, 3);
        assert_eq!(metrics.duration_s, 84 + 15 + 9);
        assert_eq!(metrics.battery_pct, 2);
    }

    #[test]
    fn closed_loop_includes_return_distance() {
        let data = json!({
            "loop": "闭环",
            "points": [
                {"x": 0, "y": 0},
                {"x": 100, "y": 0},
                {"x": 100, "y": 100}
            ],
            "legs": [],
            "returnLeg": null
        });
        let metrics = route_metrics(&data, 1.0);
        assert!((metrics.distance_m - 341.4).abs() < 0.2);
    }

    /// 航段速度优先：时长估算按每段自己的速度算（返程段用 `returnLeg.speed`）。
    #[test]
    fn duration_uses_leg_speeds_over_default_speed() {
        let data = json!({
            "loop": "闭环",
            "points": [
                {"x": 0, "y": 0},
                {"x": 60, "y": 0},
                {"x": 60, "y": 30}
            ],
            // P1→P2 慢（0.5 m/s → 120s），P2→P3 快（1.5 m/s → 20s），
            // 返程段（0.5 m/s，约 67.08 m → 135s）；默认 1.2 不参与
            "legs": [{"speed": 0.5}, {"speed": 1.5}],
            "returnLeg": {"speed": 0.5}
        });
        let metrics = route_metrics(&data, 1.2);
        // 120 + 20 + ceil(67.082/0.5=134.16)=135 = 275
        assert_eq!(metrics.duration_s, 275);
        assert!((metrics.distance_m - 157.1).abs() < 0.2);
    }

    #[test]
    fn nearest_neighbor_reorders_points() {
        let data = json!({
            "points": [
                {"x": 0, "y": 0},
                {"x": 100, "y": 0},
                {"x": 10, "y": 0},
                {"x": 200, "y": 0}
            ]
        });
        let optimized = nearest_neighbor_order(&data).expect("order should be produced");
        let xs: Vec<f64> = optimized["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|point| point["x"].as_f64().unwrap())
            .collect();
        assert_eq!(xs, vec![0.0, 10.0, 100.0, 200.0]);
    }

    #[test]
    fn bearing_uses_the_map_axis_and_is_counter_clockwise() {
        let origin = json!({"x": 0, "y": 0});
        assert_eq!(bearing_degrees(&origin, &json!({"x": 10, "y": 0})), 0.0);
        assert_eq!(bearing_degrees(&origin, &json!({"x": 0, "y": 10})), 90.0);
        assert_eq!(bearing_degrees(&origin, &json!({"x": -10, "y": 0})), 180.0);
        assert_eq!(bearing_degrees(&origin, &json!({"x": 0, "y": -10})), 270.0);
        // 斜向：+X 与 +Y 之间 45°，负数也归一到 [0, 360)
        assert_eq!(
            bearing_degrees(&origin, &json!({"x": 10, "y": 10})),
            45.0
        );
        assert_eq!(
            bearing_degrees(&json!({"x": 10, "y": 10}), &origin),
            225.0
        );
    }

    #[test]
    fn auto_heading_face_the_next_point() {
        let points = vec![
            json!({"x": 0, "y": 0}),
            json!({"x": 100, "y": 0}),
            json!({"x": 100, "y": 50}),
        ];
        assert_eq!(auto_heading(&points, 0, false), Some(0.0));
        assert_eq!(auto_heading(&points, 1, false), Some(90.0));
        // 开放路线最后一个点：保持进站方向（P2 → P3 是 +Y）
        assert_eq!(auto_heading(&points, 2, false), Some(90.0));
        // 闭环最后一个点：面向首点（P3 → P1 斜向左下）
        let looped = auto_heading(&points, 2, true);
        assert_eq!(looped, Some(206.6));
    }

    #[test]
    fn auto_heading_skips_skipped_points() {
        let points = vec![
            json!({"x": 0, "y": 0}),
            json!({"x": 5, "y": 0, "skip": true}),
            json!({"x": 10, "y": 10}),
        ];
        assert_eq!(
            auto_heading(&points, 0, false),
            Some(45.0),
            "自动朝向要看向下一个真正下发的航点"
        );
    }

    #[test]
    fn auto_heading_ignores_coincident_points() {
        let points = vec![json!({"x": 0, "y": 0}), json!({"x": 0.01, "y": 0})];
        assert_eq!(auto_heading(&points, 0, false), None);
    }

    #[test]
    fn apply_auto_headings_only_touches_auto_points() {
        let mut data = json!({
            "loop": "往返",
            "points": [
                {"x": 0, "y": 0, "heading": 0, "headingMode": "auto"},
                {"x": 10, "y": 0, "heading": 123, "headingMode": "manual"},
                {"x": 10, "y": 10, "heading": 0, "headingMode": "auto"},
                {"x": 10, "y": 20, "heading": 45}
            ]
        });
        let changed = apply_auto_headings(&mut data);
        assert_eq!(changed, vec![2], "已经等于几何值的点不重复记一笔");
        let points = data["points"].as_array().unwrap();
        assert_eq!(points[0]["heading"], 0.0);
        assert_eq!(points[1]["heading"], 123.0, "手动点位不能被覆盖");
        assert_eq!(points[2]["heading"], 90.0);
        assert_eq!(points[3]["heading"], 45.0, "缺 headingMode = 手动（历史数据）");
    }

    #[test]
    fn apply_auto_headings_is_idempotent_and_skips_coincident() {
        let mut data = json!({
            "loop": "闭环",
            "points": [
                {"x": 0, "y": 0, "headingMode": "auto"},
                {"x": 0, "y": 0, "headingMode": "auto"}
            ]
        });
        assert!(apply_auto_headings(&mut data).is_empty());
        assert!(data["points"][0].get("heading").is_none());
    }

    #[test]
    fn nearest_neighbor_keeps_short_routes_unchanged() {
        let data = json!({"points": [{"x": 0, "y": 0}, {"x": 1, "y": 1}]});
        assert!(nearest_neighbor_order(&data).is_none());
    }
}
