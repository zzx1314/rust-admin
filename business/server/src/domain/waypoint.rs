//! 航点「异常策略」（`routeData.points[].onFail`）。
//!
//! 现场问题：本体在某个航点上失败（规划不出轨迹 `13377`、到点作业失败、那个点卡住
//! 超时）时，整条巡检直接停在半路，无人值守的定时巡检就白跑一轮——而绝大多数
//! 情况下「后面那几个点」完全没问题。
//!
//! 策略挂在**航点**上（一个点一个口径，与到点动作无关）：
//!
//! | `onFail` | 含义 |
//! |----------|------|
//! | `跳过继续` | 跳过这个点，从下一个点接着跑 |
//! | `重试 N 次` | 从这个点（断点）重跑，最多 N 次；用完了按「终止任务」处理 |
//! | `终止任务` | 报「异常」等人工处理（**缺省 / 历史数据**，升级不改场上表现） |
//!
//! 执行方是**平台**，不是客户端：平台收到「异常」后按 [`FailAction`] 把任务
//! 重新下发一次（载荷带 `startIndex`，与人工「从断点继续」完全同一条路径），
//! 见 `gateway::tasks::maybe_auto_redispatch`。为什么放在平台：
//!
//! - 本体协议里没有「按点失败策略」的字段（`4024` 路径点只认
//!   `position/orientation/properties{type,tasks}`），只能靠「重派一条更短的路线」
//!   来表达，而这正是平台已有的断点续跑机制；
//! - 平台的 `task_events` 能留痕（「第 3 个航点异常，已跳过，从 P4 继续」），
//!   客户端自己重发在平台上看起来只是「又跑了一次」，没人知道跳过了哪个点。
//!
//! 「哪个点算失败」的口径沿用断点（`tasks.resume_index`）：到点作业失败 →
//! 断点就是这个点；前往下一个点时失败 → 断点是下一个点。再叠加
//! `tasks.waypoint_round_start`（本轮起点）兜住「同一轮里第二次异常上报把断点算回去」
//! 的循环风险。
//!
//! `resume_index` 为空的两种情形必须分开（[`is_return_stage`] 与
//! `tasks.last_waypoint_index`）：真的在返程（不套策略）vs「这一轮一个航点都还没走到」
//! （失败点就是本轮起点，策略照常生效）。后者见
//! `gateway::tasks::maybe_auto_retry_waypoint`。

use serde_json::Value;
use sqlx::SqlitePool;

/// 单点重试次数上限：一个点重跑 5 次已经要十几分钟，再多不如人工去看
pub const MAX_RETRIES: i64 = 5;

/// 航点是否标记为「跳过」：`routeData.points[].skip === true`。
///
/// 与「异常策略 `onFail=跳过继续`」不是一回事：
/// - `onFail=跳过继续` 是**运行期**本体没完成这个点后的兜底处理；
/// - `skip=true` 是**编排期**就决定这个点不跑——平台组装任务下发载荷前把该点（连同它的
///   到点动作与「从这个点出发」的航段任务）删掉，本体 / 客户端根本收不到它。
pub fn is_skipped(point: &Value) -> bool {
    point.get("skip").and_then(Value::as_bool).unwrap_or(false)
}

/// 下发前剔除 `skip=true` 的航点，返回剔除数量。
///
/// 口径：
/// - `points` 保持剩余航点原顺序；
/// - `legs[i]` 是「从 P(i+1) 出发」那一段，源航点被跳过就一起删掉；最后按剩余航点数
///   截齐（正常 `legs.len() = points.len() - 1`，末尾多余的那一段没有相邻航点可挂）；
/// - `returnLeg` 原样保留（返航段从新的最后一个航点回起点）。
///
/// 没有任何跳过点时不做任何改写（返回 0），老路线字节级不变。
pub fn strip_skipped_points(data: &mut Value) -> usize {
    let Some(points) = data.get("points").and_then(Value::as_array) else {
        return 0;
    };
    if !points.iter().any(is_skipped) {
        return 0;
    }
    let mut kept_flags = Vec::with_capacity(points.len());
    let mut kept_points = Vec::with_capacity(points.len());
    for point in points {
        let skip = is_skipped(point);
        kept_flags.push(!skip);
        if !skip {
            kept_points.push(point.clone());
        }
    }
    let removed = points.len() - kept_points.len();
    let kept_len = kept_points.len();
    let kept_legs = data.get("legs").and_then(Value::as_array).map(|legs| {
        let mut kept: Vec<Value> = legs
            .iter()
            .enumerate()
            .filter(|(index, _)| kept_flags.get(*index).copied().unwrap_or(true))
            .map(|(_, leg)| leg.clone())
            .collect();
        kept.truncate(kept_len.saturating_sub(1));
        kept
    });
    if let Some(map) = data.as_object_mut() {
        map.insert("points".to_string(), Value::Array(kept_points));
        if let Some(legs) = kept_legs {
            map.insert("legs".to_string(), Value::Array(legs));
        }
    }
    removed
}

/// 计划「验收」任务下发的路线裁剪：只保留触发告警的航点 / 航段作业。
///
/// 机器人仍按原路线走到这些点（导航 / 几何不变），但：
/// - 未被选中的航点：清空到点动作并把停留时间设为 0（不执行 AI / 测温 / 拍照 / 播报…）；
/// - 未被选中的航段：清空 `legs[i].actions`（不执行段任务）；
/// - 返航段：只有选中最后一个航点下标（`points.len() - 1`）时才保留 `returnLeg.actions`。
///
/// `point_indexes` / `leg_indexes` 都是 0 基，口径与 `routeData` 下标一致。
pub fn retain_alerted_actions(
    data: &mut Value,
    point_indexes: &[i64],
    leg_indexes: &[i64],
) -> usize {
    let mut cleared = 0;
    let Some(points) = data.get_mut("points").and_then(Value::as_array_mut) else {
        return 0;
    };
    let last_point_index = points.len().saturating_sub(1) as i64;
    for (index, point) in points.iter_mut().enumerate() {
        if point_indexes.contains(&(index as i64)) {
            continue;
        }
        if let Some(map) = point.as_object_mut() {
            if !map
                .get("actions")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            {
                cleared += 1;
            }
            map.insert("actions".to_string(), Value::Array(Vec::new()));
            map.insert("dwell".to_string(), Value::from(0));
        }
    }
    if let Some(legs) = data.get_mut("legs").and_then(Value::as_array_mut) {
        for (index, leg) in legs.iter_mut().enumerate() {
            if leg_indexes.contains(&(index as i64)) {
                continue;
            }
            if let Some(map) = leg.as_object_mut() {
                if !map
                    .get("actions")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
                {
                    cleared += 1;
                }
                map.insert("actions".to_string(), Value::Array(Vec::new()));
            }
        }
    }
    if let Some(return_leg) = data.get_mut("returnLeg").and_then(Value::as_object_mut) {
        if !leg_indexes.contains(&last_point_index) {
            if !return_leg
                .get("actions")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            {
                cleared += 1;
            }
            return_leg.insert("actions".to_string(), Value::Array(Vec::new()));
        }
    }
    cleared
}

/// 一个航点的异常策略
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailAction {
    /// 跳过这个航点，从下一个继续
    Skip,
    /// 从这个航点重跑，最多 `n` 次（1~[`MAX_RETRIES`]）
    Retry(i64),
    /// 终止任务（缺省行为）
    Abort,
}

/// 解析 `onFail`。
///
/// 字段从来没被校验过（2026-11-26 之前编辑器里挂着但没人读），历史数据里可能是
/// `跳过继续` / `重试 2 次` / 中止路线 / 人工接管 / 空，所以按关键字容错：
/// - 含「跳过」→ [`FailAction::Skip`]；
/// - 含「重试」→ [`FailAction::Retry`]，N 取里面的数字（没有就 1）；
/// - 其余一律 [`FailAction::Abort`]（含老值「中止路线」「人工接管」）。
pub fn parse_on_fail(raw: Option<&str>) -> FailAction {
    let text = raw.unwrap_or_default().trim();
    if text.contains("跳过") {
        return FailAction::Skip;
    }
    if text.contains("重试") {
        let digits: String = text.chars().filter(char::is_ascii_digit).collect();
        let count = digits.parse::<i64>().unwrap_or(1).clamp(1, MAX_RETRIES);
        return FailAction::Retry(count);
    }
    FailAction::Abort
}

/// `points[index].onFail` 对应的策略；下标越界 / 路线缺失返回 `None`（不接管）。
pub fn policy_at(points: &[Value], index: usize) -> Option<FailAction> {
    let point = points.get(index)?;
    Some(parse_on_fail(point.get("onFail").and_then(Value::as_str)))
}

/// 落库前把 `points[].onFail` 归一成三个规范值（`跳过继续` / `重试 N 次` / `终止任务`）。
///
/// 历史数据里有「中止路线」「人工接管」这类从没被消费过的写法，也有手填的
/// 「重试3次」；归一之后**控制台下拉 / 平台的重派判据 / 文档**三者才对得上。
/// 空 / 没有这个字段保持原样（缺省就是「终止任务」，但不去给每条老数据刷一遍字段）。
///
/// 认不出来的值归一成 `终止任务`——那本来就是它的实际行为，留着一个没人认识的字串
/// 只会让现场以为「配了点什么」。
pub fn normalize_on_fail(data: &mut Value) -> usize {
    let Some(points) = data.get_mut("points").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut changed = 0;
    for point in points {
        let Some(map) = point.as_object_mut() else {
            continue;
        };
        let Some(raw) = map.get("onFail").and_then(Value::as_str) else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        let canonical = match parse_on_fail(Some(raw)) {
            FailAction::Skip => "跳过继续".to_string(),
            FailAction::Retry(count) => format!("重试 {count} 次"),
            FailAction::Abort => "终止任务".to_string(),
        };
        if canonical != raw {
            map.insert("onFail".to_string(), Value::String(canonical));
            changed += 1;
        }
    }
    changed
}

/// 路线里的实际下发数据（已剔除 `skip=true` 的航点）。解析失败返回 `None`。
pub async fn route_data(db: &SqlitePool, route_id: i64) -> Option<Value> {
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT route_data FROM routes WHERE id = ?1")
            .bind(route_id)
            .fetch_optional(db)
            .await
            .ok()?;
    let mut value: Value = serde_json::from_str(raw.flatten()?.as_str()).ok()?;
    strip_skipped_points(&mut value);
    Some(value)
}

/// 任务**真正下发**的路线数据：优先取 `tasks.route_snapshot.routeData`（下发时冻结，
/// 与客户端收到的完全相同，也已经是剔除跳过点后的路线）；没有快照的老任务退回
/// `routes.route_data` 并同样剔除跳过点。
///
/// 任务进度里的 `waypointIndex` / `failedIndex` / `skipped_waypoint_indexes` /
/// AI 识别窗口的 `pointIndex` 都是**这份路线**的下标——必须用它解析动作与异常策略，
/// 否则路线里有跳过点时下标会整体错位。
pub async fn task_route_data(db: &SqlitePool, task_code: &str) -> Option<Value> {
    let row: Option<(Option<String>, Option<i64>)> =
        sqlx::query_as("SELECT route_snapshot, route_id FROM tasks WHERE task_code = ?1")
            .bind(task_code)
            .fetch_optional(db)
            .await
            .ok()?;
    let (snapshot, route_id) = row?;
    if let Some(raw) = snapshot
        && let Ok(value) = serde_json::from_str::<Value>(&raw)
        && let Some(mut data) = value.get("routeData").cloned()
    {
        strip_skipped_points(&mut data);
        return Some(data);
    }
    let route_id = route_id?;
    route_data(db, route_id).await
}

/// 任务实际下发的航点数组（`routeData.points`），索引口径与客户端上报一致。
pub async fn task_route_points(db: &SqlitePool, task_code: &str) -> Option<Vec<Value>> {
    let data = task_route_data(db, task_code).await?;
    Some(data.get("points")?.as_array()?.clone())
}

/// 路线里的航点数组（`routeData.points`，已剔除跳过点）。解析失败返回 `None`。
pub async fn route_points(db: &SqlitePool, route_id: i64) -> Option<Vec<Value>> {
    let value = route_data(db, route_id).await?;
    Some(value.get("points")?.as_array()?.clone())
}

/// 这类失败**不该**套航点策略：重派只会把电量 / 时间再烧一遍。
///
/// - 低电 / 电量：本体自己按 `min_recharge_battery` 回充，重派必然再被客户端低电守卫拦；
/// - 急停 / 本体离线 / 未连接本体：设备不可用，重派只会得到一条失败事件；
/// - 已取消：人工叫停，不能再自己跑起来；
/// - 本体正在执行上一轮任务 / `13897 capability busy` / 「本体上仍有未结束的任务」：
///   客户端**根本没把这条任务下发下去**（`dispatch` 的「本体忙」门禁，文案前缀就那句；
///   或段内 `5000` 一直回 13897、客户端重试 6×5s 后放弃——见
///   `client zhpro::route::capability_busy_give_up`），重派 20s 后还是撞在同一轮身上。
///   注意这个 3 是**我们自己任务**造成的正常上报，不是抢权。
///
/// ⛔ 不认 13897 的后果（2026-12-04 10:48 `TK-1203-29` 现场）：平台把这次
/// **下发级**失败当成「第 1 个航点作业失败」，套用该点的 `跳过继续`，20s 后带
/// `startIndex=1` 重派——狗还在停车点没动，整点作业（AI / 播报 / 测温）被静默跳过，
/// 时间线上写着「第 1 个航点异常」，可它一次都没开始过（10:59 又跳了一次）。
///
/// 定位类失败不在这里判：它有自己的计划级预算（`locate_retries`），
/// 两套预算叠加会把一次故障的重试次数放大成 10 次。
pub fn is_untouchable_failure(message: Option<&str>) -> bool {
    let Some(message) = message else {
        return false;
    };
    const BLOCKERS: [&str; 11] = [
        "低电",
        "电量",
        "急停",
        "离线",
        "未连接本体",
        "本体链路",
        "已取消",
        "正在执行上一轮任务",
        // 旧客户端（不带 BUSY_MARKER）只写这两句，认码 / 认原文都能拦住
        "13897",
        "capability busy",
        "本体上仍有未结束的任务",
    ];
    BLOCKERS.iter().any(|word| message.contains(word))
}

/// 任务此刻是不是已经在返程（`patrol.returning*`）。
///
/// 只用来区分「没有断点时」的两种失败：返程失败（所有航点都到过，再跑一遍没意义）
/// 与「前往第一个航点的路上就失败」（失败点就是本轮起点，策略要照常生效）。
/// 认前缀而不是精确值：`patrol.returning` / `patrol.returning_to_charge` 都要算上。
pub fn is_return_stage(stage: Option<&str>) -> bool {
    stage.is_some_and(|stage| stage.starts_with("patrol.returning"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recognises_the_return_trip_stages() {
        assert!(is_return_stage(Some("patrol.returning")));
        assert!(is_return_stage(Some("patrol.returning_to_charge")));
        assert!(!is_return_stage(Some("patrol.navigating")));
        assert!(!is_return_stage(Some("patrol.retrying")));
        assert!(!is_return_stage(None));
    }

    #[test]
    fn parses_the_three_canonical_modes() {
        assert_eq!(parse_on_fail(Some("跳过继续")), FailAction::Skip);
        assert_eq!(parse_on_fail(Some("重试 2 次")), FailAction::Retry(2));
        assert_eq!(parse_on_fail(Some("终止任务")), FailAction::Abort);
    }

    #[test]
    fn parses_legacy_and_hand_written_values() {
        // 老编辑器的两个值：「中止路线」「人工接管」都等于终止（不能再自己跑）
        assert_eq!(parse_on_fail(Some("中止路线")), FailAction::Abort);
        assert_eq!(parse_on_fail(Some("人工接管")), FailAction::Abort);
        // 手写的空格 / 没空格 / 只有数字
        assert_eq!(parse_on_fail(Some("重试3次")), FailAction::Retry(3));
        assert_eq!(parse_on_fail(Some("  跳过继续 ")), FailAction::Skip);
        // 次数缺省 / 越界都夹回 1~MAX_RETRIES
        assert_eq!(parse_on_fail(Some("重试")), FailAction::Retry(1));
        assert_eq!(parse_on_fail(Some("重试 0 次")), FailAction::Retry(1));
        assert_eq!(
            parse_on_fail(Some("重试 99 次")),
            FailAction::Retry(MAX_RETRIES)
        );
        // 空 / 认不出来 = 终止（升级当天不能让没配的点自己跳过）
        assert_eq!(parse_on_fail(None), FailAction::Abort);
        assert_eq!(parse_on_fail(Some("")), FailAction::Abort);
        assert_eq!(parse_on_fail(Some("随便写的")), FailAction::Abort);
    }

    #[test]
    fn save_normalizes_point_policies_to_the_canonical_wording() {
        let mut data = json!({
            "points": [
                {"name": "P1", "onFail": "中止路线"},
                {"name": "P2", "onFail": "重试3次"},
                {"name": "P3", "onFail": "跳过继续"},
                {"name": "P4"},
            ]
        });
        assert_eq!(normalize_on_fail(&mut data), 2, "只改写不规范的两条");
        assert_eq!(data["points"][0]["onFail"], json!("终止任务"));
        assert_eq!(data["points"][1]["onFail"], json!("重试 3 次"));
        assert_eq!(data["points"][2]["onFail"], json!("跳过继续"));
        assert!(
            data["points"][3].get("onFail").is_none(),
            "没有这个字段就保持缺省，不往老数据里刷字段"
        );
        // 幂等：再归一一次什么都不改
        assert_eq!(normalize_on_fail(&mut data), 0);
    }

    #[test]
    fn policy_lookup_follows_the_point_index() {
        let points = vec![
            json!({"name": "P1", "onFail": "跳过继续"}),
            json!({"name": "P2"}),
            json!({"name": "P3", "onFail": "重试 3 次"}),
        ];
        assert_eq!(policy_at(&points, 0), Some(FailAction::Skip));
        assert_eq!(
            policy_at(&points, 1),
            Some(FailAction::Abort),
            "缺字段 = 终止"
        );
        assert_eq!(policy_at(&points, 2), Some(FailAction::Retry(3)));
        assert_eq!(policy_at(&points, 3), None, "越界不接管");
    }

    #[test]
    fn battery_and_estop_failures_are_not_retried() {
        assert!(is_untouchable_failure(Some(
            "巡检任务拒绝下发: 电量 12% 低于阈值 20%"
        )));
        assert!(is_untouchable_failure(Some("急停未解除")));
        // 客户端「执行中低电中断 · 已返航」的结论（`LOW_BATTERY_ABORT_MARKER`）：
        // 不能套航点策略、也不能按定位预算自动重派——补电之前派出去只会再被拦一次。
        assert!(is_untouchable_failure(Some(
            "低电中断：本体可用电量 9% 不高于任务低电阈值 25%（min_recharge_battery，\
             双电池取较低那节）；已停止当前任务并返航（返回起步点），请补电后从断点继续（0）"
        )));
        assert!(is_untouchable_failure(Some("本体链路已断")));
        assert!(is_untouchable_failure(Some("任务已取消")));
        // 客户端「本体忙」门禁的文案前缀：这条任务根本没下发下去，重派一定再撞
        assert!(is_untouchable_failure(Some(
            "本体正在执行上一轮任务（本地仍有正在执行的本体任务）：本条未下发给本体"
        )));
        assert!(!is_untouchable_failure(Some(
            "终点（第 4 个航点）进不去：本体连续 3 次报规划失败（code=13377）"
        )));
        assert!(!is_untouchable_failure(None));
    }

    #[test]
    fn strip_skipped_points_drops_point_and_its_outgoing_leg() {
        let mut data = json!({
            "points": [
                {"name": "P1"},
                {"name": "P2", "skip": true},
                {"name": "P3"},
                {"name": "P4"}
            ],
            "legs": [
                {"name": "L1", "actions": []},
                {"name": "L2", "actions": []},
                {"name": "L3", "actions": []}
            ],
            "returnLeg": {"name": "return", "actions": []}
        });
        assert_eq!(strip_skipped_points(&mut data), 1);
        let names: Vec<&str> = data["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|point| point["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["P1", "P3", "P4"]);
        let legs: Vec<&str> = data["legs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|leg| leg["name"].as_str().unwrap())
            .collect();
        assert_eq!(legs, vec!["L1", "L3"], "P2 出发的 L2 被删，前后两段仍对齐");
        assert_eq!(data["returnLeg"]["name"], json!("return"));
    }

    #[test]
    fn strip_skipped_points_handles_first_last_and_none() {
        let mut no_skip = json!({
            "points": [{"name": "P1"}, {"name": "P2"}],
            "legs": [{"name": "L1"}]
        });
        let before = no_skip.to_string();
        assert_eq!(strip_skipped_points(&mut no_skip), 0);
        assert_eq!(no_skip.to_string(), before, "没跳过点时不做任何改写");

        let mut data = json!({
            "points": [
                {"name": "P1", "skip": true},
                {"name": "P2"},
                {"name": "P3", "skip": true}
            ],
            "legs": [{"name": "L1"}, {"name": "L2"}],
            "returnLeg": {"name": "return"}
        });
        assert_eq!(strip_skipped_points(&mut data), 2);
        assert_eq!(data["points"].as_array().unwrap().len(), 1);
        assert_eq!(data["points"][0]["name"], json!("P2"));
        assert_eq!(
            data["legs"].as_array().unwrap().len(),
            0,
            "只剩一个航点时没有相邻航段"
        );
        assert_eq!(data["returnLeg"]["name"], json!("return"));

        // 幂等：再剔一次什么都不改
        assert_eq!(strip_skipped_points(&mut data), 0);
    }

    /// 段内 `5000` 一直回 13897、客户端重试预算用完的失败也不许套航点策略。
    ///
    /// 2026-12-04 10:48 `TK-1203-29`：狗还在停车点（就是第 1 个航点），`5000` 回
    /// `13897 capability busy`，平台当成第一点的作业失败 → 套「跳过继续」→ 带
    /// `startIndex=1` 重派，整点 AI / 播报 / 测温被静默跳过。
    #[test]
    fn capability_busy_during_dispatch_is_not_a_waypoint_failure() {
        // 新版客户端：文案带 BUSY_MARKER
        assert!(is_untouchable_failure(Some(
            "航点 新航点 2 执行失败: 本体正在执行上一轮任务（13897 能力忙，已等 6 次 × 5s，\
             本体上仍有未结束的任务）：导航任务失败: 5001 响应失败: code=13897 \
             resource conflict (capability busy)"
        )));
        // 老客户端：只有原文 / 错误码，没有那句前缀
        assert!(is_untouchable_failure(Some(
            "航点 新航点 2 执行失败: 导航任务失败: 5001 响应失败: code=13897 resource \
             conflict (capability busy)（本体上仍有未结束的任务，请先取消或重启本体）"
        )));
        assert!(is_untouchable_failure(Some(
            "巡检任务失败: 5001 响应失败: capability busy"
        )));
    }

    #[test]
    fn retain_alerted_actions_keeps_only_selected_points_and_legs() {
        let mut data = serde_json::json!({
            "points": [
                {"name": "P1", "dwell": 5, "actions": [{"type": "AI 识别"}]},
                {"name": "P2", "dwell": 8, "actions": [{"type": "可见光拍照"}]},
                {"name": "P3", "dwell": 12, "actions": [{"type": "红外测温"}]}
            ],
            "legs": [
                {"name": "L1", "actions": [{"type": "全程录像"}]},
                {"name": "L2", "actions": [{"type": "连续测温"}]}
            ],
            "returnLeg": {"name": "return", "actions": [{"type": "静默通行"}]}
        });
        // 只保留 P2 的到点作业 + L2（从 P2 出发）段任务 + 返航段
        let cleared = retain_alerted_actions(&mut data, &[1], &[1, 2]);
        assert_eq!(cleared, 3, "P1、P3 与 L1 的动作被清空");
        assert!(data["points"][0]["actions"].as_array().unwrap().is_empty());
        assert_eq!(data["points"][0]["dwell"], 0);
        assert_eq!(data["points"][1]["actions"][0]["type"], "可见光拍照");
        assert_eq!(data["points"][1]["dwell"], 8);
        assert!(data["points"][2]["actions"].as_array().unwrap().is_empty());
        assert_eq!(data["points"][2]["dwell"], 0);
        assert!(data["legs"][0]["actions"].as_array().unwrap().is_empty());
        assert_eq!(data["legs"][1]["actions"][0]["type"], "连续测温");
        assert_eq!(data["returnLeg"]["actions"][0]["type"], "静默通行");

        // 不选返航段则清空 returnLeg 动作
        retain_alerted_actions(&mut data, &[1], &[1]);
        assert!(data["returnLeg"]["actions"].as_array().unwrap().is_empty());
    }
}
