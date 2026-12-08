//! 路线动作表的**一次遍历**：`points` / `legs` / `returnLeg` 只走一遍，六个解码器共用。
//!
//! 为什么要有这一层：AI / 灯光 / 录像 / 播报 / 拍照 / 测温的 `parse_*` 以前各自把
//! `routeData` 走一遍，于是下面这些**同一套规则**被抄了六份：
//!
//! - `points[i].actions[]` → 航点动作，下标 = 航点下标，名字默认 `航点`；
//! - `legs[i].actions[]` → 航段动作，下标 = **起点航点下标**（`legs[i]` 从 P{i+1} 出发），
//!   名字 `航段 i→i+1`；
//! - `returnLeg.actions` → 闭环返航段，下标 = 最后一个航点，名字 `返航段`；
//! - 脏数据里 `legs` 比 `points` 还多、返航段与某条出发段撞了同一个起点时 **出发段优先**
//!   （`ai_patrol` 的注释里甚至写着「与 `record::parse_record_plan` 同一套规则」）。
//!
//! 这里只负责「遍历 + 下标 / 名字 / 节点元数据」，**不判断动作类型**：每个解码器自己
//! 决定认哪条动作、怎么合并——播报 / 拍照 / 测温 / 录像 / AI 只认第一条，灯光按「或」合并。
//! 那些差异是业务语义（见各自模块的文档），不能在这里统一掉。
//!
//! 遍历顺序与各解码器此前的输出顺序一致：先航点（升序），再航段（升序），最后返航段。
//! 所以调用方拿到的 `Vec` 不需要再排序。

use serde_json::Value;

/// 航点名字的默认值（六个解码器以前各写一份 `"航点"`）
pub const DEFAULT_POINT_NAME: &str = "航点";
/// 闭环返航段的展示名（回传到平台当 `pointName`）
pub const RETURN_LEG_NAME: &str = "返航段";

/// 动作挂在哪儿：决定**什么时候执行**，也是去重键的一半。
///
/// 与 `lights::LightScope` / `speak` 的 `scope` / 录像的 `scope` 字符串同一套语义：
/// 航点到点做、**离开航点收**；航段**起步（离开起点航点）才做**、走完这一段收。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeScope {
    /// 航点动作（`points[].actions[]`）
    Point,
    /// 航段动作（`legs[].actions[]` / `returnLeg.actions[]`）
    Leg,
}

/// 一个动作挂载点：航点 / 航段（含返航段）+ 它自己的动作列表
#[derive(Debug, Clone)]
pub struct ActionNode<'a> {
    pub scope: NodeScope,
    /// 航点下标（0 基）；航段是**起点航点下标**
    pub index: i64,
    /// 展示名：航点名字（默认 [`DEFAULT_POINT_NAME`]）/ `航段 1→2` / [`RETURN_LEG_NAME`]
    pub name: String,
    /// `points[i].dwell`（航段恒 0：段级窗口不按停留时长算）
    pub dwell: i64,
    /// 是不是闭环返航段（`returnLeg`）
    pub is_return_leg: bool,
    /// 节点上的动作列表；节点没有 / 不是数组时是空切片
    pub actions: &'a [Value],
}

impl ActionNode<'_> {
    /// 返航段是否该让位给「从这里出发的那一段」（脏数据里的冲突口径）。
    ///
    /// 判据是**解码器已经收下的段**，不是 `legs` 里有没有这一条：录像 / AI 只收带自己
    /// 动作的节点，所以由调用方把「已收下的起点下标」用闭包交进来。
    /// 现在只有录像 / AI 需要让位；灯光是按「或」合并的，不适用。
    pub fn yields_to_start_leg(&self, start_leg_taken: impl Fn(i64) -> bool) -> bool {
        self.is_return_leg && start_leg_taken(self.index)
    }
}

/// 六个解码器的共用输入：解析好的一组 [`ActionNode`]（顺序即业务顺序）
#[derive(Debug)]
pub struct RouteActions<'a> {
    nodes: Vec<ActionNode<'a>>,
}

impl<'a> RouteActions<'a> {
    /// 遍历一次 `routeData`：`points` → `legs` → `returnLeg`
    pub fn parse(route_data: &'a Value) -> Self {
        let points = route_data.get("points").and_then(Value::as_array);
        let point_count = points.map(Vec::len).unwrap_or(0);
        let mut nodes = Vec::with_capacity(point_count);
        if let Some(points) = points {
            for (index, point) in points.iter().enumerate() {
                nodes.push(ActionNode {
                    scope: NodeScope::Point,
                    index: index as i64,
                    name: point
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(DEFAULT_POINT_NAME)
                        .to_string(),
                    dwell: point.get("dwell").and_then(Value::as_i64).unwrap_or(0),
                    is_return_leg: false,
                    actions: actions_of(point),
                });
            }
        }
        if let Some(legs) = route_data.get("legs").and_then(Value::as_array) {
            nodes.reserve(legs.len() + 1);
            for (index, leg) in legs.iter().enumerate() {
                nodes.push(ActionNode {
                    scope: NodeScope::Leg,
                    index: index as i64,
                    name: leg_name(index as i64),
                    dwell: 0,
                    is_return_leg: false,
                    actions: actions_of(leg),
                });
            }
        }
        // 返航段算在最后一个航点上（闭环路线）；没有航点就无从归属，直接不收
        if let (Some(return_leg), Some(index)) = (
            route_data.get("returnLeg"),
            point_count.checked_sub(1).map(|index| index as i64),
        ) {
            nodes.push(ActionNode {
                scope: NodeScope::Leg,
                index,
                name: RETURN_LEG_NAME.to_string(),
                dwell: 0,
                is_return_leg: true,
                actions: actions_of(return_leg),
            });
        }
        Self { nodes }
    }

    /// 全部节点（航点 + 航段 + 返航段），顺序即业务顺序
    pub fn nodes(&self) -> &[ActionNode<'a>] {
        &self.nodes
    }

    /// 只有航点
    pub fn points(&self) -> impl Iterator<Item = &ActionNode<'a>> + '_ {
        self.nodes
            .iter()
            .filter(|node| node.scope == NodeScope::Point)
    }

    /// 航段（含返航段）：要走 `NodeScope::Leg` 的解码器用这个
    pub fn legs(&self) -> impl Iterator<Item = &ActionNode<'a>> + '_ {
        self.nodes
            .iter()
            .filter(|node| node.scope == NodeScope::Leg)
    }
}

/// `legs[i]` 的展示名：`航段 1→2`（下标是**起点**航点）
fn leg_name(index: i64) -> String {
    format!("航段 {}→{}", index + 1, index + 2)
}

/// 节点上的 `actions` 数组；没有 / 不是数组时返回空切片
fn actions_of(node: &Value) -> &[Value] {
    node.get("actions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(NO_ACTIONS)
}

/// 空动作表（`&'static` 可以直接当任意生命周期的 `&[Value]`）
const NO_ACTIONS: &[Value] = &[];

/// 节点上**第一条** `type` 命中 `matches` 的动作。
///
/// `type` 缺失 / 不是字符串一律不算命中（历史脏数据的兜底）。各模块的
/// `is_record_action` / `is_speak_action` / … 都是「动作类型名」谓词，直接传进来即可。
pub fn first_action(actions: &[Value], matches: impl Fn(&str) -> bool) -> Option<&Value> {
    actions.iter().find(|action| {
        action
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(&matches)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn types(action: &str) -> bool {
        action.contains("录像")
    }

    /// 三个来源各自的下标 / 名字：`legs[i]` 用起点航点下标，返航段是最后一个航点。
    #[test]
    fn points_legs_and_return_leg_get_the_right_index_and_name() {
        let route = json!({
            "points": [
                {"name": "P1", "actions": [], "dwell": 5},
                {"actions": []},
                {"name": "P3", "actions": []}
            ],
            "legs": [{"actions": []}, {"actions": []}],
            "returnLeg": {"actions": []}
        });
        let table = RouteActions::parse(&route);
        let nodes = table.nodes();
        assert_eq!(nodes.len(), 6, "3 个航点 + 2 段 + 返航段");
        assert_eq!(nodes[0].name, "P1");
        assert_eq!(nodes[0].dwell, 5);
        assert_eq!(nodes[1].name, DEFAULT_POINT_NAME, "没有名字时用默认值");
        assert_eq!(nodes[3].scope, NodeScope::Leg);
        assert_eq!(nodes[3].index, 0, "legs[0] 从 P1 出发");
        assert_eq!(nodes[3].name, "航段 1→2");
        assert_eq!(nodes[4].name, "航段 2→3");
        assert_eq!(nodes[5].index, 2, "返航段起点 = 最后一个航点");
        assert_eq!(nodes[5].name, RETURN_LEG_NAME);
        assert!(nodes[5].is_return_leg);
    }

    /// 没有 `points` 时没有返航段可归属（历史数据 / 只传了一段 actions 数组）
    #[test]
    fn no_points_means_no_return_leg() {
        let only_return_leg = json!({"returnLeg": {"actions": []}});
        let table = RouteActions::parse(&only_return_leg);
        assert!(table.nodes().is_empty(), "{:?}", table.nodes());
        let not_a_route = json!([{"type": "录像采集"}]);
        let table = RouteActions::parse(&not_a_route);
        assert!(table.nodes().is_empty(), "传进来的不是 routeData 就当空表");
    }

    /// 只有类型命中才算；`type` 缺失 / 非字符串不算
    #[test]
    fn first_action_ignores_missing_or_non_string_type() {
        let actions = json!([{"type": 3}, {"param": "录像"}, {"type": "录像采集"}]);
        let actions = actions.as_array().unwrap();
        assert_eq!(
            first_action(actions, types).and_then(|a| a.get("type")),
            Some(&json!("录像采集"))
        );
        assert!(first_action(actions, |_| false).is_none());
    }

    /// 返航段撞上「从这里出发的段」时让位；没有出发段时照常生效
    #[test]
    fn return_leg_yields_only_when_the_start_leg_is_taken() {
        let route = json!({
            "points": [{"actions": []}, {"actions": []}],
            "legs": [{"actions": []}],
            "returnLeg": {"actions": []}
        });
        let table = RouteActions::parse(&route);
        let return_leg = table.legs().find(|node| node.is_return_leg).unwrap();
        assert!(return_leg.yields_to_start_leg(|index| index == 1));
        assert!(!return_leg.yields_to_start_leg(|index| index == 0));
    }
}
