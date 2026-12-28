//! 设备运行时状态：本体 1315 数值、任务上下文与运动门禁。

use crate::actions::ai_patrol::AiPoint;
use crate::actions::lights::LightPoint;
use crate::actions::lights::NightWindow;
use crate::actions::lights::light_point_at;
use crate::net::wire::HeartbeatPayload;
use crate::task::body_map_state::ActiveMapRecord;
use crate::zhpro::protocol::{Pose, Quaternion};
use rand::Rng;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

use crate::*;

// ─── 机器人运行时状态 ──────────────────────────────────────────

/// 「本机自动补的暂停 / 恢复」在 5009 上报里算多久（见 `ActiveTask::auto_nudging`）。
///
/// 5004 → 5006 的间隔是 `START_NUDGE_GAP`（500 ms），5009 也是 500 ms 一帧；
/// 3 s 足够盖住那一帧 `lifecycle=paused`（及其重发），又短到不会把操作员随后
/// 真按的暂停也当成自动的。
const AUTO_NUDGE_REPORT_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

/// 谁发起的这次载图定位（只用于日志，方便现场对账「到底是谁在反复载图」）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocateSource {
    /// 定位看门狗（启动自检 / 空闲自愈）
    Watch,
    /// 派单守卫（`body::locate::ensure_localized`）
    Guard,
    /// 平台指令（「重新定位」/「下发地图」）
    Command,
}

impl LocateSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            LocateSource::Watch => "定位看门狗",
            LocateSource::Guard => "派单守卫",
            LocateSource::Command => "平台指令",
        }
    }
}

/// 一次「正在飞」的载图定位（`4030`）
///
/// 为什么要单独记一笔：**每发一条 `4030`，`robot_localization` 就再吃一份地图**。
/// 现场 2026-12-02 那张 5.9 GB / 409 万点的图被两个自动重定位源（看门狗 8 次 +
/// 派单守卫 5 次，19 次完整载图）来回载，内存叠到 8.8 GB 后被 OOM 杀掉，OOM 风暴里
/// GPS 驱动、RealSense 的 USB 链路一起掉——平台看到的就是「12672 传感器无数据」+
/// 没有相机画面。所以每次 `4030` 都要在这里登记，别人看到还有一次在飞就**等**它，
/// 而不是再发一条。
///
/// ⚠️ 登记是**全局唯一**的（不按图分）：换一张图载同样要再吃一份内存（换图不释放旧图），
/// 所以同一时刻允许「载图在飞」的次数是 **1**，不是「每张图各 1 次」。
#[derive(Debug, Clone)]
pub(crate) struct LocateFlight {
    /// 本次载图的唯一编号（[`RobotState::begin_locate_flight`] 返回）
    ///
    /// 只有**发起人**能凭它收尾：等别人的那次载图时超时，不许把别人的登记清掉——
    /// 清了之后下一个触发方就会再发一条 `4030`，本体上那份地图还在载，等于又来一份。
    pub(crate) id: u64,
    /// 本体目录名（`<map_root>/history_map/<map>`）
    pub(crate) map: String,
    pub(crate) source: LocateSource,
    /// 超过这个时刻还没收敛就当它作废：允许别人接盘（本体真卡住时不能永远堵着）
    pub(crate) deadline: Instant,
}

/// 设备运行时状态：数值优先取本体 1315 上报，否则按任务推演
pub(crate) struct RobotState {
    pub(crate) battery: i64,
    /// 双电池里**较低**的那一节（`power1/power2` 取 min）——平台展示用 max，
    /// 但低电保护/巡检阈值必须按较低的那节算（ALG 就是按这个值判低电的）
    pub(crate) battery_min: i64,
    /// 是否拿到过**可信**电量读数（模拟模式用配置值算可信）
    ///
    /// 重连瞬间的 1315 会带 `power1 = power2 = 0`（BMS 还没出数），那是「读不到」
    /// 不是「没电」。这种帧不清零、也不置 false，只保留上一次有效值。
    pub(crate) battery_known: bool,
    /// 最近一次**可信**电量读数的时刻；坏帧不刷新，超过 `BATTERY_FRESH` 就当未知
    pub(crate) battery_at: Option<Instant>,
    pub(crate) temperature: f64,
    pub(crate) position: String,
    /// 最近一帧 `1401` 的完整位姿（地图系 x / y / yaw）
    ///
    /// 用途只有一个：导航模式的「返回起点」要回到本体**起步时站的那个点**
    /// （巡检是本体自己 `capture_origin_pose` 采的，导航形态没有这一步）。
    /// 见 [`Self::standstill_pose`]。
    last_pose: Option<Pose>,
    /// 上面那帧位姿收到的时刻：判「拍完之后本体有没有再动过」
    pose_at: Option<Instant>,
    /// 重定位刚回到就绪后的稳定窗截止时刻：窗内的 `1401` 不记成起步位姿
    /// （见 [`POSE_READY_SETTLE`]）
    pose_ready_settle_until: Option<Instant>,
    /// 今日运行分钟（实际累计，非帧计数；跨本地自然日自动清零）
    pub(crate) runtime_minutes: i64,
    /// 上一次 1315 `mile_data` 原始读数（米）：判「本体在动」/ 导航段进度用，**不要**直接当里程上报
    pub(crate) odometer: f64,
    /// 上一次 1315 `mile_data`：判「本体在动」的基准（`None` = 还没有基准，第一帧不算动）
    mile_last: Option<f64>,
    /// 最近一帧 1315 的线速度模长（m/s）：停留期「溜车」判据用（见
    /// [`crate::zhpro::route::runner`] 的到点驻车守卫）。1315 过期 / 没带 `speed` 时为 `None`
    pub(crate) last_speed_mps: Option<f64>,
    /// 客户端估算的累计行驶距离（米，随心跳作为 `odometer` 上报）：
    /// `mile_data` 增量优先；固件 `mile_data` 恒 0（`.246` 实测）时用 1315 `speed` 积分兜底。
    /// 平台按增量累加成设备累计公里数（见 server `next_odometer_tick`）。
    distance_m: f64,
    /// `mile_data` 是否观察到过有效增量（一旦确认可用就只用它，不再用 speed 积分叠一遍）
    mile_alive: bool,
    /// 今日运行时长的自然日归属（YYYY-MM-DD，本地时区）
    runtime_day: String,
    /// 今日已运行秒数（按 1315 帧间隔 / 心跳间隔累计）
    runtime_seconds: f64,
    /// 上一次计入运行时长 / 距离积分的时刻
    runtime_sample_at: Option<Instant>,
    /// 最近一次「本体自己在动」的时刻（1315 里程在涨）
    ///
    /// 定位看门狗拿它判「有人正在遥控」：`ctrl_source = 1`（APP / 平板）在**待命时也是 1**
    /// （`deploy/robodog-body.md` §4.7 的在线待命就是 `ctrl_source=1`），光看控制源分不出
    /// 「人正在开」和「App 只是挂在后台」；里程在涨才是真的有人在开。
    /// 见 `body::locate_watch`（现场 2026-12「遥控着走着走着就停了、要重新去拿控制权」）。
    pub(crate) moved_at: Option<Instant>,
    /// 自上次「定位确认」以来，本体被**人工驱动**过（遥控器 / APP / 平台摇杆）。
    ///
    /// 与 `moved_at` 的区别：`moved_at` 只要本体在动就刷新（含正在跑任务），是给定位看门狗
    /// 「别打断人开车」用的**短窗口**；这里只在**本体空闲时**（5009 `body_idle`，本体上没有
    /// 任务）动过才落的**留痕**，而且不随时间过期——派单守卫拿它判「起步前要不要先切导航模式」
    /// （定位已就绪且同图时**只切模式、不重载地图**，见 `body::locate::ensure_localized`）。
    ///
    /// 为什么需要它（2026-12-03 18:04 `TK-1202-26` 现场）：17:53~17:59 有人用遥控器把狗开了
    /// 一趟（walk → lie_down → stand_up → walk），本体停在 `remote`（遥控 / 通用）模式；
    /// 18:04 派单时判据只有「同图 + `loc=100`」，于是连 `1302 cmd=62`（切导航模式）一起跳过，
    /// 本体在遥控模式下受理了 `5000 kind=2`：5009 一路 `running / navigation.navigating /
    /// loc=100`、平台显示「前往航点 50%」，底盘一厘米没动（nav2 的 `cmd_vel` 被运控丢掉），
    /// 白等 60s 后取消又拿不到 5003 回执，留下的僵尸任务把后续每次下发都堵成
    /// 「本体正在执行上一轮任务」。
    ///
    /// ⚠️ 不能用 `ctrl_source=1` 或 `robot_mode=remote` 直接判「被遥控过」：待命时也是这两个值
    /// （`deploy/robodog-body.md` §4.7），分不出「人正在开」和「App 只是挂着」。
    ///
    /// ⚠️ 判据只有一帧（`speed ≥ 0.05` 就算）、而且不过期——单帧噪声也会留痕，代价是一次
    /// `1302 cmd=62`（定位已就绪 + 同图时不载图，定位真被重置才多一次全量重定位）。
    /// 所以留痕时同步采一份样本（`task::move_probe`：连续帧数 / 原始读数 / 空闲多久），
    /// **先收证据再决定要不要收紧**（2026-12-04）。
    pub(crate) manual_drive_at: Option<Instant>,
    /// 上一次人工驾驶留痕的采样摘要（`task::move_probe`）：派单守卫打日志时带上
    manual_drive_note: Option<String>,
    /// 连续第几帧在动（1315 是 1 Hz）：区分「真开狗」与「单帧 `speed` 噪声」的输入
    moving_frames: u32,
    /// 本体从什么时刻开始空闲（任务终态 / 上电）：采样里记「空闲多久才动」
    idle_since: Option<Instant>,
    pub(crate) current_task: Option<String>,
    pub(crate) firmware: String,
    /// 本体型号（智航 1201 `type`），未知时为空
    pub(crate) model: Option<String>,
    pub(crate) loc_status: i64,
    pub(crate) loc_fresh: bool,
    /// 最近一帧 5009 快照的时刻（`loc_status` / `body_idle` 的新鲜度依据）
    pub(crate) status_at: Option<Instant>,
    /// 最近一帧 5009 里本体是否**空闲**（`task_state=idle` 且没有 current / pending）
    pub(crate) body_idle: bool,
    /// 最近一帧 5009 里本体上挂着的那条任务：`(任务号, 名字)`
    ///
    /// 只在 `body_idle = false` 时有值。用途是「本体忙」拒单时把**到底是谁占着导航
    /// 能力**写进文案（2026-12-03 现场：一条**已删计划**的暂停任务把后续下发全堵住，
    /// 日志里只有一句「本体正在执行上一轮任务」，查了半天才在 5009 里看到任务名）。
    pub(crate) body_task: Option<(String, String)>,
    /// 1315 `ctrl_source`：谁在控制本体（遥控器 / APP / SDK）
    pub(crate) ctrl_source: Option<i64>,
    pub(crate) active_map: Option<String>,
    /// 本体算法节点的 `boot_id`（5009 `data.boot_id`）："载图留痕"认不认就靠它
    pub(crate) body_boot_id: Option<String>,
    /// 「本体载的是哪张图」的本地留痕文件（`None` = 不可用，不落盘）
    pub(crate) active_map_file: Option<PathBuf>,
    /// 启动时从留痕文件读出来的记录（等 `boot_id` 对上 + 定位收敛后再用）
    pub(crate) active_map_record: Option<ActiveMapRecord>,
    /// 「我们希望本体载的那张图」：派单 / 载图都会写（失败也写）。
    ///
    /// 与 `active_map`（确认**已经**载进去了）分开：看门狗发现定位不健康时，就是拿它
    /// 去自动重新载图（启动自检 + 空闲自愈，见 `body::locate_watch`）。**存本体目录名**。
    pub(crate) locate_target: Option<String>,
    /// 目标图对应的**业务地图 ID**（平台注册回执 / 派单给的）。
    ///
    /// 心跳上报给平台的 `map_id` 要尽量是它：平台拿这个和**路线地图**比对（任务实时地图
    /// 上「本体当前载图 ≠ 路线地图」的提示）。同一张本体图可能有多条已发布记录
    /// （v1.0 / v1.1 各自一个业务 ID），所以这里只解决「别报成目录名」这一半。
    pub(crate) locate_target_id: Option<String>,
    /// 定位操作的串行锁：看门狗与派单守卫不能同时发 `4030`
    pub(crate) locate_lock: Arc<tokio::sync::Mutex<()>>,
    /// 「一次载图定位（`4030`）正在飞」的共享标记（见 [`LocateFlight`]）
    ///
    /// `locate_lock` 只保证**不并发**，挡不住「一前一后各发一条」——那种重复每条都是
    /// 一份完整的地图进内存。拿锁之后先问 [`Self::locate_flight_in_progress`]：
    /// 同一张图还在飞就等它收敛。
    pub(crate) locate_flight: Option<LocateFlight>,
    /// 下一个载图登记的编号（只增不减，见 [`LocateFlight::id`]）
    pub(crate) locate_flight_seq: u64,
    /// 「载图前先重启定位节点」（`[body] restart_locate_before_load`，默认关）
    ///
    /// 一张图载进 `robot_localization` 就常驻 6.5~8.8 GB，16 GB 的算法机上不重启就直接
    /// 载第二张 → OOM（OOM 风暴里 GPS / 相机 USB 一起掉）。开着时每次发 `4030` 前先
    /// `robot-launch restart localization`，见 `body::locate::restart_locate_node`。
    pub(crate) locate_restart: Option<crate::body::body_restart::RestartJob>,
    /// 已在后台开始下发、但 runner 还没建出来的任务号（见 `handlers::dispatch_gate`）
    pub(crate) dispatching_task: Option<String>,
    /// 后台下发开始的时刻：给「下发中」进度上报算已耗时（见 `net::session` 的进度定时器）
    ///
    /// 下发那一段（地图解析 / 定位守卫 / 等本体释放能力）现场实测 10~60s，
    /// 而 `active` 已经建好、`local_runner` 还是空的。进度定时器必须能把
    /// 「正在下发」和「真的没有执行上下文」分开，否则会把占位当孤儿清掉，
    /// 平台 120s 看门狗随之把任务判成「未收到进度上报」。
    pub(crate) dispatching_since: Option<Instant>,
    /// 下发途中收到的「取消」（任务号）
    ///
    /// 下发是抛到后台跑的，平台在那一段里点取消时 `local_runner` 里还是上一轮的、
    /// 甚至还没有，取消会丢（狗照样把这一轮跑起来）。这里记一笔，下发流程在
    /// 「建 runner / 发 5000」之前自己收口。
    pub(crate) cancel_while_dispatching: Option<String>,
    /// 下发编号（只增不减）：每收到一条 `task_dispatch` 领一个
    ///
    /// 同一条任务会被反复下发（定位失效自动重试 + 人工「开始执行」）：旧那一次还在
    /// 慢段里（`ensure_localized` 10~60s），新一次已经排进 `dispatch_gate` 队列。
    /// 旧那一次醒来后不能再上报（它的「任务已取消（下发途中收到…）」会把新一次已经
    /// 跑起来的进度盖成异常 —— 2026-12-16 `TK-1215-38` 16:00:24 报「已取消」、16:01
    /// 新一次已经到 P1 并检出），所以要能认出「我已被更新的下发顶替」。
    pub(crate) dispatch_seq: u64,
    /// 每条任务最近一条 `task_dispatch` 的编号（判定「这次下发是否已被顶替」）
    pub(crate) latest_dispatch: HashMap<String, u64>,
    /// 本体上现有的地图目录名（4013 列表，见 [`crate::maps::refresh_body_maps`]）
    ///
    /// 随心跳 `maps` 上报，平台派单前据此判断「计划要用的地图在不在狗体上」。
    pub(crate) body_maps: Option<Vec<String>>,
    /// 板端 AI 模型目录（`GET /api/detect/tasks` 原样，60s 刷新一次）
    ///
    /// 随心跳 `aiCatalog` 上报：平台据此汇总「平台 AI 模型库」并记录这台狗装了哪些
    /// 模型包；路线模板编辑只读平台库，不连板端（见业务平台 `handlers/ai_scenes.rs`）。
    /// 读不到时保持 `None`（平台保留上次快照，不知道 ≠ 没有）。
    pub(crate) ai_catalog: Option<Value>,
    /// 最近一次收到本体 1315 的时刻：超过 `BODY_STATUS_FRESH` 视为本体掉线
    pub(crate) body_status_at: Option<Instant>,
    /// **第一次**收到 1315 的时刻（之后不再刷新）
    ///
    /// 只给 [`Self::still_for`] 用：`moved_for()` 在「起来之后一次都没动过」时返回
    /// `None`（不知道），而那一刻我们其实已经观测了这么久 —— 看成「不知道」会让起步看门狗
    /// 永远不判「60s 里一厘米没动」
    pub(crate) body_status_since: Option<Instant>,
    /// 工作模式：robot（接本体）/ sim（纯模拟）
    pub(crate) mode: &'static str,
    /// 充电状态：来自 1315（充电桩接入 / 电池电源状态），模拟模式恒 false
    pub(crate) charging: bool,
    /// 本体工作模式：1315 `mode`（协议里的 MachineStatus），如 remote / auto
    pub(crate) robot_mode: Option<String>,
    /// 运动状态：1315 `motion_status`（stand_up / balance_stand / lie_down …）
    ///
    /// 固件不回 `1303`，所以站立 / 卧倒是否生效只能看这个字段的变化
    pub(crate) motion_status: Option<String>,
    /// 软件急停是否处于按下态：1315 `estop.software`
    pub(crate) estop_software: Option<bool>,
    /// 1207 `modules[]` 里的 `sdk_node` 是否可用；false 时本体不会执行运动/导航
    pub(crate) sdk_node_available: Option<bool>,
    /// 前补光灯开关：1315 `fill_light.front`
    pub(crate) fill_light_front: Option<bool>,
    /// 最近一次「摇杆被门禁拒绝」的原因与上报时刻，用于限频（否则 10Hz 摇杆会刷爆事件流）
    pub(crate) teleop_block_notice: Option<(String, Instant)>,
    /// 强制接管标记：平台二次确认后忽略 `ctrl_source = 3`（遥控器占用）这一条门禁
    ///
    /// 现场：遥控器关了但本体还在报 `ctrl_source = 3`，常规门禁会把摇杆全部拦掉。
    /// 这个开关只放行 ctrl_source 一条，其余（离线 / sdk_node / 急停 / 卧倒）照旧。
    pub(crate) teleop_force: bool,
}

/// 本体状态新鲜窗口：1315 是 1Hz，30s 收不到就认为本体链路已不可信
pub(crate) const BODY_STATUS_FRESH: Duration = Duration::from_secs(30);

/// 5009 快照的新鲜窗口：超过它就当「没有可信的定位 / 空闲快照」，重新等一帧
pub(crate) const STATUS_FRESH: Duration = Duration::from_secs(3);

/// 定位刚回到「就绪（100）」后，这么短时间内的 `1401` 先不当起步位姿。
///
/// 本体在载图 / 重定位收敛的瞬间会先把状态翻成 `100 / ACTIVE`，但 `map -> base_link`
/// 的位姿复位晚一两帧才生效：2026-12-21 `TK-1208-34` 现场 localization 日志里
/// `ACTIVE 100` 的第一帧 `[base2map]` 还是 `(-0.215, -0.007)`（地图原点附近），
/// 下一帧才是真位姿 `(47.93, 121.80)`；客户端恰好在两帧之间拿到一帧旧位姿
/// `(-5.19, 2.61, -134°)`，任务结束「返回起点」就往建图起点开。
/// 这里用一个短稳定窗把复位前后的 `1401` 全部挡掉，等真位姿出来再记账。
const POSE_READY_SETTLE: Duration = Duration::from_millis(1000);

/// 1315 `mile_data` 单帧涨这么多才算「本体真的在动」
///
/// 1315 是 1Hz，0.05 m 能滤掉里程抖动 / 重发，又足够在小步挪动时抓到（0.05 m/s = 0.18 km/h）。
pub(crate) const MOVED_STEP_METERS: f64 = 0.05;

/// 1315 `speed` 超过这个线速度（m/s）就算「本体真的在动」
///
/// ⚠️ 现场 `.246` 那台的 `mile_data` **恒为 0**（里程不上报），所以不能只靠里程：
/// 1315 还带 `speed{x,y,yaw}`（m/s，1Hz 瞬时值）。协议样例里静止时是 0.005 这种噪声，
/// 0.05 m/s 的阈值能把噪声滤掉、又能抓住“慢慢挪”。
pub(crate) const MOVED_SPEED_MPS: f64 = 0.05;

/// 1315 `speed.yaw`（rad/s）超过这条也算在动：原地转向时 `x/y` 都接近 0
pub(crate) const MOVED_TURN_RPS: f64 = 0.15;

/// 里程增量的合理速度上限（m/s）：超过按读数跳变处理（不把跳变计进累计里程）
pub(crate) const DISTANCE_MAX_SPEED_MPS: f64 = 5.0;

/// `speed` 积分兜底的最大帧间隔（秒）：重连后上一帧的速度早已过期，不再拿它积分
pub(crate) const SPEED_INTEGRATION_MAX_DT: f64 = 5.0;

/// 电量读数新鲜窗口：超过这么久的最后一条可信读数不再用来做低电守卫
///
/// 与 `BODY_STATUS_FRESH` 分开：本体链路新鲜（1315 照常 1Hz）不代表**电量**可信——
/// 重连后的坏帧会被丢弃、不刷新这个时刻（见 [`RobotState::apply_robot_status`]）。
pub(crate) const BATTERY_FRESH: Duration = Duration::from_secs(30);

/// 「摇杆被门禁拒绝」上报平台的限频窗口（原因相同则最多这么久一条）
pub(crate) const TELEOP_BLOCK_NOTICE_INTERVAL: Duration = Duration::from_secs(30);

impl RobotState {
    pub(crate) fn new(config: &Config) -> Self {
        // 启动就把「本体上次载的是哪张图」的留痕读进来：客户端重启（升级 / systemd 拉起）
        // 后不必为它白做一次全量重定位（见 `task::body_map_state`）。
        let active_map_file = crate::task::body_map_state::default_path();
        let active_map_record = active_map_file
            .as_deref()
            .and_then(crate::task::body_map_state::load);
        let locate_target_base = active_map_record.as_ref().and_then(|record| {
            let map = record.map.trim();
            if !map.is_empty() {
                Some(map.to_string())
            } else {
                let target = record.target.trim();
                (!target.is_empty()).then(|| target.to_string())
            }
        });
        Self {
            battery: config.battery,
            temperature: 32.0,
            position: config.position.clone(),
            last_pose: None,
            pose_at: None,
            pose_ready_settle_until: None,
            runtime_minutes: 0,
            odometer: 0.0,
            mile_last: None,
            last_speed_mps: None,
            distance_m: 0.0,
            mile_alive: false,
            runtime_day: chrono::Local::now().format("%Y-%m-%d").to_string(),
            runtime_seconds: 0.0,
            runtime_sample_at: None,
            moved_at: None,
            manual_drive_at: None,
            manual_drive_note: None,
            moving_frames: 0,
            idle_since: None,
            current_task: None,
            firmware: config.firmware.clone(),
            model: None,
            loc_status: 255,
            loc_fresh: false,
            status_at: None,
            body_idle: false,
            body_task: None,
            ctrl_source: None,
            active_map: None,
            body_boot_id: None,
            active_map_file,
            // 目标图（想让它载的那张）也能从留痕里带回来：启动自检 / 看门狗要用它，
            // 而且不要求 `boot_id` 一致（本体重启后正是「照这张重新载一次」的场景）。
            locate_target: locate_target_base,
            locate_target_id: None,
            locate_lock: Arc::new(tokio::sync::Mutex::new(())),
            locate_flight: None,
            locate_flight_seq: 0,
            locate_restart: crate::body::body_restart::RestartJob::locate_from_config(config),
            active_map_record,
            dispatching_task: None,
            dispatching_since: None,
            cancel_while_dispatching: None,
            dispatch_seq: 0,
            latest_dispatch: HashMap::new(),
            body_maps: None,
            ai_catalog: None,
            body_status_at: None,
            body_status_since: None,
            mode: "sim",
            charging: false,
            robot_mode: None,
            motion_status: None,
            battery_min: 100,
            battery_known: true,
            battery_at: None,
            estop_software: None,
            sdk_node_available: None,
            fill_light_front: None,
            teleop_block_notice: None,
            teleop_force: false,
        }
    }

    /// 最近一帧 5009 快照是否还算「现状」
    ///
    /// 5009 是 500ms 一帧（变化补帧），3s 内收到的快照拿来当「本体现在是什么状态」
    /// 足够可靠；派单链路用它省掉「等下一帧」的整段空转（见
    /// `body::locate::ensure_localized` / `RouteRunner::wait_body_idle`）。
    pub(crate) fn status_fresh(&self) -> bool {
        self.status_at
            .map(|at| at.elapsed() < STATUS_FRESH)
            .unwrap_or(false)
    }

    /// 收到一条 `task_dispatch`：领一个新编号并记成这条任务的最新一次下发。
    ///
    /// 在消息到达时就领（不是真正开始下发时才领）：同一条任务后到的下发要能立刻
    /// 把还在慢段里的旧下发标成「被顶替」，否则旧那一次的迟到收尾会盖掉新一次。
    pub(crate) fn next_dispatch_generation(&mut self, task_code: &str) -> u64 {
        self.dispatch_seq += 1;
        let generation = self.dispatch_seq;
        // 只留最近的几十条，避免长期运行后地图无限长（每条任务只关心最近一次编号）
        if self.latest_dispatch.len() >= 64
            && let Some(oldest) = self
                .latest_dispatch
                .iter()
                .min_by_key(|(_, seq)| **seq)
                .map(|(code, _)| code.clone())
        {
            self.latest_dispatch.remove(&oldest);
        }
        self.latest_dispatch
            .insert(task_code.to_string(), generation);
        generation
    }

    /// 这次下发是不是已经被同一条任务更新的 `task_dispatch` 顶替了
    pub(crate) fn dispatch_is_superseded(&self, task_code: &str, generation: u64) -> bool {
        self.latest_dispatch
            .get(task_code)
            .is_some_and(|latest| *latest > generation)
    }

    /// 后台下发开始：记下这条任务正在下发（新一轮清掉上一轮遗留的取消标记）
    pub(crate) fn begin_dispatch(&mut self, task_code: &str) {
        self.dispatching_task = Some(task_code.to_string());
        self.dispatching_since = Some(Instant::now());
        self.cancel_while_dispatching = None;
    }

    /// 后台下发结束（runner 已建出来 / 下发失败返回）：之后的取消走正常路径
    pub(crate) fn finish_dispatch(&mut self, task_code: &str) {
        if self.dispatching_task.as_deref() == Some(task_code) {
            self.dispatching_task = None;
            self.dispatching_since = None;
        }
    }

    /// 这条任务是不是**正处在后台下发阶段**（runner 还没建出来）；是则返回已耗时。
    ///
    /// 进度定时器用它区分「还在下发（照常报进度，不能清占位）」与
    /// 「真的没有执行上下文（客户端重启过 / 下发失败，清占位）」。
    pub(crate) fn dispatching_for(&self, task_code: &str) -> Option<Duration> {
        if self.dispatching_task.as_deref() != Some(task_code) {
            return None;
        }
        self.dispatching_since.map(|at| at.elapsed())
    }

    /// 平台在下发途中点了取消：记一笔，交给下发流程自己收口
    ///
    /// 返回 `true` = 确实记下了（这条任务正在后台下发）。返回 `false` 时调用方走
    /// 常规路径（runner 已在槽位里，`Control::Cancel` 会生效）。
    pub(crate) fn cancel_during_dispatch(&mut self, task_code: &str) -> bool {
        if self.dispatching_task.as_deref() != Some(task_code) {
            return false;
        }
        self.cancel_while_dispatching = Some(task_code.to_string());
        true
    }

    /// 取下发的取消标记（有就清掉）
    pub(crate) fn take_dispatch_cancel(&mut self, task_code: &str) -> bool {
        if self.cancel_while_dispatching.as_deref() == Some(task_code) {
            self.cancel_while_dispatching = None;
            return true;
        }
        false
    }

    /// 一帧 5009 的快照：快照时刻、本体是否空闲、定位状态、本体上挂着哪条任务
    pub(crate) fn on_status_snapshot(
        &mut self,
        idle: bool,
        boot_id: &str,
        loc_status: i64,
        body_task: Option<(String, String)>,
    ) -> Option<String> {
        self.status_at = Some(Instant::now());
        if idle && !self.body_idle {
            // 记下「从什么时候开始空闲」：采样里要能看出「刚终态就动」还是「空闲很久才动」
            self.idle_since = Some(Instant::now());
        } else if !idle {
            self.idle_since = None;
        }
        self.body_idle = idle;
        self.body_task = body_task;
        // 算法节点重启过（`boot_id` 变了）：手上那帧位姿是上一个节点的（可能还是别的图的），
        // 「返回起点」不能再拿它当目标点，作废。
        if !boot_id.trim().is_empty()
            && self
                .body_boot_id
                .as_deref()
                .is_some_and(|old| old != boot_id)
        {
            self.forget_pose();
        }
        // `boot_id` 是「载图留痕」能不能认的依据，空值不当真值写
        if !boot_id.trim().is_empty() {
            self.body_boot_id = Some(boot_id.to_string());
        }
        // 定位状态一并记账（离开就绪就作废位姿，见 [`Self::set_loc_status`]）。
        // 5009 帧都会先经 `set_loc_status`，这里再兜一次：只走快照、不走 pump
        // 的路径（回归用例 / 以后的调用方）也要有同一条口径。
        self.set_loc_status(loc_status);
        self.seed_active_map(boot_id, loc_status)
    }

    /// 本体上挂着的那条任务（任务号, 名字）：给「本体忙」的拒单文案用
    pub(crate) fn busy_body_task(&self) -> Option<(String, String)> {
        self.body_task.clone()
    }

    /// 记下「本体此刻载的是这张图」，并落盘一份（重启后据此跳过无谓的全量重定位）
    ///
    /// 只有在**真的载进去了**（`4030` 收敛 / 「下发地图」/ 手动「载图」）之后才调，
    /// 不能按计划里的 `mapId` 乐观写入：这个字段同时是心跳 `map_id` 和「召回充电」
    /// `5014` 的校验参数。
    ///
    /// 不知道本体目录名时用这个（目标图保持原样）：知道目录的调用点一律走
    /// [`Self::set_loaded_map`]。
    #[allow(dead_code)] // 调用点都改走 `set_loaded_map`，这里留给只拿到业务 ID 的场景
    pub(crate) fn set_active_map(&mut self, map: impl Into<String>) {
        self.active_map = Some(map.into());
        self.persist_body_map();
    }

    /// 「真的载进去了」的统一入口：确认载入的图 + 看门狗要用的**本体目录名**
    ///
    /// 两个字段语义不同：`active` 是给人看 / 心跳上报 / `map_matches` 用的（业务 ID 优先）；
    /// 看门狗要靠 `dir` 推 `4030` 的路径（`<map_root>/history_map/<dir>`）——用业务 ID
    /// 合成出来的目录名在本体上根本不存在，会 4030 失败。
    ///
    /// `dir` 不知道（老调用点）时沿用已有目标；连目标都没有才退回 `active`。
    pub(crate) fn set_loaded_map(&mut self, active: impl Into<String>, dir: Option<&str>) {
        let active = active.into();
        self.active_map = Some(active.clone());
        match dir.map(str::trim).filter(|value| !value.is_empty()) {
            Some(dir) => {
                self.locate_target = Some(dir.to_string());
                // 报给平台的图名别用目录名（平台要拿它跟路线地图的业务 ID 比）
                if active != dir {
                    self.locate_target_id = Some(active);
                }
            }
            None => {
                if self.locate_target.is_none() {
                    self.locate_target = Some(active);
                }
            }
        }
        // 落盘要在两个字段都写完**之后**：留痕里 `map` 是「确认载入」的图
        self.persist_body_map();
    }

    /// 采纳平台下发的「目标图」（`register_ack` 的 `mapId` / `mapDir`）
    ///
    /// 客户端启动时手上可能**没有任何**目标（第一次装、留痕被清），这时看门狗不知道该
    /// 载哪张图，只能干等第一次派单。平台在注册回执里告诉它「这台设备应该在 X 上」，
    /// 看门狗才能当场把图载好（这就是「启动后自动定位」的输入）。
    ///
    /// 采纳规则：没有目标 → 直接采纳；已有目标但不同 → 只在**空闲且没确认载图**时采纳
    /// （跑着的任务 / 已确认的载图比平台台账更新，不能被回执覆盖）。
    pub(crate) fn adopt_locate_target(&mut self, map_id: &str, map_dir: &str) -> Option<String> {
        let dir = map_dir.trim();
        let id = map_id.trim();
        let target = if dir.is_empty() { id } else { dir };
        if target.is_empty() {
            return None;
        }
        if self.locate_target.as_deref() == Some(target) {
            // 目标目录没变，但业务地图 ID 可能是刚补上的（同一张本体图有 v1.0 / v1.1
            // 两条记录，目录一样、业务 ID 不同）：记下来，心跳才好报给平台
            if !id.is_empty() && self.locate_target_id.as_deref() != Some(id) {
                self.locate_target_id = Some(id.to_string());
                return Some(target.to_string());
            }
            return None;
        }
        let busy = self.dispatching_task.is_some() || self.current_task.is_some();
        if self.locate_target.is_some() && (busy || self.active_map.is_some()) {
            return None;
        }
        self.locate_target = Some(target.to_string());
        if !id.is_empty() {
            self.locate_target_id = Some(id.to_string());
        }
        self.persist_body_map();
        Some(target.to_string())
    }

    /// 看门狗按**目录名**载图成功：`active_map` 优先报业务地图 ID
    ///
    /// 心跳里的 `map_id` 是平台比对「本体载图 vs 路线地图」的唯一依据，报成目录名
    /// 会让任务实时地图一直提示「不一致，点位可能对不上」（同一张图、两种写法）。
    pub(crate) fn mark_loaded_by_dir(&mut self, dir: &str) {
        let active = self
            .locate_target_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| dir.to_string());
        self.set_loaded_map(active, Some(dir));
    }

    /// 本体刚重启过定位节点（或本体自己重启了）：手上没有任何地图了
    ///
    /// 不把 `active_map` 作废的话，派单会以为「本体载的就是这张图」直接放行，
    /// 结果狗在**没载图**的坐标系里跑。留痕一起清（`target` 留着，看门狗知道该载哪张）。
    pub(crate) fn forget_loaded_map(&mut self) {
        if self.active_map.take().is_none() && self.active_map_record.is_none() {
            return;
        }
        self.active_map_record = None;
        self.persist_body_map();
    }

    /// 现在有没有载图定位在飞（任意一张图）。顺手清掉已经超时的那次
    ///
    /// 「一次载图都不许重发」的通用闸门：平台指令（「重新定位」/「下发地图」）拿它
    /// 直接**放弃**，派单守卫 / 看门狗拿它决定「等」还是「不载」。
    pub(crate) fn locate_flight_active(&mut self) -> Option<LocateFlight> {
        if let Some(flight) = self.locate_flight.as_ref()
            && Instant::now() >= flight.deadline
        {
            self.locate_flight = None;
        }
        self.locate_flight.clone()
    }

    /// 现在有没有**同一张图**的载图定位在飞（顺手清掉已经超时的那次）
    ///
    /// 业务代码一律用 [`Self::locate_flight_active`]（同一时刻只允许一份地图在载，
    /// 换图也要再吃一份内存）；这个只看某张图的版本留给回归断言用。
    #[cfg(test)]
    pub(crate) fn locate_flight_in_progress(&mut self, map: &str) -> Option<LocateFlight> {
        let map = map.trim();
        self.locate_flight_active()
            .filter(|flight| flight.map.trim() == map)
    }

    /// 登记「我这就发一条 `4030`」
    ///
    /// 已经有一次载图在飞（**不管是不是同一张图**：换图同样要再吃一份完整地图，
    /// 换图还不释放旧图）→ 返回 `None`，调用方**不许再发**。
    ///
    /// 返回编号后，只有发起人能凭它 [`Self::finish_locate_flight`]：等别人那次的人
    /// 超时了也不许清别人的登记。
    pub(crate) fn begin_locate_flight(
        &mut self,
        map: &str,
        source: LocateSource,
        timeout: Duration,
    ) -> Option<u64> {
        if self.locate_flight_active().is_some() {
            return None;
        }
        self.locate_flight_seq = self.locate_flight_seq.wrapping_add(1);
        let id = self.locate_flight_seq;
        self.locate_flight = Some(LocateFlight {
            id,
            map: map.trim().to_string(),
            source,
            deadline: Instant::now() + timeout,
        });
        Some(id)
    }

    /// 这次载图收尾（收敛 / 失败都算）：清掉登记，后面的重试才能再发
    ///
    /// 按**编号**清：只有发起人能收尾。别在「本来就不是我发起的」那条路径上调它
    /// （会把别人正在等的那次抹掉，下一个触发方就会再载一份地图）。
    pub(crate) fn finish_locate_flight(&mut self, id: u64) {
        if self
            .locate_flight
            .as_ref()
            .is_some_and(|flight| flight.id == id)
        {
            self.locate_flight = None;
        }
    }

    /// 记下「我们希望本体载这张图」（派单时的计划地图）：**失败也写**
    ///
    /// 派单定位没成功时，看门狗会拿这个目标继续在后台重试——平台的「定位重试」
    /// 重派过来时多半已经好了。
    pub(crate) fn set_locate_target(&mut self, map: impl Into<String>) {
        let map = map.into();
        if map.trim().is_empty() {
            return;
        }
        if self.locate_target.as_deref() == Some(map.as_str()) {
            return;
        }
        self.locate_target = Some(map);
        // 目标变了：留痕里的「已确认载入」就不代表目标了，但 **不清** `map`
        // （它仍然是「本体此刻载的可能是哪张」的证据，`seed_active_map` 自己会判断）
        self.persist_body_map();
    }

    /// 把「确认载入的图 + 目标图」写进留痕文件（写不了只记日志）
    fn persist_body_map(&self) {
        let Some(path) = self.active_map_file.as_deref() else {
            return;
        };
        crate::task::body_map_state::save(
            path,
            self.body_boot_id.as_deref(),
            self.active_map.as_deref().unwrap_or_default(),
            self.locate_target.as_deref().unwrap_or_default(),
        );
    }

    /// 这张图还在不在本体上（`None` = 4013 列表还没刷新，不知道）
    pub(crate) fn body_has_map(&self, map: &str) -> Option<bool> {
        let maps = self.body_maps.as_ref()?;
        Some(maps.iter().any(|dir| {
            dir == map
                || dir == &crate::zhpro::mapping::to_map_dir_name(map)
                || crate::zhpro::mapping::candidate_dir_name(map).as_deref() == Some(dir.as_str())
        }))
    }

    /// 用落盘留痕恢复 `active_map`，返回恢复出来的地图名
    ///
    /// 三个条件同时成立才认（判定依据与边界见 `task::body_map_state`）：`boot_id` 没变、
    /// 定位已收敛到 `100`、这张图还在本体 4013 列表里（不知道列表时不约束）。
    /// 不成立一律返回 `None`，由调用方走原来的「不知道 → 重定位」路径。
    pub(crate) fn seed_active_map(&mut self, boot_id: &str, loc_status: i64) -> Option<String> {
        if self.active_map.is_some() || boot_id.trim().is_empty() {
            return None;
        }
        if !crate::zhpro::mapping::loc_status_ready(loc_status) {
            return None;
        }
        let record = self.active_map_record.clone()?;
        if record.boot_id != boot_id {
            // 本体重启 / dog_task 重启 / 换过图：载图状态不可考
            self.active_map_record = None;
            return None;
        }
        // 空 `map` = 「知道该载哪张，但确认没载过」（见 `forget_loaded_map`）：不能认
        if record.map.trim().is_empty() {
            self.active_map_record = None;
            return None;
        }
        // 图已经被删 / 改名（4013 列表里没了）就别认了；列表还没刷新（None）不约束。
        //
        // ⚠️ 要拿**本体目录名**（`record.target`）去比 4013 列表：`record.map` 通常是
        // **业务地图 ID**（`ROS-MAP-1795935186934@v1.1`），而 4013 报的是目录名
        // （`2026_11_27_09_54_17`），两者永远对不上——现场表现就是「留痕永远认不回来 →
        // 每次客户端重启都多一次全量载图」（2026-12-02：客户端被重启 9 次 = 白载 9 份
        // 5.9 GB 的图，直接推到 OOM）。只有 `target` 空的老记录才退回用 `map`。
        let checked = if record.target.trim().is_empty() {
            self.body_has_map(&record.map)
        } else {
            self.body_has_map(&record.target)
        };
        if checked == Some(false) {
            debug!(
                "载图留痕里的 {}（目录 {}）不在本体地图列表里，不恢复（仍会走一次定位）",
                record.map, record.target
            );
            return None;
        }
        self.active_map = Some(record.map.clone());
        self.active_map_record = None;
        Some(record.map)
    }

    /// 本体链路是否在线：以 1315 心跳新鲜度为准（TCP 还连着但本体不出数也算掉线）
    pub(crate) fn body_status_fresh(&self) -> bool {
        self.body_status_at
            .map(|at| at.elapsed() < BODY_STATUS_FRESH)
            .unwrap_or(false)
    }

    /// 距离上次「本体自己在动」多久（`None` = 没见过它动过）
    ///
    /// 定位看门狗用它避开人工遥控：见 `body::locate_watch::MOVED_GRACE`。
    pub(crate) fn moved_for(&self) -> Option<Duration> {
        self.moved_at.map(|at| at.elapsed())
    }

    /// 本体「已经多久没动过」：**「从拿到第一帧 1315 起就没动过」也算**（返回观测了多久）。
    ///
    /// 与 [`Self::moved_for`] 只差「没见过它动」这一种情况：那边返回 `None`（不知道），
    /// 这里返回「从第一帧 1315 到现在」——那时我们确实观测了这么久、一帧都没动过。
    /// 也只有这时才返回 `Some` 之外的 `None`：1315 过期（现在真的不知道它在不在动）。
    ///
    /// 消费方是起步看门狗（[`crate::zhpro::route`]）：2026-12-10 `TK-1208-34` 现场
    /// 5009 一路 `running / navigation.navigating`、`ctrl_source=3`，狗在起步点
    /// 一厘米没动，而 `progress` 整段是 `None`、`mile_data` 恒 0、`detail_index` 空——
    /// 三个「在走」信号全哑，`moved_for() == None` 又让它判不出「没动」，最后只能等
    /// 180s 段预算到期报「没驱动底盘」→ 重启 `dog_task`（现场看到狗趴下 ~1 分钟）。
    pub(crate) fn still_for(&self) -> Option<Duration> {
        if !self.body_status_fresh() {
            return None;
        }
        match self.moved_at {
            Some(at) => Some(at.elapsed()),
            None => self.body_status_since.map(|at| at.elapsed()),
        }
    }

    /// 距离上次「本体被人工驱动」多久（`None` = 自上次定位确认以来没被遥控 / 摇杆开过）
    ///
    /// **不过期**：人开了狗又放着不动，模式仍然停在遥控，派单前照样要先切导航模式。
    /// 挑出来给 `body::locate::ensure_localized` 用，成功后由 `clear_manual_drive` 销账。
    pub(crate) fn manual_drive_for(&self) -> Option<Duration> {
        self.manual_drive_at.map(|at| at.elapsed())
    }

    /// 定位确认 / 任务起步后销账：位姿已经刷新、本体也回到导航模式了。
    pub(crate) fn clear_manual_drive(&mut self) {
        self.manual_drive_at = None;
        self.manual_drive_note = None;
    }

    /// 电量读数是否可信：低电守卫只认这个。
    ///
    /// 现场事故（2026-11-27 18:10，`AL-BAT-0202222672400230-20261127181011907`）：
    /// 本体重连后的第一帧 1315 带 `power1=power2=0`（`ctrl_source=0`，算法节点刚起来），
    /// 心跳把这帧当「电量 0%」上报 → 假低电量告警 + 工单 + 企业微信群；同一窗口内派单
    /// 还会被巡检低电守卫直接拒掉（任务 `0/N（100%）` 异常）。
    /// 所以：坏帧 / 过期一律「未知」，不拿去做低电判定；模拟模式没有 1315，按配置值算可信。
    pub(crate) fn battery_fresh(&self) -> bool {
        if !self.battery_known {
            return false;
        }
        match self.battery_at {
            Some(at) => at.elapsed() < BATTERY_FRESH,
            None => self.mode == "sim",
        }
    }

    /// 心跳里要不要带电量：只有可信读数才报（老平台 / 模拟模式不受影响）。
    ///
    /// 不带这个字段时平台保留上一次有效值——宁可显示旧值，也不要把一次坏帧的 0
    /// 写进 `devices.battery`（那正是假低电量告警的来源）。
    pub(crate) fn heartbeatable_battery(&self) -> Option<i64> {
        (self.battery_known && (self.battery_at.is_some() || self.mode == "sim"))
            .then_some(self.battery)
    }

    /// 运动/任务前置条件（对齐官方 App 的 ready 门禁）。
    ///
    /// 官方 App 在 `sdk_node` 未就绪时显示“设备初始化中”，在 `ctrl_source`
    /// 被外部程序/遥控器抢占时暂停遥控，在急停未解除时不允许运动；这里把
    /// 同样的判断收敛到客户端，避免“平台显示已下发、本体实际拒收”。
    pub(crate) fn motion_block_reason(&self, require_posture: bool) -> Option<String> {
        self.motion_block_reason_with(require_posture, false)
    }

    /// 同上，但可选择忽略 `ctrl_source = 3` 这一条
    ///
    /// `allow_ctrl_preempt` 只给强制接管后的手动动作与摇杆用：遥控器断电后本体
    /// 仍可能报 `ctrl_source = 3`，不放行就永远接不回来。任务/导航类指令不进这个开关。
    pub(crate) fn motion_block_reason_with(
        &self,
        require_posture: bool,
        allow_ctrl_preempt: bool,
    ) -> Option<String> {
        if self.body_status_at.is_none() {
            return Some("尚未收到本体 1315 状态（设备初始化中），请稍后重试".to_string());
        }
        if !self.body_status_fresh() {
            return Some("本体 1315 状态超过 30s 未更新（本体离线或算法节点未启动）".to_string());
        }
        if self.sdk_node_available == Some(false) {
            return Some(
                "本体 SDK 节点未就绪（sdk_node=false），请等待初始化或重启本体算法节点".to_string(),
            );
        }
        if self.estop_software == Some(true) {
            return Some("本体软件急停已触发，请先点「解除急停」".to_string());
        }
        if self.ctrl_source == Some(3) && !allow_ctrl_preempt {
            return Some(
                "本体控制权不在平台（ctrl_source=3）：可能是物理遥控器 / 第三方 App，\
                 也可能是本体内部残留任务占着导航能力。先关闭遥控器电源 / 退出第三方 App；\
                 若是本体残留任务，在官方 App 取消任务，或到运控机（.1）执行 \
                 `robot-launch restart dog_task`（不动 motion_control，腿不掉力）；\
                 确认外部控制已断开后可点「强制接管」只放行摇杆"
                    .to_string(),
            );
        }
        if require_posture {
            match self.motion_status.as_deref() {
                Some("lie_down") => {
                    return Some("本体当前为卧倒姿态，请先点「站立」再执行".to_string());
                }
                // `1302 cmd=13`：锁定态同样不能迈步（解锁走「站立」，见 `zhpro::teleop`）
                Some("locked") => {
                    return Some("本体当前为锁定姿态，请先点「站立」解锁再执行".to_string());
                }
                _ => {}
            }
        }
        None
    }

    /// 处理 1315 `kRobotStatus` 本体状态上报。
    ///
    /// 现场实测字段（`data`）：`battery{power1,power2,present1,present2,temperature1,
    /// temperature2,voltage1,current1,power_supply_status1...}`、`temp`、`mile_data`、
    /// `charging_pile_connect`、`mode`、`motion_status`、`speed{}`、`estop{}` 等。
    /// 电量 / 温度 / 里程 / 充电状态全部只从这里取，不做任何推断或随机漂移。
    pub(crate) fn apply_robot_status(&mut self, data: &Value) {
        let now = Instant::now();
        let frame_dt = self
            .body_status_at
            .map(|at| now.saturating_duration_since(at).as_secs_f64());
        // 链路断过（超过新鲜窗口才回来）：那段时间本体可能被重启 / 被人开走了，
        // 手上的位姿快照不再可信——「返回起点」拿它当目标点会把狗开去别的地方。
        if self
            .body_status_at
            .is_some_and(|at| at.elapsed() > BODY_STATUS_FRESH)
        {
            self.forget_pose();
        }
        self.body_status_at = Some(now);
        self.body_status_since.get_or_insert(now);
        self.bump_runtime(5.0);

        if let Some(battery) = data.get("battery") {
            // 电量：只接受**可信**读数。重连后的第一帧常常是 `power1 = power2 = 0`
            // （BMS / 算法节点还没出数，`ctrl_source` 通常同时是 0），字段也可能缺失、
            // `present*=false`。那些都不代表「没电」——老代码 `unwrap_or(0.0)` 会把
            // `battery` / `battery_min` 直接刷成 0，于是：
            //   ① 心跳上报 0% → 平台假低电量告警（建单 + 推群）；
            //   ② 巡检低电守卫拿 0 比阈值 → 任务当场判失败（2026-11-27 18:10 现场）。
            // 现在：不可信的帧**只记日志**，保留上一次有效值。
            match plausible_battery(battery) {
                Some((power, power_min)) => {
                    self.battery = power.round().clamp(0.0, 100.0) as i64;
                    self.battery_min = power_min.round().clamp(0.0, 100.0) as i64;
                    self.battery_known = true;
                    self.battery_at = Some(Instant::now());
                    if power - power_min >= 5.0 {
                        // 平台上展示的是较高那节，本体 ALG 用的是可用电量（较低那节），差值大时
                        // 会出现「平台 52%、ALG 23%」这种误判，巡检查电量阈值时要用 battery_min
                        warn!(
                            "两节电池差异较大：较高 {:.0}%、较低 {:.0}%，平台展示取较高值 {}%，\
                             按可用电量 {}% 判断低电保护",
                            power, power_min, self.battery, self.battery_min
                        );
                    }
                }
                None => {
                    let field = |key: &str| {
                        battery
                            .get(key)
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "-".to_string())
                    };
                    warn!(
                        "本体电量读数不可用（疑似读取异常），保留上次有效值 {}%/{}%：\
                         power1={} power2={} present1={} present2={} voltage1={} voltage2={} \
                         ctrl_source={}",
                        self.battery,
                        self.battery_min,
                        field("power1"),
                        field("power2"),
                        field("present1"),
                        field("present2"),
                        field("voltage1"),
                        field("voltage2"),
                        data.get("ctrl_source")
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "-".to_string())
                    );
                }
            }

            // 充电判定：充电桩接入，或电池电源状态为 charging(1) / full(4)。
            // power_supply_status 用的是标准枚举：0=unknown 1=charging 2=discharging
            // 3=not_charging 4=full（现场实测放电时是 2），所以只认 1 和 4。
            let pile = data
                .get("charging_pile_connect")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let supply = [1_i64, 4].iter().any(|status| {
                [
                    battery.get("power_supply_status1"),
                    battery.get("power_supply_status2"),
                ]
                .iter()
                .any(|value| value.and_then(Value::as_i64) == Some(*status))
            });
            self.charging = pile || supply;

            // 温度优先取机体 `temp`，缺省（0）时退回电池温度
            let body_temp = data.get("temp").and_then(Value::as_f64).unwrap_or(0.0);
            let battery_temp = ["temperature1", "temperature2"]
                .iter()
                .filter_map(|key| battery.get(*key).and_then(Value::as_f64))
                .find(|value| *value > 0.0)
                .unwrap_or(0.0);
            let temperature = if body_temp > 0.0 {
                body_temp
            } else {
                battery_temp
            };
            if temperature > 0.0 {
                self.temperature = temperature;
            }
        }

        // 本体工作模式：协议里叫 MachineStatus，网关以字符串 `mode` 下发
        // （现场实测 `remote`）；个别固件给数值枚举，原样保留成字符串由前端展示
        if let Some(mode) = data
            .get("mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                data.get("machine_status")
                    .or_else(|| data.get("machineStatus"))
                    .and_then(|value| {
                        value
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| value.as_i64().map(|code| code.to_string()))
                    })
            })
        {
            self.robot_mode = Some(mode);
        }

        // 控制源：0 未知 / 1 APP / 2 SDK / 3 其他（硬件遥控器走这条）
        if let Some(source) = data.get("ctrl_source").and_then(Value::as_i64)
            && self.ctrl_source != Some(source)
        {
            info!("本体控制源变化: ctrl_source={source}");
            self.ctrl_source = Some(source);
        }

        // 「这一帧本体在不在动」：里程 / 瞬时速度任一命中即算（判据不变，只是把
        // 采样留到本函数末尾，好让 `motion_status` / `mode` 已经是这一帧的值）。
        // 噪声 vs 真开狗靠 `task::move_probe` 收的证据判（连续帧数 / 原始读数）。
        let mut moved_by: Option<&'static str> = None;
        let mut speed_snapshot: Option<[f64; 3]> = None;
        let mut mile_snapshot: Option<(f64, f64)> = None;
        let mut mile_reading: Option<(f64, Option<f64>)> = None;
        if let Some(mile) = data.get("mile_data").and_then(Value::as_f64) {
            // 里程在涨 = 本体真的在动（人工遥控 / 上一轮任务还没收尾都算）。定位看门狗
            // 据此避开「人正开着狗，我们把位姿重置掉」。第一帧没有基准，只记不判
            // （否则客户端刚起来时里程从 0 跳到 42 m，会白等一整个宽限窗口）。
            let prev = self.mile_last;
            let delta = prev.map(|last| mile - last);
            if delta.is_some_and(|delta| delta.abs() >= MOVED_STEP_METERS) {
                moved_by = Some("mile");
            }
            self.mile_last = Some(mile);
            self.odometer = mile;
            mile_snapshot = Some((mile, delta.unwrap_or_default()));
            mile_reading = Some((mile, prev));
        }
        // 瞬时速度：现场有些固件的 `mile_data` 恒为 0（`.246` 实测就是），只靠里程
        // 永远判不出「人在开」。1315 `speed{x,y,yaw}` 是 1Hz 瞬时值，m/s / rad/s。
        if let Some(speed) = data.get("speed") {
            let read = |key: &str| speed.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let values = [read("x"), read("y"), read("yaw")];
            speed_snapshot = Some(values);
            let linear = values[0].abs() >= MOVED_SPEED_MPS || values[1].abs() >= MOVED_SPEED_MPS;
            let turning = values[2].abs() >= MOVED_TURN_RPS;
            if linear || turning {
                moved_by.get_or_insert("speed");
            }
        }
        // 累计里程估算：`mile_data` 可用时按增量记；恒 0 的固件用 `speed` 模长积分兜底。
        let speed_mps = speed_snapshot.map(|[x, y, _]| (x * x + y * y).sqrt());
        self.last_speed_mps = speed_mps;
        self.note_distance(mile_reading, speed_mps, frame_dt);

        // 运动状态 / 急停 / 补光灯：
        //
        // 固件不回 1303（实测），下发 1302 后只能靠这三个字段确认是否真的生效，
        // 所以变化时打一条 info，运维在 journalctl 里就能看到「站立命令到底动没动」。
        if let Some(status) = data
            .get("motion_status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
        {
            if self.motion_status.as_deref() != Some(status.as_str()) {
                info!("本体运动状态: {status}");
            }
            self.motion_status = Some(status);
        }
        if let Some(estop) = data
            .get("estop")
            .and_then(|value| value.get("software"))
            .and_then(Value::as_bool)
        {
            if self.estop_software != Some(estop) {
                if estop {
                    warn!("本体软件急停按下中（estop.software=true）：运动指令会被拒");
                } else {
                    info!("本体软件急停已解除");
                }
            }
            self.estop_software = Some(estop);
        }
        if let Some(front) = data
            .get("fill_light")
            .and_then(|value| value.get("front"))
            .and_then(Value::as_bool)
        {
            if self.fill_light_front != Some(front) {
                info!("前补光灯: {}", if front { "开" } else { "关" });
            }
            self.fill_light_front = Some(front);
        }

        // 运动采样 / 人工驾驶留痕放到最后：上面的 `motion_status` / `mode` / `ctrl_source`
        // 已经是这一帧的值，采样里才能对上「当时本体是什么状态」（见 `task::move_probe`）。
        self.note_movement(moved_by, speed_snapshot, mile_snapshot);
    }

    /// 累计里程估算（米）：`mile_data` 增量优先，里程恒 0 的固件用 `speed` 积分兜底。
    ///
    /// 两套不叠加：一旦观察到 `mile_data` 真的在涨（`mile_alive`），就只用它；
    /// 否则用 `speed` 模长 × 帧间隔。回读回落（本体重启 / 客户端重启 / 固件清零）
    /// 只把基准挪到新读数，不影响已经累计的 `distance_m`。
    fn note_distance(
        &mut self,
        mile: Option<(f64, Option<f64>)>,
        speed_mps: Option<f64>,
        dt_secs: Option<f64>,
    ) {
        if let Some((mile, Some(prev))) = mile {
            let delta = mile - prev;
            // 合理速度上限：5 m/s；帧间隔按 0~30s 夹取（重连后的第一帧通常 delta 为 0 或回落）
            let max_delta = DISTANCE_MAX_SPEED_MPS * dt_secs.unwrap_or(1.0).clamp(0.0, 30.0) + 2.0;
            if delta > 0.0 && delta <= max_delta {
                self.distance_m += delta;
                self.mile_alive = true;
            }
        }
        if self.mile_alive {
            return;
        }
        let (Some(speed), Some(dt)) = (speed_mps, dt_secs) else {
            return;
        };
        if dt > 0.0 && dt <= SPEED_INTEGRATION_MAX_DT && speed >= MOVED_SPEED_MPS {
            self.distance_m += speed * dt;
        }
    }

    /// 今日运行时长累计（实际秒，按本地自然日清零）：
    /// `max_gap_secs` 用来丢掉链路断开后那段间隔（1315 正常 1Hz 取 5s；模拟心跳取 120s）。
    fn bump_runtime(&mut self, max_gap_secs: f64) {
        let now = Instant::now();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if self.runtime_day != today {
            self.runtime_day = today;
            self.runtime_seconds = 0.0;
        } else if let Some(last) = self.runtime_sample_at {
            let dt = now.saturating_duration_since(last).as_secs_f64();
            if dt > 0.0 && dt <= max_gap_secs {
                self.runtime_seconds += dt;
            }
        }
        self.runtime_sample_at = Some(now);
        self.runtime_minutes = (self.runtime_seconds / 60.0).floor() as i64;
    }

    /// 这一帧本体在不在动 → 刷新 `moved_at`，空闲时落「人工驾驶」留痕并采集证据
    ///
    /// 判据沿用现场口径（一帧 `speed ≥ 0.05 m/s` / `yaw ≥ 0.15 rad/s` / 里程涨 ≥ 5cm 即算）。
    /// ⚠️ **先别收紧它**：2026-12-03 现场「人开完狗、下一次任务底盘不动」就是靠这条
    /// 拦住的（`1302 cmd=62` + `4030`）。但这条判据单帧噪声也会命中、而且不过期，
    /// 所以这里把「连续第几帧 / 原始读数 / 空闲多久」记下来（`task::move_probe`），
    /// 攒够证据再决定要不要改成「连续 N 帧才算」。
    fn note_movement(
        &mut self,
        moved_by: Option<&'static str>,
        speed: Option<[f64; 3]>,
        mile: Option<(f64, f64)>,
    ) {
        let Some(trigger) = moved_by else {
            // 这一帧没动：连续帧计数清零。1315 是 1 Hz，真开狗会一直命中，
            // 单帧噪声（`frames == 1`）就不该被当成人工驾驶——证据在 move_probe 里。
            self.moving_frames = 0;
            return;
        };
        self.moving_frames = self.moving_frames.saturating_add(1);
        self.moved_at = Some(Instant::now());
        if !self.body_idle {
            // 跑任务时的移动是我们让它走的，不算人工驾驶
            return;
        }
        self.manual_drive_at = self.moved_at;
        let sample = crate::task::move_probe::MoveSample {
            frames: self.moving_frames,
            trigger,
            idle_for: self.idle_since.map(|at| at.elapsed()),
            speed,
            mile,
            motion: self.motion_status.as_deref(),
            ctrl_source: self.ctrl_source,
            mode: self.robot_mode.as_deref(),
            loc_status: self.loc_status,
            active_map: self.active_map.as_deref(),
        };
        self.manual_drive_note = Some(sample.summary());
        sample.record();
    }

    /// 上一次「人工驾驶」留痕的采样摘要（派单守卫打日志时带上，排查用）
    pub(crate) fn manual_drive_note(&self) -> Option<&str> {
        self.manual_drive_note.as_deref()
    }

    /// 处理 1401 实时位姿（bulkdata）
    ///
    /// 除了心跳要用的 `position` 字符串，还留一份**带偏航的完整位姿**给「返回起点」用
    /// （见 [`Self::standstill_pose`]）。
    ///
    /// ⚠️ **只在定位就绪（`loc_status == 100`）时记账**：载图 / 重定位期间
    /// （`0/1/120/121/122`）本体推的 `1401` 还是 odom 系 / 上一张图的旧值，
    /// 2026-12-08 17:53 现场就是拿这种帧（`x=0.00 y=0.00 yaw=-43°`，地图原点）
    /// 当成了起步位姿，任务跑完「返回起点」直接往地图原点开（狗真正起步的位置在
    /// P1 附近）。心跳用的 `position` 照旧更新——那只是展示。
    pub(crate) fn apply_pose(&mut self, data: &Value) {
        self.apply_pose_at(data, Instant::now());
    }

    fn apply_pose_at(&mut self, data: &Value, now: Instant) {
        let Some(pose) = data.get("pose") else {
            return;
        };
        let x = pose
            .get("position")
            .and_then(|p| p.get("x"))
            .and_then(Value::as_f64);
        let y = pose
            .get("position")
            .and_then(|p| p.get("y"))
            .and_then(Value::as_f64);
        let yaw = pose
            .get("orientation")
            .and_then(quaternion_of)
            .map(|q| q.yaw());
        self.position = format!("{:.2}, {:.2}", x.unwrap_or(0.0), y.unwrap_or(0.0));
        if !crate::zhpro::mapping::loc_status_ready(self.loc_status) {
            // 定位没就绪：这帧不可信，**连旧的也一起作废**（图可能正在换，
            // 旧位姿属于上一段定位上下文）
            self.forget_pose();
            return;
        }
        if self
            .pose_ready_settle_until
            .is_some_and(|until| now < until)
        {
            // 重定位刚报 100，本体还没把 map->base_link 复位完：这帧是旧上下文 /
            // 地图原点附近的占位位姿，不能记（见 `POSE_READY_SETTLE`）
            return;
        }
        self.pose_ready_settle_until = None;
        // 三个分量都齐才算一帧可用位姿：四元数全零（`Pose::unspecified` 那种写法）
        // 在协议里表示「还没有位姿」，拿它当目标点只会把狗开去地图原点。
        if let (Some(x), Some(y), Some(yaw)) = (x, y, yaw) {
            self.last_pose = Some(Pose::new(x, y, yaw));
            self.pose_at = Some(now);
        }
    }

    /// 记下 5009 的定位状态。
    ///
    /// **离开「就绪」就作废手上那帧位姿**：那时候本体正在载图 / 重定位，之前的
    /// 坐标不再属于现在这份定位上下文（见 [`Self::apply_pose`]）。
    ///
    /// **回到「就绪」也要先等一个稳定窗**（[`POSE_READY_SETTLE`]）：从已知非就绪
    /// 状态（载图中 / 重定位中 / 定位失败…）回到 `100` 时，本体可能还会推一两帧复位
    /// 前的旧位姿；不挡掉就会把它当成起步点，任务结束「返回起点」跑回建图起点。
    pub(crate) fn set_loc_status(&mut self, status: i64) {
        self.set_loc_status_at(status, Instant::now());
    }

    fn set_loc_status_at(&mut self, status: i64, now: Instant) {
        if status != self.loc_status {
            let was_ready = crate::zhpro::mapping::loc_status_ready(self.loc_status);
            let now_ready = crate::zhpro::mapping::loc_status_ready(status);
            if !now_ready {
                self.forget_pose();
                self.pose_ready_settle_until = None;
            } else if !was_ready && self.loc_status != 255 {
                // 上一次是已知的非就绪状态（不是刚启动时的「未知」）：按重定位收敛处理
                self.forget_pose();
                self.pose_ready_settle_until = Some(now + POSE_READY_SETTLE);
            }
        }
        self.loc_status = status;
    }

    /// 本体**此刻站着**的位姿（地图系）：最近一帧 `1401`，且**之后它没再动过**。
    ///
    /// 为什么判「之后没再动」而不是判「多久以前」：狗在停车位歇一小时，一小时前的位姿
    /// 照样等于它现在站的位置；反过来，只要 `1315` 之后报过移动（[`Self::moved_at`]，
    /// 1Hz，里程 5 cm / `speed` 0.05 m/s 就算），那帧位姿就可能已经过期了。
    /// 拿不到就返回 `None`——调用方（导航模式「返回起点」）退回路线 P1，
    /// **绝不**退回地图原点（巡检 `end_task=1` 踩过：位姿成原点，返航跑回原点）。
    ///
    /// 返回 `(位姿, 这一帧是多久以前收到的)`：后者只用于日志（现场能看出用的是
    /// 「几秒前」还是「半小时前」的位姿）。
    pub(crate) fn standstill_pose(&self) -> Option<(Pose, Duration)> {
        let pose = self.last_pose?;
        let at = self.pose_at?;
        // 地图原点不是「起步点」：巡检 `end_task=1` 踩过「位姿成原点、返航跑回原点」，
        // 导航模式的 1401 也会在载图 / 重定位刚结束时报 `(0,0)`（2026-12-08 17:53
        // 现场：狗实际停在 P1 附近，记下来的却是 `x=0.00 y=0.00`，任务结束就往地图
        // 原点开）。宁可退回路线 P1，也不拿原点当目标。
        const ORIGIN_EPS: f64 = 0.05;
        if pose.position.x.abs() < ORIGIN_EPS && pose.position.y.abs() < ORIGIN_EPS {
            return None;
        }
        if self.moved_at.is_some_and(|moved| moved > at) {
            return None;
        }
        Some((pose, at.elapsed()))
    }

    /// 位姿快照作废：本体重启过 / 链路断过之后，之前那一帧不再代表「现在在哪」
    fn forget_pose(&mut self) {
        self.last_pose = None;
        self.pose_at = None;
    }

    /// 模拟模式下的状态漂移
    pub(crate) fn tick(&mut self, running: bool) {
        let mut rng = rand::thread_rng();
        let drain = if running { 1 } else { 0 };
        self.battery = (self.battery - drain).clamp(0, 100);
        self.temperature = (self.temperature + rng.gen_range(-0.1..0.3)).clamp(20.0, 65.0);
        // 模拟模式没有 1315：按心跳节奏（默认 10s）累计真实在线时长
        self.bump_runtime(120.0);
    }

    pub(crate) fn heartbeat(&self) -> HeartbeatPayload {
        HeartbeatPayload {
            battery: self.heartbeatable_battery(),
            temperature: f64::trunc(self.temperature * 10.0) / 10.0,
            position: self.position.clone(),
            // 当前朝向（度）：只取可信位姿（定位就绪 + 过了稳定窗、四元数非零），
            // 拿不到就不带 —— 实时打点宁可退回自动朝向，也不要按旧图 / odom 的朝向落点。
            heading: self.last_pose.map(|pose| heading_degrees(pose.yaw())),
            // 上报客户端估算的累计米读数（不是 `mile_data` 原始值，也不是公里）：
            // 平台按增量累加到设备累计里程（km），并兼容老客户端的 `mile_data` 米值。
            odometer: f64::trunc(self.distance_m * 10.0) / 10.0,
            runtime_minutes: self.runtime_minutes,
            current_task: self.current_task.clone(),
            firmware: self.firmware.clone(),
            model: self.model.clone(),
            body_online: self.body_status_fresh(),
            mode: self.mode.to_string(),
            charging: self.body_status_fresh().then_some(self.charging),
            robot_mode: self.robot_mode.clone(),
            loc_status: Some(self.loc_status),
            map_id: self.active_map.clone(),
            maps: self.body_maps.clone(),
            ctrl_source: self.ctrl_source,
            // 由 `session` 从当前本体链路的 1205 / 1523 通知里填（`ZhProClient` 才知道
            // 自己是不是 owner）：状态里没有这个字段，和 `signal` 一样在发送前补上
            control_owner: None,
            motion_status: self.motion_status.clone(),
            estop_software: self.estop_software,
            sdk_node_available: self.sdk_node_available,
            // 由 `session` 从板端联网信号探针填（`robodog_device_client::core::signal`）：状态里没有这个字段，
            // 因为信号来自背包板子而不是本体
            signal: None,
            signal_source: None,
            ai_catalog: self.ai_catalog.clone(),
            // 由 `session` 从板端背包服务健康探针填（见 `core::backpack`）
            backpack_ok: None,
            backpack_error: None,
        }
    }
}

/// 地图系偏航角（弧度）→ 航点 / 心跳口径的朝向（度）：0° = +X、逆时针为正，
/// 归一化到 [0, 360) 并保留 1 位小数（与路线航点 `heading` 同一口径）。
fn heading_degrees(yaw: f64) -> f64 {
    let deg = ((yaw.to_degrees() % 360.0) + 360.0) % 360.0;
    let rounded = (deg * 10.0).round() / 10.0;
    if rounded >= 360.0 { 0.0 } else { rounded }
}

/// 1401 `pose.orientation` → 四元数；缺字段 / 非有限数 / **全零**（协议里表示
/// 「这一帧没有位姿」）都返回 `None`，调用方据此不更新位姿快照。
fn quaternion_of(orientation: &Value) -> Option<Quaternion> {
    let read = |key: &str| orientation.get(key).and_then(Value::as_f64);
    let quaternion = Quaternion {
        x: read("x")?,
        y: read("y")?,
        z: read("z")?,
        w: read("w")?,
    };
    let finite = [quaternion.x, quaternion.y, quaternion.z, quaternion.w]
        .iter()
        .all(|value| value.is_finite());
    (finite && !quaternion.is_zero()).then_some(quaternion)
}

/// 从 1315 `battery{}` 里取出可信电量：`(展示值, 可用值)`；不可信时返回 `None`。
///
/// 规则（都是现场踩过的误报来源）：
/// - `present* = false` 的那一节不算（电池不在 / 没识别到），以前会读到它的 `power=0`；
/// - `power` 缺失、`null`、`<= 0` 或 `> 100.5` 都不可信：真·0% 的狗已经断电，
///   能上网报 0 的帧基本都是 BMS / 算法节点刚启动（重连瞬间第一帧带 `ctrl_source=0`）；
/// - 两节都在时，展示取 max、低电判定取 min（与 ALG 一致）。
fn plausible_battery(battery: &Value) -> Option<(f64, f64)> {
    let read = |present: &str, power: &str| -> Option<f64> {
        if battery.get(present).and_then(Value::as_bool) == Some(false) {
            return None;
        }
        battery
            .get(power)
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite() && *value > 0.0 && *value <= 100.5)
    };
    match (read("present1", "power1"), read("present2", "power2")) {
        (Some(p1), Some(p2)) => Some((p1.max(p2), p1.min(p2))),
        (Some(p1), None) => Some((p1, p1)),
        (None, Some(p2)) => Some((p2, p2)),
        (None, None) => None,
    }
}

/// 任务执行上下文：把业务 taskCode 与智航任务绑定
#[derive(Default, Clone)]
pub(crate) struct ActiveTask {
    pub(crate) task_code: String,
    pub(crate) task_name: String,
    pub(crate) nav_task_id: Option<String>,
    pub(crate) stage: Option<String>,
    /// 当前航点下标（5009 `detail_index` + 断点偏移，0 基原始下标）：定时摘要里
    /// 单独作为 `waypointIndex` 上报
    pub(crate) point_index: Option<i64>,
    /// 断点续跑起点（0 基，原始路线下标）：本轮本体路径里只有这之后的航点，
    /// 5009 的 `detail_index` 是本轮下标，查本地动作表 / 上报平台都要加回这个偏移。
    /// `0` = 从起点跑（正常一轮）。
    pub(crate) start_index: i64,
    /// 本轮是不是**导航模式**（`5000 kind=2`，见 `core::config::DispatchMode`）。
    ///
    /// 导航模式按「到点要做作业的航点」切成若干段，每段一条独立的导航任务；
    /// 因此 5009 的 `detail_index` 是**段内下标**、终态也首先是「这一段跑完了」。
    /// 巡检（`kind=4`）整个任务只有一条，这里恒为 `false`。
    pub(crate) nav_mode: bool,
    /// 当前导航段的起始下标（**原始路线下标**，0 基）：`detail_index + nav_offset`
    /// 才是查本地动作表 / 上报平台的 `waypointIndex`。
    pub(crate) nav_offset: i64,
    /// 整条路线的航点数（导航模式的进度分母；段内 `detail_total` 只是这一段的目标数）。
    pub(crate) nav_total: i64,
    /// 当前这条导航任务的终态是不是**直接就是业务任务终态**：
    ///
    /// - `false`（路线各段）：段尾航点还要按 dwell / recordSeconds 停住做作业，
    ///   业务终态由 runner 收尾上报；
    /// - `true`（返程段）：跑到起点就结束了，pump 按正常终态收口。
    pub(crate) nav_final_segment: bool,
    /// 当前这条导航任务是**返程段**（回起点）：位姿要上报、进度保持 100%，
    /// 但**不能再跑一遍起点航点的作业**（AI / 拍照 / 录像 / 播报 / 灯光 / 测温）。
    pub(crate) nav_return_trip: bool,
    /// 狗此刻**停在航点上做作业**（导航模式的 `RouteRunner::hold_at_point`）。
    ///
    /// 本体到达段尾目标后会连发 `goal_arrived` → `settling` → **`navigation.navigating`**
    /// → 段终态：那串 `navigating` 是段任务在收尾，**狗根本没走**，后面还有 `dwell` 停留。
    /// 5009 pump 拿它当「已离开航点」的话，点级 AI 窗口会被提前关掉（2026-12-02
    /// `TK-1202-28` 17:49 现场：窗口开了 3 秒就被收，一帧都识别不完），
    /// 航段窗口也会在停留期间提前打开、把点上的检出算成航段。
    /// 由 runner 在「到达本段最后一个目标」时置 true、下一段起步（`mark_active_nav`）清掉。
    pub(crate) holding_point: bool,
    /// 本机自动补的那对「暂停 → 继续」（起步卡住的看门狗）刚发出去的时刻。
    ///
    /// 那一对 `5004` / `5006` 会让 5009 冒一帧 `lifecycle=paused`，pump 直接按
    /// `classify_stage` 翻就是「任务已暂停」——平台的事件流里就成了一条
    /// 「进度更新 100% · 任务已暂停」，现场以为是谁按了暂停（2026-12-14
    /// `TK-1208-34` 返程段 11:16:20）。带时间戳（而不是布尔）是为了只在那一小段
    /// 窗口里改文案：过了窗口本体真被平台暂停时仍照常报「已暂停」。
    ///
    /// 由 `RouteRunner::mark_auto_nudge` 写，pump 只在 `auto_nudging()` 为真时用。
    pub(crate) nudging_since: Option<std::time::Instant>,
    /// 本条路线里带「AI 识别」动作的航点（到点时按 `detail_index` 查）
    pub(crate) ai_points: Vec<AiPoint>,
    /// 板端能不能**同时**识别多个模型（`/api/detect/status.multi_model`）。
    ///
    /// 决定 `hold_at_point` 要不要把停留时长按 AI 动作数拉长：
    /// - 能同时识别（新板端）：一个窗口跑完全部模型，停留还是 `max(dwell, record)`；
    /// - 不能（老板端）：一个窗口里按切片依次跑，得留出 N 份时间。
    ///
    /// pump 每帧到点顺手刷新（`AiPatrol::is_parallel`），派单前也会主动探一次。
    pub(crate) ai_parallel: bool,
    /// 本条路线里带「AI 识别」动作的**航段**（`legs[]` / `returnLeg`）。
    /// 下标 = 起点航点下标：起步（离开这个航点）才开窗，到达下一个航点 / 终态收口。
    pub(crate) ai_legs: Vec<AiPoint>,
    /// 本条路线里带「开补光灯 / 开 LED」动作的航点**和航段**（与 `ai_points` 分开：
    /// 有点只开灯不识别）。航段灯用起点航点下标 + `LightScope::Leg`，
    /// 同一个下标两处都配时航点动作优先（见 `lights::light_point_at`）
    pub(crate) light_points: Vec<LightPoint>,
    /// 计划级「仅夜间自动开灯」（`tasks.light_night_only` → 载荷 `lightNightOnly`）：
    /// 为 true 时把 `nightOnly` 交给板端按本地时间窗判，白天到达不开灯
    pub(crate) light_night_only: bool,
    /// 计划级「自动开灯」（`tasks.light_fill` / `light_led` → 载荷 `lightFill` / `lightLed`）：
    /// `Some` = **以计划为准**，航点动作里的到点开 / 离开关全不生效，任务一开始就开、
    /// 终态 / 取消才关。下标固定 `PLAN_LIGHT_INDEX`（不是真航点）。
    pub(crate) plan_lights: Option<LightPoint>,
    /// 计划里自定义的「仅夜间」时段（`lightNightStart` / `lightNightEnd`）：
    /// **只搬运给板端判夜**，客户端自己不算时间；`None` = 板端默认。
    pub(crate) light_window: Option<NightWindow>,
}

impl ActiveTask {
    /// 这一帧的「已暂停」是不是**本机自动补的**暂停 / 恢复（不是人或平台按的）。
    ///
    /// 看门狗补的那对 `5004 → 5006` 会让 5009 冒一帧 `lifecycle=paused`；只在发出去
    /// 之后的 [`AUTO_NUDGE_REPORT_WINDOW`] 内算「自动」，避免把真正的操作员暂停也盖掉。
    pub(crate) fn auto_nudging(&self) -> bool {
        self.nudging_since
            .is_some_and(|at| at.elapsed() < AUTO_NUDGE_REPORT_WINDOW)
    }

    /// 5009 `detail_index`（当前导航任务 / 巡检任务内的下标）→ **原始路线下标**。
    ///
    /// 巡检：`detail_index` + 断点偏移；导航：`detail_index` + 当前段起点（断点偏移
    /// 已经含在 `nav_offset` 里，不能再加一次）。
    pub(crate) fn route_index(&self, detail_index: i64) -> i64 {
        if self.nav_mode {
            detail_index + self.nav_offset
        } else {
            detail_index + self.start_index
        }
    }

    /// 到了 `index` 这个航点要开哪几盏灯。
    ///
    /// **计划级自动开灯优先**：配了计划灯就忽略航点 / 航段动作（包括「这个点没配灯」），
    /// 这样 5009 里的航点切换（到点 / 离开）都不会把灯翻来翻去。
    /// 没配计划灯时：航点动作优先，没配才用「从这里出发的航段」的灯
    /// （`light_at` 返回的 `scope` 决定开关灯时机：航点灯到点开 / 离开关，
    /// 航段灯到点只记账、**起步（离开航点）才开**，见 `PointLights::leave_point`）。
    pub(crate) fn light_at(&self, index: i64) -> Option<LightPoint> {
        if let Some(plan) = self.plan_lights.as_ref() {
            return Some(plan.clone());
        }
        light_point_at(&self.light_points, index).cloned()
    }

    /// 是不是按计划开灯（全程开、不跟航点动作）
    pub(crate) fn plan_lighting(&self) -> bool {
        self.plan_lights.is_some()
    }
}
pub(crate) type Shared<T> = Arc<Mutex<T>>;

/// 复位本地任务上下文。
///
/// 任务没真正跑起来（航点缺失 / 地图不在本体 / 定位未就绪）时必须调这个：
/// 否则 5s 进度定时器会继续拿这条已失败的任务上报「已暂停 / 等待本体连接」，
/// 把刚发出去的「异常」覆盖掉，平台事件流也会被刷屏。
pub(crate) async fn clear_active_task(
    active: &Shared<Option<ActiveTask>>,
    state: &Shared<RobotState>,
) {
    *active.lock().await = None;
    state.lock().await.current_task = None;
}

/// 只在当前上下文仍是 `task_code` 时才复位。
///
/// 上一轮的收尾是**异步**的（本地 runner 的 `tokio::spawn`、建图 4001、任务取消），
/// 收尾跑到时 `active` 里可能已经换成了新下发的任务。无条件 `*active = None`
/// 会把新任务的上下文清掉，后果是：5009 不再跟随（`handle_status_frame` 找不到
/// 绑定的 `nav_task_id`）、5s 进度定时器停报、AI 窗口/航点灯光全部失效——
/// 平台看到的是「任务已下发但没有任何进度」，而狗其实已经在跑。
/// 所以收尾一律按自己的 `task_code` 比对，不是自己的就不许动。
pub(crate) async fn clear_active_task_if(
    active: &Shared<Option<ActiveTask>>,
    state: &Shared<RobotState>,
    task_code: &str,
) -> bool {
    let mut guard = active.lock().await;
    let ours = guard
        .as_ref()
        .is_some_and(|task| task.task_code == task_code);
    if !ours {
        return false;
    }
    *guard = None;
    drop(guard);
    let mut st = state.lock().await;
    st.current_task = None;
    true
}

/// 把本体任务号补进 `active`（只在「还是这条任务、且尚未绑定」时写一次）。
///
/// 巡检（`TaskMode::Route`）的 5000 是客户端 `RouteRunner` 自己发的，本体任务号只存在于
/// runner 里，`ActiveTask.nav_task_id` 一直是 `None`。而 5009 的跟随（航点 AI、航点灯光、
/// 阶段 / 终态上报）都以 `active.nav_task_id` 为前提：以前靠 `task_type == "patrol"` 兜底
/// 绑定，改成「必须已绑定」之后兜底没了，每一帧都在 `bound_id?` 处返回——表现就是
/// 「计划勾了自动开灯，到点也不开灯」「AI 识别不触发」（2026-11-23 19:35 现场）。
///
/// 为什么从 runner 取而不是从 5009 的 `current_task` 猜：`current_task` 可能是上一轮
/// 还没交还的任务，猜错就会把整条任务绑到别人的 `task_id` 上（且不会自我纠正）。
pub(crate) async fn bind_nav_task(
    active: &Shared<Option<ActiveTask>>,
    task_code: &str,
    nav_task_id: &str,
) -> bool {
    let mut guard = active.lock().await;
    let Some(task) = guard.as_mut() else {
        return false;
    };
    if task.task_code != task_code || task.nav_task_id.is_some() {
        return false;
    }
    task.nav_task_id = Some(nav_task_id.to_string());
    true
}

#[cfg(test)]
mod active_task_light_tests {
    use super::*;
    use crate::actions::lights::LightScope;
    use crate::actions::lights::PLAN_LIGHT_INDEX;

    fn light(index: i64, fill: bool, led: bool) -> LightPoint {
        LightPoint {
            index,
            scope: LightScope::Point,
            fill,
            led,
        }
    }

    fn leg_light(index: i64, fill: bool, led: bool) -> LightPoint {
        LightPoint {
            index,
            scope: LightScope::Leg,
            fill,
            led,
        }
    }

    /// **计划级自动开灯优先**：配了计划灯就忽略航点动作（到点开 / 离开关都不做）。
    ///
    /// 现场要求「计划里配了自动开灯，航点上的开灯关灯不生效，以计划为准」——灯从任务
    /// 开始亮到结束，不在每个航点上翻一遍。
    #[test]
    fn plan_lights_override_waypoint_actions() {
        let plan = light(PLAN_LIGHT_INDEX, false, true);
        let mut task = ActiveTask {
            light_points: vec![light(0, true, false), light(2, false, false)],
            plan_lights: Some(plan.clone()),
            ..ActiveTask::default()
        };

        assert!(task.plan_lighting());
        // 航点 0 自己配了补光灯，但以计划为准（只开 LED）
        assert_eq!(task.light_at(0), Some(plan.clone()));
        // 没配灯的航点也返回计划灯：5009 的「到达无灯光动作的航点 → 关灯」不会触发
        assert_eq!(task.light_at(3), Some(plan));

        // 没配计划灯 → 回到航点动作（老行为）
        task.plan_lights = None;
        assert!(!task.plan_lighting());
        assert_eq!(task.light_at(0), Some(light(0, true, false)));
        assert_eq!(task.light_at(1), None);
    }

    /// 航段灯：这个点没配航点灯时，「从这里出发的航段」的灯就是这个点的灯；
    /// 两处都配时**航点动作优先**（与语音播报同一条规则）。
    #[test]
    fn leg_lights_apply_at_the_leg_start_with_point_priority() {
        let mut task = ActiveTask {
            light_points: vec![
                light(0, true, false),
                leg_light(0, false, true),
                leg_light(2, true, true),
            ],
            ..ActiveTask::default()
        };

        // P1 上既有航点灯又有航段灯 → 航点优先（走起来就关，航段那盏不生效）
        assert_eq!(task.light_at(0), Some(light(0, true, false)));
        // P3 只有航段灯（返程段）→ 用航段的：`scope` 让它在到点时只记账、起步才亮
        assert_eq!(task.light_at(2), Some(leg_light(2, true, true)));
        // 什么都没配的点：不用开灯
        assert_eq!(task.light_at(1), None);

        // 计划灯仍然压倒两者
        task.plan_lights = Some(light(PLAN_LIGHT_INDEX, true, true));
        assert_eq!(task.light_at(2), Some(light(PLAN_LIGHT_INDEX, true, true)));
    }
}

/// 电量读数「可信 / 不可信」的回归：2026-11-27 18:10 现场（`TK-1127-22` / `AL-BAT-…181011907`）。
///
/// 本体重连后的第一帧 1315 带 `power1 = power2 = 0`（`ctrl_source = 0`，BMS 还没出数），
/// 老代码把它当「电量 0%」：心跳上报 0 → 平台假低电量告警 + 工单 + 企业微信群；
/// 同一窗口内派单还会被巡检低电守卫直接拒掉（任务 `0/N（100%）` 异常）。
#[cfg(test)]
mod battery_tests {
    use super::*;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};
    use serde_json::json;

    fn robot() -> RobotState {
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
        let mut state = RobotState::new(&config);
        state.mode = "robot";
        state
    }

    /// 重连瞬间的 `power = 0` 是「读不到」，不是「没电」：保留上次有效值，也不刷新可信时刻
    #[test]
    fn zero_battery_frame_keeps_the_last_known_value() {
        let mut state = robot();
        state.apply_robot_status(&json!({
            "battery": {"power1": 68, "power2": 70, "present2": true}
        }));
        assert_eq!(state.battery, 70, "展示取较高那节");
        assert_eq!(state.battery_min, 68, "低电守卫取较低那节");
        assert!(state.battery_fresh());
        let trusted_at = state.battery_at;

        state.apply_robot_status(&json!({
            "battery": {"power1": 0, "power2": 0, "present2": true},
            "ctrl_source": 0,
        }));
        assert_eq!(state.battery, 70, "坏帧不能把电量刷成 0");
        assert_eq!(state.battery_min, 68, "坏帧不能把可用电量刷成 0");
        assert_eq!(state.battery_at, trusted_at, "坏帧不算一次可信读数");
        assert!(state.battery_fresh());
    }

    /// 字段缺失 / `present=false` / 超范围 都不算可信读数
    #[test]
    fn implausible_readings_are_ignored() {
        let mut state = robot();
        state.apply_robot_status(&json!({"battery": {"power1": 55}}));
        assert_eq!(state.battery, 55);

        for frame in [
            json!({"battery": {}}),
            json!({"battery": {"power1": null, "power2": null}}),
            json!({"battery": {"present1": false, "power1": 0}}),
            json!({"battery": {"power1": 0, "power2": 0, "present2": true}}),
            json!({"battery": {"power1": 130}}),
        ] {
            state.apply_robot_status(&frame);
            assert_eq!(state.battery, 55, "坏帧不能改电量: {frame}");
            assert_eq!(state.battery_min, 55, "坏帧不能改可用电量: {frame}");
        }
    }

    /// 双节电池口径没变：展示取 max、低电守卫取 min；`present2=false` 时不能算第二节的 0
    #[test]
    fn dual_battery_keeps_max_for_display_and_min_for_the_guard() {
        let mut state = robot();
        state.apply_robot_status(&json!({
            "battery": {"power1": 52, "power2": 23, "present2": true}
        }));
        assert_eq!(state.battery, 52);
        assert_eq!(state.battery_min, 23);

        // 第二节不在：它的 `power2=0` 不能把可用电量拉到 0
        state.apply_robot_status(&json!({
            "battery": {"power1": 60, "power2": 0, "present2": false}
        }));
        assert_eq!(state.battery, 60);
        assert_eq!(state.battery_min, 60);

        // 单节电池（老固件不带 present 字段）照旧
        state.apply_robot_status(&json!({"battery": {"power1": 41}}));
        assert_eq!(state.battery, 41);
        assert_eq!(state.battery_min, 41);
    }

    /// 心跳：读不到电量时**不带** `battery` 字段，让平台保留上一次有效值
    #[test]
    fn heartbeat_omits_battery_when_the_reading_is_unusable() {
        let mut state = robot();
        assert!(
            state.heartbeat().battery.is_none(),
            "还没收到 1315 时不该报一个假电量"
        );

        state.apply_robot_status(&json!({"battery": {"power1": 0, "power2": 0}}));
        assert!(state.heartbeat().battery.is_none(), "坏帧不能报 0%");
        let serialized = serde_json::to_value(state.heartbeat()).expect("心跳应能序列化");
        assert!(
            serialized.get("battery").is_none(),
            "未知电量时心跳不应带 battery 字段（平台保留上次有效值）: {serialized}"
        );

        state.apply_robot_status(&json!({"battery": {"power1": 37}}));
        assert_eq!(state.heartbeat().battery, Some(37));
    }

    /// 模拟模式没有 1315：按配置值上报（不能因为「没收到本体帧」就一个字段都不发）
    #[test]
    fn sim_mode_keeps_reporting_the_configured_battery() {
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
        let state = RobotState::new(&config);
        assert_eq!(state.mode, "sim");
        assert_eq!(state.heartbeat().battery, Some(state.battery));
        assert!(state.battery_fresh());
    }

    /// 本体地图目录名随心跳 `maps` 上报：平台靠它判断「计划要用的地图在不在狗体上」。
    ///
    /// 还没读到过列表时**不带**这个字段：平台当「不知道」（不拦任务），不是「本体上一张
    /// 图都没有」——后者会把所有计划都拦下来。
    #[test]
    fn heartbeat_carries_the_body_map_list() {
        let mut state = robot();
        let serialized = serde_json::to_value(state.heartbeat()).expect("心跳应能序列化");
        assert!(
            serialized.get("maps").is_none(),
            "没读到过列表时不能上报空数组：{serialized}"
        );

        state.body_maps = Some(vec!["2026_12_02_10_30_00".to_string()]);
        let serialized = serde_json::to_value(state.heartbeat()).expect("心跳应能序列化");
        assert_eq!(serialized["maps"], json!(["2026_12_02_10_30_00"]));

        // 本体上一张图都没有（真·列表为空）也要上报：平台据此提示「本体上一张地图都没有」
        state.body_maps = Some(Vec::new());
        let serialized = serde_json::to_value(state.heartbeat()).expect("心跳应能序列化");
        assert_eq!(serialized["maps"], json!([]));
    }
}

/// 「本体自己在动」的记账：定位看门狗拿它避开人工遥控（见 `body::locate_watch`）。
#[cfg(test)]
mod moved_tests {
    use super::*;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};
    use serde_json::json;

    fn robot() -> RobotState {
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
        let mut state = RobotState::new(&config);
        state.mode = "robot";
        state
    }

    /// 里程在涨 = 本体真的在动；第一帧只当基准，不白等一整个宽限窗口
    #[test]
    fn odometer_growth_marks_the_body_as_moving() {
        let mut state = robot();
        // 客户端刚起来时里程从 0 跳到 42 m（本体已经跑过很久了）：那是基准，不是「在动」
        state.apply_robot_status(&json!({ "mile_data": 42.0 }));
        assert!(state.moved_for().is_none(), "第一帧没有基准，不该当成在动");

        // 1cm 抖动不算动
        state.apply_robot_status(&json!({ "mile_data": 42.01 }));
        assert!(state.moved_for().is_none());

        // 走了半米：真的在动（遥控 / 任务跑着都算）
        state.apply_robot_status(&json!({ "mile_data": 42.5 }));
        assert!(state.moved_for().is_some(), "里程涨了 0.5 m 应该算在动");
        assert_eq!(state.odometer, 42.5);

        // 站住不动：时刻不再刷新（靠 `moved_for` 自然变大来过宽限窗口）
        let first = state.moved_at;
        state.apply_robot_status(&json!({ "mile_data": 42.52 }));
        assert_eq!(state.moved_at, first, "没动就不该刷新时刻");
    }

    /// 里程恒为 0 的固件（现场 `.246`）：靠 1315 `speed` 判「人在开」
    #[test]
    fn speed_marks_the_body_as_moving_when_the_odometer_is_dead() {
        let mut state = robot();
        // 协议样例里静止时的噪声：0.005 m/s / -0.001 rad/s
        state.apply_robot_status(&json!({
            "mile_data": 0,
            "speed": { "x": 0.005, "y": -0.002, "yaw": -0.001 },
        }));
        assert!(state.moved_for().is_none(), "噪声不算动");

        // 往前开 0.4 m/s
        state.apply_robot_status(&json!({
            "mile_data": 0,
            "speed": { "x": 0.4, "y": 0.0, "yaw": 0.0 },
        }));
        assert!(state.moved_for().is_some(), "0.4 m/s 应该算在动");

        // 原地转身（x/y 都≈0，只有 yaw）也算：那时人也在操作
        let mut state = robot();
        state.apply_robot_status(&json!({
            "speed": { "x": 0.0, "y": 0.0, "yaw": 0.6 },
        }));
        assert!(state.moved_for().is_some(), "原地转向也算在动");

        // 侧移（只有 y）也算
        let mut state = robot();
        state.apply_robot_status(&json!({ "speed": { "x": 0.0, "y": -0.3 } }));
        assert!(state.moved_for().is_some(), "侧移也算在动");
    }

    /// 空闲时本体在动 = 有人在遥控 / 摇杆开它：落一条**不过期**的留痕，派单前据此切模式
    ///
    /// 2026-12-03 18:04 `TK-1202-26` 现场：17:53~17:59 遥控开过一趟，18:04 派单时判据只有
    /// 「同图 + loc=100」→ 跳过 `1302 cmd=62` → 本体在 remote 模式下受理任务、底盘不动。
    #[test]
    fn idle_movement_is_latched_as_a_manual_drive() {
        let mut state = robot();
        assert!(state.manual_drive_for().is_none(), "没动过就没有留痕");

        // 本体空闲（5009 说 idle）时开了 0.4 m/s
        state.body_idle = true;
        state.apply_robot_status(&json!({ "speed": { "x": 0.4, "y": 0.0 } }));
        assert!(
            state.manual_drive_for().is_some(),
            "空闲时在动 = 人工驱动，要留痕"
        );

        // 留痕**不过期**：人开着狗跑了 5 分钟，然后放着不动，模式仍然停在遥控
        state.manual_drive_at = Some(std::time::Instant::now() - Duration::from_secs(300));
        assert!(
            state.manual_drive_for().is_some(),
            "过了 moved 宽限窗口也不能当没被遥控过"
        );

        // 定位确认后销账
        state.clear_manual_drive();
        assert!(state.manual_drive_for().is_none());
    }

    /// 留痕同时采集证据：连续第几帧、原始读数、空闲多久
    ///
    /// 现场 2026-12-04：任务结束后几乎每次下发都打「本体 Ns 前被人工遥控过」，付一次
    /// 全量重定位（还各载一份 6.5~8.8 GB 地图）。判据只是「一帧 speed ≥ 0.05 m/s 就留痕、
    /// 且不过期」，所以先把证据收起来（`task::move_probe`）再决定要不要收紧。
    #[test]
    fn manual_drive_latch_collects_the_sample_that_tells_noise_from_a_real_drive() {
        let mut state = robot();
        state.body_idle = true;
        // 第一帧就动 → `frames = 1`（单帧最可疑：1315 是 1 Hz，真开狗不会只有一帧）
        state.apply_robot_status(&json!({
            "speed": { "x": 0.061, "y": 0.0, "yaw": 0.0 },
            "mode": "remote",
            "ctrl_source": 1,
            "motion_status": "walk",
        }));
        assert_eq!(state.moving_frames, 1);
        let note = state
            .manual_drive_note()
            .expect("留痕要带采样摘要")
            .to_string();
        assert!(note.contains("第 1 帧/speed"), "{note}");
        assert!(note.contains("motion=walk"), "{note}");
        assert!(note.contains("ctrl=Some(1)"), "{note}");

        // 连续第二帧还在动（真开狗就是这个样子）
        state.apply_robot_status(&json!({ "speed": { "x": 0.2, "y": 0.0 } }));
        assert_eq!(state.moving_frames, 2);
        assert!(
            state
                .manual_drive_note()
                .unwrap_or_default()
                .contains("第 2 帧"),
            "连续帧数要跟着涨"
        );

        // 站住一帧：计数清零，下一段动从 1 重新算
        state.apply_robot_status(&json!({ "speed": { "x": 0.0, "y": 0.0, "yaw": 0.0 } }));
        assert_eq!(state.moving_frames, 0);

        // 定位确认后销账：摘要一起清掉
        state.clear_manual_drive();
        assert!(state.manual_drive_note().is_none());
    }

    /// 跑任务时的移动不算人工驱动：否则每轮任务结束后重新下发都要白花一次重定位
    #[test]
    fn movement_while_a_task_runs_is_not_a_manual_drive() {
        let mut state = robot();
        state.body_idle = false; // 本体上挂着我们下发的任务
        state.apply_robot_status(&json!({ "speed": { "x": 0.4, "y": 0.0 } }));
        assert!(state.moved_for().is_some(), "看门狗那边照样算「在动」");
        assert!(
            state.manual_drive_for().is_none(),
            "自己跑任务不该被当成被遥控过"
        );
    }

    /// 累计里程按 `mile_data` 增量累加（不是直接拿读数当公里）；本体重启 / 读数回落不回退累计
    #[test]
    fn distance_accumulates_mile_deltas_and_survives_a_body_reboot() {
        let mut state = robot();
        state.apply_robot_status(&json!({ "mile_data": 42.0 }));
        assert_eq!(state.distance_m, 0.0, "第一帧只记基准");
        state.apply_robot_status(&json!({ "mile_data": 42.5 }));
        assert!((state.distance_m - 0.5).abs() < 1e-6);
        assert!(state.mile_alive);

        // 回落（本体 / 固件重启清零）：只挪基准，累计不回退
        state.apply_robot_status(&json!({ "mile_data": 1.0 }));
        assert!((state.distance_m - 0.5).abs() < 1e-6);
        state.apply_robot_status(&json!({ "mile_data": 1.4 }));
        assert!((state.distance_m - 0.9).abs() < 1e-6);

        let hb = state.heartbeat();
        assert!(
            (hb.odometer - 0.9).abs() < 0.05,
            "心跳上报的是累计里程米读数，实际 {}",
            hb.odometer
        );
    }

    /// 里程恒 0 的固件（`.246`）：用 `speed` 积分兜底；一旦 `mile_data` 可用就只认里程
    #[test]
    fn dead_mile_data_falls_back_to_speed_integration() {
        let mut state = robot();
        state.apply_robot_status(&json!({ "mile_data": 0.0 }));

        state.body_status_at = Some(Instant::now() - Duration::from_secs(1));
        state.apply_robot_status(&json!({
            "mile_data": 0.0,
            "speed": { "x": 0.5, "y": 0.0, "yaw": 0.0 },
        }));
        let moved = state.distance_m;
        assert!(
            (0.4..1.0).contains(&moved),
            "1s × 0.5 m/s 约 0.5m，实际 {moved}"
        );

        // 静止噪声不累计
        state.body_status_at = Some(Instant::now() - Duration::from_secs(1));
        state.apply_robot_status(&json!({
            "mile_data": 0.0,
            "speed": { "x": 0.0, "y": 0.0, "yaw": 0.0 },
        }));
        assert!((state.distance_m - moved).abs() < 1e-6);

        // 一旦 `mile_data` 真的开始涨：切回里程，后续不再叠加 speed 积分
        state.body_status_at = Some(Instant::now() - Duration::from_secs(1));
        state.apply_robot_status(&json!({
            "mile_data": 0.4,
            "speed": { "x": 0.9, "y": 0.0, "yaw": 0.0 },
        }));
        assert!(state.mile_alive);
        assert!((state.distance_m - (moved + 0.4)).abs() < 1e-6);
    }

    /// 今日运行时长按实际秒数累计（不是每帧 +1 分钟）、跨本地自然日清零
    #[test]
    fn runtime_minutes_count_actual_seconds_and_reset_on_a_new_day() {
        let mut state = robot();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        state.runtime_day = today.clone();
        state.runtime_seconds = 59.0;
        state.runtime_sample_at = Some(Instant::now() - Duration::from_secs(2));
        state.apply_robot_status(&json!({ "mile_data": 0 }));
        assert_eq!(state.runtime_minutes, 1, "59s + 2s 应到 1 分钟");

        // 跨天：旧累计清零
        state.runtime_day = "2000-01-01".to_string();
        state.runtime_seconds = 600.0;
        state.runtime_sample_at = Some(Instant::now() - Duration::from_secs(2));
        state.apply_robot_status(&json!({ "mile_data": 0 }));
        assert_eq!(state.runtime_minutes, 0);
        assert_eq!(state.runtime_day, today);
    }
}

/// 「返回起点」用的位姿快照：`1401` 的 x/y/四元数 → 地图系位姿。
///
/// 巡检的起点位姿是本体 `capture_origin_pose` 采的，导航形态（`5000 kind=2`）没有这一步，
/// 所以客户端自己从 `1401` 记一份（见 `route::runner::nav::navigate_back_to_start`）。
#[cfg(test)]
mod pose_snapshot_tests {
    use super::*;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};
    use serde_json::json;

    fn robot() -> RobotState {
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
        let mut state = RobotState::new(&config);
        state.mode = "robot";
        state
    }

    /// 45° 朝向的位姿帧（`z = sin(22.5°)` / `w = cos(22.5°)`）
    fn pose_frame(x: f64, y: f64) -> serde_json::Value {
        json!({
            "pose": {
                "position": { "x": x, "y": y, "z": 0.0 },
                "orientation": { "x": 0.0, "y": 0.0, "z": 0.38268343, "w": 0.92387953 }
            }
        })
    }

    #[test]
    fn the_last_pose_is_kept_for_return_to_start() {
        let mut state = robot();
        assert!(state.standstill_pose().is_none(), "还没收到 1401");

        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(3.0, -4.0));
        let (pose, age) = state.standstill_pose().expect("这一帧应当可用");
        assert!((pose.position.x - 3.0).abs() < 1e-9);
        assert!((pose.position.y + 4.0).abs() < 1e-9);
        assert!(
            (pose.yaw() - std::f64::consts::FRAC_PI_4).abs() < 1e-6,
            "朝向要跟着位姿走：{}",
            pose.yaw()
        );
        assert!(age < Duration::from_secs(1));
        // 心跳要用的字符串照旧
        assert_eq!(state.position, "3.00, -4.00");
        assert_eq!(
            state.heartbeat().heading,
            Some(45.0),
            "心跳要带上可信位姿换算出的当前朝向（度）"
        );
    }

    /// 朝北 / 朝西这种负角度或超过 180° 的朝向，要归一化到 [0, 360) 的航点口径
    #[test]
    fn heartbeat_heading_is_normalized_like_waypoint_heading() {
        let mut state = robot();
        assert_eq!(state.heartbeat().heading, None, "还没收到可信 1401");
        state.on_status_snapshot(true, "boot-1", 100, None);
        let half_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
        state.apply_pose(&json!({
            "pose": {
                "position": { "x": 2.0, "y": 3.0, "z": 0.0 },
                "orientation": { "x": 0.0, "y": 0.0, "z": -half_sqrt2, "w": half_sqrt2 }
            }
        }));
        assert_eq!(
            state.heartbeat().heading,
            Some(270.0),
            "-90° 应归一化成 270°"
        );
        assert_eq!(
            super::heading_degrees(359.96_f64.to_radians()),
            0.0,
            "四舍五入到 360° 归 0"
        );
    }

    /// 拍完之后本体又动过 → 那帧位姿不再等于「现在在哪」，不能拿去返程
    #[test]
    fn movement_after_the_pose_makes_it_unusable() {
        let mut state = robot();
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(1.0, 2.0));
        assert!(state.standstill_pose().is_some());

        state.moved_at = Some(Instant::now() + Duration::from_millis(1));
        assert!(
            state.standstill_pose().is_none(),
            "动过之后就得退回路线 P1，不能拿旧位姿当「现在在哪」"
        );
    }

    /// 四元数全零 = 「这一帧没有位姿」（协议 §2.4.1）：拿它当目标点会把狗开去地图原点
    #[test]
    fn a_zero_quaternion_pose_is_ignored() {
        let mut state = robot();
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&json!({
            "pose": {
                "position": { "x": 5.0, "y": 6.0 },
                "orientation": { "x": 0.0, "y": 0.0, "z": 0.0, "w": 0.0 }
            }
        }));
        assert!(state.standstill_pose().is_none());
        assert_eq!(state.position, "5.00, 6.00", "心跳里的位置照旧更新");
        assert_eq!(state.heartbeat().heading, None, "不可信位姿不带朝向");

        // 缺 orientation 也一样：没有可信位姿就不记
        state.apply_pose(&json!({ "pose": { "position": { "x": 1.0, "y": 1.0 } } }));
        assert!(state.standstill_pose().is_none());
        assert_eq!(state.heartbeat().heading, None);
    }

    /// 载图 / 重定位期间推的 `1401` 不是「起步点」：那时是 odom 系 / 上一张图的旧值。
    ///
    /// 2026-12-08 17:53 现场：重定位刚收敛，起步位姿被记成 `x=0.00 y=0.00 yaw=-43°`
    /// （地图原点）；狗实际停在 P1 附近，任务跑完「返回起点」直接往地图原点开。
    #[test]
    fn a_pose_pushed_during_relocalization_is_not_a_departure_point() {
        let mut state = robot();
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(10.0, -139.0));
        assert!(state.standstill_pose().is_some());

        // 重新载图：旧位姿当场作废（它属于上一段定位上下文）
        state.on_status_snapshot(true, "boot-1", 120, None);
        assert!(
            state.standstill_pose().is_none(),
            "载图一开始就不能再拿旧位姿当「现在在哪」"
        );

        // 重定位中推的那帧（本体这里报的是原点 / odom 系）不能记
        state.on_status_snapshot(true, "boot-1", 121, None);
        state.apply_pose(&pose_frame(0.0, 0.0));
        assert!(
            state.standstill_pose().is_none(),
            "定位未就绪时推的位姿不可信"
        );

        // 收敛那一刻还没有任何新帧：调用方（`departure_pose`）会等一帧，等不到退回 P1
        state.on_status_snapshot(true, "boot-1", 100, None);
        assert!(
            state.standstill_pose().is_none(),
            "收敛那一刻不该凭空多一帧"
        );

        // 收敛后的稳定窗内仍不记，窗后的真位姿才可用
        state.apply_pose(&pose_frame(1.0, 2.0));
        assert!(
            state.standstill_pose().is_none(),
            "刚收敛的稳定窗里还不能记"
        );
        state.apply_pose_at(
            &pose_frame(9.8, -139.2),
            Instant::now() + POSE_READY_SETTLE + Duration::from_millis(100),
        );
        let (pose, _) = state.standstill_pose().expect("收敛后的真位姿应当可用");
        assert!((pose.position.x - 9.8).abs() < 1e-9);
        assert!((pose.position.y + 139.2).abs() < 1e-9);
    }

    /// 重定位刚报 100 的那一帧「旧上下文位姿」不能当起步位姿（2026-12-21 `TK-1208-34`）。
    ///
    /// 现场：localization `RELOCALIZING -> ACTIVE(100)` 的第一帧 `[base2map]` 还是
    /// 地图原点附近 `(-0.215, -0.007)`，下一帧才复位到真位姿 `(47.93, 121.80)`；
    /// 客户端在两帧之间拿到一帧旧位姿 `(-5.19, 2.61)`，任务跑完「返回起点」回了建图起点。
    /// 稳定窗（[`POSE_READY_SETTLE`]）内的 1401 一律不记，窗后的真位姿才可用。
    #[test]
    fn a_pose_right_after_localization_becomes_ready_is_not_a_departure_point() {
        let base = Instant::now();
        let mut state = robot();
        state.set_loc_status_at(121, base);
        // 定位刚报 100（重定位收敛）
        state.set_loc_status_at(100, base + Duration::from_millis(100));
        // 复位前推的旧位姿（地图原点 / 建图起点附近）：稳定窗内必须丢掉
        state.apply_pose_at(&pose_frame(-5.19, 2.61), base + Duration::from_millis(300));
        assert!(
            state.standstill_pose().is_none(),
            "重定位刚就绪的旧位姿不能当起步位姿"
        );
        // 窗后到达的真位姿才记账（本体此刻实际停在 P2 附近）
        state.apply_pose_at(
            &pose_frame(47.93, 121.80),
            base + Duration::from_millis(1200),
        );
        let (pose, _) = state.standstill_pose().expect("稳定窗后的真位姿应当可用");
        assert!((pose.position.x - 47.93).abs() < 1e-9);
        assert!((pose.position.y - 121.80).abs() < 1e-9);
    }

    /// 同图定位一直就绪（反复收到 100 心跳）不会重置稳定窗，已记下的位姿照旧可用
    #[test]
    fn repeated_ready_heartbeats_do_not_reset_the_pose_settle_window() {
        let base = Instant::now();
        let mut state = robot();
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(3.0, 4.0));
        assert!(state.standstill_pose().is_some());
        state.set_loc_status_at(100, base + Duration::from_secs(5));
        assert!(
            state.standstill_pose().is_some(),
            "状态没变不应该把可信位姿作废",
        );
    }

    /// 地图原点永远不是起步点（巡检 `end_task=1` 踩过「位姿成原点、返航跑回原点」）
    #[test]
    fn the_map_origin_is_never_a_departure_point() {
        let mut state = robot();
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(0.0, 0.0));
        assert!(
            state.standstill_pose().is_none(),
            "(0,0) 是地图原点占位，不是可用的起步位姿"
        );
        // 只要离开原点就是可用位姿
        state.apply_pose(&pose_frame(0.3, 0.0));
        assert!(state.standstill_pose().is_some());
    }

    /// 算法节点重启过（5009 `boot_id` 变了）→ 旧位姿是上个节点的（可能还是别的图的），作废
    #[test]
    fn a_body_restart_forgets_the_pose() {
        let mut state = robot();
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(3.0, 4.0));
        assert!(state.standstill_pose().is_some());

        // 同一个 boot_id：不动它
        state.on_status_snapshot(true, "boot-1", 100, None);
        assert!(state.standstill_pose().is_some(), "没重启就不该作废");

        // 换了 boot_id（`robot-launch restart dog_task`）：作废，退回路线 P1
        state.on_status_snapshot(true, "boot-2", 0, None);
        assert!(
            state.standstill_pose().is_none(),
            "重启过就不能拿旧位姿当「现在在哪」"
        );
    }

    /// 链路断过一大段（1315 超新鲜窗口才回来）→ 那段时间本体可能被重启 / 开走了，作废
    #[test]
    fn a_link_outage_forgets_the_pose() {
        let mut state = robot();
        state.body_status_at = Some(Instant::now());
        state.on_status_snapshot(true, "boot-1", 100, None);
        state.apply_pose(&pose_frame(3.0, 4.0));
        assert!(state.standstill_pose().is_some());

        state.body_status_at = Some(Instant::now() - BODY_STATUS_FRESH - Duration::from_secs(1));
        state.apply_robot_status(&json!({ "mile_data": 0.0 }));
        assert!(state.standstill_pose().is_none(), "断过之后旧位姿不可信");
    }
}

/// 「本体此刻载的是哪张图」的本地留痕：回归「客户端重启后不再白做一次全量重定位」。
///
/// 5009 里没有地图字段，`active_map` 只在内存里，客户端一重启（升级 / systemd 拉起）
/// 派单守卫就只能判「不知道」，于是每次升级后的第一条任务都要重定位 10~30s。
/// 落盘记录（`task::body_map_state`）就是为了消掉这一段，但**认的条件不能松**：
/// 本体重启过 / 定位没收敛 / 图已经不在 4013 列表里，一律不认。
#[cfg(test)]
mod active_map_record_tests {
    use super::*;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};

    fn robot() -> RobotState {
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
        let mut state = RobotState::new(&config);
        state.mode = "robot";
        // 单元测试不碰真实留痕文件（`/var/lib/robodog/state.json`）
        state.active_map_file = None;
        state.active_map_record = None;
        state
    }

    fn with_record(boot_id: &str, map: &str) -> RobotState {
        let mut state = robot();
        state.active_map_record = Some(ActiveMapRecord {
            boot_id: boot_id.to_string(),
            map: map.to_string(),
            target: map.to_string(),
        });
        state
    }

    /// 本体没重启 + 定位已 100 → 直接沿用「上次载的就是这张图」
    #[test]
    fn seals_when_the_body_did_not_restart_and_localization_is_ready() {
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        let seeded = state
            .seed_active_map("boot-1", 100)
            .expect("应该恢复出地图");
        assert_eq!(seeded, "MAP-ZJ-01@v2.1");
        assert_eq!(state.active_map.as_deref(), Some("MAP-ZJ-01@v2.1"));
        // 只认一次，之后走正常路径
        assert!(state.active_map_record.is_none());
        assert!(state.seed_active_map("boot-1", 100).is_none());
    }

    /// `boot_id` 变了（本体重启 / dog_task 重启）→ 不认，老老实实重定位
    #[test]
    fn does_not_seed_after_a_body_restart() {
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        assert!(state.seed_active_map("boot-2", 100).is_none());
        assert!(state.active_map.is_none(), "认不出就别乱写 active_map");
        assert!(state.active_map_record.is_none(), "坏记录不留在内存里");
    }

    /// 定位没收敛到 100（重定位中 / 丢失）→ 不认，但**保留记录**等它收敛
    #[test]
    fn does_not_seed_before_localization_converges() {
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        for status in [0, 1, 120, 121, 122, 203, 210, 255] {
            assert!(state.seed_active_map("boot-1", status).is_none());
            assert!(state.active_map.is_none());
            assert!(state.active_map_record.is_some(), "记录要留着等收敛");
        }
        assert!(
            state.seed_active_map("boot-1", 100).is_some(),
            "收敛后就能用上"
        );
    }

    /// 图已经被删 / 改名（不在 4013 列表里）→ 不认
    #[test]
    fn does_not_seed_when_the_map_is_gone_from_the_body() {
        // 留痕里可能是业务 ID，本体列表里是目录名：两种写法都要能对上
        for stored in ["MAP-ZJ-01@v2.1", "MAP-ZJ-01_v2.1"] {
            let mut state = with_record("boot-1", stored);
            state.body_maps = Some(vec!["2026_11_10_16_15_06".to_string()]);
            assert!(
                state.seed_active_map("boot-1", 100).is_none(),
                "留痕 {stored} 不在列表里，不能认"
            );
        }

        // 同一张图两种写法（业务 ID / 目录名）在列表里 → 认
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        state.body_maps = Some(vec!["MAP-ZJ-01_v2.1".to_string()]);
        assert_eq!(
            state.seed_active_map("boot-1", 100).as_deref(),
            Some("MAP-ZJ-01@v2.1")
        );
    }

    /// 载图前重启定位节点后，本体手上**没有任何地图**：`active_map` 必须作废
    ///
    /// 不作废的话派单会以为「本体载的就是这张图」直接放行，狗就在没载图的坐标系里跑。
    #[test]
    fn forgetting_the_loaded_map_clears_both_memory_and_the_record() {
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        state.active_map = Some("MAP-ZJ-01@v2.1".to_string());
        state.forget_loaded_map();
        assert!(state.active_map.is_none());
        assert!(state.active_map_record.is_none());
        // 留痕里的 `target` 还要留着（看门狗靠它知道该载哪张）
        assert_eq!(state.seed_active_map("boot-1", 100), None);
    }

    /// 留痕里 `map` 为空（= 「知道该载哪张，但确认没载过」）不能当「已载入」
    #[test]
    fn a_record_without_a_confirmed_map_is_not_seeded() {
        let mut state = robot();
        state.active_map_record = Some(ActiveMapRecord {
            boot_id: "boot-1".to_string(),
            map: String::new(),
            target: "2026_11_23_10_49_02".to_string(),
        });
        state.body_maps = Some(vec!["2026_11_23_10_49_02".to_string()]);
        assert!(state.seed_active_map("boot-1", 100).is_none());
        assert!(state.active_map.is_none());
    }

    /// 4013 列表还没刷新（`None` = 不知道）不能拦着恢复
    #[test]
    fn seeds_when_the_body_map_list_is_unknown() {
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        state.body_maps = None;
        assert!(state.seed_active_map("boot-1", 100).is_some());
    }

    /// 真实落盘记录：`map` 是**业务地图 ID**、`target` 是**本体目录名**，而 4013 列表里只有
    /// 目录名 → 必须能认回来。
    ///
    /// 2026-12-02 现场：`record.map` = `ROS-MAP-1795935186934@v1.1`、4013 报的是
    /// `2026_11_27_09_54_17`，以前拿 `map` 去比 → 永远 `Some(false)` → 留痕永远不生效，
    /// **客户端每重启一次就多一份 5.9 GB 的全量载图**（当天重启 9 次，直接推到 OOM）。
    #[test]
    fn seeds_with_a_business_id_record_against_the_body_directory_list() {
        let mut state = robot();
        state.active_map_record = Some(ActiveMapRecord {
            boot_id: "boot-1".to_string(),
            map: "ROS-MAP-1795935186934@v1.1".to_string(),
            target: "2026_11_27_09_54_17".to_string(),
        });
        state.body_maps = Some(vec!["2026_11_27_09_54_17".to_string()]);
        assert_eq!(
            state.seed_active_map("boot-1", 100).as_deref(),
            Some("ROS-MAP-1795935186934@v1.1"),
            "按 target（目录名）比对才能认回来，心跳报的还是业务 ID"
        );
    }

    /// `target` 空的老记录（迁移前落盘的）退回用 `map` 比对，不能因此就不认
    #[test]
    fn older_records_without_a_target_fall_back_to_the_map_field() {
        let mut state = robot();
        state.active_map_record = Some(ActiveMapRecord {
            boot_id: "boot-1".to_string(),
            map: "2026_11_10_16_15_06".to_string(),
            target: String::new(),
        });
        state.body_maps = Some(vec!["2026_11_10_16_15_06".to_string()]);
        assert_eq!(
            state.seed_active_map("boot-1", 100).as_deref(),
            Some("2026_11_10_16_15_06")
        );
    }

    /// 空 `boot_id`（还没有 5009）一律不认
    #[test]
    fn empty_boot_id_never_seeds() {
        let mut state = with_record("boot-1", "MAP-ZJ-01@v2.1");
        assert!(state.seed_active_map("", 100).is_none());
        assert!(state.seed_active_map("   ", 100).is_none());
        assert_eq!(state.active_map, None);
    }

    /// 「确认载入」存业务 ID（心跳 / 5014 / `map_matches` 用），看门狗的目标存**目录名**
    #[test]
    fn loaded_map_keeps_the_business_id_and_the_body_dir_apart() {
        let mut state = robot();
        let path = std::env::temp_dir().join(format!(
            "robodog-loaded-map-{}-dir.json",
            std::process::id()
        ));
        state.active_map_file = Some(path.clone());
        state.body_boot_id = Some("boot-1".to_string());
        state.set_loaded_map("ROS-MAP-3@v1.0", Some("2026_11_27_09_54_17"));

        assert_eq!(state.active_map.as_deref(), Some("ROS-MAP-3@v1.0"));
        assert_eq!(state.locate_target.as_deref(), Some("2026_11_27_09_54_17"));
        let record = crate::task::body_map_state::load(&path).expect("应该落盘了");
        assert_eq!(record.map, "ROS-MAP-3@v1.0");
        assert_eq!(record.target, "2026_11_27_09_54_17");
        let _ = std::fs::remove_file(&path);

        // 不知道目录名时不能把业务 ID 写进目标（看门狗按目录推 4030 路径）
        let mut state = robot();
        state.locate_target = Some("2026_11_27_09_54_17".to_string());
        state.set_loaded_map("ROS-MAP-4@v1.0", None);
        assert_eq!(state.active_map.as_deref(), Some("ROS-MAP-4@v1.0"));
        assert_eq!(
            state.locate_target.as_deref(),
            Some("2026_11_27_09_54_17"),
            "已有目标不该被业务 ID 覆盖"
        );
    }

    /// 看门狗按目录载图成功后，上报给平台的图名要用业务 ID（否则任务实时地图一直提示「不一致」）
    #[test]
    fn watchdog_success_reports_the_business_id_not_the_dir() {
        let mut state = robot();
        state.locate_target = Some("2026_11_27_09_54_17".to_string());
        state.locate_target_id = Some("ROS-MAP-1795935186934@v1.1".to_string());
        state.mark_loaded_by_dir("2026_11_27_09_54_17");
        assert_eq!(
            state.active_map.as_deref(),
            Some("ROS-MAP-1795935186934@v1.1"),
            "心跳 map_id 必须是业务 ID（平台拿它跟路线地图比对）"
        );
        assert_eq!(state.locate_target.as_deref(), Some("2026_11_27_09_54_17"));

        // 不知道业务 ID 时退回目录名（至少比空着好）
        let mut state = robot();
        state.mark_loaded_by_dir("2026_11_10_16_15_06");
        assert_eq!(state.active_map.as_deref(), Some("2026_11_10_16_15_06"));
    }

    /// 平台在注册回执里给的「目标图」：没有目标就采纳，忙的时候不许覆盖
    #[test]
    fn adopts_the_platform_target_only_when_free() {
        // ① 没有目标（第一次装 / 留痕被清）→ 采纳，且存的是目录名
        let mut state = robot();
        assert_eq!(
            state.adopt_locate_target("ROS-MAP-3@v1.0", "2026_11_27_09_54_17"),
            Some("2026_11_27_09_54_17".to_string())
        );
        assert_eq!(state.locate_target.as_deref(), Some("2026_11_27_09_54_17"));
        // 同一个目标 + 同一个业务 ID 再来一次：不重复写
        assert_eq!(
            state.adopt_locate_target("ROS-MAP-3@v1.0", "2026_11_27_09_54_17"),
            None
        );
        // 目录不变、业务 ID 换了（v1.0 → v1.1 指向同一张本体图）：只更新 ID
        assert_eq!(
            state.adopt_locate_target("ROS-MAP-3@v1.1", "2026_11_27_09_54_17"),
            Some("2026_11_27_09_54_17".to_string())
        );
        assert_eq!(state.locate_target_id.as_deref(), Some("ROS-MAP-3@v1.1"));

        // ② 空闲、且还没确认载过图 → 平台改了基线就跟过去
        let mut state = robot();
        state.locate_target = Some("2026_11_10_16_15_06".to_string());
        assert_eq!(
            state.adopt_locate_target("ROS-MAP-9@v1.0", "2026_11_23_10_49_02"),
            Some("2026_11_23_10_49_02".to_string())
        );

        // ③ 已经确认本体载着某张图 → 平台台账比现场旧，不覆盖
        let mut state = robot();
        state.active_map = Some("ROS-MAP-3@v1.0".to_string());
        state.locate_target = Some("2026_11_27_09_54_17".to_string());
        assert_eq!(
            state.adopt_locate_target("ROS-MAP-9@v1.0", "2026_11_23_10_49_02"),
            None
        );

        // ④ 任务在跑 / 正在派单 → 不覆盖（现场的结论比回执新）
        for busy_setup in [0, 1] {
            let mut state = robot();
            state.locate_target = Some("2026_11_10_16_15_06".to_string());
            if busy_setup == 0 {
                state.current_task = Some("A区巡检".to_string());
            } else {
                state.dispatching_task = Some("TK-1".to_string());
            }
            assert_eq!(
                state.adopt_locate_target("ROS-MAP-9@v1.0", "2026_11_23_10_49_02"),
                None,
                "忙的时候不能被注册回执改目标"
            );
        }
    }

    /// 目标图（想让它载的那张）也要落盘：启动自检 / 看门狗就靠它，没有目标图它们不动手
    #[test]
    fn locate_target_is_persisted_without_touching_the_confirmed_map() {
        let mut state = robot();
        let path = std::env::temp_dir().join(format!(
            "robodog-locate-target-{}-persist.json",
            std::process::id()
        ));
        state.active_map_file = Some(path.clone());
        state.body_boot_id = Some("boot-1".to_string());
        state.set_active_map("MAP-ZJ-01@v2.1");
        // 新一轮派的图换了：目标变了，但「确认载入的」还是上一张
        state.set_locate_target("MAP-ZJ-02@v2.1");

        let record = crate::task::body_map_state::load(&path).expect("应该落盘了");
        assert_eq!(record.map, "MAP-ZJ-01@v2.1", "确认载入的图不能被目标覆盖");
        assert_eq!(record.target, "MAP-ZJ-02@v2.1");
        assert_eq!(state.locate_target.as_deref(), Some("MAP-ZJ-02@v2.1"));
        let _ = std::fs::remove_file(&path);
    }

    /// `body_has_map`：业务 ID / 本体目录名两种写法都认；列表没刷新时是「不知道」
    #[test]
    fn body_has_map_accepts_both_naming_forms() {
        let mut state = robot();
        state.body_maps = None;
        assert_eq!(state.body_has_map("MAP-ZJ-01@v2.1"), None, "不知道 ≠ 没有");
        state.body_maps = Some(vec!["2026_11_10_16_15_06".to_string()]);
        assert_eq!(state.body_has_map("MAP-ZJ-01@v2.1"), Some(false));
        state.body_maps = Some(vec!["MAP-ZJ-01_v2.1".to_string()]);
        assert_eq!(state.body_has_map("MAP-ZJ-01@v2.1"), Some(true));
    }

    /// `set_active_map` 要顺手落盘：重启后那条记录就是靠它写出来的
    #[test]
    fn setting_the_active_map_persists_a_record() {
        let mut state = robot();
        let path = std::env::temp_dir().join(format!(
            "robodog-active-map-{}-persist.json",
            std::process::id()
        ));
        state.active_map_file = Some(path.clone());
        state.body_boot_id = Some("boot-1".to_string());
        state.set_active_map("MAP-ZJ-01@v2.1");

        let record = crate::task::body_map_state::load(&path).expect("应该落盘了");
        assert_eq!(record.boot_id, "boot-1");
        assert_eq!(record.map, "MAP-ZJ-01@v2.1");
        assert_eq!(state.active_map.as_deref(), Some("MAP-ZJ-01@v2.1"));
        let _ = std::fs::remove_file(&path);
    }
}

/// 后台下发途中的「取消」不能丢（`handlers::dispatch_gate` / `Control::Cancel` 的配合）。
///
/// 以前 `task_dispatch` 是内联在业务 WS 主读循环里跑的，取消消息排在它后面，天然
/// 「等下发跑完再取消」；现在下发是后台任务（否则一次全量重定位 10~60s 里心跳、摇杆、
/// 取消全被堵住），那一段的取消必须由下发流程自己接住。
#[cfg(test)]
mod dispatch_cancel_tests {
    use super::*;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};

    fn robot() -> RobotState {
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
        let mut state = RobotState::new(&config);
        state.active_map_file = None;
        state
    }

    #[test]
    fn cancel_is_recorded_only_while_the_same_task_is_dispatching() {
        let mut state = robot();
        state.begin_dispatch("TK-1");
        // 别的任务点了取消：跟我这条下发无关
        assert!(!state.cancel_during_dispatch("TK-2"));
        assert!(!state.take_dispatch_cancel("TK-1"));

        // 同一条任务：记下来，下发流程取走一次
        assert!(state.cancel_during_dispatch("TK-1"));
        assert!(state.take_dispatch_cancel("TK-1"));
        assert!(!state.take_dispatch_cancel("TK-1"), "只生效一次");
    }

    #[test]
    fn runner_in_place_means_cancel_goes_through_the_normal_path() {
        let mut state = robot();
        state.begin_dispatch("TK-1");
        state.finish_dispatch("TK-1");
        // runner 已经在槽位里了：`Control::Cancel` 直接落到它身上，这里不该再记
        assert!(!state.cancel_during_dispatch("TK-1"));
    }

    /// 同一条任务后到的 `task_dispatch` 会把还在慢段里的旧下发标成「已被顶替」
    /// （2026-12-16 `TK-1215-38`：旧的 16:00:24 才报「下发途中收到取消」，新的 16:01 已经在 P1）。
    /// 别的任务的编号不影响它。
    #[test]
    fn a_newer_dispatch_of_the_same_task_supersedes_the_older_one() {
        let mut state = robot();
        let first = state.next_dispatch_generation("TK-1");
        assert!(!state.dispatch_is_superseded("TK-1", first));

        // 别的任务：不能把 TK-1 这次下发顶掉
        let other = state.next_dispatch_generation("TK-2");
        assert!(!state.dispatch_is_superseded("TK-1", first));
        assert!(!state.dispatch_is_superseded("TK-2", other));

        // 同一条任务的下一次下发：旧那一次变成「已被顶替」
        let second = state.next_dispatch_generation("TK-1");
        assert!(state.dispatch_is_superseded("TK-1", first));
        assert!(!state.dispatch_is_superseded("TK-1", second));
    }

    #[test]
    fn a_new_dispatch_clears_the_stale_cancel() {
        let mut state = robot();
        state.begin_dispatch("TK-1");
        assert!(state.cancel_during_dispatch("TK-1"));
        // 同一条任务重新点「开始执行」：上一轮的取消不能把这一轮掐掉
        state.begin_dispatch("TK-1");
        assert!(!state.take_dispatch_cancel("TK-1"));
    }

    /// 收尾只清自己那条：并发的另一条下发不能被顺手清掉
    #[test]
    fn finishing_another_task_keeps_this_one_dispatching() {
        let mut state = robot();
        state.begin_dispatch("TK-1");
        state.finish_dispatch("TK-2");
        assert!(state.cancel_during_dispatch("TK-1"));
    }

    /// 下发期间必须能认出来（进度定时器靠它决定「报进度」而不是「清占位」）
    #[test]
    fn dispatching_window_is_visible_only_for_the_same_task() {
        let mut state = robot();
        assert!(state.dispatching_for("TK-1").is_none(), "没在下发就是 None");
        state.begin_dispatch("TK-1");
        assert!(
            state.dispatching_for("TK-1").is_some(),
            "下发中：runner 还没建出来，但 active 已经有了"
        );
        assert!(state.dispatching_for("TK-2").is_none(), "别的任务不受影响");
        state.finish_dispatch("TK-1");
        assert!(
            state.dispatching_for("TK-1").is_none(),
            "runner 已进槽位，再报「下发中」就是假的"
        );
    }
}

/// 「一次载图只允许一份地图进内存」（2026-12-02 OOM 回归）
#[cfg(test)]
mod locate_flight_tests {
    use super::*;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};

    const MAP: &str = "2026_11_27_09_54_17";
    const OTHER: &str = "2026_11_23_10_49_02";

    fn robot() -> RobotState {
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
        let mut state = RobotState::new(&config);
        state.active_map_file = None;
        state
    }

    /// 第一个发的人能拿到，第二个（同一张图）拿不到——这就是「合并成一次」
    #[test]
    fn the_second_caller_of_the_same_map_is_refused() {
        let mut state = robot();
        assert!(
            state
                .begin_locate_flight(MAP, LocateSource::Watch, Duration::from_secs(60))
                .is_some()
        );
        let flight = state
            .locate_flight_in_progress(MAP)
            .expect("应该看得到在飞");
        assert_eq!(flight.source, LocateSource::Watch);
        assert_eq!(flight.map, MAP);
        assert!(
            state
                .begin_locate_flight(MAP, LocateSource::Guard, Duration::from_secs(60))
                .is_none(),
            "同一张图第二次直接拒（否则本体要多载一份地图）"
        );
        // 别把第一个人的登记顶掉
        assert_eq!(
            state.locate_flight_in_progress(MAP).map(|f| f.source),
            Some(LocateSource::Watch)
        );
    }

    /// 换一张图**也一样被挡**：换图要再吃一份完整地图，而且换图不释放旧图（OOM 的推手）
    #[test]
    fn a_load_of_another_map_also_blocks() {
        let mut state = robot();
        assert!(
            state
                .begin_locate_flight(MAP, LocateSource::Guard, Duration::from_secs(60))
                .is_some()
        );
        assert!(
            state.locate_flight_in_progress(OTHER).is_none(),
            "不是这张图"
        );
        assert!(
            state
                .begin_locate_flight(OTHER, LocateSource::Watch, Duration::from_secs(60))
                .is_none(),
            "同一时刻只允许一份地图在载（换图同样要再吃一份内存）"
        );
        assert_eq!(
            state.locate_flight_active().map(|f| f.map),
            Some(MAP.to_string()),
            "在飞的还是第一次那次"
        );
    }

    /// 超时的那次自动作废：本体载得慢也不能永远堵住后面的重试
    #[test]
    fn an_expired_flight_is_dropped() {
        let mut state = robot();
        state.locate_flight = Some(LocateFlight {
            id: 7,
            map: MAP.to_string(),
            source: LocateSource::Watch,
            deadline: Instant::now() - Duration::from_secs(1),
        });
        assert!(state.locate_flight_active().is_none());
        assert!(state.locate_flight_in_progress(MAP).is_none());
        assert!(
            state
                .begin_locate_flight(MAP, LocateSource::Guard, Duration::from_secs(60))
                .is_some()
        );
    }

    /// 收尾只能清自己那一次：等别人载图的人超时了也不许把别人的登记抹掉
    ///
    /// 以前按图清：派单守卫 join 看门狗那次、等超时了就把登记清掉，下一个触发方
    /// 立刻又发一条 `4030`——本体上那份地图还在载，等于又来一份（OOM 的直接推手）。
    #[test]
    fn finishing_clears_only_my_own_flight() {
        let mut state = robot();
        let mine = state
            .begin_locate_flight(MAP, LocateSource::Guard, Duration::from_secs(60))
            .expect("应该能登记");
        // 别人的编号（等别人那次的人手上只有在飞信息，不该拿它收尾）
        state.finish_locate_flight(mine + 1);
        assert!(
            state.locate_flight_in_progress(MAP).is_some(),
            "不是自己的登记不许清"
        );
        state.finish_locate_flight(mine);
        assert!(state.locate_flight_in_progress(MAP).is_none());
        assert!(
            state
                .begin_locate_flight(MAP, LocateSource::Guard, Duration::from_secs(60))
                .is_some(),
            "清掉之后下一次重试才能再发"
        );
    }
}
