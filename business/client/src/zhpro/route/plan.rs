//! 路线的数据结构：航点 / 动作 / 飞行计划 / 结束动作 / 控制指令。

use crate::zhpro::protocol::*;
use serde::{Deserialize, Serialize};

/// 航点动作（业务侧 `actions[]`）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WaypointAction {
    #[serde(default, rename = "type")]
    pub action_type: String,
    #[serde(default)]
    pub param: String,
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub threshold: String,
    #[serde(default)]
    pub retry: i64,
    /// 「录像采集」：这个航点录多久（秒）。路线编辑器写 `recordSeconds`。
    ///
    /// 两处用途：客户端到点让板端起 ffmpeg 录这么久；**同时**把本体路径点的
    /// 等待任务拉长到至少这么久——否则狗到点拍完照就走，录不到画面。
    #[serde(default)]
    pub record_seconds: Option<u32>,
}

/// 巡检航点
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Waypoint {
    #[serde(default)]
    pub name: String,
    /// 地图坐标系 x（米）
    #[serde(default)]
    pub x: f64,
    /// 地图坐标系 y（米）
    #[serde(default)]
    pub y: f64,
    /// 到位停留秒数
    #[serde(default)]
    pub dwell: i64,
    /// 到点后机身转过头对准的偏航角（度）：写成本体路径点 `orientation` 的 yaw。
    /// 本体协议没有云台/PTZ 指令，这里转的是整只狗（roll/pitch 恒 0）。
    #[serde(default)]
    pub heading: f64,
    #[serde(default)]
    pub actions: Vec<WaypointAction>,
}

impl Waypoint {
    pub fn pose(&self) -> Pose {
        Pose::new(self.x, self.y, self.heading.to_radians())
    }

    /// 用一个**实测位姿**造一个「纯目标点」：坐标 / 朝向原样取位姿，不带任何到点作业。
    ///
    /// 导航模式的「返回起点」用它（见 `route::runner::nav::navigate_back_to_start`）：
    /// 目标是本体**起步时站的那个点**（与巡检 `end_task=1` 由本体 `capture_origin_pose`
    /// 采的起点位姿同一口径），不是路线 P1 的坐标——狗可能是在别处起步的。
    /// `dwell = 0` / `actions` 为空：返程到达不跑任何航点作业（与巡检返程一致）。
    pub fn at_pose(name: impl Into<String>, pose: &Pose) -> Self {
        Self {
            name: name.into(),
            x: pose.position.x,
            y: pose.position.y,
            heading: pose.yaw().to_degrees(),
            dwell: 0,
            actions: Vec::new(),
        }
    }

    /// 这个点要录多久（秒）：取第一条录像动作的 `recordSeconds`，老数据从 `param` 文本里读
    pub fn record_seconds(&self) -> Option<u32> {
        self.actions
            .iter()
            .filter(|action| crate::actions::record::is_record_action(&action.action_type))
            .find_map(|action| {
                action
                    .record_seconds
                    .or_else(|| crate::actions::record::seconds_from_param(&action.param))
            })
            .map(|seconds| seconds.clamp(3, 300))
    }

    /// 是否需要在点上执行拍照：动作名包含「拍照 / 摄像 / 录像」或显式 `capture`
    pub fn wants_photo(&self) -> bool {
        self.actions.iter().any(|action| {
            let t = action.action_type.as_str();
            t.contains("拍照") || t.contains("摄像") || t.contains("录像") || t.contains("capture")
        })
    }

    /// 这个点配了几个「AI 识别」动作。
    ///
    /// 板端单模型，所以一个点配几个就只能**排队各开一窗**（见 `actions::ai_patrol`）。
    /// 停留时长要按它拉长，否则后面那几个模型一帧都跑不到。
    pub fn ai_action_count(&self) -> usize {
        self.actions
            .iter()
            .filter(|action| crate::actions::ai_patrol::is_ai_kind(&action.action_type))
            .count()
    }

    /// 这个点是否需要**停下来做作业**（停留 / 拍照 / 其它动作）。
    ///
    /// 巡检里它决定路径点的 `properties.type`：有作业就是 `1`（作业点），否则 `0`
    /// （途径点）；路径点的 `tasks` 由停留/拍照翻成 `[0 等待…] / [1 拍照]`
    /// （见 [`point_path_tasks`]）。
    ///
    /// 导航模式里它是**分段边界**：一段导航任务只停在这类航点上，客户端在这时做作业
    /// （见 [`plan_segments`]）。
    pub fn has_on_point_work(&self) -> bool {
        self.dwell > 0 || self.wants_photo() || !self.actions.is_empty()
    }
}

/// 导航模式「返回起点」的目标点：**起步位姿优先**，拿不到才退回路线 P1。
///
/// 为什么不能直接用 P1：路线 P1 只是「计划的第一个航点」，狗未必从那里起步
/// （停在停车位 / 建图原点 / 断点继续的当前位置）。巡检形态由本体
/// `capture_origin_pose` 采起步位姿，导航形态没有这一步，所以客户端自己从 `1401`
/// 记一份（`RobotState::standstill_pose`）带到这里。
///
/// 与 P1 重合（≤ 0.2 m，狗就是从 P1 起步）时仍用路线 P1：名字 / 朝向更贴近现场，
/// 日志里也不会凭空冒一个「起步点」。
pub(crate) fn return_start_goal(first: &Waypoint, departure: Option<Pose>) -> Waypoint {
    match departure {
        Some(pose) if pose.distance_to(&first.pose()) > 0.2 => Waypoint::at_pose("起步点", &pose),
        _ => first.clone(),
    }
}

/// 本段的「进入腿」：从哪儿出发（只算里程、不算作业，见 [`patrol_timeout_secs_from`]）。
///
/// 断点续跑 / 后续段用**上一个航点**；**全量起步的第一段**用**起步位姿**——路线里没有
/// 「起点」这个点，不算它的话「起点离 P1 很远」的第一段永远只拿到 `180 s` 的地板
/// （`points` 里只有一个目标，`route_length` 算出的里程是 0）。
///
/// 2026-12-10 `TK-1208-34` 现场就是这个：起步点离 P1 一段路，段预算 180 s 先到期，
/// 狗还没走到就被判「超时 / 没驱动底盘」，接着去重启 `dog_task`
/// （现场看到的是「变蓝灯、直接趴下、约 1 分钟才站起来继续走」）。
/// `departure = None`（没拿到可信的 `1401`）时退回地板——宁可给得不够，也不要拖着派单等位姿。
pub(crate) fn segment_entry<'a>(
    route: &'a [Waypoint],
    absolute_start: usize,
    departure: Option<&'a Waypoint>,
) -> Option<&'a Waypoint> {
    absolute_start
        .checked_sub(1)
        .and_then(|index| route.get(index))
        .or(departure)
}

/// 把「本轮要跑的点」切成若干导航任务段（导航模式 `5000 kind=2`）。
///
/// 为什么要分段：本体同一时刻**只允许一个导航任务**，而一条导航任务的目标点
/// （`params.goals`）到齐就结束了——狗不会在点上等客户端做 AI / 拍照 / 录像。
/// 所以段尾必须是「要停下来做作业」的航点（或最后一个点）；段内连续的纯导航点
/// 合并进同一条任务的 `goals` 里，按顺序一次发给本体。
///
/// 与已删除的旧实现（`58538330^`）同一套规则：常见「每点都停留 / 拍照」的巡检
/// 航线上，切出来仍是「一点一段」；纯导航点不会每点白起一条任务、白等一次 13897。
///
/// `goal_speeds[i]` 是「到达 `points[i]` 那一段」的速度（见 [`FlightPlan::arrival_speed`]）。
/// 一条 `5000 kind=2` 只有一个 `speed_limit`，所以到达速度不一样时也要在这里切开，
/// 否则后面那段会顶着前一段的速度跑（航段速度形同虚设）。
pub(crate) fn plan_segments(
    points: &[Waypoint],
    goal_speeds: &[f64],
) -> Vec<std::ops::Range<usize>> {
    let speed_at = |index: usize| goal_speeds.get(index).copied().unwrap_or_default();
    let mut segments = Vec::new();
    let mut start = 0_usize;
    for (index, point) in points.iter().enumerate() {
        let last = index + 1 == points.len();
        let speed_changes = !last && (speed_at(index + 1) - speed_at(start)).abs() > 1e-9;
        if point.has_on_point_work() || last || speed_changes {
            segments.push(start..index + 1);
            start = index + 1;
        }
    }
    if start < points.len() {
        segments.push(start..points.len());
    }
    segments
}

/// 任务结束后的去向
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndTask {
    /// 原地待命
    #[default]
    None,
    /// 返回起点
    ReturnToStart,
    /// 返回充电点
    ReturnToCharge,
}

impl EndTask {
    pub fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or_default().trim() {
            "返回起点" | "return_to_start" => EndTask::ReturnToStart,
            "返回充电" | "返回充电点" | "return_to_charge" => EndTask::ReturnToCharge,
            // 显式「原地」：以前落到 `_ => None`，带 `endTaskMode="none"` 时会被
            // `patrol_end_task` 的闭环兜底误当成「没指定」→ 还是返航，所以这里要认出来。
            "原地" | "原地待命" | "待命" | "none" | "return_none" | "stay" => EndTask::None,
            _ => EndTask::None,
        }
    }

    /// 编排用字符串（与业务侧中文枚举一致）
    pub fn as_str(self) -> &'static str {
        match self {
            EndTask::None => "",
            EndTask::ReturnToStart => "返回起点",
            EndTask::ReturnToCharge => "返回充电",
        }
    }
}

/// 业务服务下发的任务执行计划
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlightPlan {
    pub task_code: String,
    pub task_name: String,
    /// 业务侧地图版本号，例如 `MAP-ZJ-01@v2.1`
    #[serde(default)]
    pub map_id: String,
    /// 机器人上的地图绝对路径，可由 mapId 推导
    #[serde(default)]
    pub map_path: String,
    /// 导航地图类型：2D 栅格 / Route 路网
    #[serde(default = "default_map_type")]
    pub map_type: u32,
    #[serde(default)]
    pub waypoints: Vec<Waypoint>,
    /// 循环模式：闭环 / 往返（闭环额外回到首点）
    #[serde(default)]
    pub loop_mode: String,
    /// 全局速度上限 m/s（= 服务端下发的 `speedLimit`，来源路线默认速度）
    ///
    /// **兜底用**：配了航段速度（`leg_speeds` / `return_leg_speed`）时以航段速度为准。
    #[serde(default = "default_speed")]
    pub speed_limit: f64,
    /// 航段速度（对齐 `routeData.legs`：`leg_speeds[i]` = P_i → P_{i+1} 那一段）。
    ///
    /// 优先级高于 `speed_limit`：配了（> 0）就用航段速度，没配才退回全局兜底。
    #[serde(default)]
    pub leg_speeds: Vec<Option<f64>>,
    /// 返航段速度（`routeData.returnLeg`：最后一点 → 起点）；缺省退回全局兜底
    #[serde(default)]
    pub return_leg_speed: Option<f64>,
    /// 避障等级 10/20/30/40
    #[serde(default = "default_avoid")]
    pub avoid_level: u32,
    /// 结束后动作
    #[serde(default)]
    pub end_task: String,
    /// 结束动作是否为**任务级显式配置**（服务端载荷里的 `endTaskMode`）。
    ///
    /// 必须与 `end_task` 分开：`end_task` 为空 / `none` 既可能是「没指定」，也可能是
    /// 「显式原地」，而这两种在 [`patrol_end_task`] 里的结果完全不同（闭环兜底 vs 0）。
    #[serde(default)]
    pub end_task_explicit: bool,
    /// 这张图是否走路网（决定 5000 用 2D 栅格还是路网地图）：
    /// 来自服务端下发的地图类型（`mapType=3`），不再看航段的过渡方式
    #[serde(default)]
    pub road_network: bool,
    /// 电子围栏文件路径；空表示不带围栏
    #[serde(default)]
    pub fence_path: Option<String>,
    /// 断点续跑起点（0 基，对应业务侧 `routeData.points` 的下标）。
    ///
    /// 业务平台「从断点继续」时下发 `startIndex`：本轮**本体路径里只写这个下标之后的
    /// 航点**（之前走过的点不再执行），5009 的 `detail_index` 因此是本轮下标，
    /// 查本地动作表 / 上报平台都要加回这个偏移（见 `ActiveTask.start_index`）。
    /// `0` / 缺省 = 从起点跑。
    #[serde(default)]
    pub start_index: usize,
}

pub(super) fn default_map_type() -> u32 {
    1
}
pub(super) fn default_speed() -> f64 {
    1.2
}
pub(super) fn default_avoid() -> u32 {
    40
}

impl FlightPlan {
    /// 全局兜底速度：`speed_limit`（0 / 非法值给一个能跑的默认值，0 会让本体拒任务）
    pub fn default_speed(&self) -> f64 {
        if self.speed_limit > 0.0 {
            self.speed_limit
        } else {
            default_speed()
        }
    }

    /// 第 `index` 段（P_index → P_{index+1}）的速度：**航段速度优先**，没配才用全局兜底
    pub fn leg_speed(&self, index: usize) -> f64 {
        self.leg_speeds
            .get(index)
            .and_then(|speed| *speed)
            .filter(|speed| *speed > 0.0)
            .unwrap_or_else(|| self.default_speed())
    }

    /// 到达原始下标 `point_index` 那一段（P_{point_index-1} → P_point_index）的速度。
    ///
    /// 起点（下标 0）前面没有航段（起步位姿 → P1 不是路线的一段），用全局兜底速度。
    /// 导航模式按它切段 / 下发 `5000 kind=2` 的 `speed_limit.vx`。
    pub fn arrival_speed(&self, point_index: usize) -> f64 {
        match point_index.checked_sub(1) {
            Some(leg) => self.leg_speed(leg),
            None => self.default_speed(),
        }
    }

    /// 返航段（`returnLeg`）速度：配了用配的，没配用全局兜底
    pub fn return_speed(&self) -> f64 {
        self.return_leg_speed
            .filter(|speed| *speed > 0.0)
            .unwrap_or_else(|| self.default_speed())
    }

    /// 巡检形态（`5000 kind=4`）只有整条任务一个 `speed_limit`：有航段速度就取最慢的一段
    /// （不能拿默认速度顶上去超速跑），一段都没配才用全局兜底
    pub fn patrol_speed(&self) -> f64 {
        let slowest = self
            .leg_speeds
            .iter()
            .flatten()
            .chain(self.return_leg_speed.iter())
            .copied()
            .filter(|speed| *speed > 0.0)
            .fold(f64::INFINITY, f64::min);
        if slowest.is_finite() {
            slowest
        } else {
            self.default_speed()
        }
    }

    pub fn end_task(&self) -> EndTask {
        EndTask::parse(Some(self.end_task.as_str()))
    }

    /// 日志 / 事件里的结束动作文案。
    ///
    /// `EndTask::None` 既可能是「显式原地」也可能是「没配置」（跟随路线 → 闭环兜底），
    /// 两者的 `params.end_task` 不同，日志必须能区分，否则现场看不出到底是谁决定的。
    pub fn end_task_label(&self) -> &'static str {
        match (self.end_task(), self.end_task_explicit) {
            (EndTask::ReturnToStart, _) => "返回起点",
            (EndTask::ReturnToCharge, _) => "返回充电点",
            (EndTask::None, true) => "原地待命（任务显式配置）",
            (EndTask::None, false) => "跟随路线",
        }
    }

    /// 本体地图目录名（4013 `path` 的最后一段）。
    ///
    /// 5014 返充、4030 重定位这类接口要的都是**目录名**，不是业务地图 ID
    /// （`ROS-MAP-3@v1.0` 在本体上并不存在）。下发前 `map_path` 已被替换成本体
    /// 上报的绝对路径，取最后一段即可；没有路径时退回业务 ID 合成名。
    pub fn robot_map_dir(&self) -> String {
        let trimmed = self.map_path.trim().trim_end_matches('/');
        let last = trimmed.rsplit('/').next().unwrap_or_default();
        if last.is_empty() {
            crate::zhpro::mapping::to_map_dir_name(&self.map_id)
        } else {
            last.to_string()
        }
    }

    /// 断点续跑起点（0 基）；`None` = 下发了一个越界的起点，直接拒绝执行。
    ///
    /// 不静默夹到最后一个点：那会让「从 P5 继续」变成「又跑了一遍 P5」，
    /// 而静默从头跑会把已经巡检过的点全部重来——两种都比报错难查。
    pub fn resume_offset(&self) -> Option<usize> {
        if self.start_index == 0 {
            return Some(0);
        }
        (self.start_index < self.waypoints.len()).then_some(self.start_index)
    }

    /// 地图路径推导：优先使用显式 mapPath，否则用 `map_root/history_map/<目录名>`
    pub fn resolve_map_path(&self, map_root: &str) -> String {
        if !self.map_path.trim().is_empty() {
            return self.map_path.clone();
        }
        let dir = crate::zhpro::mapping::to_map_dir_name(&self.map_id);
        format!("{}/history_map/{dir}", map_root.trim_end_matches('/'))
    }
}

/// 执行结果
#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub success: bool,
    pub message: String,
    pub completed_points: usize,
    pub total_points: usize,
    pub skipped: usize,
}

/// 5xx 控制命令：暂停 / 恢复 / 取消
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Pause,
    Resume,
    Cancel,
}
