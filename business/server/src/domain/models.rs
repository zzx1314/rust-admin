use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sqlx::FromRow;

/// 区分「字段缺失」(None) 与「显式传 null」(Some(None))。
/// 更新接口用它识别「把路线清空为临时路径」这类操作。
pub fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Park {
    pub id: i64,
    pub park_code: String,
    pub park_name: String,
    pub park_description: Option<String>,
    pub park_address: Option<String>,
    pub area: f64,
    pub owner_name: Option<String>,
    pub park_type: Option<String>,
    pub status: String,
    pub color: String,
    pub created_at: String,
    pub updated_at: String,
    pub map_version_id: Option<String>,
    /// 这个园区**绑定**的地图（可多张，第一张是默认；`map_version_id` 就是默认那张）。
    /// 不落在 `parks` 上，由 `handlers/parks.rs` 从 `park_map_bindings` 补进来。
    #[sqlx(skip)]
    pub map_version_ids: Vec<String>,
    pub map_status: String,
    pub zone_count: i64,
    pub device_count: i64,
    pub task_count: i64,
    pub done_count: i64,
    pub created_by: Option<i64>,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapVersion {
    pub id: String,
    /// 归属园区；`None` 表示这张设备地图还没绑定园区（创建园区时挑选后才写入）
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    /// 采集这张地图的设备编号（`devices.device_id`），地图只跟设备有关系
    pub device_code: Option<String>,
    pub map_name: String,
    pub version: String,
    pub frame_id: Option<String>,
    pub crs: Option<String>,
    pub origin: Option<String>,
    pub resolution: Option<String>,
    pub floors: Option<String>,
    pub road_count: i64,
    pub no_go_count: i64,
    pub status: String,
    pub map_hash: Option<String>,
    pub map_width: Option<i64>,
    pub map_height: Option<i64>,
    pub note: Option<String>,
    pub published_at: Option<String>,
    pub created_at: String,
    pub source: String,
    pub source_id: Option<String>,
    pub file_name: Option<String>,
    pub file_path: Option<String>,
    pub file_size: Option<i64>,
    /// 中台地图归属用户（机器狗建图时的 owner）
    pub owner_user_id: Option<i64>,
    pub owner_username: Option<String>,
    /// 机器人本体地图路径，用于自动 / 手动同步去重
    pub source_ref: Option<String>,
    pub route_count: i64,
    pub task_count: i64,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapRefRoute {
    pub id: i64,
    pub route_code: String,
    pub route_name: String,
    pub status: String,
    pub version: String,
    pub point_count: i64,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapRefTask {
    pub id: i64,
    pub task_code: String,
    pub task_name: String,
    pub task_status: String,
    pub route_id: Option<i64>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapRefs {
    pub map: MapVersion,
    pub routes: Vec<MapRefRoute>,
    pub tasks: Vec<MapRefTask>,
    pub device_count: i64,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapRaster {
    pub map_id: String,
    pub image: String,
    pub resolution: Option<String>,
    pub origin: Option<String>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Zone {
    pub id: i64,
    pub park_id: i64,
    pub park_name: Option<String>,
    pub zone_name: String,
    pub zone_type: Option<String>,
    pub frequency: Option<String>,
    pub status: String,
    pub device_count: i64,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<i64>,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: i64,
    pub device_id: String,
    pub model: Option<String>,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub zone_id: Option<i64>,
    pub zone_name: Option<String>,
    pub status: String,
    pub battery: i64,
    /// 联网信号强度（0-100）：板端 WiFi SIGNAL / 4G CSQ 折算，客户端随心跳上报；
    /// 0 = 从未报过（页面显示 `—`）
    pub signal: i64,
    /// 信号来源：`wifi` / `cellular`（4G）；NULL = 老客户端 / 没连网
    pub signal_source: Option<String>,
    pub temperature: f64,
    pub runtime_minutes: i64,
    pub odometer: f64,
    pub position: Option<String>,
    /// 本体当前朝向（度，地图系：0° = +X、逆时针为正）；NULL = 老客户端 / 未上报可信位姿
    pub heading: Option<f64>,
    pub current_task_name: Option<String>,
    pub last_heartbeat: Option<String>,
    pub firmware: Option<String>,
    pub device_ip: Option<String>,
    /// 当前远程接管人；为空表示无人接管，遥控指令一律拒绝
    pub teleop_holder: Option<String>,
    /// 接管时间，用于超时自动释放
    pub teleop_at: Option<String>,
    /// 强制接管标记：1 = 跳过 `ctrl_source = 3`（遥控器抢占）这一条健康门禁
    ///
    /// 遥控器关了但本体还在报 `ctrl_source = 3` 时，运维可二次确认后强制接管；
    /// 其余门禁（离线 / `sdk_node` / 急停 / 卧倒）照旧生效。释放接管或掉线时清零。
    pub teleop_force: bool,
    /// 本体链路是否在线：0 表示客户端处于模拟模式 / 本体掉线，电量等数值不可信
    pub body_online: bool,
    /// 客户端工作模式：robot（接本体）/ sim（纯模拟）/ NULL（未上报）
    pub run_mode: Option<String>,
    /// 充电状态：本体 1315 上报（充电桩接入 / 电池电源状态），不是按电量猜的
    pub charging: bool,
    /// 本体工作模式：1315 `mode`（协议里的 MachineStatus），如 `remote`
    pub robot_mode: Option<String>,
    /// 定位状态：智航 5009 `loc_state.status`（100 正常 / 122 丢失 / 210 失败）
    pub loc_status: i64,
    /// 机器人当前生效地图（业务侧 mapId）；为空表示未上报或未载图
    pub active_map_id: Option<String>,
    /// 设备管理里人工选定的地图（园区绑定集合里的某一张）；为空 = 跟随园区默认基线。
    /// 与 `active_map_id` 区分：后者是设备心跳上报的当前生效图。
    pub map_version_id: Option<String>,
    /// 控制源：0 未知 / 1 APP / 2 SDK / 3 其他（含硬件遥控器）
    pub ctrl_source: i64,
    /// RoamerX 控制权被**其他客户端**持有时的 `client_id`（智航 `1205` / `1523`），
    /// NULL / 0 = 控制权在本端或无人持有。
    ///
    /// 与 `ctrl_source` 互补：别人走 control 通道拿 1204 时固件可能仍报
    /// `ctrl_source=1`；我们自己的任务在跑时又会常驻 3，边沿判据看不出来。
    pub ctrl_owner: Option<i64>,
    /// 控制权**确实像**被外部抢占（服务端结论，心跳每帧重算）。
    ///
    /// `ctrl_source = 3` 本身不是结论：我们自己的任务在跑、或者任务刚结束 /
    /// 刚返回起点（本体还没把导航能力交回来，宽限 `CTRL_PREEMPT_RELEASE_GRACE_SECS`）
    /// 时也会报 3。前端只按这个字段弹「控制权不在平台」/ 标「控制权被占用」，
    /// `ctrl_source` 仍是原始读数（遥控 / 下发的门禁照旧按它拦）。
    pub ctrl_preempt: bool,
    /// 运动状态：1315 `motion_status`（卧倒时摇杆不走）
    pub motion_status: Option<String>,
    /// 1315 `estop.software`：软件急停是否按下；true 时禁止遥控/任务
    pub estop_software: Option<bool>,
    /// 1207 `modules[]` 的 `sdk_node`：本体算法节点是否就绪
    pub sdk_node_available: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: i64,
    pub task_code: String,
    pub task_name: String,
    pub task_type: Option<String>,
    pub execute_mode: Option<String>,
    /// 结束动作（返航开关）：`NULL` 跟随路线 / `none` / `return_to_start` /
    /// `return_to_charge`，见 [`crate::device::dispatch::resolve_task_end`]。
    pub end_task: Option<String>,
    /// 计划级「仅夜间自动开灯」：勾上时航点动作上的 `lightFill` / `lightLed` 只在
    /// 板端夜间时间窗内生效（`LIGHT_NIGHT_START`/`LIGHT_NIGHT_END`，默认 18:00-06:00）。
    /// 见迁移 030。
    pub light_night_only: bool,
    /// 计划级「自动开灯」的两盏灯：任一为真就以计划为准（见迁移 032）。
    ///
    /// `true` = 航点动作里的 `lightFill` / `lightLed` 不再生效，任务开始→终态全程开灯。
    pub light_fill: bool,
    pub light_led: bool,
    /// 计划级「仅夜间」的自定义时段（`HH:MM`，可跨零点；见迁移 033）。
    /// 都为空 = 用板端默认（`LIGHT_NIGHT_START`/`LIGHT_NIGHT_END`）。
    pub light_night_start: Option<String>,
    pub light_night_end: Option<String>,
    /// 计划级定位容错：定位类失败后**自动从断点重新派单**的次数（迁移 040）。
    ///
    /// 一次重试 = 一条完整的 `task_dispatch`（客户端重新载图定位，有断点就从断点继续），
    /// 同时覆盖「在该路段起步时定位不收敛」与「巡检途中定位失效」。
    pub locate_retries: i64,
    /// 计划级定位容错：客户端**单次**载图重定位等收敛的上限（秒，原来硬编码 60）。
    pub locate_timeout_secs: i64,
    /// 本轮已经自动重试过几次：与 [`Self::locate_retries`] 一起构成重试预算，
    /// 人工下发 / 任务完成时清零。
    pub locate_retry_count: i64,
    /// **本轮**下发的起点航点（0 基，迁移 041）。
    ///
    /// 每次下发由 `push_task_dispatch` 写成载荷里的 `startIndex`。航点异常策略
    /// （`routeData.points[].onFail`）用它兜住「同一轮的第二条异常上报把断点算回
    /// 被跳过的点」：目标点取 `max(resume_index, waypoint_round_start)`。
    pub waypoint_round_start: i64,
    /// 当前正在按「重试 N 次」重试的航点（0 基；`None` = 没有在重试）。
    /// 目标点变了就重新计数，见 `gateway::tasks::maybe_auto_retry_waypoint`。
    pub waypoint_retry_point: Option<i64>,
    /// 该航点已经自动重试过几次（与 `onFail` 里的 N 一起构成预算）。
    pub waypoint_retry_count: i64,
    /// **连续失败次数**（迁移 044）：只在「执行中 → 异常」这一跳 +1，
    /// 超过熔断窗口重算，任务「已完成」清零。
    ///
    /// 与 `locate_retry_count` / `waypoint_retry_count` 的区别：那两个是**预算**
    /// （人工拖回待执行会清零），这个是**计划健康度**（只看有没有真的跑成过）。
    /// 自动重派在它达到熔断阈值时直接停手，见 `gateway::tasks::auto_retry_blocked`。
    pub fail_streak: i64,
    /// 这一串连续失败的第一条时间（判断熔断窗口是否还新鲜）。
    pub fail_streak_started_at: Option<String>,
    /// **本轮**平台已经自动重派过几次（迁移 044）。人工下发 / 任务完成清零。
    ///
    /// 卡片上据此显示「本轮自动重试 N 次」：不然「异常 → 执行中」看起来像平台自己乱跑。
    pub auto_retry_count: i64,
    /// 最近一次自动重派的时间。
    pub auto_retry_at: Option<String>,
    /// **本轮**按航点异常策略「跳过继续」跳过了几个航点（迁移 045）。
    ///
    /// 与 `auto_retry_count` 的区别：那个是「平台又跑了一遍」，这个是「这一轮有几个点
    /// 的作业没做」。任务「已完成」**不清零**——「跑完了但有 2 个点没做」正是现场最
    /// 容易误解的那句话，卡片 / 列表 / 详情都靠它说话；人工下发或拖回待执行才清零。
    pub skipped_waypoints: i64,
    /// 本轮被跳过的航点下标（0 基，`routeData.points` 下标；迁移 046）。
    ///
    /// 数量（`skipped_waypoints`）只能提示「少了作业」，要对到地图上 / 说出是哪几个点，
    /// 必须知道下标。库里存逗号分隔的 TEXT（只追加 / 整列清空），对外是数组。
    pub skipped_waypoint_indexes: Vec<i64>,
    pub level: Option<String>,
    pub device_id: Option<i64>,
    pub device_code: Option<String>,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub zone_id: Option<i64>,
    pub zone_name: Option<String>,
    pub route_id: Option<i64>,
    pub route_code: Option<String>,
    pub route_name: Option<String>,
    pub plan_start: Option<String>,
    pub plan_end: Option<String>,
    /// 周期日（`1,2,3,4,5`；1=周一 … 7=周日），空 = 每天都执行
    pub schedule_days: Option<String>,
    /// 最近一次「到点下发」的日期（`YYYY-MM-DD`）：同一窗口内不重复下发
    pub last_dispatched_on: Option<String>,
    /// 发布状态：`草稿` / `已发布`。只有「已发布」的计划才会被自动调度
    /// （`schedule::is_published`），草稿只保存、不下发。与执行状态 `task_status` 是两回事。
    pub publish_status: String,
    /// 最近一次发布的时间（撤回不清空，用于回溯这一版从什么时候开始自动跑）
    pub published_at: Option<String>,
    pub task_status: String,
    pub progress: i64,
    /// 最近一次上报的「已到达航点」0 基下标（= 客户端 `waypointIndex` / 5009 `detail_index`）。
    /// 只用于「中断后从哪继续」，不参与下发。
    pub last_waypoint_index: Option<i64>,
    /// 断点续跑：下次下发从这个航点（0 基，`routeData.points` 下标）开始。
    ///
    /// `NULL` = 从起点跑。只有人工「从断点继续」（`POST /tasks/{id}/dispatch` 带
    /// `resume`）才会把它带进下发载荷 `startIndex`；执行完成 / 拖回待执行都会清掉。
    pub resume_index: Option<i64>,
    pub dispatch_policy: Option<String>,
    pub description: Option<String>,
    /// 智航 Pro 本体侧任务标识
    pub robot_task_id: Option<String>,
    /// 智航 Pro 执行阶段（mapping.* / navigation.* / patrol.* / recharge.* …）
    pub robot_stage: Option<String>,
    pub robot_updated_at: Option<String>,
    /// **下发时**的路线快照（迁移 048；老任务为 `None`）。
    ///
    /// 形状：`{routeId, routeCode, routeName, mapVersionId, routeData, frozenAt}`。
    /// 任务地图 / 事件文案要画的是「这条任务收到的那份坐标」，不是 `routes` 里现在
    /// 那份：路线可以在发布后继续拖点 / 换朝向 / 重排，而历史任务的规划线、狗点位、
    /// 跳过航点下标都是按下发时的坐标算的。只用它展示，**不参与下发**
    /// （下发读 `routes.route_data`，要带断点 / 结束动作等任务级字段）。
    ///
    /// 2026-12-14 现场：路线 39 在 11:29:45 被改过，回看 11:15 那轮就成了一条停在
    /// 「半路」的规划线 + 狗不在航点图标上（旧 P1 17.43,-78.40 → 现在 11.582,-76.85）。
    pub route_snapshot: Option<serde_json::Value>,
    /// 路线快照的轻量版本号（迁移 050）：每次真正下发写下快照就 +1。
    ///
    /// 列表不能带整份 `routeSnapshot`（几 KB~几十 KB × N 条），但前端需要知道
    /// 「弹窗开着期间有没有又下发过一轮」（心跳补发 / 自动重派 / 从断点继续）。
    /// 前端拿它与已加载的快照版本比对，变了才重取 `/tasks/{id}`。
    /// `0` = 从没冻结过快照（老任务 / 临时路径）。
    pub route_snapshot_version: i64,
    /// 验收任务对应的原巡检计划（迁移 055）；普通任务为 `None`
    pub verify_source_task_id: Option<i64>,
    /// 验收任务只执行的航点下标（0 基，`routeData.points`）
    pub verify_points: Vec<i64>,
    /// 验收任务只执行的航段下标（0 基，起点航点下标；最后一个点 = returnLeg）
    pub verify_legs: Vec<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<i64>,
}

/// `"1,4"` → `[1, 4]`：跳过的航点下标（脏值 / 空值一律忽略，不让一条坏数据把任务接口打挂）。
fn parse_index_list(raw: Option<&str>) -> Vec<i64> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut list: Vec<i64> = raw
        .split(',')
        .filter_map(|item| item.trim().parse::<i64>().ok())
        .filter(|index| *index >= 0)
        .collect();
    list.sort_unstable();
    list.dedup();
    list
}

/// 跳过的航点下标 → 事件文案用的「第 2、5 个航点」；没有 / 坏值给空串。
pub fn skip_index_labels(raw: Option<&str>) -> String {
    let list = parse_index_list(raw);
    if list.is_empty() {
        return String::new();
    }
    let text: Vec<String> = list
        .iter()
        .map(|index| (index + 1).to_string())
        .collect();
    format!("（第 {} 个航点）", text.join("、"))
}

/// `tasks` 的**持久化投影**：`TASK_SELECT`（任务行 + 设备/园区/区域/路线名称）1:1 对应。
///
/// 为什么和 [`Task`] 分开：
///
/// - 这是**库里的形状**：迁移加一列、改一个 join 都动这里，前端不该被动跟着变；
///   以前 `Task` 同时是 `FromRow` 和响应体，加一列就等于改了 HTTP 契约；
/// - 反过来，`Task` 是**对外的形状**：要不要把新列给前端、叫什么名字，
///   在 `From` 里显式决定，而不是被数据库推着走。
///
/// 集成测试也可以直接用它取行（`query_as::<_, TaskRow>` + `.into()`）。
#[derive(Debug, FromRow)]
pub struct TaskRow {
    pub id: i64,
    pub task_code: String,
    pub task_name: String,
    pub task_type: Option<String>,
    pub execute_mode: Option<String>,
    pub end_task: Option<String>,
    pub light_night_only: bool,
    pub light_fill: bool,
    pub light_led: bool,
    pub light_night_start: Option<String>,
    pub light_night_end: Option<String>,
    pub locate_retries: i64,
    pub locate_timeout_secs: i64,
    pub locate_retry_count: i64,
    pub waypoint_round_start: i64,
    pub waypoint_retry_point: Option<i64>,
    pub waypoint_retry_count: i64,
    pub fail_streak: i64,
    pub fail_streak_started_at: Option<String>,
    pub auto_retry_count: i64,
    pub auto_retry_at: Option<String>,
    pub skipped_waypoints: i64,
    pub skipped_waypoint_indexes: Option<String>,
    pub level: Option<String>,
    pub device_id: Option<i64>,
    pub device_code: Option<String>,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub zone_id: Option<i64>,
    pub zone_name: Option<String>,
    pub route_id: Option<i64>,
    pub route_code: Option<String>,
    pub route_name: Option<String>,
    pub plan_start: Option<String>,
    pub plan_end: Option<String>,
    pub schedule_days: Option<String>,
    pub last_dispatched_on: Option<String>,
    pub route_snapshot_version: i64,
    pub publish_status: String,
    pub published_at: Option<String>,
    pub task_status: String,
    pub progress: i64,
    pub last_waypoint_index: Option<i64>,
    pub resume_index: Option<i64>,
    pub dispatch_policy: Option<String>,
    pub description: Option<String>,
    pub robot_task_id: Option<String>,
    pub robot_stage: Option<String>,
    pub robot_updated_at: Option<String>,
    pub verify_source_task_id: Option<i64>,
    pub verify_points: Option<String>,
    pub verify_legs: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<i64>,
}

impl From<TaskRow> for Task {
    fn from(row: TaskRow) -> Self {
        Self {
            id: row.id,
            task_code: row.task_code,
            task_name: row.task_name,
            task_type: row.task_type,
            execute_mode: row.execute_mode,
            end_task: row.end_task,
            light_night_only: row.light_night_only,
            light_fill: row.light_fill,
            light_led: row.light_led,
            light_night_start: row.light_night_start,
            light_night_end: row.light_night_end,
            locate_retries: row.locate_retries,
            locate_timeout_secs: row.locate_timeout_secs,
            locate_retry_count: row.locate_retry_count,
            waypoint_round_start: row.waypoint_round_start,
            waypoint_retry_point: row.waypoint_retry_point,
            waypoint_retry_count: row.waypoint_retry_count,
            fail_streak: row.fail_streak,
            fail_streak_started_at: row.fail_streak_started_at,
            auto_retry_count: row.auto_retry_count,
            auto_retry_at: row.auto_retry_at,
            skipped_waypoints: row.skipped_waypoints,
            skipped_waypoint_indexes: parse_index_list(row.skipped_waypoint_indexes.as_deref()),
            level: row.level,
            device_id: row.device_id,
            device_code: row.device_code,
            park_id: row.park_id,
            park_name: row.park_name,
            zone_id: row.zone_id,
            zone_name: row.zone_name,
            route_id: row.route_id,
            route_code: row.route_code,
            route_name: row.route_name,
            plan_start: row.plan_start,
            plan_end: row.plan_end,
            schedule_days: row.schedule_days,
            last_dispatched_on: row.last_dispatched_on,
            publish_status: row.publish_status,
            published_at: row.published_at,
            task_status: row.task_status,
            progress: row.progress,
            last_waypoint_index: row.last_waypoint_index,
            resume_index: row.resume_index,
            dispatch_policy: row.dispatch_policy,
            description: row.description,
            robot_task_id: row.robot_task_id,
            robot_stage: row.robot_stage,
            robot_updated_at: row.robot_updated_at,
            // 路线快照只在**单条任务**里带（`fetch_task` 单独查一次）：任务列表不分页，
            // 几十 KB 的 `routeData` × N 条会把列表撑大（迁移 048）；列表只带轻量版本号
            // `routeSnapshotVersion`（迁移 050），前端据此决定要不要重取单条任务。
            route_snapshot: None,
            route_snapshot_version: row.route_snapshot_version,
            verify_source_task_id: row.verify_source_task_id,
            verify_points: parse_index_list(row.verify_points.as_deref()),
            verify_legs: parse_index_list(row.verify_legs.as_deref()),
            created_at: row.created_at,
            updated_at: row.updated_at,
            created_by: row.created_by,
        }
    }
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub id: i64,
    pub route_code: String,
    pub route_name: String,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub zone_id: Option<i64>,
    pub zone_name: Option<String>,
    pub status: String,
    pub version: String,
    pub loop_mode: String,
    pub default_speed: f64,
    pub route_description: Option<String>,
    pub route_data: Option<String>,
    pub point_count: i64,
    pub distance_m: f64,
    pub duration_s: i64,
    pub battery_pct: i64,
    pub published_at: Option<String>,
    pub map_version_id: Option<String>,
    pub map_status: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub used_task_count: i64,
    pub created_by: Option<i64>,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Alert {
    pub id: i64,
    pub alert_code: String,
    pub level: String,
    pub content: String,
    pub device_id: Option<i64>,
    pub device_code: Option<String>,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub status: String,
    pub occurred_at: String,
    pub handled_at: Option<String>,
    pub created_at: String,
    /// 派单到的责任人（按当班排班匹配，见 `alert_flow`）
    pub staff_id: Option<i64>,
    /// 责任人姓名快照（责任人库改名/删除后仍显示当时派给了谁）
    pub assignee: Option<String>,
    /// 自动生成的工单；非空表示这条告警已经派过单
    pub work_order_id: Option<i64>,
    /// 工单编号（`WO-1115-01`），列表直接显示，免得再点一次
    pub work_order_code: Option<String>,
    /// 派单依据：当班排班 SH-001（早班 08:00 - 16:00）/ 园区负责人 / 当天没有排班…
    pub assignee_note: Option<String>,
}

/// 告警证据图（平台侧留档）：板端 AI 命中 / 数量不一致的画框 JPG。
///
/// 图片字节在告警上报时已随 `ai_detect` / `ai_alert` / `ai_evidence` 到服务端，
/// 以前只拿去做企业微信 `msgtype=image`、推送成功就让板端删掉，告警正文只剩路径。
/// 现在同步落一份到 `<alert_evidence_dir>/<alert_id>/`，工单详情按 id 取 Blob 显示。
/// `source_path` 是板端原始路径（仅展示 / 排查），服务端从不按它打开磁盘。
#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AlertEvidence {
    pub id: i64,
    pub alert_id: i64,
    pub label: Option<String>,
    pub source_path: Option<String>,
    pub file_name: String,
    pub mime: String,
    pub file_size: i64,
    pub created_at: String,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Setting {
    pub id: i64,
    pub group_name: String,
    pub setting_key: String,
    pub setting_value: Option<String>,
    pub value_type: String,
    pub description: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TaskEvent {
    pub id: i64,
    pub event_type: String,
    pub title: String,
    pub description: Option<String>,
    /// 这条事件是谁造成的（迁移 044）：登录账号 / `系统`（自动重试、看门狗、到点下发）/
    /// `中台`；设备上报的进度事件留空。
    pub actor: Option<String>,
    pub device_code: Option<String>,
    pub task_code: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    pub id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub role: String,
    /// 关联的中台账号 id；本地服务账号为空
    pub zentai_user_id: Option<i64>,
    pub zentai_username: Option<String>,
    pub is_admin: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    pub token: String,
    pub user: UserInfo,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParkRequest {
    pub park_code: Option<String>,
    pub park_name: String,
    pub park_description: Option<String>,
    pub park_address: Option<String>,
    pub area: Option<f64>,
    pub owner_name: Option<String>,
    pub park_type: Option<String>,
    pub status: Option<String>,
    pub color: Option<String>,
    pub map_version_id: Option<String>,
    /// 园区**绑定**的地图（可多张）：整表替换；缺省 = 不改动已有绑定。
    /// 默认图（`map_version_id`）总会被包含进来。
    #[serde(default)]
    pub map_version_ids: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneRequest {
    pub park_id: i64,
    pub zone_name: String,
    pub zone_type: Option<String>,
    pub frequency: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRequest {
    pub device_id: String,
    pub model: Option<String>,
    pub park_id: Option<i64>,
    pub zone_id: Option<i64>,
    pub status: Option<String>,
    pub battery: Option<i64>,
    pub temperature: Option<f64>,
    pub runtime_minutes: Option<i64>,
    pub odometer: Option<f64>,
    pub position: Option<String>,
    pub current_task_name: Option<String>,
    pub last_heartbeat: Option<String>,
    pub firmware: Option<String>,
    pub device_ip: Option<String>,
    /// 设备选用地图（园区绑定地图之一）。缺省 = 保持原值；显式传 null = 清回跟随园区默认。
    #[serde(default, deserialize_with = "double_option")]
    pub map_version_id: Option<Option<String>>,
}

/// 手动把设备绑定到园区（可同时指定园区下的区域）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindParkRequest {
    pub park_id: i64,
    pub zone_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRequest {
    pub task_code: Option<String>,
    pub task_name: String,
    pub task_type: Option<String>,
    pub execute_mode: Option<String>,
    /// 结束动作（返航开关）：`none` / `return_to_start` / `return_to_charge`。
    /// 缺省 = 跟随路线；更新时显式传 null 表示改回「跟随路线」。
    #[serde(default, deserialize_with = "double_option")]
    pub end_task: Option<Option<String>>,
    /// 计划级「仅夜间自动开灯」：`true` 时计划灯的「自动开灯」只在夜间时段生效。
    /// 缺省 / `null` = 保持原值（新建时 = 不勾）；老调用方不发这个字段，行为不变。
    pub light_night_only: Option<bool>,
    /// 计划级「自动开灯」：`lightFill` / `lightLed` 任选一盏。配了就**以计划为准**，
    /// 航点动作里的到点开灯 / 离开关灯全不生效（全程开、终态关）。缺省保持原值。
    pub light_fill: Option<bool>,
    pub light_led: Option<bool>,
    /// 计划级「仅夜间」的自定义时段（`HH:MM`，允许跨零点）。**要么都给、要么都不给**：
    /// 只给一个 / 格式不对 / 起止相同都会 400（静默退默认会让现场以为改了没生效）。
    /// 更新时传空串 = 清回板端默认。
    pub light_night_start: Option<String>,
    pub light_night_end: Option<String>,
    /// 计划级定位容错（迁移 040）：定位类失败后自动从断点重派的次数。
    ///
    /// 缺省 1（迁移时存量计划一并给 1，比历史行为多一层自愈）；编辑时不传 = 保持原值。
    /// 取值 0~10，超范围 400（静默夹到上限会让现场以为配了 10 次其实只跑 1 次）。
    pub locate_retries: Option<i64>,
    /// 计划级定位容错：客户端单次载图重定位等收敛的上限（秒）。
    /// 新建时缺省 = 60（与历史硬编码一致）；取值 10~600。
    pub locate_timeout_secs: Option<i64>,
    pub level: Option<String>,
    pub device_id: Option<i64>,
    pub park_id: Option<i64>,
    pub zone_id: Option<i64>,
    /// 更新时显式传 null 表示解除路线关联（临时路径）
    #[serde(default, deserialize_with = "double_option")]
    pub route_id: Option<Option<i64>>,
    pub plan_start: Option<String>,
    pub plan_end: Option<String>,
    /// 周期日（`1,2,3,4,5`；1=周一 … 7=周日），空 = 每天都执行
    pub schedule_days: Option<String>,
    /// 发布状态：`草稿` / `已发布`（缺省 = 已发布，保持老调用方「建好就排期」的语义）
    pub publish_status: Option<String>,
    pub task_status: Option<String>,
    pub progress: Option<i64>,
    pub dispatch_policy: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusRequest {
    pub task_status: String,
    pub progress: Option<i64>,
    /// 暂停 / 取消的原因，会透传给客户端
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteRequest {
    pub route_code: Option<String>,
    pub route_name: String,
    pub park_id: Option<i64>,
    pub zone_id: Option<i64>,
    pub status: Option<String>,
    pub version: Option<String>,
    pub loop_mode: Option<String>,
    pub default_speed: Option<f64>,
    pub route_description: Option<String>,
    pub route_data: Option<serde_json::Value>,
    pub map_version_id: Option<String>,
    /// 乐观锁：前端读取这条路线时的 `updatedAt`。带上时若与库里不一致 → 409，
    /// 防止旧页面 / 旧标签页的自动保存把别人刚改好的路线覆盖回去（2026-12-15
    /// `TK-1215-38` 现场：`dwell=60` 的发布版被一个旧草稿自动保存覆盖成 `10`）。
    /// 老前端 / 脚本不带这个字段时保持原行为。
    #[serde(default)]
    pub expected_updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapVersionRequest {
    pub note: Option<String>,
    pub map_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBackendMapRequest {
    pub backend_map_id: i64,
    /// 目标园区；缺省时按中台地图的 parkCode 反查业务园区
    pub park_id: Option<i64>,
    #[serde(default)]
    pub bind: bool,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BackendMap {
    pub id: i64,
    pub map_name: String,
    /// 归属园区编码（业务库 `parks.park_code`，中台只存不校验）
    pub park_code: Option<String>,
    /// 归属园区名称（中台冗列存储）
    pub park_name: Option<String>,
    /// 上报设备编号：中台「发布」后业务平台靠它认回「同一张本体图」的业务行
    pub device_code: Option<String>,
    pub file_name: Option<String>,
    pub file_path: Option<String>,
    pub file_format: Option<String>,
    pub file_size: Option<i64>,
    pub remarks: Option<String>,
    pub map_version: Option<String>,
    pub frame_id: Option<String>,
    pub crs: Option<String>,
    pub map_origin: Option<String>,
    pub resolution: Option<String>,
    pub floors: Option<String>,
    pub road_count: Option<i64>,
    pub nogo_count: Option<i64>,
    pub map_status: Option<String>,
    pub map_hash: Option<String>,
    pub publish_time: Option<String>,
    pub map_width: Option<i64>,
    pub map_height: Option<i64>,
    pub create_time: Option<String>,
    /// 中台 `dog_map.user_id`，用于按登录用户过滤地图
    pub user_id: Option<i64>,
    pub owner_username: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapQuery {
    pub park_id: Option<i64>,
    pub status: Option<String>,
    pub source: Option<String>,
    /// 只看某台设备采的地图
    pub device_code: Option<String>,
    /// 只看尚未归属园区的设备地图（创建园区挑图用）
    pub unbound: Option<bool>,
    /// 按中台用户过滤（管理员可指定他人）；非管理员强制看自己
    pub owner_user_id: Option<i64>,
}

/// 中台地图库筛选：按业务园区编码 / 归属用户过滤
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendMapQuery {
    pub park_code: Option<String>,
    /// 管理员可按中台用户 id 过滤
    pub owner_user_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertRequest {
    pub alert_code: Option<String>,
    pub level: String,
    pub content: String,
    pub device_id: Option<i64>,
    pub park_id: Option<i64>,
    pub status: Option<String>,
    pub occurred_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingItem {
    pub setting_key: String,
    pub setting_value: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRequest {
    pub command: String,
    /// 指令附加参数（目前只有「重启算法服务」用：`{"force": true}` 二次确认）
    #[serde(default)]
    pub params: Option<serde_json::Value>,
}

/// 任务详情页的「呼叫」（人工喊话）。
///
/// `text` 会经设备客户端与板端 Agent 两层白名单净化（去空白、只留中文汉字 + 中文标点
/// + 数字、中文 ≤30 字）；这里只拦掉“空内容”与明显超长，给出可读原因。
///
/// `loop` 为真时按 `seconds` 循环播报（默认 30s，上限 `SPEAK_MAX_SECS`）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRequest {
    pub text: String,
    /// 字段名 `loop` 是 Rust 关键字，只能改个名再靠 `rename_all` / `rename` 映射
    #[serde(default, rename = "loop")]
    pub r#loop: bool,
    pub seconds: Option<i64>,
}

/// 重新定位（载图 + 可选的初始位姿）。
///
/// - 全部字段缺省：用机器人当前已载入的地图，下零位姿（SLAM 读上一份位姿文件完整重定位）
/// - 指定 `map_id`：先载这张图再定位（设备被换园区、刚重开机的场景）
/// - 指定 `x` / `y` / `heading`：以该位姿为初值定位（设备被搬动后的快速纠偏）；
///   `heading` 单位为度，与路线航点一致
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocateRequest {
    pub map_id: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub heading: Option<f64>,
}

impl LocateRequest {
    /// 组装下发给客户端 `params.pose`；未给坐标时为 `None`（完整重定位）
    pub fn pose(&self) -> Result<Option<Value>, String> {
        match (self.x, self.y) {
            (None, None) => Ok(None),
            (Some(x), Some(y)) => Ok(Some(serde_json::json!({
                "x": x,
                "y": y,
                "heading": self.heading.unwrap_or(0.0),
            }))),
            _ => Err("设置初始位姿需要同时提供 x 与 y".to_string()),
        }
    }
}

/// 遥控摇杆下发
///
/// `forward` / `strafe` / `turn` 取值 -1.0 ~ 1.0，全 0 表示停止。
/// `speed` 为 0.1 ~ 1.0 的档位系数，缺省按 1.0。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeleopRequest {
    #[serde(default)]
    pub forward: f64,
    #[serde(default)]
    pub strafe: f64,
    #[serde(default)]
    pub turn: f64,
    pub speed: Option<f64>,
}

impl TeleopRequest {
    pub fn speed_ratio(&self) -> f64 {
        self.speed.unwrap_or(1.0).clamp(0.1, 1.0)
    }

    /// 三轴全 0 即为停车指令
    pub fn is_stop(&self) -> bool {
        self.forward == 0.0 && self.strafe == 0.0 && self.turn == 0.0
    }

    pub fn clamped(&self) -> Self {
        Self {
            forward: self.forward.clamp(-1.0, 1.0),
            strafe: self.strafe.clamp(-1.0, 1.0),
            turn: self.turn.clamp(-1.0, 1.0),
            speed: self.speed,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceQuery {
    pub q: Option<String>,
    pub park_id: Option<i64>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQuery {
    pub task_status: Option<String>,
    pub device_id: Option<i64>,
    pub park_id: Option<i64>,
    pub route_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertQuery {
    pub status: Option<String>,
    pub level: Option<String>,
    pub park_id: Option<i64>,
    /// 页码（1 基）。缺省 1
    pub page: Option<i64>,
    /// 每页条数。缺省 20，上限 200（见 `handlers::alerts::MAX_PAGE_SIZE`）
    pub page_size: Option<i64>,
}

/// 分页返回值：`items` 只有本页，`total` 是**过滤后的总条数**（不受分页影响）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteQuery {
    pub q: Option<String>,
    pub park_id: Option<i64>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneQuery {
    pub park_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParkQuery {
    pub q: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Staff {
    pub id: i64,
    pub staff_code: String,
    pub name: String,
    pub role: Option<String>,
    pub team: Option<String>,
    pub phone: Option<String>,
    pub color: String,
    pub status: String,
    pub skills: Option<String>,
    /// 绑定平台账号（`users.id`）：决定「我的工单」与处置权限；空 = 没账号的现场人员
    pub user_id: Option<i64>,
    /// 绑定账号的用户名（列表展示用）
    pub user_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// 本周班次数（列表按 `from` / `to` 统计；不传时统计全部）
    pub shift_count: i64,
    /// 在办工单数（状态不是「已完成」）
    pub open_order_count: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaffRequest {
    pub staff_code: Option<String>,
    pub name: String,
    pub role: Option<String>,
    pub team: Option<String>,
    pub phone: Option<String>,
    pub color: Option<String>,
    pub status: Option<String>,
    pub skills: Option<String>,
    /// 绑定平台账号。
    ///
    /// 三态：**字段不出现** = 不改动（编辑时前端没带就沿用原值）；
    /// `null` = 解除绑定；`数字` = 绑定到该账号。
    /// 用 `Option<Option<i64>>` + `double_option` 表达「缺失 vs 显式 null」，
    /// 否则解绑和「没传」在 JSON 里长得一样，解绑永远生效不了。
    #[serde(default, deserialize_with = "double_option")]
    pub user_id: Option<Option<i64>>,
}

/// 责任人库 Excel 导入：逐行结果（只回报跳过 / 失败的行，成功的只计数）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StaffImportRow {
    /// Excel 行号（1 开始），前端按它回显
    pub row: i64,
    pub name: String,
    /// `skipped`（重名 / 工号重复，不算错）/ `failed`（内容不合法或写库失败）
    pub status: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StaffImportResult {
    /// 文件里的数据行数（不含表头与空行）
    pub total: i64,
    pub created: i64,
    pub skipped: i64,
    pub failed: i64,
    /// 新加入责任人库的姓名（前端提示用）
    pub created_names: Vec<String>,
    pub issues: Vec<StaffImportRow>,
}

/// 排班关联的一条巡检计划（快照）。一个排班可以关联多个计划（`shift_tasks`）。
#[derive(Debug, FromRow, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ShiftTask {
    pub task_id: i64,
    pub task_name: Option<String>,
}

/// 排班：一条 = 某天某班次由某个责任人负责若干条巡检计划。
#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Shift {
    pub id: i64,
    pub shift_code: String,
    /// `YYYY-MM-DD`，周视图 / 列表按它分列
    pub shift_date: String,
    pub slot: String,
    pub time_range: String,
    pub staff_id: Option<i64>,
    pub owner_name: String,
    pub staff_role: Option<String>,
    pub staff_team: Option<String>,
    pub staff_color: Option<String>,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub zone_id: Option<i64>,
    pub zone_name: Option<String>,
    pub task_id: Option<i64>,
    pub task_name: Option<String>,
    /// 关联的全部巡检计划（`shift_tasks` 联表补入）；`taskId` / `taskName` 保留第一个
    /// 关联计划，兼容旧调用方。
    #[sqlx(skip)]
    pub tasks: Vec<ShiftTask>,
    /// 负责设备台数：按园区/区域里已绑定的设备实时统计
    pub device_count: i64,
    pub status: String,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftRequest {
    /// `YYYY-MM-DD`
    pub shift_date: Option<String>,
    pub slot: Option<String>,
    pub staff_id: Option<i64>,
    pub owner_name: Option<String>,
    pub park_id: Option<i64>,
    pub zone_id: Option<i64>,
    /// 关联巡检计划（多选）：`Some([])` = 显式清空，缺省 = 不改 / 不关联。
    /// 旧字段 `taskId` 仍兼容（单值）；两者同时传时以 `taskIds` 为准。
    #[serde(default)]
    pub task_ids: Option<Vec<i64>>,
    /// 关联巡检计划（单值，旧字段）；显式传 null 表示解除
    #[serde(default, deserialize_with = "double_option")]
    pub task_id: Option<Option<i64>>,
    pub task_name: Option<String>,
    pub status: Option<String>,
    pub note: Option<String>,
}

/// 复制单条排班到另一天 / 另一班次（周视图拖拽）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftDuplicateRequest {
    /// 目标日期 `YYYY-MM-DD`
    pub shift_date: String,
    /// 目标班次；缺省沿用源排班的班次
    pub slot: Option<String>,
}

/// 整段复制排班（上一周 / 上个月 → 当前区间）。
///
/// 复制按「源区间第一天 → 目标区间第一天」的天数偏移对齐：
/// 周复制保持同名星期，月复制保持同一日号；超出目标区间（当月天数不足）的记录跳过。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftCopyRequest {
    /// `YYYY-MM-DD`，源区间闭区间
    pub source_from: String,
    pub source_to: String,
    /// 目标区间闭区间（同时用于裁剪：目标日期必须落在区间内）
    pub target_from: String,
    pub target_to: String,
    /// 复制后的状态；缺省保持源排班状态
    pub status: Option<String>,
    /// `skip`（默认，跳过目标时段已有排班）/ `replace`（覆盖目标时段）
    pub mode: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftCopySkip {
    pub shift_date: String,
    pub slot: String,
    pub owner_name: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftCopyResult {
    /// 源区间命中的排班条数
    pub source: i64,
    pub created: i64,
    /// 被覆盖掉的目标排班条数（`mode = replace` 才有）
    pub replaced: i64,
    pub skipped: Vec<ShiftCopySkip>,
}

/// 班次定义：早 / 中 / 夜三班是迁移插入的默认行，现场可以自定义更多班次。
#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSlot {
    pub id: i64,
    pub name: String,
    /// `HH:MM`
    pub start_time: String,
    /// `HH:MM`；`end <= start` 表示跨零点
    pub end_time: String,
    /// `08:00 - 16:00`，由 start_time / end_time 现算（前端不用自己拼）
    pub time_range: String,
    pub color: String,
    /// 周视图行顺序，小的在上
    pub sort_order: i64,
    /// 停用的班次不出现在新建排班下拉里，历史排班照旧显示
    pub active: bool,
    pub note: Option<String>,
    /// 引用该班次的排班条数：有引用的班次不允许删除，只能停用
    pub shift_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// 班次新增 / 修改：只传要改的字段（新建时名称、开始、结束必填）
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSlotRequest {
    pub name: Option<String>,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub color: Option<String>,
    pub sort_order: Option<i64>,
    pub active: Option<bool>,
    pub note: Option<String>,
}

/// 责任人库统计窗口：只影响「本周班次」列
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaffQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftQuery {
    /// `YYYY-MM-DD`，闭区间
    pub from: Option<String>,
    pub to: Option<String>,
    pub status: Option<String>,
    pub staff_id: Option<i64>,
    pub park_id: Option<i64>,
}

/// 工单主记录（列表用）
#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrder {
    pub id: i64,
    pub order_code: String,
    pub title: String,
    pub order_type: String,
    pub source: String,
    pub source_ref: Option<String>,
    pub priority: String,
    pub staff_id: Option<i64>,
    pub assignee: String,
    pub staff_team: Option<String>,
    pub staff_color: Option<String>,
    pub park_id: Option<i64>,
    pub park_name: Option<String>,
    pub device_id: Option<i64>,
    pub device_code: Option<String>,
    pub deadline: Option<String>,
    pub status: String,
    pub progress: i64,
    pub description: Option<String>,
    pub alert_id: Option<i64>,
    pub closed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<i64>,
}

#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderLog {
    pub id: i64,
    pub work_order_id: i64,
    pub actor: String,
    pub action: String,
    pub content: String,
    pub created_at: String,
}

/// 工单关联的告警（自动派单时由告警建单，一条工单可能挂多条同类告警）。
///
/// 现场用途：`result.json` 每轮会被覆盖、群里也只推关键几条，
/// 所以「这个航点历次识别的结论 + 证据图」要能在工单详情里翻到。
/// `evidence` 是平台侧留档的证据图（`alert_evidence` 表），图片字节走独立文件接口取。
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderAlert {
    pub id: i64,
    pub alert_code: String,
    pub level: String,
    pub content: String,
    pub status: String,
    pub occurred_at: String,
    pub evidence: Vec<AlertEvidence>,
}

/// 工单详情 = 主记录 + 处理轨迹 + 关联告警（列表不返回，避免翻页时体量翻倍）
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderDetail {
    #[serde(flatten)]
    pub order: WorkOrder,
    pub logs: Vec<WorkOrderLog>,
    pub alerts: Vec<WorkOrderAlert>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderRequest {
    pub title: String,
    pub order_type: Option<String>,
    pub source: Option<String>,
    pub source_ref: Option<String>,
    pub priority: Option<String>,
    pub staff_id: Option<i64>,
    pub assignee: Option<String>,
    pub park_id: Option<i64>,
    pub device_id: Option<i64>,
    pub deadline: Option<String>,
    pub description: Option<String>,
    /// 由告警「转工单」时带上，工单详情可反查原始告警
    pub alert_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderStatusRequest {
    pub status: String,
    /// 流转备注，写进处理轨迹（默认按状态给一句）
    pub note: Option<String>,
    /// 操作人，缺省用登录账号
    pub actor: Option<String>,
    pub progress: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderLogRequest {
    pub content: String,
    pub actor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderQuery {
    pub status: Option<String>,
    pub priority: Option<String>,
    pub staff_id: Option<i64>,
    pub park_id: Option<i64>,
    /// 按巡检计划（`tasks.id`）筛选：只返回该计划关联告警（`alerts.task_id`）派生的工单
    pub task_id: Option<i64>,
    pub q: Option<String>,
    /// 只看「派给我的」（当前账号绑定的责任人），见 `staff.user_id`
    #[serde(default)]
    pub mine: Option<bool>,
    /// 页码（1 基）。缺省 1
    pub page: Option<i64>,
    /// 每页条数。缺省 20，上限 200（见 `handlers::workorders::MAX_PAGE_SIZE`）
    pub page_size: Option<i64>,
}

/// 计划页的告警汇总：按 `alerts.task_id` 聚合（`GET /api/tasks/alert-summary`）。
#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TaskAlertSummary {
    pub task_id: i64,
    pub alert_count: i64,
    /// 还没标成「已处理」的告警数
    pub pending_alert_count: i64,
    /// 关联工单正停在「待验收」的告警数
    pub pending_verify_count: i64,
}

/// 计划详情里关联的告警（带来源工单编号 / 状态，点进去能跳到工单详情）。
#[derive(Debug, FromRow, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TaskAlert {
    pub id: i64,
    pub alert_code: String,
    pub level: String,
    pub content: String,
    pub status: String,
    pub occurred_at: String,
    pub handled_at: Option<String>,
    pub work_order_id: Option<i64>,
    pub work_order_code: Option<String>,
    pub work_order_status: Option<String>,
    pub assignee: Option<String>,
}

/// 计划「验收」结果：扫描该计划关联告警 / 工单后的状态汇总。
#[derive(Debug, Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskVerifyResult {
    pub task_id: i64,
    pub total_alerts: i64,
    pub handled_alerts: i64,
    pub pending_alerts: i64,
    pub total_orders: i64,
    /// 验收后已完成的工单数（含本次自动完成）
    pub completed_orders: i64,
    /// 仍未完成的工单数（关联告警还有未处理的）
    pub pending_orders: i64,
    /// 本次验收自动标记为「已完成」的工单数
    pub verified_orders: i64,
    /// 本次验收生成的新任务（只执行触发告警的航点 / 航段）；没有待验收告警时为 None
    pub verify_task_id: Option<i64>,
    pub verify_task_code: Option<String>,
    /// 验收任务是否已成功下发到设备（设备离线 / 被占用时为 false，任务留在待执行）
    pub verify_dispatched: bool,
    /// 验收任务已创建但下发失败时的原因
    pub verify_dispatch_error: Option<String>,
    /// 验收任务只执行的航点下标
    pub verify_points: Vec<i64>,
    /// 验收任务只执行的航段下标（最后一个点下标 = 返航段）
    pub verify_legs: Vec<i64>,
}

#[cfg(test)]
mod tests {
    use super::{parse_index_list, skip_index_labels};

    #[test]
    fn skipped_point_indexes_are_parsed_leniently() {
        assert_eq!(parse_index_list(Some("1,4")), vec![1, 4]);
        // 排序 + 去重 + 忽略坏值（手工改库 / 老数据不该把任务接口打挂）
        assert_eq!(parse_index_list(Some(" 4 , 1,1,x,-2,")), vec![1, 4]);
        assert!(parse_index_list(Some("")).is_empty());
        assert!(parse_index_list(None).is_empty());
    }

    #[test]
    fn skipped_point_labels_are_one_based() {
        assert_eq!(skip_index_labels(Some("1")), "（第 2 个航点）");
        assert_eq!(skip_index_labels(Some("1,4")), "（第 2、5 个航点）");
        assert_eq!(skip_index_labels(None), "");
    }
}
