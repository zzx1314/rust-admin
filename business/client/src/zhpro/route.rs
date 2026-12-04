//! 航线任务执行引擎。
//!
//! 职责：把业务服务下发的任务（路线航点 + 动作 + 地图）翻译成智航 Pro 的任务，
//! 并按 5009 状态机推进、把进度回传业务服务。
//!
//! 下发形态由 **配置** 决定（`[robot] task_mode` / `--task-mode` / `ROBODOG_TASK_MODE`，
//! 见 [`DispatchMode`]），两种都保留：
//!
//! - **导航 `navigation`（默认，`5000 kind=2`）**：按「到点要做作业的航点」把路线切成若干段
//!   （[`plan_segments`]），每段下发一条带 `params.goals` 有序目标点的导航任务；
//!   到点作业（AI / 拍照 / 录像 / 播报 / 灯光 / 测温）仍由 5009 pump 驱动，
//!   段内下标由 `ActiveTask::nav_offset` 换算回原始路线下标。协议 §2.5.1.4 / §2.6.6。
//!   平台主用形态（协议有正式文档）。
//! - **巡检 `patrol`（备选，`5000 kind=4`）**：先把路线写成本体 `nav_paths/<path_id>`
//!   （`4024` 添加 / `4028` 覆盖），再下发一条巡检任务；航点、到点动作、返程全部由
//!   本体 ALG 执行，客户端只跟 `5009 patrol.*`。字段依据 2026-11-14 抓到官方 App 的
//!   真实报文（见 [`patrol_task_payload`]）——**厂商没有 kind=4 的文档**，所以只作备选。
//!
//! 共同点：暂停 = 5004；恢复 = 5006；取消 = 5002 + 等本体释放导航能力；
//! 结束动作按 `endTask` 映射（返充 5014 / 返起点 / 原地）。

use super::client::ZhProClient;
use super::protocol::*;
use super::status::TaskSnapshot;
use robodog_device_client::core::config::DispatchMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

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

/// 把「本轮要跑的点」切成若干导航任务段（导航模式 `5000 kind=2`）。
///
/// 为什么要分段：本体同一时刻**只允许一个导航任务**，而一条导航任务的目标点
/// （`params.goals`）到齐就结束了——狗不会在点上等客户端做 AI / 拍照 / 录像。
/// 所以段尾必须是「要停下来做作业」的航点（或最后一个点）；段内连续的纯导航点
/// 合并进同一条任务的 `goals` 里，按顺序一次发给本体。
///
/// 与已删除的旧实现（`58538330^`）同一套规则：常见「每点都停留 / 拍照」的巡检
/// 航线上，切出来仍是「一点一段」；纯导航点不会每点白起一条任务、白等一次 13897。
pub(crate) fn plan_segments(points: &[Waypoint]) -> Vec<std::ops::Range<usize>> {
    let mut segments = Vec::new();
    let mut start = 0_usize;
    for (index, point) in points.iter().enumerate() {
        let last = index + 1 == points.len();
        if point.has_on_point_work() || last {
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
    /// 全局速度上限 m/s
    #[serde(default = "default_speed")]
    pub speed_limit: f64,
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

fn default_map_type() -> u32 {
    1
}
fn default_speed() -> f64 {
    1.2
}
fn default_avoid() -> u32 {
    40
}

impl FlightPlan {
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
            super::mapping::to_map_dir_name(&self.map_id)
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
        let dir = super::mapping::to_map_dir_name(&self.map_id);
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

/// 本体「能力忙」错误码：`13897 resource conflict (capability busy)`
///
/// 现场含义：本体上还有一个没结束的任务（典型是被 `5004` 暂停后一直挂着的导航任务），
/// 新的 `5000` 会被直接拒。属于**可重试**的忙。
pub const CODE_CAPABILITY_BUSY: &str = "13897";

/// 本体「任务不存在」错误码：`13896 task not found`
///
/// 拿它当「代理任务已不在本体上」的判据（例如固件不认 `task_id: "current"`）。
pub const CODE_TASK_NOT_FOUND: &str = "13896";

/// 能力忙的重试次数与间隔（合计约 30s，等本体把上一个任务收尾）
pub const BUSY_RETRIES: u32 = 6;
pub const BUSY_BACKOFF: Duration = Duration::from_secs(5);

/// 建任务前 / 5002 取消后，等本体 `5009 robot.task_state` 回到 `idle` 的最长时间。
///
/// 本体同一时刻只允许一个导航任务，t 从"终态"到"能力真的释放"有几百毫秒延迟，
/// 不等就会拿到 13897。
pub const IDLE_WAIT: Duration = Duration::from_secs(15);

/// 任务被本体排进 `pending_task`（已受理、等旧任务停稳 / 释放资源）后，
/// 多久还没真正驱动底盘就判失败。
///
/// 这不是「跑得慢」：pending 期间底盘根本没被驱动（尾巴灯不会变成任务色、狗不动），
/// 而平台因为已经收到「执行中」会一直干等。60s 足够覆盖本体换任务的停稳时间，
/// 又不会让现场对着一条永远不会开始的任务等到 180s/点 的截止时间。
pub const PENDING_TIMEOUT: Duration = Duration::from_secs(60);

/// 巡检任务**已被本体受理**（`5001` 给了 `task_id`）却一直没驱动底盘，多久补一次
/// 「暂停 / 恢复」（`5004` + `5006`）。
///
/// 现场症状（2026-12）：平台派单后「定位已经收敛、手柄也能看到任务地图」，狗就是不动、
/// 尾巴灯停在**普通遥控色（蓝）**，平台只能看到「执行中 0%」；此时人工在平台上点一次
/// 「暂停」再点「继续」，本体立刻变绿起步。也就是说 `5000` 被受理了、本体却没把这条
/// 任务接上（`5009` 里要么根本没有它，要么 `stage` 停在
/// `pending` / `patrol.preparing` / `patrol.localizing` / `patrol.capturing_origin`）。
///
/// 60 s 覆盖得住本体自己的一次全量重定位（现场 30 s 上下），又不会让现场对着一条永远
/// 不会开始的任务干等到 `180 s/点` 的总超时。
pub const START_STALL_GRACE: Duration = Duration::from_secs(60);

/// 补过「暂停 / 恢复」之后又等这么久还没起步，就给出结论（不再无声挂住）。
///
/// 小于单点的总超时下界（180 s）：同一条卡住的任务要报「没开始执行」，
/// 而不是报一句假的「巡检任务超时」。
pub const START_STALL_TIMEOUT: Duration = Duration::from_secs(150);

/// 「暂停 → 恢复」之间的间隔：给本体受理 `5004` 的时间，再发 `5006`。
pub const START_NUDGE_GAP: Duration = Duration::from_millis(500);

/// 本体链路断了（`control` / `bulkdata` 任一关闭）时给平台的结论。
///
/// 断链之后**重连会换一个新的 `ZhProClient`**，还在跑的 `RouteRunner` 握着旧 client：
/// 它既收不到 `5009`（旧广播没人再写），也发不出 `5002`（旧 control 通道永久关闭）。
/// 以前这里什么都不做，一直等到 `180 s/点` 的预算用完才报「巡检任务超时」——
/// 2026-11-27 `TK-1127-22` 现场就是这样：17:14:03 遥控器抢权断链，17:18:46 平台判
/// 「超时」，而狗 17:22:23 还在跑那条任务。所以断链要**立刻失败**并说明真因。
pub const BODY_LINK_LOST: &str = "本体连接已断开（control/bulkdata 通道关闭），本轮任务已无法跟踪；\
     断链期间本体上的那条任务会在链路恢复后取消，请重新下发";

/// 巡检总超时的**估速**（m/s）。
///
/// 官方实测 `vx≈0.5`，绕障 / 让行会掉到 0.3 左右；估速宁小勿大——估大了长航段
/// 又被误判「超时」（2026-11-27 现场：181 m 航段、2 个点只给 360 s，狗差 1 秒
/// 跑完却被取消）。
pub const PATROL_EST_SPEED: f64 = 0.4;

/// 单个航点作业的固定开销（AI 识别窗口 / 拍照 / 播报 / 收尾），秒
pub const PATROL_POINT_OVERHEAD: f64 = 15.0;

/// 一轮巡检的固定开销（切导航模式 / 采起点位姿 / 写路径 / 建任务 / 终态收尾），秒
pub const PATROL_FIXED_OVERHEAD: f64 = 90.0;

/// 绕障 / 让行 / 重试的余量：按「行进 + 作业」之和的 15% 加，不按点数加
pub const PATROL_TIMEOUT_SLACK: f64 = 0.15;

/// 导航段「真的往前走了」的判据：5009 `progress`（0~100）比受理时涨这么多点。
///
/// 导航模式是**按段**下发、按段给进度的：健康的一腿几十米在 60 s 里能涨几十点，
/// 而「受理了但没驱动底盘」的现场是 `progress` 卡在 3.2% 一动不动
/// （2026-12-03 `TK-1203-30` 第 10 点）。取 3 点是给只有 1~2 个目标、进度粒度很粗的
/// 老固件留余量。
pub const NAV_MOVED_PROGRESS: f64 = 3.0;

/// 导航段「真的往前走了」的另一个判据：1315 累计里程（`mile_data`）涨这么多米。
///
/// 与 [`NAV_MOVED_PROGRESS`] 互为兜底：有些固件的 `progress` 是「到点数」口径
/// （一段只有一个目标时永远是 0），那种固件只能靠里程判断狗有没有在走。
pub const NAV_MOVED_METERS: f64 = 0.5;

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
fn timeout_message(round_points: usize, budget: Duration) -> String {
    format!(
        "巡检任务超时（本轮 {round_points} 个航点，超时预算 {}s）",
        budget.as_secs()
    )
}

/// 「导航任务超时」的文案：按**本段**目标数说。
///
/// 以前用的是整条路线剩余的点数（`total - absolute_start`），现场看到的是
/// 「本轮 13 个目标，超时预算 180s」这种自相矛盾的话——预算是按本段的 1 个目标算的。
fn nav_timeout_message(round_points: usize, budget: Duration) -> String {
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
fn nav_stall_message(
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
fn describe_ctrl_source(source: Option<i64>) -> String {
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

/// 结论里出现它 = 「本体受理了任务但底盘没被驱动」（不是跑得慢）。
///
/// 段循环拿它区分「这次失败要不要上强制手段」（重启算法服务 + 重发本段），
/// 文案本身见 [`nav_stall_message`]（现场 `grep 没驱动底盘` 能直接找到）。
const NO_DRIVE_MARKER: &str = "没驱动底盘";

pub(crate) fn is_no_drive_failure(message: &str) -> bool {
    message.contains(NO_DRIVE_MARKER)
}

/// 这次失败要不要上「重启算法服务 + 重发本段」。
///
/// 三个条件同时成立才动手：
/// - 确实是「底盘没被驱动」（跑得慢 / 定位失效 / 被取消 / 断链都不算）；
/// - 这条任务还没重启过（**一条任务只重启一次**，别把狗反复重启）；
/// - 开关 / ssh 都齐了（`[body] auto_restart`）。
fn should_restart_body(error: &str, already_restarted: bool, can_restart: bool) -> bool {
    can_restart && !already_restarted && is_no_drive_failure(error)
}

/// 「起步不动 / 拿不到完整控制权」时的强制恢复手段（现场口径 2026-12-03）。
///
/// 顺序就是强度：先 `1204`（必要时 `1302 cmd=62` 切导航模式）→ 再补一次
/// 「暂停 → 继续」→ 还不动就重启 `.1` 的 `dog_task` 并重发本段。
/// 配置见 `[body] force_control` / `[body] auto_restart`。
pub struct Recovery {
    /// 卡住时除了 `1204` 再补一发切导航模式（`1302 cmd=62`）
    pub force_control: bool,
    /// 还不动就重启算法服务并重发本段（`None` = 关掉 / 没配 ssh）
    pub restart: Option<crate::body::body_restart::RestartJob>,
    /// 重启后重载图用的 `map_root`（`plan.resolve_map_path` 要用）
    pub map_root: String,
    /// 重启后单次载图重定位等收敛的上限（计划级 `locateTimeoutSecs`）
    pub locate_timeout: Duration,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            force_control: true,
            restart: None,
            map_root: String::new(),
            locate_timeout: Duration::from_secs(60),
        }
    }
}

/// 导航段「这一段到底有没有往前走」的判据。
///
/// 只判**起步**（一次都没动），不判中途停一下（让行 / 绕障 / 等路径都可能是正常的）：
/// 三个信号任一成立就算真的在走——
/// 1. 5009 `progress` 涨够 [`NAV_MOVED_PROGRESS`] 点；
/// 2. 1315 累计里程涨够 [`NAV_MOVED_METERS`] 米；
/// 3. 5009 的到点下标前进到 **1 个以上**目标（`detail.last_arrived_goal.index >= 1`）。
///
/// 下标 0 不算：那是「第 1 个目标到达」，单目标段就是收尾那一刻；而且有的固件 /
/// 假本体把 `last_arrived_goal.index` 一开始就填成 0，拿它当「走过了」会把卡住的段
/// 直接放行。
#[derive(Debug, Default)]
struct MotionWatch {
    baseline_progress: Option<f64>,
    baseline_odometer: Option<f64>,
    moved: bool,
}

impl MotionWatch {
    /// 喂一帧信号，返回「现在能确认它真的在走吗」。
    fn observe(
        &mut self,
        progress: Option<f64>,
        odometer: Option<f64>,
        arrived_index: Option<i64>,
    ) -> bool {
        if self.moved {
            return true;
        }
        if let Some(progress) = progress {
            match self.baseline_progress {
                None => self.baseline_progress = Some(progress),
                Some(base) if progress >= base + NAV_MOVED_PROGRESS => self.moved = true,
                _ => {}
            }
        }
        if let Some(odometer) = odometer {
            match self.baseline_odometer {
                None => self.baseline_odometer = Some(odometer),
                Some(base) if odometer >= base + NAV_MOVED_METERS => self.moved = true,
                _ => {}
            }
        }
        if arrived_index.is_some_and(|index| index >= 1) {
            self.moved = true;
        }
        self.moved
    }

    fn moved(&self) -> bool {
        self.moved
    }
}

/// 5009 跟随循环的「预算时钟」：**暂停期间不计时**。
///
/// 现场背景（2026-12-02 `TK-1127-21`）：巡检员 16:05:45 点「暂停」，本体也确实停在
/// `navigation.paused`（5009 一路报「任务已暂停」），但导航段的 180 s 预算是纯墙钟
/// （`Instant::now() + budget`），暂停满 180 s 照样判「导航任务超时」→ 客户端 `5002`
/// 收尾并上报「异常」→ 平台把「已暂停 → 异常」当成一次普通失败，按航点异常策略
/// 20 s 后自动重派，狗在巡检员按着暂停的情况下又跑了起来（16:09:05 那条 `5000`）。
///
/// 暂停是**人工意图**，不是「跑得慢」，所以暂停时长必须从预算里扣掉；配套地，
/// 暂停期间也**不判**任何看门狗（起步卡住 / pending 排队 / 终点卡死 / 定位丢失），
/// 否则「起步卡住」的 5004→5006 补救会替操作员把暂停解开。
struct PauseClock {
    budget: Duration,
    deadline: tokio::time::Instant,
    paused_at: Option<tokio::time::Instant>,
    paused_total: Duration,
}

/// 暂停期间收帧的轮询粒度：不判超时，但要定期醒来看一眼是否已恢复 / 取消。
const PAUSED_POLL: Duration = Duration::from_secs(2);

impl PauseClock {
    fn new(budget: Duration) -> Self {
        Self {
            budget,
            deadline: tokio::time::Instant::now() + budget,
            paused_at: None,
            paused_total: Duration::ZERO,
        }
    }

    /// 每轮循环开头调一次。进入暂停开始计时；**恢复**时返回这一段的暂停时长，
    /// 调用方拿它把自己的看门狗起点（`accepted_at` / `pending_since` …）一起后移。
    fn sync(&mut self, paused: bool) -> Option<Duration> {
        match (paused, self.paused_at) {
            (true, None) => {
                self.paused_at = Some(tokio::time::Instant::now());
                None
            }
            (false, Some(at)) => {
                let paused_for = at.elapsed();
                self.paused_at = None;
                self.paused_total += paused_for;
                self.deadline += paused_for;
                Some(paused_for)
            }
            _ => None,
        }
    }

    fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// 本轮等 5009 的上限：暂停时换成短轮询窗口（**永不判超时**）。
    fn remaining(&self) -> Duration {
        if self.is_paused() {
            return PAUSED_POLL;
        }
        self.deadline
            .saturating_duration_since(tokio::time::Instant::now())
    }

    /// 预算是否真的用完：**暂停期间永远是 false**。
    fn expired(&self) -> bool {
        !self.is_paused() && self.remaining().is_zero()
    }
}

/// 等本体链路断开（`true` = control / bulkdata 已断，旧 client 的通道永久关闭）。
///
/// `watch` 的发送端被丢弃也算断（旧 `ZhProClient` 被回收，再也不会有人写推送）。
async fn wait_link_down(down: &mut tokio::sync::watch::Receiver<bool>) {
    if *down.borrow() {
        return;
    }
    while down.changed().await.is_ok() {
        if *down.borrow() {
            return;
        }
    }
}

/// 终态帧到「本体真的把导航能力放开」之间的容忍窗口。
///
/// 5009 的终态由算法侧给出，`dog_task` 把 `task_state` 改回 `idle` 往往晚几百毫秒
/// 到几秒。不等这个窗口就发 5002，会对每条正常结束的任务都补一刀（纯噪声，
/// 还可能把已完成的任务在本体记录里改成取消）。
pub const TERMINAL_SETTLE: Duration = Duration::from_secs(5);

/// 「只剩最后一个航点没到」持续这么久，才开始怀疑终点本身进不去。
///
/// 与 180 s/点 的总超时分开：那是「跑得慢」，这是「根本到不了」。150 s 足够覆盖
/// 一条长航段（0.5 m/s 能跑 75 m），又不至于让现场对着一条挂住的任务干等到总超时
/// （5 个点就是 15 分钟）。
pub const FINAL_POINT_STALL_WINDOW: Duration = Duration::from_secs(150);

/// 窗口内至少出现这么多次规划类故障才判「终点进不去」。
/// `4021` 是**周期性重推**（同一故障每 5s 一条，实测），所以计次数是有效的。
pub const FINAL_POINT_STALL_FAULTS: usize = 3;

/// **中途**航点「明明要去、本体却一直原地不动」的判定窗（见 [`waypoint_stall_reason`]）。
///
/// 与终点那条（[`FINAL_POINT_STALL_WINDOW`] = 150 s，只认「只剩最后一个点」）分开：
/// 中途点进不去时现场没有任何提示，只能等 180 s/点 的段预算、甚至整条任务的超时，
/// 而那期间平台的航点异常策略（`跳过继续` / `重试 N 次`）根本没有机会接管。
/// 90 s 足够放过「绕一下 / 让人先过」这类会自己好的情形（规划器每 5 s 重试一次，
/// 9 次都没成功），又不至于让人对着一条挂住的任务干等十几分钟。
///
/// ⚠️ 这个窗口是「**已经开始要求它为这个目标动**」之后的时长，不是「上次动到现在」
/// （见 [`StallWatch`]）；而且第一次满窗只让一次（记日志 + 时钟归零），
/// 第二次仍然一动不动才给结论——总等待 2 × 90 = 180 s，与老的 `180 s/点` 同量级。
pub const WAYPOINT_STALL_WINDOW: Duration = Duration::from_secs(90);

/// 窗口内至少这么多次规划类故障 + 本体**一厘米没动**才判「这个点到不了」。
pub const WAYPOINT_STALL_FAULTS: usize = 3;

/// 指向「规划不出到目标的轨迹」的故障码（全文见 `deploy/robodog-body.md` §10.8）：
///
/// - `13377` 无有效绕障轨迹，搜索失败，等待中；
/// - `13378` 无有效绕障轨迹，机器人离障碍物太近，等待中（级别1，2026-12 现场码）；
/// - `13440` 导航指令非法（常与 `13446` 成对出现）；
/// - `13446` 全局规划失败，起点/目标被障碍物占据。
///
/// `13378` 与 `13377` 是同一种「规划器拒绝出轨迹」的两个形态（都是「等待中」，每 5 s
/// 重推一次），区别只在判据落在「离障碍物太近」：**设计点位被障碍物 / 未知区占了**时
/// 现场看到的就是它（2026-12：前往下一个航点时一直刷 `code=13378, 级别=1`）。
///
/// 定位类（`13120` / `13136` / `13381`）与传感器类（`12672` / `13504`）**不算**：
/// 它们要给的是「修定位/修传感器」，报成「目标点被占」会把现场带偏。
pub const PLANNING_FAULT_CODES: [i64; 4] = [13377, 13378, 13440, 13446];

/// 定位类故障码（长直道 / 特征重复路段实测）：
/// - `13120` 定位超时 / 重定位失败；
/// - `13136` 定位与地图不匹配；
/// - `13381` 位姿跳变被丢弃。
///
/// 它们**不算**「终点被障碍占据」（见 [`PLANNING_FAULT_CODES`]），但属于「该重定位了」：
/// 平台按计划级「定位重试」预算从断点重派。
pub const LOCALIZATION_FAULT_CODES: [i64; 3] = [13120, 13136, 13381];

/// 判断「定位类失败」的故障码回看窗口（4021 周期重推，窗口取宽一点）
pub const LOCALIZATION_FAULT_WINDOW: Duration = Duration::from_secs(120);

/// 巡检途中 5009 持续报「重定位中 / 定位丢失 / 定位失败」多久判本任务已经跑不下去。
///
/// 不能只靠本体自己报错：特征重复的路段上它会一直挂着「前往 Pn」反复规划，
/// 直到 180 s/点 的总超时——现场看到的是「执行中」干等十几分钟，
/// 而平台也不知道该重定位。30s 足够过滤掉偶发的 121 抖动。
pub const LOCALIZATION_LOST_GRACE: Duration = Duration::from_secs(30);

/// 巡检任务**起步阶段**的 stage：本体在这几步里本来就在载图 / 重定位 / 采起点位姿。
///
/// 这几帧的 `121 重定位中` 是**过程**，不是故障：一次全量重定位现场就要 30 s 上下，
/// 正好等于 [`LOCALIZATION_LOST_GRACE`]，拿它算「定位失效」等于在刚收敛的那一刻把
/// 任务判异常（平台再按「定位重试」预算重派，白跑一遍）。
const PATROL_START_STAGES: [&str; 3] = [
    "patrol.preparing",
    "patrol.localizing",
    "patrol.capturing_origin",
];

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
    matches!(status, 121 | 122) || super::mapping::loc_status_fatal(status)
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
/// 抽成纯函数是为了能单测三条边界：**取消**（原文返回，不打标）/ 文案里就能看出定位
/// （直接打标）/ 只能靠回看故障码（`13120` 这种告警级，只在真的不是取消时才当证据）。
pub fn describe_terminal_failure(error: &str, fault_codes: &[i64]) -> String {
    if is_cancel_failure(error) {
        return error.to_string();
    }
    if is_localization_failure(error) {
        return format!("定位失效：{error}");
    }
    let mut codes: Vec<i64> = fault_codes
        .iter()
        .copied()
        .filter(|code| LOCALIZATION_FAULT_CODES.contains(code))
        .collect();
    if codes.is_empty() {
        return error.to_string();
    }
    codes.sort_unstable();
    codes.dedup();
    let codes: Vec<String> = codes.into_iter().map(|code| code.to_string()).collect();
    format!("定位失效：{error}（本体故障码 {}）", codes.join(" / "))
}

/// 5000 `params.speed_limit` 缺省线速度（航线没配速度时用）
const DEFAULT_SPEED_LIMIT: f64 = 1.2;

/// 路径点「等待」动作在本体侧的实现时长：**固定 2 s，协议没有秒数参数**（文档 §2.2.3.7）。
///
/// 要停更久只能重复同一个动作（`[0,0,0]` = 3 次等待），见 [`wait_task_count`]。
pub const WAIT_TASK_SECONDS: i64 = 2;

/// 单个点最多展开多少个「等待」（300 s）。
///
/// `dwell` 是平台侧可填的秒数，手滑填成 3600 会把路径撑成 1800 个动作，
/// 本体大概率直接拒载；这里封顶并告警，而不是静默发出去。
pub const MAX_WAIT_TASKS: i64 = 150;

/// 停留秒数 → 需要重复几个「等待」动作（向上取整，因为粒度是 2 s）。
///
/// `0` 表示不停留；`1~2` → 1 个（实际 2 s）；`5~6` → 3 个（实际 6 s）。
fn wait_task_count(dwell: i64) -> usize {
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
fn is_travel_stage(stage: &str) -> bool {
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
struct StallWatch {
    /// 从「要求它为这个目标动」算起的时刻
    since: tokio::time::Instant,
    /// 上一帧是不是行进阶段（行进阶段的**第一次**帧要重新起算）
    traveling: bool,
    /// 这一轮「让一让」的机会已经用掉了
    excused: bool,
}

impl StallWatch {
    fn new() -> Self {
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
    fn observe(&mut self, stage: &str, unmoved: Option<Duration>, window: Duration) {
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
    fn waiting(&self, unmoved: Option<Duration>) -> Option<Duration> {
        unmoved.map(|unmoved| unmoved.min(self.since.elapsed()))
    }

    /// 暂停恢复：暂停期间狗本来就不该动，那段时间不算「卡住」，重新起算。
    fn restart(&mut self) {
        self.since = tokio::time::Instant::now();
        self.traveling = false;
    }

    /// 第一次满窗：放过这一轮、时钟归零。返回 `true` = 这一次让掉了；
    /// `false` = 已经让过了，该给结论了。
    fn excuse(&mut self) -> bool {
        if self.excused {
            return false;
        }
        self.excused = true;
        self.since = tokio::time::Instant::now();
        true
    }
}

/// 故障码里属于「规划不出来」的那部分（排序去重，便于写进文案）。
fn planning_fault_codes(faults: &[i64]) -> Vec<i64> {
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
/// `waypointIndex` / 断点的语义都是「最近到过的航点」（见 `AGENTS.md` 里那段事故记录），
/// 所以「卡住的是哪个点」= 到过 + 1；一个点都还没到（`None` / 负值）时就是本轮起点
/// `origin`（断点续跑要按原始下标算，不能当 0）。
fn stalled_target(last_arrived: Option<i64>, origin: usize, total: usize) -> usize {
    let target = match last_arrived.filter(|index| *index >= 0) {
        Some(index) => index as usize + 1,
        None => origin,
    };
    target.min(total.saturating_sub(1))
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

/// 5000 `params.speed_limit.vz`：**角速度上限**，单位 rad/s
///
/// 取协议文档示例的 1.5。以前写死 0.0，等于告诉本体「不允许转向」，
/// 需要拐弯的航点会被规划器判为「无有效绕障轨迹，搜索失败」。
const YAW_LIMIT: f64 = 1.5;

/// 导航任务（`kind=2`）的到点容差（米 / 弧度），取协议文档示例值。
const NAV_GOAL_TOLERANCE: f64 = 0.25;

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
fn capability_busy_give_up(kind: &str, error: &str) -> String {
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
            "speed_limit": { "vx": speed_vx(plan), "vy": 0.0, "vz": YAW_LIMIT },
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
        "speed_limit": { "vx": speed_vx(plan), "vy": 0.0, "vz": YAW_LIMIT },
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
pub(crate) fn add_nav_path_payload(map_id: &str, path_id: &str, points: &[Waypoint]) -> Value {
    json!({
        "add_nav_path": [map_id, path_id, nav_path_points(points), []]
    })
}

/// `4028 modify_nav_path` 载荷：`[map_id, old_path, new_path, points, forbidden_zones]`
pub(crate) fn modify_nav_path_payload(
    map_id: &str,
    old_path: &str,
    new_path: &str,
    points: &[Waypoint],
) -> Value {
    json!({
        "modify_nav_path": [map_id, old_path, new_path, nav_path_points(points), []]
    })
}

fn nav_path_points(points: &[Waypoint]) -> Vec<Value> {
    points
        .iter()
        .map(|point| {
            let pose = point.pose();
            let (kind, tasks) = point_path_tasks(point);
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
fn point_path_tasks(point: &Waypoint) -> (u8, Vec<u8>) {
    if !point.has_on_point_work() {
        return (0, Vec::new());
    }
    let mut tasks = Vec::new();
    // 录像点必须让狗留在点上：本体只有「固定 2 s 的等待任务」，所以按
    // 「停留时长」和「录制时长」里更长的那个展开。只配了录像没配停留时，
    // 不这么做就是「到点拍张照就走」，板端只录到 1~2 秒。
    let dwell = point
        .record_seconds()
        .map(|seconds| point.dwell.max(i64::from(seconds)))
        .unwrap_or(point.dwell);
    let waits = wait_task_count(dwell);
    if waits > 0 {
        tasks.extend(std::iter::repeat_n(0, waits)); // 等待（本体每次固定 2 s）
    }
    if point.wants_photo() {
        tasks.push(1); // 拍照（调 /capture_image）
    }
    (1, tasks)
}

/// 巡检的 `map_type` 枚举：`0` = 2D 栅格、`1` = 路网（`plan.map_type` 里 `3` 才是路网）
fn patrol_map_type(plan: &FlightPlan) -> u32 {
    if plan.map_type == 3 { 1 } else { 0 }
}

/// 巡检的 `end_task` 数字枚举：`0` = 原地 / `1` = 返回起点 / `2` = 返回充电点
///
/// 闭环航线且**没显式指定**结束动作时，按「返回起点」下发（与旧 `kind=2` 的闭环语义一致）。
/// 任务里配了结束动作（载荷带 `endTaskMode`，含显式「原地」）就不再走这条兜底。
fn patrol_end_task(plan: &FlightPlan) -> u32 {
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
fn ends_at_start(plan: &FlightPlan) -> bool {
    match plan.end_task() {
        EndTask::ReturnToStart => true,
        EndTask::ReturnToCharge => false,
        EndTask::None => !plan.end_task_explicit && plan.loop_mode == "闭环",
    }
}

/// 官方 `execute_at` 用的是**本地时间字符串**（`YYYY-MM-DD HH:MM:SS`），不是毫秒时间戳
fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 航线没配速度时给一个可跑的值（0 会让本体拒任务）
fn speed_vx(plan: &FlightPlan) -> f64 {
    if plan.speed_limit > 0.0 {
        plan.speed_limit
    } else {
        DEFAULT_SPEED_LIMIT
    }
}

/// 航点执行状态机
pub struct RouteRunner {
    client: Arc<ZhProClient>,
    plan: Mutex<Option<FlightPlan>>,
    /// 当前正在执行的智航导航任务 ID
    nav_task_id: Mutex<Option<String>>,
    /// 取消标记
    cancelled: AtomicBool,
    /// 暂停标记（客户端侧作业暂停）
    paused: AtomicBool,
    /// 是否真的在跑（`run()` 进入→返回之间）
    ///
    /// 业务侧的「忙碌门禁」（下发地图 / 继续任务）只认这个标记，不认
    /// `local_runner` 槽位是否为空：槽位在任务结束（正常完成 / 取消 / 下发失败）
    /// 之后可能还残留着上一轮的 runner（2026-11-19 现场 `0202222672400230`
    /// 下发地图连续 6 次报「设备正在执行任务」的根因）。
    running: AtomicBool,
    /// 本 runner 是不是被「同一 taskCode 的新一轮下发」顶替了。
    ///
    /// 与 [`Self::cancelled`] 分开是因为两者的**对外语义完全相反**：
    /// - 取消：平台在等一个结论，必须报「任务已取消」；
    /// - 顶替：平台已经把这条任务下成新的一轮了，旧一轮再报终态就是**撞车**——
    ///   2026-11-27 `TK-1127-22` 现场 17:12:30 旧 runner 报了一条「任务已取消」，
    ///   把平台任务翻成「异常」，紧接着新一轮的「执行中」上报全被终态不可回退
    ///   的守卫丢掉，平台从 17:12 到 17:16 一条进度都没有。
    superseded: AtomicBool,
    total: Mutex<usize>,
    completed: Mutex<usize>,
    skipped: Mutex<usize>,
    /// 巡检路径名前缀（本体 `nav_paths/<前缀>-<task_code>`）
    patrol_path_prefix: Mutex<String>,
    /// 任务下发形态：巡检 `kind=4`（默认）/ 导航 `kind=2`（配置见 [`DispatchMode`]）
    mode: Mutex<DispatchMode>,
    /// 业务任务上下文（可选，`handlers/task.rs` 里装上）。
    ///
    /// 导航模式按段下发：段起点 / 是否最后一段 / 本体任务号都要在发 `5000` 前
    /// 写给 5009 pump——它才是驱动航点作业（AI / 灯光 / 录像 / 播报 / 拍照 / 测温）
    /// 的地方，没有这份映射就会把「段内第 0 个目标」当成「路线 P1」。
    active: Mutex<Option<crate::task::state::Shared<Option<crate::task::state::ActiveTask>>>>,
    /// 巡检任务返充电量阈值
    min_recharge_battery: Mutex<f64>,
    /// 本体可用电量（双电池取较低那节，%）。`None` = 未知 / 坏帧 / 过期，低电守卫不据此拒发
    battery_percent: Mutex<Option<i64>>,
    /// 本体链路监视（`true` = control / bulkdata 已断）
    ///
    /// 断链后重连会换一个新的 `ZhProClient`，本 runner 里的 `client` 就永久死了：
    /// 只能靠这个信号**立刻失败**，不能干等到 `180 s/点` 的预算用完（见 [`BODY_LINK_LOST`]）。
    body_down: tokio::sync::watch::Receiver<bool>,
    /// 起步看门狗的两个窗口：`(补暂停/恢复, 下结论)`，默认见 [`START_STALL_GRACE`] /
    /// [`START_STALL_TIMEOUT`]。联调 / 回归用例可以缩短，免得每个用例干等 60 s。
    start_watchdog: Mutex<(Duration, Duration)>,
    /// 「航点进不去」的判定窗（默认 [`WAYPOINT_STALL_WINDOW`]）。联调 / 回归用例可以缩短，
    /// 免得每个用例要干等 90 s × 2（见 [`StallWatch`]）。
    waypoint_stall_window: Mutex<Duration>,
    /// 本体状态（心跳 / 5009 快照）：**可选**，只在 `handlers/task.rs` 里装上。
    ///
    /// 有了它，`wait_body_idle` 可以拿「最近一帧 5009 说本体 idle」当依据直接过，
    /// 不必为了等下一帧白花 0.5~1s（派单链路每一段都在「等一帧」时，加起来就是现场
    /// 看到的「点了开始执行、好久才动」）。没装就退回原来的等帧行为。
    state: Mutex<Option<crate::task::state::Shared<crate::task::state::RobotState>>>,
    /// 收到 `task_dispatch` 的时刻：只用来在日志里拆「下发耗时」
    dispatch_started: Mutex<Option<std::time::Instant>>,
    /// 起步不动 / 拿不到完整控制权时的强制恢复手段（`[body] force_control` / `auto_restart`）
    recovery: Mutex<Recovery>,
}

impl RouteRunner {
    pub fn new(client: Arc<ZhProClient>) -> Self {
        let body_down = client.body_link();
        Self {
            client,
            plan: Mutex::new(None),
            nav_task_id: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            running: AtomicBool::new(false),
            superseded: AtomicBool::new(false),
            total: Mutex::new(0),
            completed: Mutex::new(0),
            skipped: Mutex::new(0),
            patrol_path_prefix: Mutex::new("平台".to_string()),
            mode: Mutex::new(DispatchMode::default()),
            active: Mutex::new(None),
            min_recharge_battery: Mutex::new(25.0),
            battery_percent: Mutex::new(None),
            body_down,
            start_watchdog: Mutex::new((START_STALL_GRACE, START_STALL_TIMEOUT)),
            waypoint_stall_window: Mutex::new(WAYPOINT_STALL_WINDOW),
            state: Mutex::new(None),
            dispatch_started: Mutex::new(None),
            recovery: Mutex::new(Recovery::default()),
        }
    }

    /// 接上强制恢复手段（`[body] force_control` / `auto_restart`）：
    /// 起步一直不动时先强制拿控制权，还不动就重启 `.1` 的 `dog_task` 并重发本段。
    pub async fn set_recovery(&self, recovery: Recovery) {
        *self.recovery.lock().await = recovery;
    }

    /// 从客户端配置组装强制恢复手段（`[body] force_control` / `auto_restart`）
    pub fn recovery_from_config(
        config: &robodog_device_client::core::config::Config,
        locate_timeout: Duration,
    ) -> Recovery {
        Recovery {
            force_control: config.body_force_control,
            restart: config
                .body_auto_restart
                .then(|| crate::body::body_restart::RestartJob::from_config(config)),
            map_root: config.map_root.clone(),
            locate_timeout,
        }
    }

    /// 是不是允许「强制重启算法服务」：开关开着 + 配了 ssh（否则只按原逻辑报错）。
    async fn can_restart_body(&self) -> bool {
        self.recovery.lock().await.restart.is_some()
    }

    /// 接上本体状态（可选）：`wait_body_idle` 据此用最近的 5009 快照短路。
    pub async fn set_state(
        &self,
        state: crate::task::state::Shared<crate::task::state::RobotState>,
    ) {
        *self.state.lock().await = Some(state);
    }

    /// 接上业务任务上下文（可选）：导航模式按段下发时，段起点 / 最后一段标记 /
    /// 本体任务号都要实时写给 5009 pump（见 [`Self::mark_active_nav`]）。
    pub async fn set_active(
        &self,
        active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>>,
    ) {
        *self.active.lock().await = Some(active);
    }

    /// 设定任务下发形态（巡检 `kind=4` / 导航 `kind=2`），由 `[robot] task_mode` 决定。
    pub async fn set_mode(&self, mode: DispatchMode) {
        *self.mode.lock().await = mode;
    }

    /// 当前下发形态
    pub async fn mode(&self) -> DispatchMode {
        *self.mode.lock().await
    }

    /// 记下「收到 task_dispatch」的时刻，收尾时在日志里给出整段下发耗时。
    pub async fn set_dispatch_started(&self, at: std::time::Instant) {
        *self.dispatch_started.lock().await = Some(at);
    }

    /// 从收到 `task_dispatch` 到现在过了多少毫秒（没记就返回 `None`）
    async fn dispatch_elapsed_ms(&self) -> Option<u128> {
        self.dispatch_started
            .lock()
            .await
            .map(|at| at.elapsed().as_millis())
    }

    /// 改「起步看门狗」的两个窗口（联调 / 回归用；现场不需要动）。
    #[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
    pub async fn set_start_watchdog(&self, grace: Duration, timeout: Duration) {
        *self.start_watchdog.lock().await = (grace, timeout);
    }

    /// 改「航点进不去」的判定窗（联调 / 回归用；现场不需要动）。
    #[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
    pub async fn set_waypoint_stall_window(&self, window: Duration) {
        *self.waypoint_stall_window.lock().await = window;
    }

    /// 本体链路是不是已经断了（断了就不要再等任何东西）
    fn body_link_lost(&self) -> bool {
        *self.body_down.borrow()
    }

    /// 本体可用电量（双电池取较低那节）。巡检下发前用它和 `min_recharge_battery` 比：
    /// 低于阈值时本体 ALG 会在起步阶段中断巡检，报的却是
    /// `origin pose unavailable for return-to-start`（因为起点位姿还没采），
    /// 现场完全看不出是电量问题，所以这里提前拦掉。
    ///
    /// ⚠️ 传 `None` 表示「读不到」（1315 坏帧 / 过期）：重连瞬间的 `power1=power2=0`
    /// 不是真的没电（见 `state::RobotState::battery_fresh`），拿它去拦会把整轮巡检误杀。
    pub async fn set_battery_percent(&self, percent: Option<i64>) {
        *self.battery_percent.lock().await = percent.filter(|value| *value > 0);
    }

    /// 巡检相关参数：本体路径名前缀、返充电量阈值
    pub async fn set_patrol_options(&self, prefix: &str, min_recharge_battery: f64) {
        *self.patrol_path_prefix.lock().await = prefix.trim().to_string();
        *self.min_recharge_battery.lock().await = min_recharge_battery.clamp(0.0, 100.0);
    }

    /// 准备执行计划：总点数 = 路线点数（巡检由本体按 `nav_paths` 里的点执行，不做闭环补点）
    ///
    /// 断点续跑：`completed` 从起点下标开始，进度条 / 「已完成 n/N」直接体现
    /// 「前 N 个点已巡检」；`total` 始终是**整条路线**的点数（不是切片后的）。
    pub async fn prepare(&self, plan: FlightPlan) {
        let total = plan.waypoints.len();
        *self.total.lock().await = total;
        *self.completed.lock().await = plan.start_index.min(total);
        *self.skipped.lock().await = 0;
        *self.plan.lock().await = Some(plan);
        self.cancelled.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.superseded.store(false, Ordering::SeqCst);
    }

    /// 被「同一 taskCode 的新一轮下发」顶替：收尾时**不许**再上报终态、
    /// 也不许再动 AI / 灯光 / 播报 / 拍照的按 `taskCode` 共享的状态——
    /// 那些现在归新一轮了。
    pub fn mark_superseded(&self) {
        self.superseded.store(true, Ordering::SeqCst);
    }

    /// 是不是已被新一轮顶替（见 [`Self::mark_superseded`]）
    pub fn is_superseded(&self) -> bool {
        self.superseded.load(Ordering::SeqCst)
    }

    pub async fn progress(&self) -> (usize, usize) {
        (*self.completed.lock().await, *self.total.lock().await)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 是否处于暂停中（对外同步任务状态用：暂停时不能继续报「执行中」）
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// 当前导航任务 ID（对外同步 5009 状态用）
    pub async fn current_nav_task(&self) -> Option<String> {
        self.nav_task_id.lock().await.clone()
    }

    /// 处理业务侧控制
    pub async fn control(&self, control: Control) -> Result<(), String> {
        match control {
            Control::Cancel => {
                self.cancelled.store(true, Ordering::SeqCst);
                let current = self.current_nav_task().await;
                if let Some(task_id) = current {
                    // 5002 只保证受理，终态以 5009 为准。
                    // 本体上已经没有这个任务（已终态 / 固件不认这个 id）时目的已达到，不报错。
                    match self
                        .client
                        .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
                        .await
                    {
                        Ok(_) => {}
                        Err(e) if is_task_not_found(&e) => {
                            warn!("取消任务时本体报 task not found，视为已收尾: {e}");
                        }
                        Err(e) => {
                            // 链路断了：这条取消没送到本体，狗会继续跑。登记进补发队列，
                            // 链路重建后由 `body::finish_relink` 补（见 [`crate::body::orphan`]）。
                            if self.body_link_lost() {
                                crate::body::orphan::remember(&task_id).await;
                                warn!("取消导航任务失败: {e}（已登记，链路恢复后补发 5002）");
                            }
                            return Err(e);
                        }
                    }
                    *self.nav_task_id.lock().await = None;
                }
                Ok(())
            }
            Control::Pause => {
                self.paused.store(true, Ordering::SeqCst);
                if let Some(task_id) = self.current_nav_task().await {
                    self.client
                        .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
                        .await?;
                }
                Ok(())
            }
            Control::Resume => {
                self.paused.store(false, Ordering::SeqCst);
                if let Some(task_id) = self.current_nav_task().await {
                    self.client
                        .call(T_TASK_RESUME, json!({ "task_id": task_id }))
                        .await?;
                }
                Ok(())
            }
        }
    }

    /// 是否真的在执行中（`run()` 期间为 true）
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 标记执行中 / 已收尾
    ///
    /// 正常由 [`RouteRunner::run`] 自己置位与复位；单独暴露是为了让业务侧的
    /// 忙碌门禁在单元测试里能构造「跑着」和「跑完了」两种状态。
    pub fn mark_running(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
    }

    /// 执行整条航线（巡检 `5000 kind=4`）
    pub async fn run(&self) -> Result<ExecutionOutcome, String> {
        // 不管从哪条分支返回（未准备 / 低电 / 超时 / 取消 / 终态失败）都必须复位，
        // 否则「设备正在执行任务」会一直挂在那里，直到客户端重启。
        self.mark_running(true);
        let outcome = self.run_prepared().await;
        self.mark_running(false);
        outcome
    }

    async fn run_prepared(&self) -> Result<ExecutionOutcome, String> {
        let plan = self
            .plan
            .lock()
            .await
            .clone()
            .ok_or_else(|| "未准备执行计划".to_string())?;
        let total = *self.total.lock().await;
        if self.mode().await.is_navigation() {
            return self.run_navigation(&plan, total).await;
        }
        self.run_patrol(&plan, total).await
    }

    /// 把当前导航段的参数写给 5009 pump（业务任务上下文还没建立时什么都不做）。
    ///
    /// `offset` 是**原始路线下标**的段起点（断点续跑已经含在里面），`final_segment`
    /// 决定这段的终态是「这一段跑完了」还是「整个业务任务结束」。发新 `5000` 前先清掉
    /// 旧的本体任务号：上一段终态帧可能还在 `recent_terminal_tasks` 里，留着会被当成
    /// 当前段的状态。
    async fn mark_active_nav(
        &self,
        plan: &FlightPlan,
        offset: i64,
        total: i64,
        final_segment: bool,
        return_trip: bool,
    ) {
        let Some(active) = self.active.lock().await.clone() else {
            return;
        };
        let mut guard = active.lock().await;
        let Some(task) = guard.as_mut() else {
            return;
        };
        if task.task_code != plan.task_code {
            return;
        }
        task.nav_mode = true;
        task.nav_offset = offset;
        task.nav_total = total.max(1);
        task.nav_final_segment = final_segment;
        task.nav_return_trip = return_trip;
        task.nav_task_id = None;
        // 新一段开始：不再「停在航点上」（见 `ActiveTask::holding_point`）
        task.holding_point = false;
    }

    /// 把新的本体任务号绑到业务任务上下文（5009 跟随的前提，见 `state::bind_nav_task`）。
    async fn bind_active_nav_task(&self, plan: &FlightPlan, task_id: &str) {
        let Some(active) = self.active.lock().await.clone() else {
            return;
        };
        let mut guard = active.lock().await;
        if let Some(task) = guard.as_mut()
            && task.task_code == plan.task_code
        {
            task.nav_task_id = Some(task_id.to_string());
        }
    }

    /// 起步卡住时补一对 `5004` → `5006`：等价现场人工在平台上点「暂停 → 继续」。
    ///
    /// 现场 2026-12 实测：`5000` 被本体受理（`5001` 给了 task_id）、定位也收敛了，
    /// 但狗就是不动、尾巴灯停在普通遥控色；手动点一次暂停再继续，本体立刻重新驱动当前任务。
    /// 两条都是 best-effort：失败只记日志，结论由 [`START_STALL_TIMEOUT`] 兜。
    async fn nudge_stalled_start(client: &ZhProClient, task_id: &str) {
        match client
            .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => debug!("起步卡住：已发 5004 暂停 {task_id}"),
            // 本体已经不认识这条任务了（已终态 / 固件不认这个 id）：继续往下走，
            // 5006 会回 13896，反正 START_STALL_TIMEOUT 会给结论。
            Err(e) => warn!("起步卡住，暂停（5004）没送出去: {e}"),
        }
        tokio::time::sleep(START_NUDGE_GAP).await;
        match client
            .call(T_TASK_RESUME, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => info!("起步卡住：已发 5006 恢复 {task_id}，等本体重新驱动底盘"),
            Err(e) => warn!("起步卡住，恢复（5006）没送出去: {e}"),
        }
    }

    /// 导航模式（`5000 kind=2`）执行整条航线：按段下发有序目标点，到点作业由 5009 pump 驱动。
    ///
    /// 与巡检的三点区别：
    /// 1. 不需要 `4024/4028`（坐标直接写在 `params.goals` 里）；
    /// 2. 一条导航任务到齐目标点就结束，所以只有「段尾」的点能停住做作业；段与段之间
    ///    由客户端在这里按停留时长压节奏（`hold_at_point`）；
    /// 3. 返程不再由本体的 `end_task` 处理：返充走 `5014`，返起点再发一段单目标导航
    ///    （`nav_return_trip` 让 pump 不把起点航点的作业重跑一遍）。
    async fn run_navigation(
        &self,
        plan: &FlightPlan,
        total: usize,
    ) -> Result<ExecutionOutcome, String> {
        // 断点续跑：只跑断点之后的航点，`offset` 是它们到原始下标的偏移。
        let Some(offset) = plan.resume_offset() else {
            return Ok(self
                .outcome(
                    false,
                    format!(
                        "断点位置 P{} 超出航点数（共 {total} 个）：请从起点重跑",
                        plan.start_index + 1
                    ),
                    total,
                )
                .await);
        };
        let points: Vec<Waypoint> = plan.waypoints.iter().skip(offset).cloned().collect();
        if points.is_empty() {
            return Ok(self.outcome(false, "航线没有航点".to_string(), total).await);
        }
        if offset > 0 {
            info!(
                "断点续跑（导航模式）：跳过前 {offset} 个航点，从 P{} 开始（本轮 {} 个点，共 {total} 个）",
                offset + 1,
                points.len()
            );
        }

        // 低电守卫 / 断链守卫与巡检完全一致（理由见 `run_patrol`）
        let threshold = *self.min_recharge_battery.lock().await;
        let battery = *self.battery_percent.lock().await;
        match low_battery_check(battery, threshold) {
            LowBattery::Reject(message) => {
                warn!("导航任务拒绝下发: {message}");
                return Ok(self.outcome(false, message, total).await);
            }
            LowBattery::Unknown => warn!(
                "导航任务 {}：本体可用电量未知（坏帧 / 过期），跳过低电守卫，\
                 由本体 min_recharge_battery 兜底",
                plan.task_code
            ),
            LowBattery::Pass => {}
        }
        if self.body_link_lost() {
            warn!("导航任务 {} 拒绝下发: 本体链路已断", plan.task_code);
            return Err(BODY_LINK_LOST.to_string());
        }

        // `4044/5000` 都在 4000~5999 非白名单区间，没控制权网关不转发。
        // 定位与导航模式由派单链路（`body::locate::ensure_localized`）先做好，
        // 这里**不再**补 `1302 cmd=62`（切模式会重置刚收敛的定位，见 `run_patrol`）。
        if let Err(e) = self.client.ensure_control().await {
            warn!("取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
        }
        self.apply_avoid_level(plan.avoid_level).await;

        let segments = plan_segments(&points);
        // 结束后是不是要回起点（显式「返回起点」或闭环兜底）。
        // ⚠️ 不管要不要返程，**路线各段的终态都不是业务终态**：段尾航点还要按
        // dwell / recordSeconds 停住做作业（AI / 拍照 / 录像 / 播报 / 灯光 / 测温），
        // 提前当终态处理会把它们当场收掉。业务终态统一由 runner 收尾上报
        // （handler 里 `report_progress(已完成/异常)` + `finish_*` 收口）；
        // 只有返程段（`navigate_back_to_start`）才标 `final=true`。
        let return_to_start = ends_at_start(plan);
        info!(
            "航线执行计划（导航模式 5000 kind=2）: {} 个航点 → {} 段导航任务\
             （本体同一时刻只允许一个导航任务）{}",
            points.len(),
            segments.len(),
            if return_to_start {
                "，结束后返回起点"
            } else {
                ""
            }
        );
        // 先标成导航模式：第一段的 5000 之前 pump 就可能收到帧
        self.mark_active_nav(plan, offset as i64, total as i64, false, false)
            .await;

        for (seg_index, range) in segments.iter().enumerate() {
            self.wait_while_paused().await;
            if self.is_cancelled() {
                return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
            }
            if self.body_link_lost() {
                return Err(BODY_LINK_LOST.to_string());
            }
            let seg_points = &points[range.clone()];
            let absolute_start = offset + range.start;
            // 进入本段的那条腿（上一个航点 → 本段第一个目标）：段预算要算它，但
            // **不能**算它的作业（那个点的停留 / 拍照 / AI 已经在上一段做完了）。
            // 不传的话「一段一个目标」永远只拿到 180 s 的下界，见
            // [`patrol_timeout_secs_from`]。
            let entry = absolute_start
                .checked_sub(1)
                .and_then(|index| plan.waypoints.get(index));
            // 派单链路已经 `ensure_localized`（「这张图 + 100」）才走到这里：
            // 再让本体载一次图白花 10~30s、还会重置位姿，所以 `need_locate=false`。
            // `final_segment=false`：路线段的终态只代表「这一段跑完了」，后面还有段尾作业，
            // 或者还要返程。
            self.mark_active_nav(plan, absolute_start as i64, total as i64, false, false)
                .await;
            info!(
                "执行导航段 {}/{}: 第 {}-{} 点（{} 个目标，need_locate=false）",
                seg_index + 1,
                segments.len(),
                range.start + offset + 1,
                range.end + offset,
                seg_points.len(),
            );
            // 段与段之间本体会把控制权交回 APP（`ctrl_source` 3 → 1）。下一个 5000 到
            // 之前如果还没回到「本体内部任务」，底盘就不会执行算法指令，任务会一直停在
            // `navigating` 上不动（2026-12-03 `TK-1203-30` 第 10 点就是这样）。所以每段
            // 下发前先把控制权对齐一次（本地标记失效时重发 `1204`）。
            //
            // 「底盘一直不动」→ 强制恢复阶梯（现场口径 2026-12-03）：
            // ① 段内看门狗已经补过「强制拿控制权 + 暂停→继续」；
            // ② 还不动 → 在这里重启 `.1` 的 `dog_task`、重新载图，然后**重发本段**；
            // ③ 一条任务只重启一次，再不动就按原逻辑报错（不把狗反复重启）。
            let mut body_restarted = false;
            let result = loop {
                self.ensure_segment_control().await;
                match self
                    .run_navigation_segment(plan, entry, seg_points, absolute_start, total)
                    .await
                {
                    Ok(()) => break Ok(()),
                    Err(e) => {
                        let can_restart = self.can_restart_body().await;
                        if !should_restart_body(&e, body_restarted, can_restart) {
                            break Err(e);
                        }
                        body_restarted = true;
                        warn!(
                            "导航段 {}/{} 起步一直不动，按现场口径上强制手段：重启算法服务后重发本段\
                             （{e}）",
                            seg_index + 1,
                            segments.len()
                        );
                        self.abort_task().await;
                        if self.is_cancelled() {
                            return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                        }
                        match self.restart_body_and_wait(plan).await {
                            Ok(note) => {
                                info!("强制恢复完成（{note}），重发本段");
                                continue;
                            }
                            Err(e2) => {
                                break Err(format!("{e}；自动重启算法服务也失败：{e2}"));
                            }
                        }
                    }
                }
            };
            match result {
                Ok(()) => {
                    *self.completed.lock().await = offset + range.end;
                    if self.is_cancelled() {
                        return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                    }
                    // 段尾有作业：狗已停在点上（导航任务结束），按停留 / 录像时长
                    // 压住节奏；pump 在这段时间里跑 AI / 拍照 / 录像 / 播报 / 灯光 / 测温。
                    // 下一段一开（`navigation.navigating`）或 runner 收尾时才收口。
                    if let Some(last) = seg_points.last() {
                        self.hold_at_point(last).await;
                        if self.is_cancelled() {
                            return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                        }
                    }
                }
                Err(e) => {
                    self.abort_task().await;
                    if self.is_cancelled() {
                        return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
                    }
                    let failed = seg_points.last();
                    let name = failed.map(|point| point.name.as_str()).unwrap_or("");
                    // 位置写 **P{n}**（1 基原始下标，与路线编辑器 / 平台告警同一口径）：
                    // 航点名不跟着增删点重编号，只写名字时现场会把「第 2 个点」读成别的点
                    // （2026-12-04 `TK-1203-29`：三个点叫新航点 2 / 新航点 3 / 新航点 3）。
                    let failed_no = range.end + offset;
                    return Ok(self
                        .outcome(
                            false,
                            format!(
                                "航点 P{failed_no}「{name}」执行失败: {e}（导航模式 5000 kind=2，\
                                 第 {}/{} 点起 {} 个目标）",
                                range.start + offset + 1,
                                total,
                                seg_points.len()
                            ),
                            total,
                        )
                        .await);
                }
            }
        }

        if self.is_cancelled() {
            return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
        }

        // 结束动作：导航模式没有本体的 `end_task`，返程由客户端再发一段导航任务。
        match plan.end_task() {
            EndTask::ReturnToCharge => {
                info!("航线结束（导航模式），返回充电点");
                // 5014 的 `map_id` 是本体目录名，不是业务地图 ID
                if let Err(e) = self
                    .client
                    .call(
                        T_RETURN_TO_CHARGE,
                        json!({ "map_id": plan.robot_map_dir() }),
                    )
                    .await
                {
                    warn!("返回充电点失败: {e}");
                }
            }
            EndTask::ReturnToStart => {
                self.navigate_back_to_start(plan, &plan.waypoints, total)
                    .await?;
            }
            // 闭环且没有显式结束动作：与巡检 `end_task=1` 的兑底一致，回起点。
            EndTask::None if return_to_start => {
                self.navigate_back_to_start(plan, &plan.waypoints, total)
                    .await?;
            }
            EndTask::None => info!("航线结束（导航模式），原地待命"),
        }

        *self.nav_task_id.lock().await = None;
        Ok(self
            .outcome(true, "巡检完成（导航模式）".to_string(), total)
            .await)
    }

    /// 返起点：再发一段单目标导航任务。
    ///
    /// 进度/上报仍按「最后一个航点」算（`nav_total` 做分母），并打上 `nav_return_trip`：
    /// 位姿、里程都还在，但**不能再跑一遍起点航点的作业**（AI / 拍照 / 录像 / 播报 /
    /// 灯光 / 测温）——巡检路线返程也一样不重跑作业。
    async fn navigate_back_to_start(
        &self,
        plan: &FlightPlan,
        route_points: &[Waypoint],
        total: usize,
    ) -> Result<(), String> {
        let Some(first) = route_points.first().cloned() else {
            return Ok(());
        };
        info!("航线结束（导航模式），返回起点 {}", first.name);
        let last_index = (total.saturating_sub(1)) as i64;
        self.mark_active_nav(plan, last_index, total as i64, true, true)
            .await;
        match self
            .run_navigation_segment(
                plan,
                route_points.last(),
                std::slice::from_ref(&first),
                // 返程段按**最后一个航点**算起（不是 `offset`）：进度早就是 `total`，
                // 回到起点再改一次没意义；更重要的是「航点 P{n} 进不去」那条判定
                // （[`waypoint_stall_reason`]）不能在返程上开火：平台那边
                // `resume_index` 已空、`is_return_stage` 也不套航点策略，
                // 报出来只会给现场一句「「跳过继续」会从 P…接着跑」的误导文案。
                total.saturating_sub(1),
                total,
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                self.abort_task().await;
                // 返程失败不改任务结论：航点都跑完了，只是没回起点（与巡检
                // `end_task=1` 失败一致），只记日志、留给平台看进度。
                warn!("返回起点失败（不影响已完成航点的结论）: {e}");
                Ok(())
            }
        }
    }

    /// 段尾停留：把「停留时长」与「录像时长」里更长的那个等完（与巡检路径点的
    /// `tasks` 展开同一口径：`dwell` 与 `recordSeconds` 取大）。
    async fn hold_at_point(&self, point: &Waypoint) {
        let dwell = point.dwell.max(0) as u64;
        let record = point.record_seconds().map(u64::from).unwrap_or(0);
        let hold = dwell.max(record);
        if hold == 0 {
            return;
        }
        info!(
            "导航段尾 {}：停留 {}s（dwell={dwell}s，录像={record}s），到点作业在这一段里完成",
            point.name, hold
        );
        self.sleep_checked(Duration::from_secs(hold)).await;
    }

    /// 下发一段导航任务（`5000 kind=2`）并跟到终态。
    ///
    /// `entry` 是「本段从哪个航点出发」（只参与预算里程，见 [`patrol_timeout_secs_from`]），
    /// `absolute_start` 是本段第一个目标点对应的**原始路线下标**（进度用），
    /// `total` 是整条路线的点数。
    async fn run_navigation_segment(
        &self,
        plan: &FlightPlan,
        entry: Option<&Waypoint>,
        points: &[Waypoint],
        absolute_start: usize,
        total: usize,
    ) -> Result<(), String> {
        let data = navigation_task_payload(plan, points, false);
        debug!(
            "5000 kind=2 载荷（第 {} 点起 {} 个目标，路线共 {total} 个）: {data}",
            absolute_start + 1,
            points.len()
        );
        let round_points = points.len().max(1);
        let budget = Duration::from_secs(patrol_timeout_secs_from(
            entry,
            points,
            speed_vx(plan),
            round_points,
        ));
        debug!(
            "导航段超时预算 {}s（{} 个目标，含进入本段的那条腿）",
            budget.as_secs(),
            round_points
        );
        let mut busy_waits = 0_u32;
        loop {
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            if self.body_link_lost() {
                return Err(BODY_LINK_LOST.to_string());
            }
            self.wait_body_idle(IDLE_WAIT).await;
            let error = match self
                .create_navigation_task(plan, &data, absolute_start, total, round_points, budget)
                .await
            {
                Ok(()) => return Ok(()),
                Err(e) => e,
            };
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            self.abort_task().await;
            if is_capability_busy(&error) {
                busy_waits += 1;
                if busy_waits > BUSY_RETRIES {
                    return Err(capability_busy_give_up("导航任务", &error));
                }
                warn!(
                    "本体能力忙（13897），{}s 后重试 {busy_waits}/{BUSY_RETRIES}",
                    BUSY_BACKOFF.as_secs()
                );
                tokio::time::sleep(BUSY_BACKOFF).await;
                // 与巡检同理：第一次只补控制权（切模式会重置刚收敛的定位），
                // 连续 2 次以上才怀疑本体停在通用模式。
                if busy_waits == 1 {
                    if let Err(e) = self.client.ensure_control().await {
                        warn!("重试前取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
                    }
                } else if let Err(e) = super::teleop::enter_navigation_mode(&self.client).await {
                    warn!("连续能力忙，重试前切导航模式失败: {e}");
                }
                continue;
            }
            return Err(format!(
                "导航任务失败: {error}（map={} 目标 {} 个，第 {} 点起）",
                plan.robot_map_dir(),
                points.len(),
                absolute_start + 1
            ));
        }
    }

    /// 下发一次 `5000 kind=2` 并跟到终态。
    ///
    /// 进度取 `5009 detail.last_arrived_goal.index`（段内 0 基，加回段起点才是路线下标）；
    /// 导航的终态只是「这一段跑完了」，业务任务是否结束由外层继续发下一段决定。
    async fn create_navigation_task(
        &self,
        plan: &FlightPlan,
        data: &Value,
        absolute_start: usize,
        total: usize,
        round_points: usize,
        budget: Duration,
    ) -> Result<(), String> {
        let mut rx = self.client.subscribe();
        let reply = self.client.call(T_TASK_CREATE, data.clone()).await?;
        debug!("5001 应答（导航）: {reply}");
        let task_id = reply
            .get("task_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if task_id.is_empty() {
            return Err("导航任务未返回 task_id".to_string());
        }
        *self.nav_task_id.lock().await = Some(task_id.clone());
        // 5009 跟随（航点作业 / 段终态判定）要先有本体任务号
        self.bind_active_nav_task(plan, &task_id).await;
        info!(
            "导航任务已受理: {task_id}（第 {} 点起，路线共 {total} 个航点）",
            absolute_start + 1
        );
        if let Some(elapsed) = self.dispatch_elapsed_ms().await {
            info!(
                "任务下发耗时：收到 task_dispatch → 本体受理 5000 共 {elapsed}ms（含等本体空闲）"
            );
        }

        // 暂停期间不计入超时预算（见 [`PauseClock`]）。
        let mut clock = PauseClock::new(budget);
        let mut accepted_at = tokio::time::Instant::now();
        let mut started = false;
        // 「本体到底有没有往前走」：只判**起步**（一次都没动），不判中途停一下。
        // 基线里程在这里取（不是第一帧）：5001 受理到第一帧 5009 之间狗已经在走的不算卡。
        let mut motion = MotionWatch {
            baseline_odometer: self.body_odometer().await,
            ..Default::default()
        };
        let mut nudged = false;
        // 给「没驱动底盘」的结论留证据（超时那一刻已经拿不到 frame 了）
        let mut seen_lifecycle = String::new();
        let mut seen_stage = String::new();
        let mut seen_progress: Option<f64> = None;
        let (stall_grace, stall_timeout) = *self.start_watchdog.lock().await;
        // 「航点进不去」的判定窗 + 时钟（基线是本段开始要求它动，不是「上一次动」）
        let stall_window = *self.waypoint_stall_window.lock().await;
        let mut stall = StallWatch::new();
        let mut gate = super::status::SeqGate::default();
        loop {
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            if let Some(paused_for) = clock.sync(self.is_paused()) {
                accepted_at += paused_for;
                // 暂停期间狗本来就不该动，别把这段算进「这个点进不去」（[`StallWatch`]）
                stall.restart();
                info!(
                    "导航段暂停 {}s（累计 {}s，本轮预算 {}s）不计入超时，恢复后继续跟 5009",
                    paused_for.as_secs(),
                    clock.paused_total.as_secs(),
                    clock.budget.as_secs()
                );
            }
            if clock.expired() {
                // 一次都没往前走：这不是「跑得慢」（几百米的段也不会一厘米不动），
                // 而是底盘没被驱动。文案必须说清，否则现场只能看到一句「超时」。
                if !motion.moved() {
                    let (ctrl_source, robot_mode) = self.body_control().await;
                    return Err(nav_stall_message(
                        round_points,
                        budget,
                        &seen_lifecycle,
                        &seen_stage,
                        seen_progress,
                        ctrl_source,
                        robot_mode.as_deref(),
                    ));
                }
                return Err(nav_timeout_message(round_points, budget));
            }
            let remaining = clock.remaining();
            let mut down = self.body_down.clone();
            let env = tokio::select! {
                () = wait_link_down(&mut down) => return Err(BODY_LINK_LOST.to_string()),
                result = tokio::time::timeout(remaining, rx.recv()) => match result {
                    Ok(Ok(env)) => env,
                    Ok(Err(_)) => return Err("推送通道关闭".to_string()),
                    // 暂停时用的是短轮询窗口，到点先回循环看是不是已经恢复 / 超时
                    Err(_) => continue,
                },
            };
            if env.head.msg_type != T_TASK_STATUS {
                continue;
            }
            let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
                continue;
            };
            let gate_result = gate.accept(&frame);
            if !gate_result.accepted {
                continue;
            }
            if gate_result.boot_changed {
                return Err("算法节点重启（boot_id 变化），本体任务已失效".to_string());
            }
            let Some(task) = frame.task_for(&task_id) else {
                continue;
            };
            // 到达**本段最后一个目标**：狗要在这点上做作业（`hold_at_point`）。
            // 接下来本体还会发 `navigation.settling` / `navigation.navigating` / 段终态，
            // 但那串 `navigating` 是段任务收尾、**狗没走**——告诉 5009 pump 别把点级
            // AI 窗口当成「已离开航点」，也别在停留期间把航段窗口打开
            // （2026-12-02 `TK-1202-28` 17:49：点窗开了 3 秒就被收）。
            if task.stage == "navigation.goal_arrived"
                && task
                    .detail_index
                    .is_some_and(|index| index >= 0 && index as usize + 1 >= round_points)
                && let Some(active) = self.active.lock().await.clone()
            {
                let mut guard = active.lock().await;
                if let Some(active) = guard.as_mut()
                    && active.task_code == plan.task_code
                {
                    active.holding_point = true;
                }
            }
            seen_lifecycle = task.lifecycle.clone();
            seen_stage = task.stage.clone();
            if task.progress.is_some() {
                seen_progress = task.progress;
            }
            // 「真的在走」的判据是 progress / 里程 / 到点下标，不是阶段串：
            // 本体受理后第一帧就是 `lifecycle=running stage=navigation.navigating`，
            // 拿它当「已起步」就什么都看不出来（见 [`MotionWatch`]）。
            let moved =
                motion.observe(task.progress, self.body_odometer().await, task.detail_index);
            // 起步看门狗（精简版）：已受理但一直停在排队 / 载图定位，就当场给结论，
            // 不要对着一条没开始的任务等到 180s/点 的段预算用完（巡检那边会补
            // 5004→5006，导航段干脆直接报，减少与本体状态机的互相干扰）。
            let starting = task.lifecycle == "pending" || task.stage == "navigation.localizing";
            if starting && !started {
                // 暂停期间不判「受理了没开始」：狗本来就不该动
                if !clock.is_paused() {
                    let waited = accepted_at.elapsed();
                    if waited >= START_STALL_TIMEOUT {
                        return Err(format!(
                            "本体受理了导航任务但 {}s 都没开始执行（lifecycle={} stage={} \
                             task_state={}）：确认本体不在通用（手动）模式、没有残留任务/遥控器抢权",
                            waited.as_secs(),
                            task.lifecycle,
                            task.stage,
                            frame.robot_task_state
                        ));
                    }
                }
            } else if !starting && !started {
                started = true;
                info!(
                    "导航段起步：本体开始执行（{}，受理后 {}ms）",
                    task.stage,
                    accepted_at.elapsed().as_millis()
                );
            }
            // 「受理了、5009 也说在跑，但底盘不动」：现场 2026-12-03 `TK-1203-30`
            // 第 10 点，本体停在 remote 模式、`ctrl_source=1`（APP/平板），nav2 的
            // cmd_vel 全被丢掉，狗在 P9 上一厘米没动，而客户端只能等满 180s 报「超时」。
            // 现在 grace 内一点没动 → 先对齐控制权、再补一次「暂停 → 继续」（现场人工
            // 验证过的解法）；还不动就当场给结论（文案带 ctrl_source / 模式 / progress）。
            //
            // 只在 `ctrl_source` **已知且不是 3**（3 = 本体内部任务，正常）时才判：
            // 那种固件上 `progress` 可能是「到点数」口径，一段一个目标时永远是 0，
            // 拿它判死会把健康任务错杀。
            if !starting && !moved && !task.is_terminal() && !clock.is_paused() {
                let (ctrl_source, robot_mode) = self.body_control().await;
                if ctrl_source.is_some_and(|source| source != 3) {
                    let waited = accepted_at.elapsed();
                    if waited >= stall_timeout {
                        return Err(nav_stall_message(
                            round_points,
                            budget,
                            &task.lifecycle,
                            &task.stage,
                            task.progress,
                            ctrl_source,
                            robot_mode.as_deref(),
                        ));
                    }
                    if !nudged && waited >= stall_grace {
                        nudged = true;
                        warn!(
                            "导航段起步卡住：{}s 内底盘一点没动（lifecycle={} stage={} \
                             progress={:?} {} 模式={:?}）：强制拿控制权，再补一次「暂停 → 继续」",
                            waited.as_secs(),
                            task.lifecycle,
                            task.stage,
                            task.progress,
                            describe_ctrl_source(ctrl_source),
                            robot_mode
                        );
                        self.force_take_control().await;
                        Self::nudge_stalled_start(&self.client, &task_id).await;
                    }
                }
            }
            if let Some(index) = task.detail_index.filter(|index| *index >= 0) {
                let done = absolute_start.saturating_add(index as usize + 1);
                let mut completed = self.completed.lock().await;
                if done > *completed && done <= total {
                    *completed = done;
                }
            }
            // 目标点被障碍物占了：本体停在原地反复报规划失败
            // （`13378 无有效绕障轨迹，机器人离障碍物太近，等待中` 就是它）。
            // 以前只能等段预算跑完再报一句「导航任务超时」，配了「跳过继续」的现场
            // 就只能看着狗干等（见 [`waypoint_stall_reason`]）。
            // 时钟基线是「本段开始要求它动」，而不是「上一次动」（见 [`StallWatch`]）。
            let unmoved = self.body_unmoved_for().await;
            stall.observe(&task.stage, unmoved, stall_window);
            if !clock.is_paused()
                && !task.is_terminal()
                && let Some(stalled_for) = stall.waiting(unmoved)
                && stalled_for >= stall_window
            {
                // 本段内已到达的最后一个目标（段内 0 基）→ 原始下标；一个都没到就是段起点。
                // ⚠ 有的固件（假本体也是）段首就把 `last_arrived_goal.index` 填成 0，
                // 那会把「往 P2 走」报成 P3；这里再按本段的目标范围卡一下。
                let absolute = task
                    .detail_index
                    .filter(|index| *index >= 0)
                    .map(|index| absolute_start as i64 + index);
                let seg_last = absolute_start.saturating_add(round_points.saturating_sub(1));
                let target = stalled_target(absolute, absolute_start, total).min(seg_last);
                let faults = self.client.recent_fault_codes(stalled_for).await;
                if let Some(reason) =
                    waypoint_stall_reason(target, total, stall_window, stalled_for, &faults)
                {
                    // 第一次满窗先让一次：挡住路的往往是人 / 临时堆物，一会儿就走。
                    // 直接报「进不去」会让平台把整个航点的作业跳掉（2026-12-04 现场）。
                    if stall.excuse() {
                        warn!(
                            "导航段（第 {} 点起）：P{} 已经 {}s 没动、期间 {} 次规划失败，\
                             先给障碍物让开的机会（再等 {}s 才给「进不去」的结论）",
                            absolute_start + 1,
                            target + 1,
                            stalled_for.as_secs(),
                            faults.len(),
                            stall_window.as_secs()
                        );
                        continue;
                    }
                    warn!(
                        "导航段（第 {} 点起）判定航点 P{} 到不了: {reason}",
                        absolute_start + 1,
                        target + 1
                    );
                    return Err(reason);
                }
            }
            if task.is_terminal() {
                let result = terminal_result(task);
                let result = match result {
                    Err(error) if is_cancel_failure(&error) => Err(error),
                    Err(error) if is_localization_failure(&error) => {
                        Err(format!("定位失效：{error}"))
                    }
                    Err(error) => {
                        let faults = self
                            .client
                            .recent_fault_codes(LOCALIZATION_FAULT_WINDOW)
                            .await;
                        Err(describe_terminal_failure(&error, &faults))
                    }
                    ok => ok,
                };
                if result.is_ok() {
                    *self.nav_task_id.lock().await = None;
                }
                return result;
            }
        }
    }

    /// 暂停时原地等（业务侧点「暂停」= 客户端作业暂停 + 5004 暂停本体任务）
    async fn wait_while_paused(&self) {
        while self.paused.load(Ordering::SeqCst) && !self.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// 分片 sleep：取消后尽快退出（不要睡满 300 s 的录像/停留）
    async fn sleep_checked(&self, duration: Duration) {
        let deadline = tokio::time::Instant::now() + duration;
        while tokio::time::Instant::now() < deadline && !self.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// 巡检模式（`5000 kind=4`，与官方 App 一致）执行整条航线。
    ///
    /// 流程：切导航模式 → 设避障等级 → **把路线写成本体路径**（`4024`，已存在则 `4028`）
    /// → 下发一条巡检任务 → 跟 `5009 patrol.*` 到终态。
    /// 到点动作（停留/拍照）与返程都由本体 ALG 执行，客户端不再逐点作业。
    async fn run_patrol(
        &self,
        plan: &FlightPlan,
        total: usize,
    ) -> Result<ExecutionOutcome, String> {
        // 巡检只用原始航点：闭环/返程由 `end_task` 让本体处理，不再补回首点。
        //
        // 断点续跑：**只把断点之后的航点写进本体路径**（之前走过的点不再执行）。
        // `offset` 是本轮下标 → 原始下标的偏移，进度上报 / 终点卡死判定都要加回去。
        let Some(offset) = plan.resume_offset() else {
            return Ok(self
                .outcome(
                    false,
                    format!(
                        "断点位置 P{} 超出航点数（共 {total} 个）：请从起点重跑",
                        plan.start_index + 1
                    ),
                    total,
                )
                .await);
        };
        let points: Vec<Waypoint> = plan.waypoints.iter().skip(offset).cloned().collect();
        if points.is_empty() {
            return Ok(self.outcome(false, "航线没有航点".to_string(), total).await);
        }
        if offset > 0 {
            info!(
                "断点续跑：跳过前 {offset} 个航点，从 P{} 开始（本体路径只写 {} 个点，共 {total} 个）",
                offset + 1,
                points.len()
            );
        }
        let map_id = plan.robot_map_dir();
        let path_id = format!(
            "{}-{}",
            self.patrol_path_prefix.lock().await.as_str(),
            plan.task_code
        );
        let min_battery = *self.min_recharge_battery.lock().await;

        // 0) 低电守卫：本体 ALG 的 `min_recharge_battery` 语义是「低于阈值就中断巡检回起点」，
        //    如果**起步时**就已经不高于阈值，它会先中断、再因为还没采到起点位姿而报
        //    `origin pose unavailable for return-to-start`——现场完全看不出是电量问题。
        //    这里提前拦掉，给一句人能看懂的话。
        //    ⚠️ 只认**可信**读数：坏帧 / 过期（`None`）不拦，交给本体兜底。
        let threshold = *self.min_recharge_battery.lock().await;
        let battery = *self.battery_percent.lock().await;
        match low_battery_check(battery, threshold) {
            LowBattery::Reject(message) => {
                warn!("巡检任务拒绝下发: {message}");
                return Ok(self.outcome(false, message, total).await);
            }
            LowBattery::Unknown => warn!(
                "巡检任务 {}：本体可用电量未知（坏帧 / 过期），跳过低电守卫，\
                 由本体 min_recharge_battery 兜底",
                plan.task_code
            ),
            LowBattery::Pass => {}
        }

        // 0) 链路已经死了就别装下发：断链后重连会换新的 `ZhProClient`，本 runner 的
        //    通道永久关闭（收不到 5009、发不出 5002）。再往下走只能等到预算用完，
        //    报一句假的「巡检任务超时」——见 [`BODY_LINK_LOST`]。
        if self.body_link_lost() {
            warn!("巡检任务 {} 拒绝下发: 本体链路已断", plan.task_code);
            return Err(BODY_LINK_LOST.to_string());
        }

        // 1) 控制权：4044/5000 都在 4000~5999 非白名单区间，没控制权网关不转发。
        //
        // ⛔ **这里不许再发 `1302 cmd=62`（切导航模式）**。派单链路已经在
        // `handlers/task.rs` 的定位守卫**之前**切过一次（官方顺序：`1204` →
        // `1302 cmd=62` → 选图定位 → 建任务，见 `business/README.md`「定位与「机器狗
        // 不在图上」」），而**切模式会把已经收敛的定位上下文重置掉**。以前在 4030
        // 收敛之后、4024/5000 之前又补了一次 cmd=62，现场表现就是：
        // 「下发后 5 s 内定位准确一次 → 1~2 s 后位姿飘走 → 再过半分钟才重新收敛、
        // 狗才开始动」——那半分钟就是被自己重置出来的全量重定位。
        // `ensure_control` 是幂等的（已持有直接返回），只补 1204 的缺失（网关会丢 5000）。
        if let Err(e) = self.client.ensure_control().await {
            warn!("取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
        }
        // 1) 避障等级：导航每次回到 STANDBY 会恢复为 40，任务启动后必须重设
        let stage = std::time::Instant::now();
        self.apply_avoid_level(plan.avoid_level).await;
        let avoid_ms = stage.elapsed().as_millis();

        // 2) 把航线写成本体路径（巡检任务的航点/动作全在路径文件里）
        let stage = std::time::Instant::now();
        self.ensure_nav_path(&map_id, &path_id, &points).await?;
        let path_ms = stage.elapsed().as_millis();
        if let Some(elapsed) = self.dispatch_elapsed_ms().await {
            // 现场「点了开始执行到狗动起来」的时间线：这一行给「收到任务 → 路径就绪」
            info!(
                "任务 {} 下发前置就绪：收到 task_dispatch 后 {elapsed}ms（避障等级 {avoid_ms}ms，写本体路径 {path_ms}ms）",
                plan.task_code
            );
        }

        // 3) 下发巡检任务并跟到终态（能力忙按 §13897 退避重试）
        let data = patrol_task_payload(plan, &map_id, &path_id, min_battery);
        debug!(
            "5000 kind=4 载荷（{total} 个航点，本轮 {} 个）: {data}",
            points.len()
        );
        let mut busy_waits = 0_u32;
        // 本轮超时预算：`180 s/点` 是**下界**，长航段按几何估出来的时间会把它顶上去
        // （见 [`patrol_timeout_secs`]）。不按几何算的话，一条 181 m 的航段就吃掉
        // 2 个点的全部预算，狗差 1 秒跑完也会被判「超时」。
        let round_points = total.saturating_sub(offset).max(1);
        let budget =
            Duration::from_secs(patrol_timeout_secs(&points, speed_vx(plan), round_points));
        info!(
            "巡检超时预算: {}s（本轮 {round_points} 个航点，总里程 {:.0} m，估速 {PATROL_EST_SPEED} m/s）",
            budget.as_secs(),
            route_length(&points)
        );
        loop {
            if self.is_cancelled() {
                return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
            }
            if self.body_link_lost() {
                return Err(BODY_LINK_LOST.to_string());
            }
            let stage = std::time::Instant::now();
            self.wait_body_idle(IDLE_WAIT).await;
            let idle_ms = stage.elapsed().as_millis();
            if let Some(elapsed) = self.dispatch_elapsed_ms().await {
                debug!(
                    "任务 {} 等本体空闲 {idle_ms}ms（到发 5000 前共 {elapsed}ms）",
                    plan.task_code
                );
            }
            let error = match self.create_patrol_task(&data, total, offset, budget).await {
                Ok(()) => {
                    info!(
                        "巡检任务完成: {path_id}（{total} 个航点，本轮从 P{} 开始）",
                        offset + 1
                    );
                    return Ok(self.outcome(true, "巡检完成".to_string(), total).await);
                }
                Err(e) => e,
            };
            if self.is_cancelled() {
                return Ok(self.outcome(false, "任务已取消".to_string(), total).await);
            }
            self.abort_task().await;
            if is_capability_busy(&error) {
                busy_waits += 1;
                if busy_waits > BUSY_RETRIES {
                    return Ok(self
                        .outcome(false, capability_busy_give_up("巡检任务", &error), total)
                        .await);
                }
                warn!(
                    "本体能力忙（13897），{}s 后重试 {busy_waits}/{BUSY_RETRIES}",
                    BUSY_BACKOFF.as_secs()
                );
                tokio::time::sleep(BUSY_BACKOFF).await;
                // ⛔ 第一次 13897 **不许**补 `1302 cmd=62`。
                //
                // 2026-12-01 `TK-1201-24` 现场：`4030` 刚在 11:46:05 收敛到
                // `100`，11:46:06 的 `5000` 被回 13897（本体上一轮刚收尾，导航能力
                // 还没释放）；重试前补的那发 cmd=62 在 11:46:11 把刚收敛的定位
                // 又重置成 `0`，11:46:12→11:46:31 白做一次全量重定位，狗 11:46:33
                // 才动——就是现场「定位准过一次 → 飘走 → 过半分钟才动」。
                //
                // 所以第一次重试只补控制权（1204），**不切模式**；连续 2 次以上
                // 才当作「本体可能停在通用（手动）模式」，那时才切回导航。
                if busy_waits == 1 {
                    info!(
                        "本体能力忙（13897）第 1 次重试：只补控制权，不切导航模式\
                         （切模式会重置刚收敛的定位）"
                    );
                    if let Err(e) = self.client.ensure_control().await {
                        warn!("重试前取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
                    }
                } else if let Err(e) = super::teleop::enter_navigation_mode(&self.client).await {
                    // 连续 busy 才怀疑「本体停在通用（手动）模式」。
                    warn!("连续能力忙，重试前切导航模式失败: {e}");
                }
                continue;
            }
            return Ok(self
                .outcome(
                    false,
                    format!("巡检任务失败: {error}（path={path_id} map={map_id}）"),
                    total,
                )
                .await);
        }
    }

    /// 确保本体上存在这条巡检路径：先 `4024` 添加，失败（多半是已存在）再 `4028` 覆盖。
    async fn ensure_nav_path(
        &self,
        map_id: &str,
        path_id: &str,
        points: &[Waypoint],
    ) -> Result<(), String> {
        let add = add_nav_path_payload(map_id, path_id, points);
        match self.client.call(T_PATH_ADD, add).await {
            Ok(_) => {
                info!("已写入本体巡检路径: {path_id}（{} 个点）", points.len());
                Ok(())
            }
            Err(first) => {
                debug!("4024 添加路径失败（{first}），改用 4028 覆盖");
                let modify = modify_nav_path_payload(map_id, path_id, path_id, points);
                match self.client.call(T_PATH_MODIFY, modify).await {
                    Ok(_) => {
                        info!("已覆盖本体巡检路径: {path_id}（{} 个点）", points.len());
                        Ok(())
                    }
                    Err(second) => Err(format!("写本体路径失败（4024: {first}；4028: {second}）")),
                }
            }
        }
    }

    /// 下发一次 `5000 kind=4` 并跟到终态。
    ///
    /// 进度取 `5009 detail.last_arrived_point.index`（巡检是**0-based**，到点即 `index+1`）；
    /// 其余（终态、boot_id 变化、取消）与导航模式一致。
    ///
    /// `total` 是**整条路线**的航点数，`offset` 是本轮起点（断点续跑）：本体回报的
    /// `detail_index` 是本轮下标，进度 / 终点判定都要加回 `offset` 才是原始下标。
    ///
    /// `budget` 是本轮的总超时（见 [`patrol_timeout_secs`]）。
    async fn create_patrol_task(
        &self,
        data: &Value,
        total: usize,
        offset: usize,
        budget: Duration,
    ) -> Result<(), String> {
        let mut rx = self.client.subscribe();
        let reply = self.client.call(T_TASK_CREATE, data.clone()).await?;
        debug!("5001 应答（巡检）: {reply}");
        let task_id = reply
            .get("task_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if task_id.is_empty() {
            return Err("巡检任务未返回 task_id".to_string());
        }
        *self.nav_task_id.lock().await = Some(task_id.clone());
        info!("巡检任务已受理: {task_id}（{total} 个航点，path 见 5000 载荷）");
        if let Some(elapsed) = self.dispatch_elapsed_ms().await {
            // 「点了开始执行 → 本体受理 5000」：这一段全在客户端 + 本体通信上，
            // 超过几秒就说明卡在了门禁 / 重定位 / 重试上（日志上看前面的分段）
            info!(
                "任务下发耗时：收到 task_dispatch → 本体受理 5000 共 {elapsed}ms（含等本体空闲）"
            );
        }

        // 预算的下界是 180 s/点（老行为），长航段由几何估出来顶上去；断点续跑只算剩下的点。
        let round_points = total.saturating_sub(offset).max(1);
        // 暂停期间不计入超时预算与各个看门狗（见 [`PauseClock`]）
        let mut clock = PauseClock::new(budget);
        let mut gate = super::status::SeqGate::default();
        // 任务被本体排进 `pending_task`（已受理、等旧任务停稳 / 释放资源）后多久
        // 还没真正驱动底盘就判失败。这不是「跑得慢」，是那条 5000 根本没生效：
        // 尾巴灯不会变成任务色，平台却一直显示执行中。
        let mut pending_since: Option<tokio::time::Instant> = None;
        // 5009 持续报「重定位中 / 定位丢失 / 定位失败」的起点（见 `LOCALIZATION_LOST_GRACE`）
        let mut loc_lost_since: Option<tokio::time::Instant> = None;
        // 起步看门狗：`5001` 已经给了 task_id，可本体一直没驱动底盘（见 [`START_STALL_GRACE`]）。
        // 现场验证过的解法就是这里自动补的那一对 `5004` / `5006`。
        let (stall_grace, stall_timeout) = *self.start_watchdog.lock().await;
        // 「航点进不去」的判定窗 + 时钟（本体在点上停留时 `moved_at` 也会停走，见 [`StallWatch`]）
        let stall_window = *self.waypoint_stall_window.lock().await;
        let mut stall = StallWatch::new();
        let mut accepted_at = tokio::time::Instant::now();
        // 见到过「已经起步」的 5009 帧（`patrol.navigating` 及之后）就再也不看这个看门狗
        let mut started = false;
        // 「暂停 / 恢复」一条任务只补一次
        let mut nudged = false;
        loop {
            if self.is_cancelled() {
                return Err("任务已取消".to_string());
            }
            // 从暂停恢复：把这一段的时长从预算里扣掉，并把所有看门狗的起算点一起后移，
            // 否则「暂停 3 分钟」会被“排队超时 / 起步卡住 / 终点卡死”各自当成真的故障。
            if let Some(paused_for) = clock.sync(self.is_paused()) {
                accepted_at += paused_for;
                for since in [pending_since.as_mut(), loc_lost_since.as_mut()]
                    .into_iter()
                    .flatten()
                {
                    *since += paused_for;
                }
                // 「航点 / 终点进不去」的时钟直接重新起算：暂停期间不该动，别把这段算进去
                stall.restart();
                info!(
                    "巡检任务暂停 {}s（累计 {}s，本轮预算 {}s）不计入超时与看门狗，恢复后继续跟 5009",
                    paused_for.as_secs(),
                    clock.paused_total.as_secs(),
                    clock.budget.as_secs()
                );
            }
            if clock.expired() {
                return Err(timeout_message(round_points, budget));
            }
            let remaining = clock.remaining();
            // 等 5009，同时盯本体链路：断链后旧 client 的推送/发送都没了，
            // 与其干等满预算报假的「超时」，不如当场说清楚（见 [`BODY_LINK_LOST`]）。
            let mut down = self.body_down.clone();
            let env = tokio::select! {
                () = wait_link_down(&mut down) => return Err(BODY_LINK_LOST.to_string()),
                result = tokio::time::timeout(remaining, rx.recv()) => match result {
                    Ok(Ok(env)) => env,
                    Ok(Err(_)) => return Err("推送通道关闭".to_string()),
                    // 暂停时用的是短轮询窗口，到点先回循环看是不是已经恢复 / 超时
                    Err(_) => continue,
                },
            };
            if env.head.msg_type != T_TASK_STATUS {
                continue;
            }
            let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
                continue;
            };
            let gate_result = gate.accept(&frame);
            if !gate_result.accepted {
                continue;
            }
            if gate_result.boot_changed {
                return Err("算法节点重启（boot_id 变化），本体任务已失效".to_string());
            }
            let found = frame.task_for(&task_id).cloned();
            // 起步看门狗（现场 2026-12：`5000` 受理了、狗就是不动，尾巴灯停在普通遥控色）：
            // 5009 里**根本没有这条任务**，或者它还停在
            // `pending` / `patrol.preparing|localizing|capturing_origin`，都算「没开始执行」。
            // 先自动补一对 `5004` / `5006`（等价人工点「暂停 → 继续」），补完还不动作结论。
            let stalling = found.as_ref().is_none_or(|task| {
                !task.is_terminal() && in_patrol_start_stage(&task.lifecycle, &task.stage)
            });
            if stalling && !started {
                // 暂停期间不判「受理了没开始」：
                // 一是不该判（狗本来就不该动），二是补的那对 5004 → 5006 会把操作员
                // 按下的暂停悄悄解开。
                if !clock.is_paused() {
                    let waited = accepted_at.elapsed();
                    let detail = match found.as_ref() {
                        Some(task) => {
                            format!("5009 lifecycle={} stage={}", task.lifecycle, task.stage)
                        }
                        None => "5009 里还没有这条任务".to_string(),
                    };
                    // 本体自己在重定位（121 / 状态不新鲜）时先别踢：那是在忙，不是没接上。
                    // 现场那次是「定位已经准确了狗还不动」，所以这一脚要踢的是这个状态。
                    let localizing = frame.loc_status == 121 || !frame.loc_fresh;
                    if !nudged && waited >= stall_grace && !localizing {
                        nudged = true;
                        warn!(
                            "巡检任务 {task_id} 已受理 {}s 但本体一直没驱动底盘（{detail}，\
                             task_state={} loc={}）：强制拿控制权，再补一次「暂停 / 恢复」\
                             （5004 → 5006，等价现场点「暂停 → 继续」）",
                            waited.as_secs(),
                            frame.robot_task_state,
                            frame.loc_status
                        );
                        self.force_take_control().await;
                        Self::nudge_stalled_start(&self.client, &task_id).await;
                    } else if waited >= stall_timeout {
                        let nudge_note = if nudged {
                            "已自动补过一次「暂停 / 恢复」仍不驱动底盘"
                        } else {
                            "本体没有把这条任务接上"
                        };
                        return Err(format!(
                            "本体受理了巡检任务但 {}s 都没开始执行（{detail}，本体 task_state={} \
                             loc={}）：{nudge_note}。多半是本体停在\
                             普通遥控模式 / 导航能力被其它任务占着——先确认遥控器已断电、本体上\
                             没有残留任务；仍不行就在业务控制台点「重启算法服务」（只重启 .1 的 \
                             dog_task，腿不掉力）后重新下发",
                            waited.as_secs(),
                            frame.robot_task_state,
                            frame.loc_status
                        ));
                    }
                }
            } else if !stalling {
                // 已经起步（或在终态）：起步看门狗这一轮不再需要
                if !started && let Some(elapsed) = self.dispatch_elapsed_ms().await {
                    // 真正「狗开始动」的那一刻：现场反馈「从点击到动起来很久」就看这一行
                    info!(
                        "任务起步耗时：收到 task_dispatch → 本体开始执行共 {elapsed}ms（阶段={}）",
                        found
                            .as_ref()
                            .map(|task| task.stage.as_str())
                            .filter(|stage| !stage.is_empty())
                            .unwrap_or("-")
                    );
                }
                started = true;
            }
            let Some(task) = found.as_ref() else {
                continue;
            };
            // 只认「还在排队」：current_task 里已经是这条任务就不算 pending
            let pending = frame
                .current
                .as_ref()
                .is_none_or(|current| current.task_id != task_id)
                && frame
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.task_id == task_id);
            if pending {
                let since = *pending_since.get_or_insert_with(tokio::time::Instant::now);
                // 已经补过「暂停 / 恢复」就不再按 60s 判死：那一下可能真的把它从队列里踢出来，
                // 是否给结论交给起步看门狗（`START_STALL_TIMEOUT`）。
                // 暂停期间排队超时也不算：操作员按着暂停，本体本来就不会启动。
                if !clock.is_paused() && since.elapsed() > PENDING_TIMEOUT && !nudged {
                    return Err(format!(
                        "任务在 pending_task 排队超过 {}s 仍未启动（本体上还有一条没结束的任务 / \
                         导航能力没释放），任务未真正执行",
                        PENDING_TIMEOUT.as_secs()
                    ));
                }
            } else {
                pending_since = None;
            }
            // 巡检 `last_arrived_point.index` 从 0 开始；`point_completed` 时才算本点作业做完，
            // 这里用它推进度（至少到点就记 1，避免拍照失败时进度卡住）
            // 本体回报的是**本轮**下标（0 基）：加回断点偏移才是整条路线的进度
            let absolute = task
                .detail_index
                .filter(|index| *index >= 0)
                .map(|index| index + offset as i64);
            if let Some(index) = absolute {
                let done = (index + 1) as usize;
                let mut completed = self.completed.lock().await;
                if done > *completed && done <= total {
                    *completed = done;
                }
            }
            // 目标点被障碍物占了：本体停在原地反复报规划失败（`13377` / `13378` / `13446`）。
            // 中途中点一样会卡，不能只在「只剩最后一个点」时才管（见 [`waypoint_stall_reason`]）
            // ——现场配了「跳过继续」却一直干等，就是因为这里没有结论可上报。
            // 暂停期间狗本来就不动，不判；时钟基线是「进入行进阶段」，不是「上一次动」
            // （巡检在本体侧停留时 `moved_at` 也会停走，见 [`StallWatch`]）。
            let unmoved = self.body_unmoved_for().await;
            stall.observe(&task.stage, unmoved, stall_window);
            if !clock.is_paused()
                && !task.is_terminal()
                && let Some(stalled_for) = stall.waiting(unmoved)
                && stalled_for >= stall_window
            {
                let target = stalled_target(absolute, offset, total);
                let faults = self.client.recent_fault_codes(stalled_for).await;
                if let Some(reason) =
                    waypoint_stall_reason(target, total, stall_window, stalled_for, &faults)
                {
                    // 第一次满窗先让一次（临时障碍物一会儿就走，见 [`StallWatch`]）
                    if stall.excuse() {
                        warn!(
                            "巡检任务 {task_id}：P{} 已经 {}s 没动、期间 {} 次规划失败，\
                             先给障碍物让开的机会（再等 {}s 才给「进不去」的结论）",
                            target + 1,
                            stalled_for.as_secs(),
                            faults.len(),
                            stall_window.as_secs()
                        );
                        continue;
                    }
                    warn!(
                        "巡检任务 {task_id} 判定航点 P{} 到不了: {reason}",
                        target + 1
                    );
                    return Err(reason);
                }
            }
            // 终点卡死：只剩最后一个航点没到，而本体在反复报「规划不出到目标的轨迹」。
            // 不能等 180 s/点 的总超时：那时现场已经对着「执行中」干等十几分钟了。
            // 计时同样走 [`StallWatch`]：到点后本体停留 / 作业那几十秒不算，
            // 从真的要求它往终点走的那一刻起算（否则停留一长，一被人挡就秒判）。
            if absolute.is_some()
                && total >= 2
                && absolute == Some(total as i64 - 2)
                // 暂停期间狗本来就不动，不算「终点进不去」
                && !clock.is_paused()
                && let Some(stalled_for) = stall.waiting(unmoved)
                && stalled_for >= FINAL_POINT_STALL_WINDOW
            {
                let faults = self.client.recent_fault_codes(stalled_for).await;
                if let Some(reason) =
                    final_point_stall_reason(total, absolute, stalled_for, &faults)
                {
                    warn!("巡检任务 {task_id} 判定终点不可达: {reason}");
                    return Err(reason);
                }
            }
            // 定位丢失：本体在特征重复的长直道上经常不报错、只是挂着「前往 Pn」
            // 反复规划（位姿已经漂了）。持续 [`LOCALIZATION_LOST_GRACE`] 就主动收尾，
            // 让平台按计划级「定位重试」预算从断点重派——否则只能等满 180 s/点 的总超时，
            // 现场看到的是「执行中」干等几十分钟。
            // 起步阶段（载图 / 重定位 / 采起点位姿）里的 121/122 不算「定位失效」：
            // 本体这会儿正在做全量重定位，本来就是「重定位中」（见 `PATROL_START_STAGES`）。
            let starting = in_patrol_start_stage(&task.lifecycle, &task.stage);
            let loc_lost = loc_status_lost(frame.loc_status) && !starting;
            if loc_lost {
                let since = *loc_lost_since.get_or_insert_with(tokio::time::Instant::now);
                // 暂停期间不算「定位失效」：那时本体位姿不动，重新载图反而会重置它
                if !clock.is_paused() && since.elapsed() > LOCALIZATION_LOST_GRACE {
                    return Err(format!(
                        "定位失效：5009 定位状态 {}（{}）已持续 {}s，巡检无法继续。\
                         长直道 / 周围特征重复的路段常见；平台会按计划级「定位重试」\
                         从断点重新派单",
                        frame.loc_status,
                        super::mapping::describe_loc_status(frame.loc_status),
                        since.elapsed().as_secs()
                    ));
                }
            } else {
                loc_lost_since = None;
            }
            if task.is_terminal() {
                let threshold = *self.min_recharge_battery.lock().await;
                let battery = *self.battery_percent.lock().await;
                // 终态后「本体有没有真的把导航能力放掉」由 5009 pump 统一兜
                // （`release_nav_capability`：不是 idle 就补 5002 + 等 idle）。
                // 这里只在成功时摘掉 task_id；失败路径保留它，让外层 `abort_task`
                // 能用真实 id 发 5002。
                let result =
                    terminal_result(task).map_err(|e| explain_patrol_error(&e, threshold, battery));
                let result = match result {
                    // 取消就是取消（遥控器抢权 / 人工取消）：**不**去回看故障码，更不能
                    // 打「定位失效」——否则平台会按计划级「定位重试」自动重派，变成
                    // 「抢权 → 取消 → 自动重派 → 再被抢权」的循环。
                    Err(error) if is_cancel_failure(&error) => Err(error),
                    // 文案已经能认出定位类失败：直接打标，平台按计划级预算从断点重派
                    Err(error) if is_localization_failure(&error) => {
                        Err(format!("定位失效：{error}"))
                    }
                    // 本体原文可能是英文 / 只给故障码：回头看一眼 4021 的码值。
                    // 长直道上先是反复报定位类故障，再以一句别的错误终止——只看
                    // `error_message` 会把它当成普通失败，白白错过自愈机会。
                    Err(error) => {
                        let faults = self
                            .client
                            .recent_fault_codes(LOCALIZATION_FAULT_WINDOW)
                            .await;
                        Err(describe_terminal_failure(&error, &faults))
                    }
                    ok => ok,
                };
                if result.is_ok() {
                    *self.nav_task_id.lock().await = None;
                }
                return result;
            }
        }
    }

    async fn outcome(&self, success: bool, message: String, total: usize) -> ExecutionOutcome {
        ExecutionOutcome {
            success,
            message,
            completed_points: *self.completed.lock().await,
            total_points: total,
            skipped: *self.skipped.lock().await,
        }
    }

    /// 本体现是不是空闲（有状态源时用最近一帧 5009 快照判）
    ///
    /// 与 `wait_body_idle` 同一判据（`task_state=idle` 且没有 current / pending），
    /// 只差「不等下一帧」。快照超过 [`STATUS_FRESH`] 或没装状态源就返回 `false`，
    /// 调用方退回等帧的老行为。
    async fn body_idle_recent(&self) -> bool {
        let state = self.state.lock().await.clone();
        let Some(state) = state else {
            return false;
        };
        let guard = state.lock().await;
        let fresh = guard.status_fresh();
        let idle = guard.body_idle;
        drop(guard);
        fresh && idle
    }

    /// 本体累计里程（1315 `mile_data`）：导航段「到底有没有往前走」的硬指标。
    ///
    /// 没装状态源 / 1315 超过 [`crate::task::state::BODY_STATUS_FRESH`] 没更新就返回
    /// `None`（不判，绝不拿本地的 0 冒充「没动」）。
    async fn body_odometer(&self) -> Option<f64> {
        let state = self.state.lock().await.clone()?;
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            Some(guard.odometer)
        } else {
            None
        };
        drop(guard);
        value
    }

    /// 本体「已经多久没动过」（1315 里程 / 速度刷新 `moved_at`，见 `RobotState::note_movement`）。
    ///
    /// 「前往某个航点却进不去」靠它：规划类故障 + **停在原地**才是「点到不了」，
    /// 在绕路 / 一直在走不算（见 [`waypoint_stall_reason`]）。
    ///
    /// `None` = 不知道：没装状态源 / 1315 过期 / 上电后本体一次都没动过（`moved_at` 是
    /// 拿第一帧做基准的）。一律**不判**，退回段预算与 [`final_point_stall_reason`] 的老行为。
    ///
    /// ⚠️ 不能只看 1315 `mile_data`：现场 `.246` 实测它恒为 0，`speed` 才是可靠的那个
    /// （`RobotState::note_movement` 已经把两种信号合在 `moved_at` 里）。
    async fn body_unmoved_for(&self) -> Option<Duration> {
        let state = self.state.lock().await.clone()?;
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            guard.moved_for()
        } else {
            None
        };
        drop(guard);
        value
    }

    /// 本体控制源（1315 `ctrl_source`）与机器模式（`mode`）。
    ///
    /// 本体自己在跑任务时报 `3`（见 `business/server/src/device/gateway/tasks.rs`），
    /// `1` = APP / 平板、`0` = 未知：这两种就“控制权不在本体的任务里”，底盘不会执行
    /// 算法指令（2026-12-03 `TK-1203-30` 第 10 点就是本体停在 `remote` + `ctrl_source=1`）。
    async fn body_control(&self) -> (Option<i64>, Option<String>) {
        let Some(state) = self.state.lock().await.clone() else {
            return (None, None);
        };
        let guard = state.lock().await;
        let value = if guard.body_status_fresh() {
            (guard.ctrl_source, guard.robot_mode.clone())
        } else {
            (None, None)
        };
        drop(guard);
        value
    }

    /// 导航段下发前把控制权对齐一次。
    ///
    /// 本体在段与段之间会把控制权交回 APP（`ctrl_source` 3 → 1）：下一个 `5000` 会被
    /// 受理，但如果本体没重新把控制权拿回算法手里，底盘就不执行 `cmd_vel`——任务会
    /// 停在 `navigation.navigating` 一动不动（2026-12-03 `TK-1203-30`）。本地“持有
    /// RoamerX”的标记是缓存：它认为还持有就不会重发 `1204`，所以这里只要看到
    /// `ctrl_source` 不是「本体内部任务」就把标记作废，让 `ensure_control` 真的发一次。
    async fn ensure_segment_control(&self) {
        let (ctrl_source, robot_mode) = self.body_control().await;
        if ctrl_source.is_some_and(|source| source != 3) {
            warn!(
                "本段下发前 {}，模式={:?}：控制权不在本体的任务里，作废本地标记并重发 1204",
                describe_ctrl_source(ctrl_source),
                robot_mode
            );
            self.client.invalidate_control().await;
        }
        if let Err(e) = self.client.ensure_control().await {
            warn!("本段下发前取 RoamerX 控制权失败（5000 可能被网关丢弃）: {e}");
        }
    }

    /// 卡住时的**强制手段**（现场口径 2026-12-03）：重发 `1204` 拿 RoamerX 控制权，
    /// 按配置再补一发 `1302 cmd=62` 切导航模式（与「远程接管 → 开导航」同一条路）。
    ///
    /// 为什么不能只发 `1204`：现场第一次 `1204` 本体回了 `1205`（`client_id=3`），
    /// 但 1315 一直报 `ctrl_source=1` / `mode=remote`，nav2 的 `cmd_vel` 全被丢掉，
    /// 狗 60 s 一厘米没动；同一条路再走一遍（并切一次导航模式）才真的拿到控制权。
    /// 切模式的代价是定位上下文重置（要重新收敛 10~40 s），所以只在**已经卡住**时才做
    /// （`[body] force_control`，默认开）。
    async fn force_take_control(&self) {
        let force = self.recovery.lock().await.force_control;
        self.client.invalidate_control().await;
        if force {
            match super::teleop::enter_navigation_mode(&self.client).await {
                Ok(_) => info!("强制恢复：已重发 1204 + 1302 cmd=62（切导航模式）"),
                Err(e) => warn!("强制恢复：切导航模式失败（退回只重发 1204）: {e}"),
            }
            return;
        }
        if let Err(e) = self.client.ensure_control().await {
            warn!("强制恢复：重发 1204 失败: {e}");
        }
    }

    /// 强制手段都用完还不走：重启算法服务（`.1` 的 `dog_task`），再对齐定位。
    ///
    /// `robot-launch restart dog_task` 是「拿不到完整控制权」时的最后一步（不动
    /// `motion_control`、腿不掉力、会一并清掉卡死的急停 / 残留任务）。
    /// 重启完得看新节点的实际情况再发 `5000`：
    /// - `loc=0/1`（新 `dog_task` 手里没图）→ **必须重新载图**，直接发导航任务只会拿到
    ///   `localization not ready: not converged`（2026-12-03 18:17:43 就是这么挂的）；
    /// - `loc=100`（重启的是 `.1` 的 `dog_task`，`.234` 的定位节点根本没被动过，图还在
    ///   内存里、位姿还是收敛的）→ **不用再载图**，载一次就是一份 6.5~8.8 GB 的白花钱。
    ///
    /// 两种都交给 `ensure_localized` 判（它就是干这个的）。以前死等 `0/1`，于是「定位
    /// 一直没丢」这种更常见的情况必然白等 90 s 超时，还把一次成功的恢复写成
    /// 「自动重启算法服务也失败」，紧接着平台自动重发又多载一份图，把 `.234` 顶到 OOM
    /// （2026-12-04 17:42 `TK-1204-31`）。
    async fn restart_body_and_wait(&self, plan: &FlightPlan) -> Result<String, String> {
        use crate::body::locate::{LOCATE_READY_SETTLE, LOCATE_READY_TIMEOUT};
        let (job, map_root, locate_timeout) = {
            let guard = self.recovery.lock().await;
            (
                guard.restart.clone(),
                guard.map_root.clone(),
                guard.locate_timeout,
            )
        };
        let Some(job) = job else {
            return Err("未启用自动重启（[body] auto_restart 关着或没配 ssh）".to_string());
        };
        info!(
            "强制恢复：在 {} 执行 `{}`（只重启 dog_task，不动 motion_control）",
            job.target(),
            job.command()
        );
        let note = job.restart().await?;
        info!("强制恢复：{note}");
        // 等新节点起来：`0 Idle` / `1 Standby`（没载图，下面会载），或者 `100`（定位一直没丢）
        let loc = super::mapping::wait_body_ready_after_restart(
            &self.client,
            LOCATE_READY_TIMEOUT,
            LOCATE_READY_SETTLE,
        )
        .await
        .map_err(|e| format!("重启后等本体就绪失败: {e}"))?;
        if super::mapping::loc_status_ready(loc) {
            info!(
                "强制恢复：重启后定位仍然就绪（status={loc}，`.234` 的定位节点没被动过），\
                 不重新载图（省一份 6.5~8.8 GB）"
            );
        } else {
            info!("强制恢复：定位节点已就绪（status={loc}），重新载图");
        }
        let state = self.state.lock().await.clone();
        let Some(state) = state else {
            return Err("重启后无法重新载图（客户端没有接上本体状态）".to_string());
        };
        let map_path = plan.resolve_map_path(&map_root);
        let (status, loaded) = crate::body::locate::ensure_localized(
            &self.client,
            &state,
            &plan.map_id,
            &map_path,
            None,
            locate_timeout,
        )
        .await?;
        info!(
            "强制恢复：定位已对齐（loc={status}，本次{}），准备重发本段",
            if loaded {
                "载图重定位"
            } else {
                "未载图"
            }
        );
        Ok(note)
    }

    /// 等本体的导航能力回到 idle（`5009 robot.task_state`），最多 `max_wait`。
    ///
    /// 只发 5002 不够：固件受理后还要几百毫秒才把 `task_state` 改回 `idle`，
    /// 这期间发下一条 `5000` 依旧被回 13897——这就是「逐点下发从第 2 个点开始全 busy」
    /// 的直接原因。
    async fn wait_body_idle(&self, max_wait: Duration) {
        // 手上的 5009 已经说「本体空闲」就别再等下一帧（5000 前这一步每轮都要过）
        if self.body_idle_recent().await {
            debug!("本体已空闲（最近一帧 5009 快照），不必再等下一帧");
            return;
        }
        if !wait_body_idle(&self.client, max_wait).await {
            warn!("等待本体释放导航能力超时（{}s）", max_wait.as_secs());
        }
    }

    /// 失败 / 取消后把当前导航任务收尾，并**等本体真的释放导航能力**再继续。
    async fn abort_task(&self) {
        let task_id = self.nav_task_id.lock().await.take();
        let Some(task_id) = task_id else {
            return;
        };
        match self
            .client
            .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => info!("已 5002 取消导航任务 {task_id}，等本体释放导航能力"),
            Err(e) if is_task_not_found(&e) => {
                debug!("取消导航任务时本体报 task not found，视为已收尾: {e}");
            }
            Err(e) => {
                // 链路断了（断链后重连换了新 client，本 runner 的通道永久关闭）：
                // 这条 5002 没送到本体，狗会继续跑这条任务。只打 warn 就等于
                // 「平台判异常、狗还在跑」（2026-11-27 `TK-1127-22`）。
                // 登记下来，`body::finish_relink` 拿到新链路后补发（按任务号，误伤不了新任务）。
                crate::body::orphan::remember(&task_id).await;
                warn!("取消导航任务失败: {e}（已登记任务号，本体链路恢复后补发 5002）");
            }
        }
        // 链路已断就不要再等 15s 的 idle（旧广播不会再有人写）
        if !self.body_link_lost() {
            self.wait_body_idle(IDLE_WAIT).await;
        }
    }

    async fn apply_avoid_level(&self, level: u32) {
        let reply = self
            .client
            .call(T_SET_AVOID_LEVEL, json!({ "level": level }))
            .await;
        match reply {
            Ok(data) => {
                let effective = data
                    .get("effective_level")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                let reason = data
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if effective != u64::from(level) {
                    warn!("避障等级未完全生效: 请求 {level}, 实际 {effective} ({reason})");
                } else {
                    info!("导航避障等级已设置: {effective}");
                }
            }
            Err(e) => warn!("设置避障等级失败: {e}"),
        }
    }
}

/// 补发断链期间没送出去的 `5002`（登记见 [`crate::body::orphan`]），返回实际补发的条数。
///
/// 做两件事：
/// 1. 按**任务号**逐个 `5002`：本体上的任务号是 UUID、不会复用，补一条早就不在的
///    只会拿到 `13896 task not found`，不会误伤重连后新下发的任务；
/// 2. 有真的发出去的，再等一次 `idle`，让紧接着的 `5000` 不会因能力没释放被
///    `13897` 拒。
///
/// 补发失败的会重新登记，下一拍（定时重试 / 下次重连）再补。
pub async fn flush_pending_cancels(client: &ZhProClient, wait: Duration) -> usize {
    let pending = crate::body::orphan::take_all().await;
    flush_cancels(client, pending, wait, "链路恢复后补发").await
}

/// 定时补发（链路**没断**但 `5002` 没回执，见 [`crate::body::orphan`]）：
/// 只取等够 `after` 的那几条，别把刚登记的立刻重发一遍。
///
/// 2026-12-03 现场：暂停中的本体任务对 `5002` 不回 `5003`，以前只有「重连后补发」
/// 一个时机，那条任务就一直挂着占住导航能力，后面每条下发都被门禁拒掉。
pub(crate) async fn flush_due_cancels(
    client: &ZhProClient,
    after: Duration,
    wait: Duration,
) -> usize {
    let pending = crate::body::orphan::take_due(after).await;
    flush_cancels(client, pending, wait, "定时重试补发").await
}

/// 真正发 `5002` 的那一半（两个入口共用）
async fn flush_cancels(
    client: &ZhProClient,
    pending: Vec<String>,
    wait: Duration,
    tag: &str,
) -> usize {
    if pending.is_empty() {
        return 0;
    }
    let mut sent = 0_usize;
    for task_id in &pending {
        match client
            .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
            .await
        {
            Ok(_) => {
                sent += 1;
                info!("{tag} 5002 取消本体任务 {task_id}");
            }
            Err(e) if is_task_not_found(&e) => {
                debug!("补 5002：本体上已没有任务 {task_id}（13896），视为已收尾");
            }
            Err(e) => {
                warn!("补发 5002 取消 {task_id} 失败: {e}（保留登记，下一拍再补）");
                crate::body::orphan::remember(task_id).await;
            }
        }
    }
    if sent > 0 && !wait_body_idle(client, wait).await {
        warn!(
            "补发 5002 后 {}s 内本体仍未回到 idle：下一条 5000 可能被 13897 拒",
            wait.as_secs()
        );
    }
    sent
}

/// 等本体导航能力回到 idle：`robot.task_state == idle` **且**没有 current / pending。
///
/// `pending_task` 也是「本体没空闲」：它是已受理、等旧任务停稳的任务。只看
/// `current_task` 会把「能力被 pending 占着」当成 idle，紧接着的 5000 就被回 13897。
///
/// 返回 `true` = 在 `max_wait` 内真的回到 idle；`false` = 超时（调用方决定要不要 WARN）。
pub async fn wait_body_idle(client: &ZhProClient, max_wait: Duration) -> bool {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let env = match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => env,
            _ => return false,
        };
        if env.head.msg_type != T_TASK_STATUS {
            continue;
        }
        let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if frame.robot_task_state == "idle" && frame.current.is_none() && frame.pending.is_none() {
            return true;
        }
    }
}

/// 终态后确认本体真的把导航能力放掉。
///
/// `task_state == "idle"` 说明本体自己收尾完了，什么都不用发；否则补一条 `5002`
/// （对已结束的任务，固件通常回 `13896 task not found`，视为已收尾），再等
/// `5009` 回到 idle。等不到只 WARN，不影响已经判定的任务终态——但日志里必须留下
/// 「本体没释放」，因为下一次 `5000` 会被 13897 拒，而且狗体尾巴灯会一直停在
/// 「任务 / SDK 控制」状态，物理遥控器接管不了。
///
/// 调用点是 5009 pump（所有任务类型都经过）和 [`RouteRunner`] 自己的终态收尾；
/// 两处对同一个 `task_id` 都是幂等的（第二条 5002 只会拿到 13896）。
pub async fn release_nav_capability(client: &ZhProClient, task_id: &str, task_state: &str) {
    if task_state.is_empty() || task_state == "idle" {
        return;
    }
    // 先给 dog_task 一个自己收尾的窗口（见 [`TERMINAL_SETTLE`]）：绝大多数任务
    // 几百毫秒内就回 idle 了，这时什么都不用发。
    if wait_body_idle(client, TERMINAL_SETTLE).await {
        return;
    }
    warn!(
        "任务 {task_id} 已终态，但 {}s 后本体 task_state 仍不是 idle（导航能力未释放）：\
         补 5002 收尾，避免下一条 5000 被 13897 拒 / 尾巴灯停在任务态",
        TERMINAL_SETTLE.as_secs()
    );
    match client
        .call(T_TASK_CANCEL, json!({ "task_id": task_id }))
        .await
    {
        Ok(_) => info!("已 5002 收尾终态任务 {task_id}，等本体释放导航能力"),
        Err(e) if is_task_not_found(&e) => {
            debug!("终态任务 {task_id} 在本体上已不存在（13896），视为已收尾")
        }
        Err(e) => warn!("终态任务 {task_id} 的 5002 收尾失败: {e}"),
    }
    if !wait_body_idle(client, IDLE_WAIT).await {
        warn!(
            "终态任务 {task_id} 补 5002 后 {}s 内本体仍未回到 idle：下一条任务很可能被 \
             13897 拒；需要在本体取消残留任务，或到运控机 .1 执行 \
             robot-launch restart dog_task（不动 motion_control，腿不掉力）",
            IDLE_WAIT.as_secs()
        );
    }
}

/// 低电守卫的判定结果（见 [`low_battery_check`]）。
#[derive(Debug, PartialEq, Eq)]
enum LowBattery {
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
fn low_battery_check(battery: Option<i64>, threshold: f64) -> LowBattery {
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
fn explain_patrol_error(raw: &str, threshold: f64, battery: Option<i64>) -> String {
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

fn terminal_result(task: &TaskSnapshot) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用本体状态（只需 `status_at` / `body_idle` / `active_map` 三个字段有意义）
    fn robot_state() -> crate::task::state::Shared<crate::task::state::RobotState> {
        use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, FileConfig};
        let config = Config::resolve(
            &FileConfig::default(),
            &EnvConfig::default(),
            &CliArgs {
                device_id: Some("TEST-DEVICE".to_string()),
                ..CliArgs::default()
            },
            None,
        )
        .expect("测试配置应能解析");
        Arc::new(Mutex::new(crate::task::state::RobotState::new(&config)))
    }

    /// 测试用本体状态：直接把 1315 那几项写成确定值（不等假本体的 1Hz 推送）
    async fn robot_state_with(
        ctrl_source: i64,
        odometer: f64,
    ) -> crate::task::state::Shared<crate::task::state::RobotState> {
        let state = robot_state();
        {
            let mut guard = state.lock().await;
            guard.body_status_at = Some(std::time::Instant::now());
            guard.ctrl_source = Some(ctrl_source);
            guard.odometer = odometer;
        }
        state
    }

    /// 最近一帧 5009 说「本体空闲」时，5000 前不要再为等下一帧空转
    ///
    /// 现场「点了开始执行很久才动」的一部分就是这类「每段都等一帧 5009」：5009 是 500ms
    /// 周期推送，中间夹几步就是 1~2s 白白花掉。
    #[tokio::test]
    async fn cached_idle_snapshot_skips_waiting_for_the_next_frame() {
        let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let state = robot_state();
        {
            let mut guard = state.lock().await;
            guard.status_at = Some(std::time::Instant::now());
            guard.body_idle = true;
        }
        let runner = RouteRunner::new(client);
        runner.set_state(state).await;
        let started = tokio::time::Instant::now();
        runner.wait_body_idle(IDLE_WAIT).await;
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "快照已说空闲，不该等下一帧 5009（耗时 {:?}）",
            started.elapsed()
        );
    }

    /// 过期 / 「不空闲」/ 没装状态源 → 都不许短路（老老实实等一帧）
    #[tokio::test]
    async fn only_a_fresh_idle_snapshot_short_circuits() {
        use crate::task::state::STATUS_FRESH;
        let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));

        // 没装状态源
        let runner = RouteRunner::new(client.clone());
        assert!(!runner.body_idle_recent().await, "没状态源就不能短路");

        // 快照过期（哪怕写着空闲）
        let state = robot_state();
        {
            let mut guard = state.lock().await;
            guard.status_at =
                Some(std::time::Instant::now() - STATUS_FRESH - Duration::from_secs(1));
            guard.body_idle = true;
        }
        let runner = RouteRunner::new(client.clone());
        runner.set_state(state).await;
        assert!(!runner.body_idle_recent().await, "过期快照不能当现状");

        // 快照新鲜，但本体不空闲（还有任务占着导航能力）
        let state = robot_state();
        {
            let mut guard = state.lock().await;
            guard.status_at = Some(std::time::Instant::now());
            guard.body_idle = false;
        }
        let runner = RouteRunner::new(client);
        runner.set_state(state).await;
        assert!(!runner.body_idle_recent().await, "本体不空闲就得等");
    }

    fn point(name: &str, x: f64) -> Waypoint {
        Waypoint {
            name: name.to_string(),
            x,
            y: 0.0,
            dwell: 0,
            heading: 90.0,
            actions: vec![],
        }
    }

    fn plan(loop_mode: &str) -> FlightPlan {
        FlightPlan {
            task_code: "TK-1".to_string(),
            task_name: "测试航线".to_string(),
            map_id: "MAP-ZJ-01@v2.1".to_string(),
            map_path: String::new(),
            map_type: 1,
            waypoints: vec![point("A", 0.0), point("B", 1.0), point("C", 2.0)],
            loop_mode: loop_mode.to_string(),
            speed_limit: 1.2,
            avoid_level: 40,
            end_task: "返回充电".to_string(),
            end_task_explicit: false,
            road_network: false,
            fence_path: None,
            start_index: 0,
        }
    }

    #[test]
    fn patrol_error_explains_origin_pose_as_low_battery() {
        let raw = "导航失败: patrol step failed: origin pose unavailable for return-to-start";
        let text = explain_patrol_error(raw, 25.0, Some(23));
        assert!(text.contains("低电保护"), "要说清是低电: {text}");
        assert!(
            text.contains("23%") && text.contains("25%"),
            "要带上实测电量和阈值: {text}"
        );
        assert!(
            text.contains("min_recharge_battery"),
            "要给出可操作的配置项: {text}"
        );
        assert!(text.contains(raw), "还要保留本体原话方便对日志: {text}");
    }

    #[test]
    fn patrol_error_explains_capture_image_service() {
        let raw = "payload capture image failed: capture_image(/capture_image): service not ready";
        let text = explain_patrol_error(raw, 25.0, Some(80));
        assert!(text.contains("/capture_image"), "{text}");
        assert!(text.contains("不影响导航"), "要说清「不影响整体」: {text}");
    }

    /// 电量未知（坏帧 / 过期）时不要把锅甩给低电，实话实说：读数缺失，未用来判低电
    #[test]
    fn patrol_error_handles_unknown_battery() {
        let raw = "导航失败: patrol step failed: origin pose unavailable for return-to-start";
        let text = explain_patrol_error(raw, 25.0, None);
        assert!(text.contains("读数缺失"), "要说明读数缺失: {text}");
        assert!(!text.contains("0%"), "不能把未知说成 0%: {text}");
        assert!(text.contains("25%"), "仍要给出阈值: {text}");
    }

    /// 坏帧 / 未知 / 过期（`None`）不能被当成「电量 0%」拒发（2026-11-27 18:10 现场）
    #[test]
    fn low_battery_guard_ignores_unknown_readings() {
        assert_eq!(low_battery_check(None, 25.0), LowBattery::Unknown);
        assert_eq!(low_battery_check(Some(0), 25.0), LowBattery::Unknown);
        assert_eq!(low_battery_check(Some(-1), 25.0), LowBattery::Unknown);
        // 阈值 0 = 关掉守卫（老配置 / `--min-recharge-battery 0`）
        assert_eq!(low_battery_check(Some(5), 0.0), LowBattery::Pass);
        assert_eq!(low_battery_check(None, 0.0), LowBattery::Pass);
    }

    /// 真的不高于阈值仍然要拦（否则本体会报含糊的 origin pose unavailable）
    #[test]
    fn low_battery_guard_still_rejects_real_low_battery() {
        match low_battery_check(Some(22), 25.0) {
            LowBattery::Reject(message) => {
                assert!(message.contains("22%"), "{message}");
                assert!(message.contains("25%"), "{message}");
                assert!(message.contains("min_recharge_battery"), "{message}");
            }
            other => panic!("22% 不高于 25% 应拒发: {other:?}"),
        }
        assert!(matches!(
            low_battery_check(Some(25), 25.0),
            LowBattery::Reject(_)
        ));
        assert_eq!(low_battery_check(Some(26), 25.0), LowBattery::Pass);
    }

    #[test]
    fn patrol_error_passes_through_unknown_messages() {
        let raw = "5001 响应失败: code=13897 resource conflict (capability busy)";
        assert_eq!(explain_patrol_error(raw, 25.0, Some(80)), raw);
    }

    #[test]
    fn patrol_payload_matches_official_shape() {
        let mut p = plan("闭环");
        p.end_task = String::new(); // 未指定 → 闭环按「返回起点」
        let data = patrol_task_payload(&p, "2026_11_10_16_15_06", "平台-TK-1", 25.0);

        assert_eq!(data["kind"], 4, "巡检 = kind 4");
        assert_eq!(data["schedule"], 0);
        assert_eq!(data["priority"], 0);
        assert_eq!(data["record"], true, "巡检要落 5010/5011 记录");
        assert_eq!(data["params"]["map_id"], "2026_11_10_16_15_06");
        assert_eq!(data["params"]["map_type"], 0, "巡检枚举 0 = 2D 栅格");
        assert_eq!(data["params"]["path_id"], "平台-TK-1");
        assert_eq!(
            data["params"]["end_task"], 1,
            "闭环且未指定结束动作 → 返回起点"
        );
        assert_eq!(data["params"]["min_recharge_battery"], 25.0);
        assert_eq!(data["params"]["speed_limit"]["vx"], 1.2);
        assert!(
            data["params"].get("goals").is_none(),
            "巡检请求不带坐标，航点在本体路径文件里"
        );
        // 官方 execute_at 是本地时间字符串，不是毫秒
        let ts = data["execute_at"].as_str().unwrap_or_default();
        assert_eq!(ts.len(), 19, "YYYY-MM-DD HH:MM:SS，实际 {ts:?}");
        assert!(ts.contains('-') && ts.contains(':') && ts.contains(' '));
    }

    #[test]
    fn patrol_enums_follow_patrol_vocabulary() {
        // kind=2 的路网用 3，巡检用 1；end_task 用数字枚举
        let mut p = plan("往返");
        p.map_type = 3;
        p.end_task = "返回充电".to_string();
        let data = patrol_task_payload(&p, "m", "p", 20.0);
        assert_eq!(data["params"]["map_type"], 1, "巡检路网 = 1（不是 3）");
        assert_eq!(data["params"]["end_task"], 2, "返回充电");

        p.end_task = "原地".to_string();
        let data = patrol_task_payload(&p, "m", "p", 20.0);
        assert_eq!(data["params"]["end_task"], 0, "原地待命");

        p.end_task = "返回起点".to_string();
        let data = patrol_task_payload(&p, "m", "p", 20.0);
        assert_eq!(data["params"]["end_task"], 1, "返回起点");

        p.map_type = 1;
        let data = patrol_task_payload(&p, "m", "p", 20.0);
        assert_eq!(data["params"]["map_type"], 0, "2D 栅格 = 0");
    }

    #[test]
    fn explicit_none_overrides_closed_loop_return() {
        // 任务里显式配了「原地」（载荷带 `endTaskMode="none"`）→ end_task_explicit
        let mut p = plan("闭环");
        p.end_task = String::new();
        p.end_task_explicit = true;
        let data = patrol_task_payload(&p, "m", "p", 25.0);
        assert_eq!(
            data["params"]["end_task"], 0,
            "显式原地不能被闭环兜底改成返回起点"
        );
        assert_eq!(p.end_task_label(), "原地待命（任务显式配置）");

        // 没配（跟随路线）才按闭环兜底，保持老行为
        p.end_task_explicit = false;
        assert_eq!(p.end_task_label(), "跟随路线");
        let data = patrol_task_payload(&p, "m", "p", 25.0);
        assert_eq!(data["params"]["end_task"], 1, "闭环 + 未指定 → 返回起点");
    }

    #[test]
    fn nav_path_points_carry_type_and_tasks() {
        let mut p = plan("往返");
        p.waypoints[0].dwell = 3;
        p.waypoints[0].actions = vec![WaypointAction {
            action_type: "可见光拍照".to_string(),
            ..Default::default()
        }];
        let data = add_nav_path_payload("m", "pid", &p.waypoints);
        let tuple = data["add_nav_path"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            tuple.len(),
            4,
            "add_nav_path = [map_id, path_id, points, fences]"
        );
        assert_eq!(tuple[0], json!("m"));
        assert_eq!(tuple[1], json!("pid"));
        assert_eq!(tuple[3], json!([]), "无禁区时传空数组");

        let points = tuple[2].as_array().cloned().unwrap_or_default();
        assert_eq!(points.len(), 3);
        assert_eq!(points[0][0], json!("A"));
        // 有停留 + 拍照 → 作业点；dwell=3s 按 2 s 粒度展开成 2 个等待（实际 4 s）
        assert_eq!(points[0][1]["properties"]["type"], 1);
        assert_eq!(points[0][1]["properties"]["tasks"], json!([0, 0, 1]));
        // 纯导航点 → 途径点，tasks 为空
        assert_eq!(points[1][1]["properties"]["type"], 0);
        assert_eq!(points[1][1]["properties"]["tasks"], json!([]));
        // 位姿来自统一的 pose()
        assert_eq!(points[0][1]["position"]["x"], 0.0);
        assert!(points[0][1]["orientation"]["w"].as_f64().is_some());
    }

    #[test]
    fn dwell_seconds_expand_to_repeated_waits() {
        // 粒度 2 s：1~2 → 1 个，5~6 → 3 个
        assert_eq!(wait_task_count(0), 0);
        assert_eq!(wait_task_count(1), 1);
        assert_eq!(wait_task_count(2), 1);
        assert_eq!(wait_task_count(3), 2);
        assert_eq!(wait_task_count(6), 3);
        // 上限 300 s，超了封顶而不是把路径撑爆
        assert_eq!(wait_task_count(3600), MAX_WAIT_TASKS as usize);

        let mut p = plan("往返");
        p.waypoints[0].dwell = 6;
        p.waypoints[0].actions = vec![WaypointAction {
            action_type: "可见光拍照".to_string(),
            ..Default::default()
        }];
        p.waypoints[1].dwell = 0;
        p.waypoints[1].actions = vec![WaypointAction {
            action_type: "可见光拍照".to_string(),
            ..Default::default()
        }];
        let data = add_nav_path_payload("m", "pid", &p.waypoints);
        let points = data["add_nav_path"][2]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // dwell=6s + 拍照 → 3 个等待 + 拍照
        assert_eq!(points[0][1]["properties"]["tasks"], json!([0, 0, 0, 1]));
        // 没配停留、只拍照 → 不等待，到点拍完就走
        assert_eq!(points[1][1]["properties"]["tasks"], json!([1]));
    }

    #[test]
    fn modify_nav_path_reuses_point_builder() {
        let p = plan("往返");
        let data = modify_nav_path_payload("m", "old", "new", &p.waypoints);
        let tuple = data["modify_nav_path"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            tuple.len(),
            5,
            "modify_nav_path = [map_id, old, new, points, fences]"
        );
        assert_eq!(tuple[1], json!("old"));
        assert_eq!(tuple[2], json!("new"));
        assert_eq!(tuple[3].as_array().map(|v| v.len()), Some(3));
    }

    #[test]
    fn resolves_map_path_from_map_id() {
        let p = plan("闭环");
        assert_eq!(
            p.resolve_map_path("/ota/alg_data/map"),
            "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1"
        );
    }

    #[test]
    fn explicit_map_path_wins() {
        let mut p = plan("闭环");
        p.map_path = "/ota/alg_data/map/history_map/x".to_string();
        assert_eq!(
            p.resolve_map_path("/ignored"),
            "/ota/alg_data/map/history_map/x"
        );
    }

    #[test]
    fn parses_end_task() {
        assert_eq!(EndTask::parse(Some("返回充电")), EndTask::ReturnToCharge);
        assert_eq!(EndTask::parse(Some("返回起点")), EndTask::ReturnToStart);
        assert_eq!(EndTask::parse(None), EndTask::None);
    }

    /// 只配「录像采集」不配停留：本体也得在点上等够录制时长，否则狗到点就走。
    #[test]
    fn recording_point_stays_long_enough_for_the_clip() {
        let mut point = Waypoint {
            actions: vec![WaypointAction {
                action_type: "录像采集".to_string(),
                record_seconds: Some(15),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (kind, tasks) = point_path_tasks(&point);
        assert_eq!(kind, 1, "有作业动作 → 作业点");
        assert_eq!(
            tasks.iter().filter(|task| **task == 0).count(),
            8,
            "15s 按 2s 粒度向上取整 = 8 个等待任务：{tasks:?}"
        );
        assert_eq!(
            tasks.last().copied(),
            Some(1),
            "等待之后仍要拍照：{tasks:?}"
        );

        // 老数据没有 recordSeconds：从 param 文本里读
        point.actions[0].record_seconds = None;
        point.actions[0].param = "1080P / 25fps / 6s".to_string();
        let (_, tasks) = point_path_tasks(&point);
        assert_eq!(tasks.iter().filter(|task| **task == 0).count(), 3);

        // 用户自己配了更长的停留：以停留为准
        point.dwell = 30;
        let (_, tasks) = point_path_tasks(&point);
        assert_eq!(tasks.iter().filter(|task| **task == 0).count(), 15);
    }

    #[test]
    fn detects_photo_action() {
        let mut p = point("A", 0.0);
        assert!(!p.wants_photo());
        p.actions.push(WaypointAction {
            action_type: "可见光拍照".to_string(),
            ..Default::default()
        });
        assert!(p.wants_photo());
    }

    #[test]
    fn classifies_body_error_codes() {
        // 现场真实报文：5001 响应失败: code=13897 resource conflict (capability busy)
        let busy = "5001 响应失败: code=13897 resource conflict (capability busy)";
        assert!(is_capability_busy(busy));
        assert!(!is_task_not_found(busy));

        let missing = "5005 响应失败: code=13896 task not found";
        assert!(is_task_not_found(missing));
        assert!(!is_capability_busy(missing));

        // 普通失败不能误判成忙，否则会白等 30s
        assert!(!is_capability_busy(
            "5001 响应失败: code=13898 map not found or invalid"
        ));
    }

    /// 能力忙重试预算用完的文案**必须**带平台认的那句（`BUSY_MARKER`）。
    ///
    /// 不带的话平台把它当航点作业失败，套用该点的「跳过继续」→ 带 `startIndex` 重派：
    /// 2026-12-04 10:48 `TK-1203-29` 狗还在停车点（第 1 个航点，带 AI / 播报 / 测温），
    /// 被这么整点跳过，10:59 又跳一次。
    #[test]
    fn capability_busy_give_up_carries_the_platform_busy_marker() {
        let busy = "5001 响应失败: code=13897 resource conflict (capability busy)";
        for kind in ["导航任务", "巡检任务"] {
            let message = capability_busy_give_up(kind, busy);
            assert!(
                message.contains(crate::handlers::BUSY_MARKER),
                "平台靠这句话认「不是这个航点的错」: {message}"
            );
            assert!(message.contains(kind), "{message}");
            assert!(message.contains("13897"), "{message}");
        }
    }

    /// 取消**不能**被写成「定位失效」（现场 2026-12-02 11:50 `TK-1127-21`）
    ///
    /// 真实经过：遥控器（`client_id=6`）抢 RoamerX 控制权 → 任务暂停 → 客户端发 5002 →
    /// 本体回 `task cancelled: task cancelled by user`；最近 120s 里恰好擦了一下 `13120`
    /// （定位精度差）告警，兜底回看就把它写成了「定位失效」→ `failureKind=localization`
    /// → 平台按计划级「定位重试」自动重派 → 可以无限循环。取消就是取消。
    #[test]
    fn a_user_cancel_is_never_reported_as_a_localization_failure() {
        let cancelled = "导航被取消: task cancelled: task cancelled by user";
        assert!(is_cancel_failure(cancelled));
        // 就算最近 120s 里擦到了定位类的告警码，也不能改写成定位失效
        assert_eq!(
            describe_terminal_failure(cancelled, &[13120]),
            cancelled,
            "取消要原样返回（不打「定位失效」、不带故障码）"
        );
        // 也不该被 `is_localization_failure` 认成定位问题（否则 failureKind=localization）
        assert!(!is_localization_failure(&describe_terminal_failure(
            cancelled,
            &[13120]
        )));

        // 反例：本体是因为**定位失败**取消的，仍按定位失效处理
        let loc_cancel = "导航被取消: 13138 Relocalization failed, please reset";
        assert!(!is_cancel_failure(loc_cancel));
        assert!(is_localization_failure(&describe_terminal_failure(
            loc_cancel,
            &[]
        )));

        // 反例：普通失败 + 最近有定位类告警码 → 仍然是定位失效（这条老行为别弄丢）
        assert_eq!(
            describe_terminal_failure("导航失败: step AwaitArrival aborted", &[13120, 13136]),
            "定位失效：导航失败: step AwaitArrival aborted（本体故障码 13120 / 13136）"
        );
        // 没有定位类告警码就保持原文
        assert_eq!(
            describe_terminal_failure("导航失败: step AwaitArrival aborted", &[12608]),
            "导航失败: step AwaitArrival aborted"
        );
    }

    /// 定位类失败的分类：中英关键词 / 故障码都认，低电不算
    #[test]
    fn classifies_localization_failures() {
        // 起步定位守卫的中文文案
        assert!(is_localization_failure(
            "定位未就绪：等待定位收敛超时（90s）"
        ));
        // 巡检途中持续丢定位
        assert!(is_localization_failure(
            "定位失效：5009 定位状态 122（定位丢失）"
        ));
        // 本体原文可能是英文
        assert!(is_localization_failure(
            "localization lost while navigating"
        ));
        // 只给故障码
        assert!(is_localization_failure(
            "导航失败: pose jump dropped（code=13381）"
        ));
        // 低电 / 普通失败不能让平台去重定位重派
        assert!(!is_localization_failure(
            "origin pose 缺失：低电保护中断巡检（min_recharge_battery）"
        ));
        assert!(!is_localization_failure(
            "终点进不去：无有效绕障轨迹（code=13377）"
        ));
    }

    /// 5009 定位状态：121/122/203/210 算丢了，刚起步的 0/1/120 不算
    #[test]
    fn loc_status_loss_classification() {
        for lost in [121, 122, 203, 210] {
            assert!(loc_status_lost(lost), "status={lost} 应判定位丢失");
        }
        for ready in [0, 1, 100, 120] {
            assert!(!loc_status_lost(ready), "status={ready} 不应判定位丢失");
        }
    }

    /// 只剩最后一个点 + 反复规划失败 → 立刻给「终点进不去」的结论
    #[test]
    fn final_point_stall_needs_last_point_and_planning_faults() {
        let window = FINAL_POINT_STALL_WINDOW;
        let faults = [13377, 13377, 13446];
        // 5 个点，已到达第 4 个（0 基 3）→ 只剩最后一个
        let reason = final_point_stall_reason(5, Some(3), window, &faults).expect("应判终点不可达");
        assert!(
            reason.contains("13377") && reason.contains("13446"),
            "{reason}"
        );
        assert!(
            reason.contains("原地待命"),
            "文案要说明停车位语义: {reason}"
        );
        assert!(reason.contains("0.5 m"), "文案要给出可执行的改法: {reason}");

        // 已到达的点更靠前（还在中途）→ 不归这条管
        assert!(final_point_stall_reason(5, Some(2), window, &faults).is_none());
        // 故障次数不够
        assert!(final_point_stall_reason(5, Some(3), window, &[13377, 13377]).is_none());
        // 时间没到窗口
        assert!(
            final_point_stall_reason(5, Some(3), window - Duration::from_secs(1), &faults)
                .is_none()
        );
        // 只有定位类故障：要说的是「修定位」，不能被报成「终点被障碍占据」
        assert!(final_point_stall_reason(5, Some(3), window, &[13120, 13136, 13381]).is_none());
        // 单点航线没有「只剩最后一个点」这回事
        assert!(final_point_stall_reason(1, Some(-1), window, &faults).is_none());
    }

    /// 返回起点 / 充电的任务到过最后一个点后不会再命中（`last_arrived` 已经是 total-1）
    #[test]
    fn final_point_stall_ignores_return_leg() {
        let window = FINAL_POINT_STALL_WINDOW;
        let faults = [13377, 13446, 13377];
        assert!(final_point_stall_reason(3, Some(2), window, &faults).is_none());
    }

    /// 2026-12 现场：前往下一个航点一直刷 `13378 离障碍物太近，等待中`，
    /// 5009 停在「前往 P3」——配了「跳过继续」的现场也得先等段预算跑完才有人管。
    #[test]
    fn a_blocked_mid_route_point_is_reported_before_the_segment_budget_expires() {
        let stalled = WAYPOINT_STALL_WINDOW + Duration::from_secs(6);
        let faults = [13378, 13378, 13378, 13378];
        let reason = waypoint_stall_reason(2, 5, WAYPOINT_STALL_WINDOW, stalled, &faults)
            .expect("中途中点卡住要判出来");
        assert!(reason.contains("P3"), "文案要点名卡住的点: {reason}");
        assert!(reason.contains("13378"), "文案要带码值: {reason}");
        assert!(
            reason.contains("跳过继续") && reason.contains("P4"),
            "文案要写清策略会怎么处理: {reason}"
        );
        // 服务端靠这几个关键字分流：命中任何一个都会绕开航点策略（定位重试 / 不碰）
        assert!(
            !reason.contains("定位")
                && !reason.contains("低电")
                && !reason.contains("急停")
                && !reason.contains("离线"),
            "不能把「目标点被占」写成定位 / 电量 / 急停类失败: {reason}"
        );
    }

    #[test]
    fn a_mid_route_stall_needs_a_next_point_time_and_planning_faults() {
        let window = WAYPOINT_STALL_WINDOW;
        let faults = [13377, 13378, 13446];
        // 刚好到窗口就判（不用再多等）
        assert!(waypoint_stall_reason(2, 5, window, window, &faults).is_some());
        // 时间没到 / 故障不够 / 只有定位类 / 规划类之外的码
        assert!(
            waypoint_stall_reason(2, 5, window, window - Duration::from_secs(1), &faults).is_none()
        );
        assert!(waypoint_stall_reason(2, 5, window, window, &[13378, 13378]).is_none());
        assert!(waypoint_stall_reason(2, 5, window, window, &[13120, 13136, 13381]).is_none());
        assert!(waypoint_stall_reason(2, 5, window, window, &[12672, 13504, 12608]).is_none());
        // 最后一个点归终点那条（停车位文案），单点航线没有「下一个点」
        assert!(waypoint_stall_reason(4, 5, window, window, &faults).is_none());
        assert!(waypoint_stall_reason(0, 1, window, window, &faults).is_none());
    }

    /// 「卡住的是哪个点」= 最近到过的点 + 1；一个点都没到就是本轮起点
    /// （断点续跑不能算成 P1，否则 P4 会被报成 P1）。
    #[test]
    fn the_stalled_target_is_the_point_we_are_heading_to() {
        assert_eq!(stalled_target(Some(1), 0, 5), 2);
        assert_eq!(stalled_target(None, 3, 5), 3);
        assert_eq!(stalled_target(Some(-1), 3, 5), 3);
        // 全部到过（返程 / 收尾）不会算出越界下标
        assert_eq!(stalled_target(Some(9), 0, 5), 4);
    }

    /// 「航点进不去」的时钟：基线是「本段开始要求它动」，不是「上一次动」。
    ///
    /// 2026-12-04 现场：狗在航点上做作业（停留 + AI + 拍照）一动不动 80 s，下一段刚下发
    /// 就快满窗了，行人一挡（`13378` 每 5 s 一条，3 条只要 15 s）就被判「P{n} 进不去」，
    /// 平台随即按「跳过继续」把整个航点的作业跳掉。
    #[tokio::test(start_paused = true)]
    async fn the_stall_clock_starts_when_the_segment_asks_for_motion() {
        let window = WAYPOINT_STALL_WINDOW;
        let mut stall = StallWatch::new();
        // 上一个航点的停留 / 作业让它 5 分钟没动过
        let unmoved = Some(Duration::from_secs(300));
        stall.observe("navigation.navigating", unmoved, window);
        assert_eq!(
            stall.waiting(unmoved),
            Some(Duration::ZERO),
            "刚下发这一段还不算「停住」"
        );
        tokio::time::advance(Duration::from_secs(60)).await;
        assert_eq!(stall.waiting(unmoved), Some(Duration::from_secs(60)));

        // 狗在走（`unmoved` 掉到窗口以内）→ 下一次卡住重新给一次「让一让」的机会
        stall.observe(
            "navigation.navigating",
            Some(Duration::from_secs(1)),
            window,
        );
        assert!(!stall.excused);

        // 到点停留（巡检由本体执行作业）：阶段不是行进 → 不计时；再起步时重新起算
        tokio::time::advance(Duration::from_secs(600)).await;
        stall.observe("patrol.waiting", Some(Duration::from_secs(600)), window);
        stall.observe("patrol.navigating", unmoved, window);
        assert_eq!(
            stall.waiting(unmoved),
            Some(Duration::ZERO),
            "停留期间的时间不能算成「这个点进不去」"
        );

        // 第一次满窗只让一次（临时障碍物一会儿就走），第二次仍不动才给结论
        tokio::time::advance(window).await;
        assert_eq!(stall.waiting(unmoved), Some(window));
        assert!(stall.excuse(), "第一次满窗应当先让一次");
        assert_eq!(stall.waiting(unmoved), Some(Duration::ZERO));
        tokio::time::advance(window).await;
        assert!(!stall.excuse(), "让过之后就该给结论了");
    }

    /// 短航线不能因为几何估算变宽容：下界仍是 `180 s/点`（老行为）
    #[test]
    fn patrol_timeout_keeps_the_per_point_floor() {
        // 5 个点、相邻 1 m：几何估出来不到 400 s，但下界 5×180 = 900 s
        let points: Vec<Waypoint> = (0..5)
            .map(|i| point(&format!("P{i}"), f64::from(i)))
            .collect();
        assert_eq!(patrol_timeout_secs(&points, 1.2, 5), 900);
        // 单点也是 180 s
        assert_eq!(patrol_timeout_secs(&points[..1], 1.2, 1), 180);
        // 断点续跑只算本轮的 2 个点
        assert_eq!(patrol_timeout_secs(&points[3..], 1.2, 2), 360);
    }

    /// 长航段要按几何放宽：2026-11-27 现场 181 m 的两个点只给 360 s，
    /// 狗差 1 秒跑完却被判「巡检任务超时」
    #[test]
    fn patrol_timeout_grows_with_long_legs() {
        let mut far = point("A", 0.0);
        let mut far2 = point("B", 0.0);
        far2.y = 181.0;
        far.dwell = 5;
        far2.dwell = 5;
        let budget = patrol_timeout_secs(&[far, far2], 1.0, 2);
        // 181 m / 0.4 m/s ≈ 453 s + 作业 + 15% 余量 + 固定开销 → 远超老的 360 s
        assert!(
            budget > 600,
            "181 m 的航段必须给足预算（实际 {budget}s，老逻辑只有 360s）"
        );
        assert!(
            budget < 1800,
            "也不能宽到「狗卡住了要干等半小时」：{budget}s"
        );

        // 里程为 0（原地转圈的配置错误）时不能算成 0 秒
        assert_eq!(
            patrol_timeout_secs(&[point("A", 1.0), point("B", 1.0)], 1.0, 2),
            360
        );
    }

    /// 导航模式是**按段**下发的：段预算必须把「进入本段的那条腿」算进去。
    ///
    /// 2026-12-03 `TK-1203-30`：P9→P10 直线 80.8 m、一段只有一个目标，预算却只有
    /// 180 s（`points` 里只有目标点，`route_length` 算出的里程是 0），平台看到的文案是
    /// 「本段 1 个目标，超时预算 180s」。上一腿 P8→P9 的 114 m 同样是 180 s，实测跑了
    /// ~145 s，只差 35 s 就误判。
    #[test]
    fn navigation_budget_counts_the_leg_into_the_segment() {
        let p9 = Waypoint {
            name: "新航点 9".to_string(),
            x: -97.49,
            y: -130.335,
            dwell: 10,
            heading: 0.0,
            actions: vec![],
        };
        let p10 = Waypoint {
            name: "新航点 10".to_string(),
            x: -16.984,
            y: -136.827,
            dwell: 10,
            heading: 0.0,
            actions: vec![],
        };
        let leg = (p10.x - p9.x).hypot(p10.y - p9.y);
        assert!((leg - 80.77).abs() < 0.1, "两点直线距离应当 ~80.8 m：{leg}");

        // 不带进入腿：单目标段永远只有 180 s 下界（老逻辑）
        assert_eq!(patrol_timeout_secs(std::slice::from_ref(&p10), 1.0, 1), 180);
        // 带进入腿：80.8 m / 0.4 m/s ≈ 202 s 行进 + 固定开销 → ~351 s
        let budget = patrol_timeout_secs_from(Some(&p9), std::slice::from_ref(&p10), 1.0, 1);
        assert!(
            (300..=400).contains(&budget),
            "80.8 m 的一段应当拿到 ~351 s 预算（实际 {budget}s）"
        );

        // 进入腿只算里程、不算作业：上一个点配 300 s 录像也不能把本段预算抬起来
        let mut heavy = p9.clone();
        heavy.actions = vec![WaypointAction {
            action_type: "录像采集".to_string(),
            record_seconds: Some(300),
            ..Default::default()
        }];
        assert_eq!(
            patrol_timeout_secs_from(Some(&heavy), std::slice::from_ref(&p10), 1.0, 1),
            budget,
            "上一段的停留 / 录像已经做完了，不许算进本段预算"
        );
    }

    /// 「到底动没动」不能看阶段串：本体受理后第一帧就是
    /// `lifecycle=running stage=navigation.navigating`，那时狗可能一厘米都没走
    /// （2026-12-03 `TK-1203-30`：`progress` 卡在 3.2%、里程不变）。
    #[test]
    fn motion_watch_needs_real_movement_not_the_stage_string() {
        let mut watch = MotionWatch::default();
        // 5009 说在跑、`progress` 纹丝不动、里程只漂了 0.1 m：不算走
        assert!(!watch.observe(Some(3.2), Some(12.4), None));
        assert!(!watch.observe(Some(3.2), Some(12.5), None));
        assert!(!watch.moved());
        // 里程涨够 0.5 m：算真的在走
        assert!(watch.observe(Some(3.2), Some(12.9), None));
        assert!(watch.moved());

        // 只有 progress 的固件（没有里程）也能判
        let mut progress_only = MotionWatch::default();
        assert!(!progress_only.observe(Some(0.0), None, None));
        assert!(!progress_only.observe(Some(1.5), None, None));
        assert!(progress_only.observe(Some(3.0), None, None));

        // 到点下标前进也算（多目标段到达了下一个目标）；0 不算，见 [`MotionWatch`]
        let mut by_index = MotionWatch::default();
        assert!(!by_index.observe(Some(0.0), Some(0.0), Some(-1)));
        assert!(!by_index.observe(Some(0.0), Some(0.0), Some(0)));
        assert!(by_index.observe(Some(0.0), Some(0.0), Some(1)));
    }

    /// 断链后旧 `client` 永久死掉：runner 必须立刻失败，
    /// 不能等满 `180 s/点` 的预算才误报「巡检任务超时」
    /// （2026-11-27 `TK-1127-22`：17:14:03 遥控器抢权断链，17:18:46 判超时，狗 17:22:23 还在跑）
    #[tokio::test]
    async fn body_link_loss_fails_fast_instead_of_waiting_for_the_deadline() {
        let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client.clone());
        // 3 个点 → 预算是 540 s；按老逻辑这个用例要跑 9 分钟
        runner.prepare(plan("往返")).await;
        client.force_link_down();

        let started = tokio::time::Instant::now();
        let error = runner.run().await.expect_err("链路断了必须失败");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "断链要立刻失败，实际等了 {:?}",
            started.elapsed()
        );
        assert!(
            error.contains("本体连接已断开"),
            "要说清是断链，不是「超时」: {error}"
        );
        assert!(!runner.is_running(), "退出后必须复位执行中标记");
    }

    /// 「被新一轮顶替」的标记只属于这一轮：`prepare()` 必须清掉，
    /// 否则同一个 runner 被复用时新版永远不报终态
    #[tokio::test]
    async fn superseded_flag_is_per_round() {
        let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        assert!(!runner.is_superseded());
        runner.mark_superseded();
        assert!(runner.is_superseded());
        runner.prepare(plan("往返")).await;
        assert!(
            !runner.is_superseded(),
            "新一轮 prepare 必须清掉上一轮的顶替标记"
        );
    }

    /// 起步卡住：`5001` 已经给了 task_id，但本体一直没驱动底盘（现场：定位已收敛、
    /// 手柄能看到任务地图，狗就是不动、尾巴灯停在普通遥控色，人工点「暂停 → 继续」
    /// 立刻变绿运动）。客户端必须**自动补那一下**，而不是无声挂住。
    #[tokio::test]
    async fn accepted_but_stalled_task_gets_an_automatic_pause_resume() {
        let (host, events) = crate::body::mock_body::start_stalled_patrol(
            0,
            Duration::from_millis(50),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        // 起步看门狗是**巡检（kind=4）**独有的行为（默认形态已是 navigation，这里显式切回来）
        runner.set_mode(DispatchMode::Patrol).await;
        // 把看门狗窗口缩短到用例尺度（现场默认 60s / 150s）
        runner
            .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(5))
            .await;
        runner.prepare(plan("往返")).await;
        let outcome = tokio::time::timeout(Duration::from_secs(30), runner.run())
            .await
            .expect("看门狗应该把卡住的任务踢起来，而不是干等到总超时")
            .expect("巡检应该跑完");
        assert!(
            outcome.success,
            "自动补暂停/恢复后任务必须能跑完: {outcome:?}"
        );

        let log = events.lock().await.clone();
        let create = log
            .iter()
            .position(|event| event == "5000:4")
            .unwrap_or_else(|| panic!("应该发过 5000 kind=4：{log:?}"));
        let after: Vec<&String> = log.iter().skip(create + 1).collect();
        let pause = after
            .iter()
            .position(|event| *event == "5004")
            .unwrap_or_else(|| panic!("起步卡住必须自动补一次暂停（5004）：{log:?}"));
        assert!(
            after.iter().skip(pause + 1).any(|event| *event == "5006"),
            "暂停之后必须补恢复（5006），否则本体一直停在暂停态：{log:?}"
        );
        // 只踢一次：跑起来之后不许再反复暂停/恢复（会打断真实航点作业）
        assert_eq!(
            log.iter().filter(|event| *event == "5004").count(),
            1,
            "看门狗只该踢一次：{log:?}"
        );
        assert_eq!(
            log.iter().filter(|event| *event == "5000:4").count(),
            1,
            "踢一下就够，不该重新下发任务：{log:?}"
        );
    }

    /// 导航段「受理了但没驱动底盘」：补一次「暂停 → 继续」把狗踢起来，这一段应当正常跑完。
    ///
    /// 现场 2026-12-03 `TK-1203-30` 第 10 点：本体给了 task_id、5009 一路
    /// `lifecycle=running stage=navigation.navigating`，狗在 P9 上一厘米没动（本体停在
    /// `remote` 模式、`ctrl_source=1`），老逻辑只能干等到 180 s 报一句「导航任务超时」。
    #[tokio::test]
    async fn navigation_segment_nudges_when_the_body_never_moves() {
        let (host, events) = crate::body::mock_body::start_stalled_navigation(
            0,
            Duration::from_millis(100),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;
        // 1315 的 1Hz 推送要一会儿才到，先把控制源写成现场那个值（APP 占着控制权）
        runner.set_state(robot_state_with(1, 12.4).await).await;
        // 把看门狗窗口缩到用例尺度（现场默认 60s / 150s）
        runner
            .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(10))
            .await;

        let plan = plan("原地待命");
        let entry = point("A", 0.0);
        let target = point("B", 80.8);
        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            runner.run_navigation_segment(&plan, Some(&entry), std::slice::from_ref(&target), 1, 2),
        )
        .await
        .expect("看门狗应该把卡住的段踢起来，而不是干等到段预算");
        assert!(
            outcome.is_ok(),
            "补一次暂停/恢复后本体真的起步，这一段应当成功: {outcome:?}"
        );

        let log = events.lock().await.clone();
        let pause = log
            .iter()
            .position(|event| event == "5004")
            .unwrap_or_else(|| panic!("底盘没动必须自动补一次暂停（5004）：{log:?}"));
        // 现场口径（2026-12-03）：光重发 1204 不够（第一次会「回了 1205 但没真生效」），
        // 卡住时要连切导航模式一起做（与远程接管同一条路），而且要在补暂停之前。
        let mode_switch = log
            .iter()
            .position(|event| event == "1302:62")
            .unwrap_or_else(|| panic!("卡住时必须强制切一次导航模式（1302 cmd=62）：{log:?}"));
        assert!(
            mode_switch < pause,
            "顺序应该是「先强制拿控制权 + 切模式，再补暂停/恢复」：{log:?}"
        );
        assert!(
            log.iter().skip(pause + 1).any(|event| event == "5006"),
            "暂停之后必须补恢复（5006），否则本体一直停在暂停态：{log:?}"
        );
        // 只踢一次：跑起来之后不许再反复暂停/恢复（会打断段内作业）
        assert_eq!(
            log.iter().filter(|event| *event == "5004").count(),
            1,
            "看门狗只该踢一次：{log:?}"
        );
    }

    /// 补过「暂停 / 恢复」还是不动：结论必须是「没驱动底盘 + 谁占着控制权」，
    /// 而不是一句看不出原因的「导航任务超时」。
    #[tokio::test]
    async fn navigation_segment_reports_no_drive_instead_of_a_bare_timeout() {
        let (host, _events) = crate::body::mock_body::start_never_moving_navigation(
            0,
            Duration::from_millis(100),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;
        runner.set_state(robot_state_with(1, 12.4).await).await;
        runner
            .set_start_watchdog(Duration::from_millis(300), Duration::from_millis(1200))
            .await;

        let plan = plan("原地待命");
        let entry = point("A", 0.0);
        let target = point("B", 80.8);
        let error = tokio::time::timeout(
            Duration::from_secs(20),
            runner.run_navigation_segment(&plan, Some(&entry), std::slice::from_ref(&target), 1, 2),
        )
        .await
        .expect("看门狗必须给结论，而不是干等到段预算")
        .expect_err("本体一直不动，这一段必须失败");
        assert!(
            error.contains("没驱动底盘"),
            "文案要说清是底盘没被驱动，而不是「超时」: {error}"
        );
        assert!(
            error.contains("ctrl_source=1"),
            "要写清是谁占着控制权（现场是 APP / 平板）: {error}"
        );
        assert!(
            error.contains("progress="),
            "要带上本体自己报的进度，便于对日志: {error}"
        );
        assert!(
            !error.contains("导航任务超时"),
            "已经能判定「没动」了，不许再报成「超时」: {error}"
        );
    }

    /// 目标点被障碍物占了：本体停在原地反复报 `13378 离障碍物太近，等待中`。
    ///
    /// 现场 2026-12（用户反馈）：狗在去下一个航点的路上一路刷这条（级别1），5009 停在
    /// 「前往 P{n}」，既不终态也不报错；配了「跳过继续」的计划也只能等到段预算跑完才
    /// 轮到平台处理。现在客户端当场给结论并**点名卡住的点**，平台的航点异常策略
    /// （`跳过继续` / `重试 N 次`）随即接管（重派载荷带 `startIndex`）。
    #[tokio::test]
    async fn a_blocked_waypoint_fails_fast_with_the_point_name() {
        let (host, _events) = crate::body::mock_body::start_blocked_navigation(
            0,
            Duration::from_millis(100),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        // 本体在旁边每 5s 重推一条（`4021`）；用例里缩成每 50ms 一条，免得“让一次”之后
        // 旧的那几条已经出了计数窗（现场 90s 窗口里会一直重推）
        let feeder = tokio::spawn({
            let client = client.clone();
            async move {
                loop {
                    client.note_fault(13378).await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        });
        for _ in 0..3 {
            client.note_fault(13378).await;
        }
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;
        // 判定窗缩到 300ms：现场是 90 s，用例不干等（两段窗口 = 600ms）
        let window = Duration::from_millis(300);
        runner.set_waypoint_stall_window(window).await;
        // `ctrl_source=3`（本体自己在跑任务）：起步看门狗不插手，只验「规划不出来」这一条
        let state = robot_state_with(3, 12.4).await;
        {
            let mut guard = state.lock().await;
            // 上一个航点的停留 / 作业已经让它一动不动很久了：这段时间**不能**算进
            // 「要求它为 P2 动」的时钟（2026-12-04 现场就是被它凑够了 90 s）
            guard.moved_at =
                Some(std::time::Instant::now() - WAYPOINT_STALL_WINDOW - Duration::from_secs(30));
        }
        runner.set_state(state).await;
        let started = tokio::time::Instant::now();

        let plan = plan("原地待命");
        // 5 个点的路线，这一段从 P2（下标 1）起、目标是 P2：卡住的就是 P2
        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            runner.run_navigation_segment(&plan, Some(&point("A", 0.0)), &[point("C", 20.0)], 1, 5),
        )
        .await
        .expect("停在原地 + 反复规划失败应当当场给结论，而不是等段预算");
        feeder.abort();
        let reason = outcome.expect_err("这一段本来就到不了，必须报失败");
        assert!(
            started.elapsed() >= Duration::from_millis(500),
            "第一次满窗先让一次（障碍物可能一会儿就走），不许一满窗就判死：实际 {:?}",
            started.elapsed()
        );
        assert!(reason.contains("P2 进不去"), "文案要点名卡住的点: {reason}");
        assert!(reason.contains("13378"), "文案要带本体码值: {reason}");
        assert!(
            reason.contains("跳过继续"),
            "要告诉现场平台的异常策略会怎么处理: {reason}"
        );
    }

    /// 上一个航点停留 / 作业一动不动，**不能**算进「要求它为这个点动」的时钟。
    ///
    /// 2026-12-04 现场：狗刚到点上做作业（停留 + AI + 拍照）站了 80 s，下一段刚下发又
    /// 碰上有人挡路，十几秒就被当成「停了 90 s + 3 次规划失败」，平台按「跳过继续」把整个
    /// 航点跳掉——而那个人一会儿就走开了。这里的窗口缩到 2 s：老逻辑（基线是「上一次动」）
    /// 在**第一帧**就满窗，新逻辑要 2 × 2 s 才给结论。
    #[tokio::test]
    async fn a_long_dwell_before_the_segment_is_not_a_stall() {
        let (host, _events) = crate::body::mock_body::start_blocked_navigation(
            0,
            Duration::from_millis(100),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        for _ in 0..3 {
            client.note_fault(13378).await;
        }
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;
        runner
            .set_waypoint_stall_window(Duration::from_secs(2))
            .await;
        let state = robot_state_with(3, 12.4).await;
        {
            let mut guard = state.lock().await;
            // 上一个航点的停留 / 作业：已经一动不动 200 s
            guard.moved_at = Some(std::time::Instant::now() - Duration::from_secs(200));
        }
        runner.set_state(state).await;

        let plan = plan("原地待命");
        let outcome = tokio::time::timeout(
            Duration::from_millis(2500),
            runner.run_navigation_segment(&plan, Some(&point("A", 0.0)), &[point("C", 20.0)], 1, 5),
        )
        .await;
        assert!(
            outcome.is_err(),
            "上一段停留的时间不许算成「这一段 P2 进不去」: {outcome:?}"
        );
    }

    /// 本体自己在跑任务时（`ctrl_source = 3`）不许乱判：那类固件的 `progress` 可能是
    /// 「到点数」口径（一段一个目标时永远是 0），拿它判死会把健康任务错杀。
    #[tokio::test]
    async fn navigation_segment_owned_by_the_body_is_never_nudged() {
        let (host, events) =
            crate::body::mock_body::start_with_log(0, Duration::from_millis(50), vec![], true)
                .await
                .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;
        runner.set_state(robot_state_with(3, 12.4).await).await;
        runner
            .set_start_watchdog(Duration::from_millis(10), Duration::from_millis(200))
            .await;

        let plan = plan("原地待命");
        let entry = point("A", 0.0);
        let target = point("B", 80.8);
        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            runner.run_navigation_segment(&plan, Some(&entry), std::slice::from_ref(&target), 1, 2),
        )
        .await
        .expect("段执行不该挂住");
        assert!(outcome.is_ok(), "健康的一段必须跑完: {outcome:?}");
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "5004" || event == "5006"),
            "控制权在本体的任务里时不许插暂停/恢复：{log:?}"
        );
    }

    /// 暂停不从预算里扣时长的话，一段 180 s 的导航 / 巡检任务只要暂停满 3 分钟
    /// 就会被判「超时」（2026-12-02 `TK-1127-21` 现场就是这样：16:05:45 点「暂停」→
    /// 16:08:22 发 `5002` → 16:08:45 上报「异常」→ 平台 20 s 后自动重派，狗又跑了起来）。
    #[tokio::test(start_paused = true)]
    async fn pausing_does_not_burn_the_segment_budget() {
        let mut clock = PauseClock::new(Duration::from_secs(180));

        // 正常跑 100 s：还剩 80 s
        tokio::time::advance(Duration::from_secs(100)).await;
        assert!(!clock.expired());
        assert!(clock.remaining() <= Duration::from_secs(80));

        // 暂停：等 10 分钟也不许判超时，等帧窗口换成短轮询
        assert_eq!(clock.sync(true), None, "刚进入暂停没有「恢复时长」可报");
        assert!(clock.is_paused());
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(!clock.expired(), "暂停期间不许判超时");
        assert_eq!(clock.remaining(), PAUSED_POLL);

        // 恢复：暂停的 600 s 全部退回预算，剩的还是那 ~80 s
        let paused_for = clock
            .sync(false)
            .expect("恢复要报暂停时长，调用方拿它后移看门狗起点");
        assert_eq!(paused_for, Duration::from_secs(600));
        assert!(!clock.is_paused());
        assert!(!clock.expired(), "恢复瞬间不能直接判超时");
        assert!(clock.remaining() > Duration::from_secs(70));

        // 恢复后还要再走满剩下的预算才超时
        tokio::time::advance(Duration::from_secs(79)).await;
        assert!(!clock.expired());
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(clock.expired(), "恢复后按剩余预算判超时");
        assert_eq!(clock.paused_total, Duration::from_secs(600));
    }

    /// 暂停期间**不许**补「暂停 / 恢复」：那一下等于替操作员把暂停解开
    ///
    /// 起步看门狗（`nudge_stalled_start`）本来是为了「受理了但狗不动」，
    /// 而人工暂停时「不动」正是期望行为。
    #[tokio::test]
    async fn a_paused_task_never_gets_the_start_nudge() {
        let (host, events) = crate::body::mock_body::start_stalled_patrol(
            0,
            Duration::from_millis(50),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = Arc::new(RouteRunner::new(client));
        // 看门狗窗口缩到用例尺度（现场默认 60s / 150s）
        runner
            .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(30))
            .await;
        runner.prepare(plan("往返")).await;
        // 人工暂停（`prepare` 会清标记，所以要在它之后按）
        runner.control(Control::Pause).await.expect("暂停失败");

        let run = tokio::spawn({
            let runner = runner.clone();
            async move { runner.run().await }
        });
        // 看门狗 300 ms 就到点；等 1.5 s，若有“帮忙”就会看到 5004 / 5006
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "5004"),
            "暂停期间不能补 5004（会把操作员按下的暂停解开）：{log:?}"
        );
        assert!(
            !log.iter().any(|event| event == "5006"),
            "暂停期间更不能补 5006（那就是继续跑）：{log:?}"
        );

        // 人工取消收尾（否则用例会挂到预算用完）
        runner.control(Control::Cancel).await.expect("取消失败");
        let outcome = tokio::time::timeout(Duration::from_secs(15), run)
            .await
            .expect("取消后必须尽快退出，不能干等 180 s 预算")
            .expect("run 任务不应 panic")
            .expect("取消是正常收尾（`ExecutionOutcome{success:false}`），不是 panic / 报错");
        assert!(
            !outcome.success && outcome.message.contains("取消"),
            "暂停 + 取消的任务不该跑完：{outcome:?}"
        );
    }

    /// 起步阶段（载图 / 重定位 / 采起点位姿）的 `121` 是**过程**，不能算「定位失效」
    #[test]
    fn start_stages_do_not_count_as_localization_lost() {
        for stage in [
            "patrol.preparing",
            "patrol.localizing",
            "patrol.capturing_origin",
        ] {
            assert!(
                in_patrol_start_stage("running", stage),
                "{stage} 阶段本体正在载图重定位，不能判定位失效"
            );
        }
        // 还在等本体停稳（current_task 为空、在 pending_task 里）
        assert!(in_patrol_start_stage("pending", ""));
        // 真的在路上才算
        for stage in [
            "patrol.navigating",
            "patrol.point_arrived",
            "patrol.retrying",
        ] {
            assert!(
                !in_patrol_start_stage("running", stage),
                "{stage} 是在跑途中，定位掉了就该报"
            );
        }
    }

    /// 切导航模式（`1302 cmd=62`）必须在载图定位（`4030`）**之前**发出（真要重定位时）。
    ///
    /// 反过来（定位收敛后再切模式）会把定位上下文重置掉，现场表现就是：
    /// 「下发后 5 s 内定位准确一次 → 1~2 s 后位姿飘走 → 再过半分钟才重新收敛、狗才动」。
    /// 切模式现在由 `handlers/task.rs` → `body/locate.rs::ensure_localized` 在**确定要走
    /// 4030** 时才发（已是「本任务地图 + 100」时连它一起跳过，免得把好定位重置掉），
    /// 所以 runner 里**不许**再补一发 cmd=62。
    #[tokio::test]
    async fn navigation_mode_is_switched_before_locating_not_after() {
        let (host, events) =
            crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
                .await
                .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        // 照 `handlers/task.rs` 的真实顺序走一遍：切导航模式 → 4030 定位收敛 → 执行
        crate::zhpro::teleop::enter_navigation_mode(&client)
            .await
            .expect("切导航模式失败");
        crate::zhpro::mapping::relocalize(
            &client,
            "/ota/alg_data/map/history_map/2026_11_10_16_15_06",
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("载图定位失败");
        let runner = RouteRunner::new(client.clone());
        // 这条用例断言的是巡检（kind=4）的报文顺序：默认形态已是 navigation，显式切回来
        runner.set_mode(DispatchMode::Patrol).await;
        runner.prepare(plan("往返")).await;
        runner.run().await.expect("巡检应该能跑完");

        let log = events.lock().await.clone();
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .unwrap_or_else(|| panic!("应该发过 4030：{log:?}"));
        assert!(
            !log.iter().skip(locate + 1).any(|event| event == "1302:62"),
            "4030 收敛之后又在切导航模式（会把定位重置、白白多花 30s 重定位）：{log:?}"
        );
        assert!(
            log.iter().skip(locate + 1).any(|event| event == "5000:4"),
            "定位之后仍要下发巡检任务：{log:?}"
        );
    }

    /// `13897` 重试时**不许**补 `1302 cmd=62`：`4030` 刚收敛的定位会被它重置掉。
    ///
    /// 2026-12-01 `TK-1201-24` 现场：11:46:05 定位 100 → 11:46:06 5000 回 13897 →
    /// 重试前补的 cmd=62 在 11:46:11 把定位重置成 0 → 11:46:12~11:46:31 白做一次
    /// 全量重定位，狗 11:46:33 才动（「准过一次 → 飘走 → 过半分钟」）。
    #[tokio::test]
    async fn capability_busy_retry_does_not_reset_localization() {
        let (host, events) = crate::body::mock_body::start_busy_patrol_once(
            0,
            Duration::from_millis(100),
            vec![],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        // 照 `handlers/task.rs` 的真实顺序：切导航模式 → 4030 收敛 → 执行
        crate::zhpro::teleop::enter_navigation_mode(&client)
            .await
            .expect("切导航模式失败");
        crate::zhpro::mapping::relocalize(
            &client,
            "/ota/alg_data/map/history_map/2026_11_10_16_15_06",
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("载图定位失败");
        let runner = RouteRunner::new(client.clone());
        // 同上：断言的是巡检（kind=4）的 5000 重试顺序
        runner.set_mode(DispatchMode::Patrol).await;
        runner.prepare(plan("往返")).await;
        runner.run().await.expect("13897 重试后巡检应该能跑完");

        let log = events.lock().await.clone();
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .unwrap_or_else(|| panic!("应该发过 4030：{log:?}"));
        assert!(
            !log.iter().skip(locate + 1).any(|event| event == "1302:62"),
            "13897 重试时又切了导航模式，会把刚收敛的定位重置掉：{log:?}"
        );
        assert!(
            log.iter().filter(|event| *event == "5000:4").count() >= 2,
            "应该有一次 5000 被 13897 拒、重试后再发一次：{log:?}"
        );
    }

    /// 导航模式分段：只在「到点要做作业」的航点（或最后一个点）切段。
    #[test]
    fn navigation_segments_break_at_work_points() {
        let mut points = vec![
            point("A", 0.0),
            point("B", 1.0),
            point("C", 2.0),
            point("D", 3.0),
        ];
        // 全都只有纯导航 → 一条任务跑完
        assert_eq!(plan_segments(&points), vec![0..4]);

        // B 停留 / C 拍照 → 切成 A-B（B 停作业）、C、D 三段
        points[1].dwell = 5;
        points[2].actions.push(WaypointAction {
            action_type: "可见光拍照".to_string(),
            ..Default::default()
        });
        assert_eq!(plan_segments(&points), vec![0..2, 2..3, 3..4]);
    }

    /// 导航载荷严格按协议 §2.5.1.4：`kind=2` + 有序 `goals` + `map_type/goal_type` 一致。
    #[test]
    fn navigation_payload_matches_protocol() {
        let mut p = plan("往返");
        p.map_path = "/ota/alg_data/map/history_map/M".to_string();
        p.road_network = true;
        // 服务端可能透传 0（SDK 的 kGrid）：导航协议只认 1/3，必须归一化
        p.map_type = 0;
        let points = p.waypoints.clone();
        let data = navigation_task_payload(&p, &points, false);

        assert_eq!(data["kind"], TaskKind::Navigation.code());
        assert_eq!(data["record"], false);
        let params = &data["params"];
        assert_eq!(params["map_path"], "/ota/alg_data/map/history_map/M");
        assert_eq!(params["need_locate"], false);
        assert_eq!(params["map_type"], 1, "0 要归一化成 2D 栅格的 1");
        assert_eq!(params["goal_type"], 1, "goal_type 必须与 map_type 一致");
        assert_eq!(params["goals"].as_array().map(Vec::len), Some(3));
        assert_eq!(params["goals"][1]["position"]["x"], 1.0);
        assert!(
            params.get("fence_path").is_none(),
            "没配置围栏就不能带 fence_path（空串会被固件当成非法路径）"
        );

        // 路网地图 → 3/3；有围栏才带 fence_path
        p.map_type = 3;
        p.fence_path = Some("/ota/alg_data/map/fence.geojson".to_string());
        let data = navigation_task_payload(&p, &points, true);
        assert_eq!(data["params"]["map_type"], 3);
        assert_eq!(data["params"]["goal_type"], 3);
        assert_eq!(data["params"]["need_locate"], true);
        assert_eq!(
            data["params"]["fence_path"],
            "/ota/alg_data/map/fence.geojson"
        );
    }

    /// 导航模式真跑一遍（假本体）：按段下发 `5000 kind=2`、不写本体路径、进度按整条路线算。
    #[tokio::test]
    async fn navigation_mode_runs_one_task_per_segment() {
        let (host, events) =
            crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
                .await
                .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;

        // 把业务任务上下文接上：导航模式按段写段起点 / 最后一段标记
        let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
            Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
                task_code: "TK-1".to_string(),
                ..Default::default()
            })));
        runner.set_active(active.clone()).await;

        let mut p = plan("往返");
        p.end_task = "原地".to_string();
        // P2 停留 1s → 第一段停在 P2，第二段跑 P3
        p.waypoints[1].dwell = 1;
        runner.prepare(p).await;
        let out = runner.run().await.expect("导航模式应该能跑完");

        assert!(out.success, "导航模式应该成功: {}", out.message);
        assert_eq!(out.completed_points, 3);
        let log = events.lock().await.clone();
        assert_eq!(
            log.iter().filter(|event| *event == "5000:2").count(),
            2,
            "P2 有停留 → 切成两段导航任务：{log:?}"
        );
        assert!(
            !log.iter().any(|event| event == "4024" || event == "4028"),
            "导航模式不需要写本体 nav_paths：{log:?}"
        );

        let guard = active.lock().await;
        let task = guard.as_ref().expect("业务上下文还在");
        assert!(task.nav_mode);
        assert_eq!(task.nav_total, 3);
        assert_eq!(task.nav_offset, 2, "最后一段从 P3（下标 2）开始");
        assert!(
            !task.nav_final_segment,
            "路线段的终态不是业务终态（段尾还要停住做作业）"
        );
        assert!(!task.nav_return_trip);
    }

    /// 导航模式的「返回起点」：最后一段路线**不算**业务终态（active 留着），
    /// 返程另发一段单目标导航，并打上 `nav_return_trip`（不重跑起点作业）。
    #[tokio::test]
    async fn navigation_mode_returns_to_start_as_a_separate_segment() {
        let (host, events) =
            crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
                .await
                .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        runner.set_mode(DispatchMode::Navigation).await;
        let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
            Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
                task_code: "TK-1".to_string(),
                ..Default::default()
            })));
        runner.set_active(active.clone()).await;

        let mut p = plan("往返");
        p.end_task = "返回起点".to_string();
        runner.prepare(p).await;
        let out = runner.run().await.expect("导航模式应该能跑完");
        assert!(out.success, "导航模式应该成功: {}", out.message);
        assert_eq!(out.completed_points, 3);

        let log = events.lock().await.clone();
        assert_eq!(
            log.iter().filter(|event| *event == "5000:2").count(),
            2,
            "整条路线一段 + 返程一段：{log:?}"
        );
        assert!(
            !log.iter().any(|event| *event == "5014"),
            "返回起点不该走 5014（那是返充）：{log:?}"
        );

        let guard = active.lock().await;
        let task = guard
            .as_ref()
            .expect("返程结束前 active 不能被业务终态清掉");
        assert!(task.nav_return_trip, "返程段不能重跑起点航点的作业");
        assert!(task.nav_final_segment);
        assert_eq!(task.nav_offset, 2, "返程期间进度保持在最后一个航点");
    }

    /// 「本体没驱动底盘」这条结论要能被段循环识别出来（它决定要不要重启算法服务）。
    /// 触发重启却认不出文案 = 强制手段永远不生效，所以这条文案与识别用同一个词。
    #[test]
    fn no_drive_failure_is_recognisable_from_the_message() {
        let message = nav_stall_message(
            1,
            Duration::from_secs(180),
            "running",
            "navigation.navigating",
            Some(19.1),
            Some(1),
            Some("remote"),
        );
        assert!(message.contains("没驱动底盘"), "{message}");
        assert!(is_no_drive_failure(&message), "{message}");
        assert!(message.contains("ctrl_source=1"), "{message}");
        // 「跑得慢」类的超时不算：那是另一条结论，不该触发重启本体
        let timeout = nav_timeout_message(3, Duration::from_secs(540));
        assert!(!is_no_drive_failure(&timeout), "{timeout}");
    }

    /// 强制恢复默认开、但没配 ssh 时 `can_restart_body()` 必须为假：
    /// 现场没配 `[body] ssh_password` 的时候不能去 ssh 一顿乱试。
    #[tokio::test]
    async fn recovery_without_a_restart_job_never_restarts_the_body() {
        let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let runner = RouteRunner::new(client);
        assert!(!runner.can_restart_body().await, "默认没有重启任务");

        let mut recovery = Recovery::default();
        assert!(recovery.force_control, "强制拿控制权默认开");
        recovery.force_control = false;
        runner.set_recovery(recovery).await;
        assert!(!runner.can_restart_body().await);
    }

    /// 强制恢复阶梯的决策：只有「底盘没被驱动 + 还没重启过 + 配了 ssh」才重启本体。
    /// 别的失败（跑得慢、定位失效、取消、断链）一条都不能去动狗。
    #[test]
    fn only_a_no_drive_failure_restarts_the_body_once() {
        let stalled = nav_stall_message(
            1,
            Duration::from_secs(180),
            "running",
            "navigation.navigating",
            Some(19.1),
            Some(1),
            Some("remote"),
        );
        assert!(should_restart_body(&stalled, false, true));
        assert!(
            !should_restart_body(&stalled, true, true),
            "一条任务只重启一次，第二次仍不动就报结论"
        );
        assert!(
            !should_restart_body(&stalled, false, false),
            "没配 ssh / 关掉开关时不能去重启"
        );
        assert!(!should_restart_body("任务已取消", false, true));
        assert!(!should_restart_body(BODY_LINK_LOST, false, true));
        assert!(!should_restart_body("定位失效：not converged", false, true));
    }
}
