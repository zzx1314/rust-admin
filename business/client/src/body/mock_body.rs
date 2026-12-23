//! 联调用「假本体」：进程内的智航 Pro 网关模拟器（`--robot mock`）。
//!
//! 现场没有真机时，`--robot sim` 会在「拿到 client」那一步就 return，5000 之类的
//! 报文一条都不会生成。这个模块补上缺口：在客户端进程内起一个本地 WS 服务，
//! 实现真机必经的那几条链路，然后**照真机的方式连它**：
//!
//! ```text
//! control   → 1201(client_id/session_id/bulkdata_bind_token) → 1300/1301 心跳
//! bulkdata  → 1202 → 1203
//! 状态推送  → 1315（1Hz）/ 1207（模块可用性）/ 5009（500ms V2 快照）
//! 控制权    → 1204 → 1205(status_code=0, client_id=本端)
//! 地图      → 4012 → 4013（map_path_list / map_route_exist / charge_point_exist）
//! 路径      → 4024 → 4025 / 4028 → 4029（巡检任务的航点都在这条路径里）
//! 定位      → 4030 → 4031，随后 5009 的 loc_state.status 收敛到 100
//! 任务      → 5000 kind=2 → 5001(task_id) → 5009 running → 5009 success
//!             5002 → 5003（建图时补一条 4001 保存结果）
//!             5004/5006 → 5005/5007
//!             4044 → 4045，5014 → 5015
//! ```
//!
//! 所以客户端打印的 `5000 载荷`、这里打印的 `← 5000 …` 都是**真实报文**，
//! 和接真机时逐字段一致，唯一的差别是对端是模拟器。
//!
//! 可调项（环境变量，仅联调用）：
//!
//! | 变量 | 默认 | 说明 |
//! | --- | --- | --- |
//! | `ROBODOG_MOCK_PORT` | 0（随机空闲端口） | 固定端口，便于用别的工具连它 |
//! | `ROBODOG_MOCK_STEP_MS` | 1500 | 单个航点「走完」耗时 |
//! | `ROBODOG_MOCK_DIRS` | `2026_11_10_16_15_06` | 4013 里「本体现有地图目录」，逗号分隔 |
//! | `ROBODOG_MOCK_NO_ROUTE` | 空 | 设 1 时地图上报 `map_route_exist=false`（强制 2D 栅格） |

use crate::zhpro::protocol::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tracing::{debug, info, warn};

/// `--robot` 里触发假本体的取值
const MOCK_ALIASES: [&str; 3] = ["mock", "mock-body", "fake"];

/// 假本体的地图根目录（与真机 M1 一致）
const MAP_ROOT: &str = "/ota/alg_data/map";
/// 4013 默认上报的地图目录名（= RT-009 冻结的真实目录名）
const DEFAULT_MAP_DIR: &str = "2026_11_10_16_15_06";
/// 5009 快照间隔（真机 500ms）
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(500);
/// 假本体「跑起来」时每个快照节拍涨的里程（米）：1 m/s。
///
/// 真机跑任务时 1315 的 `mile_data` 是连续涨的，导航段的「受理了但没驱动底盘」
/// 看门狗就是拿它 / `progress` 当判据（见 `crate::zhpro::route::MotionWatch`）——
/// 假本体不涨的话，联调里健康任务也会被判「没动」。
const MOCK_METERS_PER_TICK: f64 = 0.5;
/// 1315 状态间隔（真机 1Hz）
const STATUS_INTERVAL_TICKS: u32 = 2;

pub fn is_mock_alias(raw: &str) -> bool {
    let value = raw.trim().to_ascii_lowercase();
    MOCK_ALIASES.contains(&value.as_str())
}

/// 把 4030 `initial_pose` 翻成人话（日志用）。
///
/// 零四元数才是「不指定初始位姿」，详见 [`crate::zhpro::protocol::Pose::unspecified`]；
/// 单位四元数 + 原点是**合法位姿**，等于把机器人种在地图原点。
fn describe_initial_pose(pose: Option<&Value>) -> String {
    let Some(pose) = pose else {
        return "未带 initial_pose（= 读上一份位姿文件完整重定位）".to_string();
    };
    let w = pose
        .get("orientation")
        .and_then(|o| o.get("w"))
        .and_then(Value::as_f64);
    if w == Some(0.0) {
        return "零四元数 → 读上一份位姿文件做完整重定位".to_string();
    }
    format!("显式初始位姿 {pose}")
}

/// 按环境变量启动假本体，返回可交给 `ZhProClient::connect` 的地址
///
/// 必须带 `ws://` 前缀：`host_base` 只对裸主机补 `:10010`，带端口的裸地址会被补成
/// `127.0.0.1:40827:10010`（`HTTP format error: invalid authority`）。
pub async fn start_from_env() -> Result<String, String> {
    let port = env_u64("ROBODOG_MOCK_PORT").unwrap_or(0) as u16;
    let step_ms = env_u64("ROBODOG_MOCK_STEP_MS").unwrap_or(1500).max(100);
    let dirs = std::env::var("ROBODOG_MOCK_DIRS")
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|items: &Vec<String>| !items.is_empty())
        .unwrap_or_else(|| vec![DEFAULT_MAP_DIR.to_string()]);
    let route_exist = std::env::var("ROBODOG_MOCK_NO_ROUTE").is_err();
    start(port, Duration::from_millis(step_ms), dirs, route_exist).await
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok().and_then(|v| v.trim().parse().ok())
}

/// 起假本体，返回 `ws://127.0.0.1:<port>`
pub async fn start(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<String, String> {
    start_with_log(port, step, map_dirs, route_exist)
        .await
        .map(|(host, _)| host)
}

/// 同上，额外返回「关键报文序列」，供回归用例断言协议**顺序**。
pub async fn start_with_log(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(port, step, map_dirs, route_exist, MockOptions::default()).await
}

/// 导航任务（`5000 kind=2`）受理后的行为：用来回归导航段的「受理了但没驱动底盘」看门狗。
///
/// 真机 2026-12-03 `TK-1203-30` 现场：本体给了 `task_id`、5009 一路
/// `lifecycle=running stage=navigation.navigating`，底盘一厘米没动（控制权在 APP 手里）。
/// 假本体照着把这个状态复刻出来。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StallNavigation {
    /// 正常驱动（默认）
    #[default]
    Normal,
    /// 受理后不动，收到 `5006`（恢复）才真正起步 —— 验证自动补「暂停 → 继续」
    UntilNudge,
    /// 永远不动（`5006` 也不动）—— 验证给出「没驱动底盘」的结论而不是笼统的「超时」
    Forever,
}

/// 假本体的可调行为（默认全部关着 = 真机的正常行为）。
#[derive(Debug, Clone, Copy, Default)]
pub struct MockOptions {
    /// 巡检任务 `5000 kind=4` 受理后**不驱动底盘**：留在 `current_task` 里，
    /// `lifecycle=pending` + `stage=patrol.preparing`，并且永远不会自己结束；
    /// 收到 `5006`（恢复）才真正起步。
    ///
    /// 这就是现场 2026-12 的症状：「定位已经收敛、手柄也能看到任务地图，狗就是不动、
    /// 尾巴灯停在普通遥控色（蓝）」，人工点一次「暂停 → 继续」立刻变绿运动。
    pub stall_patrol: bool,
    /// 导航任务 `5000 kind=2` 受理后**不驱动底盘**（见 [`StallNavigation`]）。
    ///
    /// 与巡检不同，这个状态在 5009 里与健康任务**长得一样**
    /// （`lifecycle=running` + `navigation.navigating`），只能靠 `progress` / 里程
    /// 判断「到底有没有在走」。
    pub stall_navigation: StallNavigation,
    /// 1315 `ctrl_source`：0 未知 / 1 APP / 2 SDK / 3 本体内部任务。
    /// `None` = 假本体原来的 `2`（SDK）。
    pub ctrl_source: Option<i64>,
    /// 开头 N 次巡检 `5000 kind=4` 直接回 `13897 capability busy`（不看本体有没有
    /// 任务），用来回归「能力忙重试时不许把刚收敛的定位重置掉」。
    pub busy_patrol_creates: u32,
    /// 切导航模式（`1302 cmd=62`）之后把定位状态清掉（`100` → `0`）。
    ///
    /// 有些固件的切模式会重置已收敛的定位上下文。客户端的口径是「人工驾驶留痕只切模式、
    /// 不重载地图」，这条用来回归「真被重置了仍然要回去载图」（不能退回
    /// 「本体受理了任务却不动底盘」）。
    pub mode_switch_resets_loc: bool,
    /// 切模式后**延迟**多久才把定位状态改掉（`None` = 立即）。
    ///
    /// 2026-12-22 现场固件实测：`1302 cmd=62` 发出去 3.85s 后 `loc` 才从 100 变 121，
    /// 超过原来的 3s 沉降窗口。用来回归「延迟重置也要被 `LOCATE_MODE_SETTLE` 抓到」。
    pub mode_switch_reset_delay: Option<Duration>,
    /// 切模式重置后的定位状态（默认 `0`；现场固件报的是 `121` 重定位中）。
    pub mode_switch_reset_status: i64,
    /// 本体**还没载图 / 没定位**时收到的 `1302 cmd=62` 会被固件丢掉（`mode` 保持
    /// `remote`）；`4030` 收敛到 `100` 之后才真正生效。
    ///
    /// 2026-12-09 `TK-1209-36` 现场：派单前刚被人工驾驶过（`loc=0`、`mode=remote`），
    /// 载图前那发 `1302 cmd=62` 没生效；`4030` 收敛后本体仍停在 `remote`，nav2 的
    /// `cmd_vel` 全被丢，狗 4 分钟没动。用来回归「载图收敛后必须复核 / 补发导航模式」。
    pub mode_switch_requires_localization: bool,
    /// 暂停态的任务对 `5002` **只回回执、不动手**（复刻 2026-12-08 `TK-1208-34`）。
    ///
    /// 真机现场：被 `5004` 暂停过的任务挂在 `dog_task` 里，`5002` 回了 `5003` 却什么都没做，
    /// 那条任务占着导航能力，之后每次下发都被拒成「本体正在执行上一轮任务」。
    /// 用来回归「按 5009 任务号清理」的阶梯（`5004` 后再取消 / `5006` 后再取消）。
    pub ignore_cancel_while_paused: bool,
    /// 假本体一上来就报这个定位状态（`None` = 原来的 `100`），而且**永远不变**。
    ///
    /// 用 `Some(120)` 复刻「`robot-launch` 重启定位节点后节点自己在按 `prior_pose` 载图」：
    /// 这时客户端根本没有 `locate_flight` 登记，只能靠 5009 的 `120/121` 认出来。
    pub initial_loc_status: Option<i64>,
    /// 任务类控制帧（`5000` / `5002` / `5004` / `5006` / `4030` / 路径写入）必须是
    /// **RoamerX owner** 才处理，否则**静默丢弃、一个应答都不回**。
    ///
    /// 复刻 `.234` gateway 的门禁（`ws_server.h`：`丢弃无 RoamerX 控制权消息
    /// type=5002 client_id=1 owner=unset_or_other`）。2026-12-10 `TK-1210-37` 现场：
    /// 官方 App 抢走控制权后，19 条补发的 `5002` 全被丢弃，客户端只看到「等待 5003 超时」，
    /// 那条暂停任务一直占着导航能力。
    pub task_frames_require_control: bool,
    /// `1302 cmd=62` 被固件**丢掉**（`mode` / `ctrl_source` 都不变），只有收到 `5006`
    /// （恢复）才把控制权切成本体内部任务（`ctrl_source=3`）。
    ///
    /// 2026-12-14 `TK-1208-34` 11:15:19 返程段：`1204` 回了 `1205 client_id=4`、`1302 cmd=62`
    /// 也发了，但 1315 一直 `ctrl_source=1` / `mode=remote`；5000 被受理、进度停在 3.8%，
    /// 狗 60s 一厘米没动，直到看门狗补的那对 `5004 → 5006` 之后 0.5s 才变 3。
    /// 前两段（11:14:07 / 11:14:42）同一套帧是受理后 0.1~0.3s 就变 3 —— 所以这不是
    /// 「客户端漏发」，而是「发了没被采纳」。
    pub navigation_mode_switch_ignored: bool,
    /// 导航任务受理后底盘没被驱动，但狗在**溜车**：5009 `progress` 与 1315 里程照常涨，
    /// `ctrl_source` / `mode` 不变。
    ///
    /// 2026-12-17 `TK-1217-40` 现场：到点停在坡上后往下滑了约 2 m，nav2 还在报
    /// `navigation.navigating`、progress 涨到 27%，`MotionWatch` 就把「起步卡住」
    /// 误判成「已经在走」，看门狗整段没触发。用来回归这种假位移不能盖住控制权未对齐。
    pub navigation_slips_while_stalled: bool,
    /// **空闲（到点停留）时溜车**：没有任务在跑也报 1315 `speed` 并在涨里程，
    /// 直到收到 `1302 cmd=13` 锁定才停（锁定后才不滑）。
    ///
    /// 复刻 2026-12-17 `TK-1217-40` 的另一半：到点停坡上作业期间滑走 → 客户端
    /// 应下发 `1302 cmd=13` 驻车，停留结束用 `1302 cmd=10` 站立解锁。
    pub slip_while_idle: bool,
    /// 一上来 RoamerX owner 就是别的客户端（`client_id` 固定成这个值）。
    /// 配 [`Self::task_frames_require_control`] 用：不先发 `1204` 什么都做不了。
    pub owner_client_id: Option<u32>,
    /// 收到 `5004` 暂停后把控制权丢给另一个客户端（`client_id=9`，并发一条 `1205`
    /// 通知，客户端据此把本地「已持有」标记作废）。只触发一次。
    ///
    /// 复刻现场时序：16:23:16 平台点暂停（当时平台是 owner）→ 16:28:23 官方 App 抢走
    /// 控制权 → 之后每一条 `5002` 都在网关被丢弃。
    pub lose_control_after_pause: bool,
    /// 导航任务 `5000 kind=2` 受理后过这么久**自行以 `lifecycle=failed` /
    /// `stage=navigation.error` 结束**（`detail_index` 不推进），复刻 2026-12-15
    /// `TK-1208-34`：P3+P4 同一段（2 个 goals），狗在去 P3 的路上 160s 被本体 abort，
    /// 还没到过本段第一个目标。
    pub navigation_fail_after: Option<Duration>,
}

/// 起假本体：**RoamerX 控制权一开始就在别的客户端**（`client_id=9`）手里，
/// 且任务类帧会被网关门禁丢弃。
///
/// 用来回归「后台补取消**不许从人手里抢控制权**」：现场可能正是人拿着 App 在开狗。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_control_owned_by_other(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            task_frames_require_control: true,
            owner_client_id: Some(9),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**任务类帧必须是 RoamerX owner**（复刻 `.234` gateway 的门禁），
/// 并且 `5004` 暂停之后控制权会被另一个客户端（`client_id=9`）抢走。
///
/// 用来回归 2026-12-10 `TK-1210-37` 现场：官方 App 抢走控制权后，补发的 `5002`
/// 全在网关被静默丢弃，客户端只看到超时；正确做法是取消之前先 `1204` 把控制权拿回来。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_control_hijacked_after_pause(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            task_frames_require_control: true,
            lose_control_after_pause: true,
            ignore_cancel_while_paused: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**巡检任务受理后不驱动底盘**，直到收到 `5006` 恢复才起步。
///
/// 用来回归「起步看门狗会自动补一次暂停 / 恢复」（见 `crate::zhpro::route::START_STALL_GRACE`）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_stalled_patrol(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_patrol: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**导航任务受理后不驱动底盘**，收到 `5006` 恢复才起步，`ctrl_source=1`
/// （APP / 平板占着控制权，与 2026-12-03 `TK-1203-30` 现场一致）。
///
/// 用来回归导航段的「受理了但没驱动底盘」看门狗会自动补一次「暂停 → 继续」。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_stalled_navigation(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::UntilNudge,
            ctrl_source: Some(1),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航任务受理后不动、**而且固件不采纳 `1302 cmd=62`**（遥控模式 / `ctrl_source=1`
/// 一直不变），只有 `5006`（恢复）才真正接手任务。
///
/// 2026-12-14 `TK-1208-34` 11:15:19 返程段的复刻：`1204` 拿到 owner、`1302` 也发了，
/// 5000 受理后 60s 仍 `ctrl_source=1` / `mode=remote`，狗停在原地到看门狗补一对
/// `5004 → 5006` 才走。用来回归「5000 之后复核 1315，没转过来就别白等 60s」。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_stalled_navigation_ignoring_mode_switch(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::UntilNudge,
            ctrl_source: Some(1),
            navigation_mode_switch_ignored: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航段受理后**控制权没交回本体任务、车在坡上溜**（`progress` / 里程在涨），
/// 收到 `5006` 恢复才真正接手（`ctrl_source=3`）。
///
/// 复刻 2026-12-17 `TK-1217-40`：到点停坡上后往后滑约 2 m，假位移让 `MotionWatch`
/// 判成 `moved`，旧逻辑因此跳过「控制权没对齐」的起步看门狗，直到 180 s 段预算到期
/// 只报一句笼统的「导航任务超时」。用来回归「溜车不能盖住控制权未交回本体任务」。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_slipping_navigation_ignoring_mode_switch(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::UntilNudge,
            ctrl_source: Some(1),
            navigation_mode_switch_ignored: true,
            navigation_slips_while_stalled: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航段受理后**控制权没交回、车一直在溜**（`progress` / 里程在涨），
/// 补 `5004 → 5006` 也不动 —— 用来回归最终结论是「没驱动底盘 + ctrl_source=1」，
/// 而不是被假位移放行后报一句笼统的「导航任务超时」。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_slipping_navigation_never_driven(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::Forever,
            ctrl_source: Some(1),
            navigation_mode_switch_ignored: true,
            navigation_slips_while_stalled: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航任务受理后**永远不动**（`5006` 也不动），`ctrl_source=1`。
///
/// 用来回归「补过还是不动 → 给出『没驱动底盘』的结论，而不是笼统的『超时』」。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_never_moving_navigation(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::Forever,
            ctrl_source: Some(1),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航任务受理后不动（收到 `5006` 才真正起步），**`ctrl_source=3`**
/// （本体说「这是我自己在跑的内部任务」）。
///
/// 复刻 2026-12-10 `TK-1208-34` 现场：5009 一路 `running / navigation.navigating`、
/// `progress` 整段是 `None`（取消那帧才出数）、`mile_data` 恒 0、`detail_index` 到点前
/// 为空 —— 三个「在走」信号全哑，`ctrl_source=3` 又让老看门狗整段沉默，最后只能等
/// 180s 段预算到期被判「没驱动底盘」→ `robot-launch restart dog_task`（狗趴下 ~1 分钟）。
/// 而那时人工点一次「暂停 → 继续」立刻就走了。（没有故障码：不是「这个点进不去」。）
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_stalled_navigation_body_driven(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::UntilNudge,
            ctrl_source: Some(3),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航任务受理后**规划不出来、一直停在原地**（`ctrl_source=3`，本体自己在跑任务）。
///
/// 模拟「设计点位被障碍物 / 未知区占了」：5009 一路 `running / navigation.navigating`、
/// 里程不动，本体在旁边反复报 `13378 无有效绕障轨迹，机器人离障碍物太近，等待中`
/// （故障码由用例用 `ZhProClient::note_fault` 塞进去）。
///
/// `ctrl_source=3` 是故意的：让段内「没驱动底盘」那条看门狗不要插手——现场那时本体
/// **确实在跑**，只是规划器拒绝出轨迹（见 `zhpro::route::waypoint_stall_reason`）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_blocked_navigation(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::Forever,
            ctrl_source: Some(3),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航任务受理后很短时间内以 `navigation.error` 自行失败（**还没到本段
/// 第一个目标**，`detail_index` 保持段首值）。
///
/// 复刻 2026-12-15 `TK-1208-34`：P2 跳过之后从 P3 起重派，P3（纯导航点）+ P4（段尾
/// 作业点）在同一段里；狗在去 P3 的路上被本体 abort，客户端旧兜底拿段尾 P4 报成失败，
/// 平台套 P4 的「跳过继续」发现它是最后一个点，任务停在异常。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_navigation_failing_before_first_goal(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            navigation_fail_after: Some(Duration::from_millis(100)),
            ctrl_source: Some(3),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：导航任务正常受理，但 5009 **一直报 `122 定位丢失`**、底盘不动。
///
/// 复刻长直道 / 周围特征重复的路段上「位姿已经漂了、本体却不报错」的现场：
/// 5009 一路 `running / navigation.navigating` + `loc_state.status=122`。
/// 用来回归导航形态的「5009 定位持续丢失 → 定位失效」判决（以前只有巡检形态有，
/// 导航段只能等段预算报一句「导航任务超时」）。
///
/// `ctrl_source=3`（本体内部任务）：让「没驱动底盘」那条看门狗不要插手，
/// 这样用例里唯一会开火的就是定位判决。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_lost_localization_navigation(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            stall_navigation: StallNavigation::Forever,
            ctrl_source: Some(3),
            initial_loc_status: Some(122),
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：开头一次巡检 `5000 kind=4` 回 `13897 capability busy`，重试才受理。
///
/// 用来回归「13897 重试时不许补 `1302 cmd=62`」（那会把刚收敛的定位重置掉）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_busy_patrol_once(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            busy_patrol_creates: 1,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**暂停态的任务对 `5002` 只回回执、不动手**（见
/// [`MockOptions::ignore_cancel_while_paused`]）。
///
/// 用来回归「按 5009 上报的任务号清残留任务」的阶梯：厂商不再提供 `.1` 的登录凭据后，
/// `restart dog_task` 那条兜底路用不了，只剩协议（5002 / 5004 / 5006）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_ignore_cancel_while_paused(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            ignore_cancel_while_paused: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**切导航模式会把定位重置**（`100` → `0`）。
///
/// 用来回归「人工驾驶留痕只切模式」的兑底：切完定位真丢了，派单守卫必须回去载图，
/// 不能拿一个 `loc=0` 去发 `5000`（那正是「受理了任务却不动底盘」）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_mode_switch_resets_loc(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            mode_switch_resets_loc: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**切导航模式后延迟**才把定位重置成 `status`（复刻 2026-12-22 现场固件
/// 3.85s 后才报 121 的时序）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_mode_switch_resets_loc_after(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
    delay: Duration,
    status: i64,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            mode_switch_resets_loc: true,
            mode_switch_reset_delay: Some(delay),
            mode_switch_reset_status: status,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：**载图前切导航模式不生效**（`1302 cmd=62` 被丢掉，`mode` 保持 `remote`），
/// `4030` 收敛之后才认。
///
/// 复刻 2026-12-09 `TK-1209-36` 现场：派单前刚被人工驾驶过、`loc=0`，客户端走全量载图；
/// 载图前那发 `1302` 被固件丢掉，载完仍停在 `remote`，nav2 的 `cmd_vel` 被运控丢弃，
/// 狗受理了任务却一直不动。用来回归「载图收敛后补发 1302 cmd=62」。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_mode_switch_requires_map(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            initial_loc_status: Some(0),
            ctrl_source: Some(1),
            mode_switch_requires_localization: true,
            ..Default::default()
        },
    )
    .await
}

/// 起假本体：一上来就报 **`120 加载地图中`** 且永远不收敛。
///
/// 复刻「`robot-launch` 重启定位节点后节点自己按 `prior_pose` 再载一遍」——那次载图
/// 客户端没有登记，只能靠 5009 的 `120/121` 认出来。用来回归「快照过期时也不许漏看，
/// 又发一条 `4030`」（见 `body::locate` 的 `body_loading` 闸门）。
#[allow(dead_code)] // 只在回归用例里用（普通构建没有调用方）
pub async fn start_already_loading_map(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
) -> Result<(String, EventLog), String> {
    start_with_options(
        port,
        step,
        map_dirs,
        route_exist,
        MockOptions {
            initial_loc_status: Some(120),
            ..Default::default()
        },
    )
    .await
}

async fn start_with_options(
    port: u16,
    step: Duration,
    map_dirs: Vec<String>,
    route_exist: bool,
    options: MockOptions,
) -> Result<(String, EventLog), String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("假本体绑定 127.0.0.1:{port} 失败: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("读取假本体端口失败: {e}"))?;
    info!("假本体已监听 ws://{addr}/control（联调模式，非真机）");

    let state = Arc::new(Mutex::new(MockState::new(
        step,
        map_dirs,
        route_exist,
        options,
    )));
    let client_seq = Arc::new(AtomicU64::new(1));
    let events: EventLog = Arc::new(Mutex::new(Vec::new()));

    let spawn_events = events.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                break;
            };
            let state = state.clone();
            let client_seq = client_seq.clone();
            let events = spawn_events.clone();
            tokio::spawn(async move {
                let mut path = String::new();
                // tungstenite 的握手回调签名固定，Err 类型不能换，这里显式放开 lint
                #[allow(clippy::result_large_err)]
                let callback = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                    path = req.uri().path().to_string();
                    Ok(resp)
                };
                let ws = match tokio_tungstenite::accept_hdr_async(stream, callback).await {
                    Ok(ws) => ws,
                    Err(e) => {
                        warn!("假本体握手失败（{peer}）: {e}");
                        return;
                    }
                };
                let path = path.clone();
                if path.contains("bulkdata") {
                    run_bulkdata(ws, peer.to_string()).await;
                } else {
                    let client_id = client_seq.fetch_add(1, Ordering::SeqCst) as u32;
                    run_control(ws, peer.to_string(), client_id, state, events).await;
                }
            });
        }
    });

    Ok((format!("ws://{addr}"), events))
}

/// 一次任务（5000 / 5014 创建）
struct MockTask {
    id: String,
    name: String,
    task_type: &'static str,
    kind: u32,
    lifecycle: String,
    stage: String,
    progress: f64,
    index: i64,
    total: i64,
    event_seq: i64,
    /// None = 不会自己结束（建图等外部取消）
    ends_at: Option<tokio::time::Instant>,
    started_at: tokio::time::Instant,
    /// 每个目标点耗时（一段任务可能有多个 goals，真机逐个 goal_arrived）
    goal_step: Duration,
}

impl MockTask {
    fn is_running(&self) -> bool {
        self.lifecycle == "running"
    }

    fn to_value(&self) -> Value {
        let mut value = json!({
            "task_id": self.id,
            "name": self.name,
            "type": self.task_type,
            "lifecycle": self.lifecycle,
            "stage": self.stage,
            "progress": self.progress,
            "last_event": {
                "seq": self.event_seq,
                "type": self.stage,
                "data": { "index": self.index, "total": self.total }
            },
            "detail": if self.kind == 4 {
                json!({ "last_arrived_point": { "index": self.index, "total": self.total,
                                                 "kind": 1, "name": self.index.to_string() } })
            } else {
                json!({ "last_arrived_goal": { "index": self.index, "total": self.total } })
            }
        });
        if self.lifecycle == "failed" {
            value["error"] = json!({
                "message": "[step AwaitArrival] navigation aborted: robot reported Failed"
            });
        }
        value
    }
}

/// 网关只处理 RoamerX owner 发来的 `4000~5999` 帧（白名单 `4012`/`4022`/`5010` 除外）。
///
/// 假本体只按用例真正用到的那几条判：`4013`（地图列表）实测**非 owner 也能拿到**，
/// 不能一起拦掉，否则现场行为反而不对。
fn requires_control(msg_type: u32) -> bool {
    matches!(
        msg_type,
        T_TASK_CREATE
            | T_TASK_CANCEL
            | T_TASK_PAUSE
            | T_TASK_RESUME
            | T_RETURN_TO_CHARGE
            | T_LOCATE
            | T_PATH_ADD
            | T_PATH_MODIFY
    )
}

struct MockState {
    boot_id: String,
    snapshot_seq: i64,
    task_seq: u64,
    current: Option<MockTask>,
    terminals: VecDeque<MockTask>,
    loc_status: i64,
    /// 4030 之后的载图收敛进度（几帧后变 100）：真机是 `100 → 0/120/121 → 100`，
    /// 客户端据此才能分清「载图前的旧 100」和「载完了的 100」
    /// （见 `zhpro::mapping::LOCATE_SETTLE_GRACE`）。
    loc_pending: u8,
    mode: String,
    /// 1315 `motion_status`：默认 `stand`；`1302 cmd=10/12/13` 分别改成
    /// `stand` / `lie_down` / `locked`（锁定按钮的假本体回读）。
    motion_status: String,
    ctrl_source: i64,
    owner: Option<u32>,
    map_dirs: Vec<String>,
    /// 巡检路径：path_id → 点数（4024/4028 写入，5000 kind=4 用它算 total）
    paths: std::collections::HashMap<String, usize>,
    route_exist: bool,
    step: Duration,
    battery: f64,
    odometer: f64,
    pose: (f64, f64),
    /// 「巡检受理了但不动底盘」模式（见 [`MockOptions::stall_patrol`]），
    /// 收到 `5006` 后自动关掉（同一条链路上的后续任务按正常行为跑）。
    stall_patrol: bool,
    /// 导航任务「受理了但不动底盘」模式（见 [`StallNavigation`]）。
    stall_navigation: StallNavigation,
    /// 还要拒绝几次巡检 `5000 kind=4`（见 [`MockOptions::busy_patrol_creates`]）。
    busy_patrol_left: u32,
    ignore_cancel_while_paused: bool,
    /// 任务类帧必须是 owner 才处理（见 [`MockOptions::task_frames_require_control`]）
    task_frames_require_control: bool,
    /// 暂停后把控制权丢给别的客户端（见 [`MockOptions::lose_control_after_pause`]）
    lose_control_after_pause: bool,
    /// 已经丢过一次了（同一个用例里只丢一次，否则阶梯里的 `5004` 会再次抢权）
    hijacked: bool,
    /// 切导航模式后是否把定位状态清掉（见 [`MockOptions::mode_switch_resets_loc`]）。
    mode_switch_resets_loc: bool,
    /// 切模式重置定位的延迟与目标状态（见 [`MockOptions::mode_switch_reset_delay`]）。
    mode_switch_reset_delay: Option<Duration>,
    mode_switch_reset_status: i64,
    /// 已排期的延迟重置：`(触发时刻, 目标状态)`
    pending_mode_reset: Option<(tokio::time::Instant, i64)>,
    /// 载图 / 定位收敛前收到的 `1302 cmd=62` 是否被丢弃
    /// （见 [`MockOptions::mode_switch_requires_localization`]）。
    mode_switch_requires_localization: bool,
    /// `1302 cmd=62` 是否**永远**被丢弃（见 [`MockOptions::navigation_mode_switch_ignored`]）：
    /// 只有 `5006` 恢复才把控制权交给本体任务。
    navigation_mode_switch_ignored: bool,
    /// 导航任务卡住时是否模拟「溜车」：progress / 里程在涨但控制权没在任务里
    /// （见 [`MockOptions::navigation_slips_while_stalled`]）。
    navigation_slips_while_stalled: bool,
    /// **空闲（到点停留）时溜车**：没有任务在跑也报 1315 `speed` 并在涨里程，
    /// 直到收到 `1302 cmd=13` 锁定才停（锁定后才不滑）。
    ///
    /// 复刻 2026-12-17 `TK-1217-40` 的另一半：到点停坡上作业期间滑走 → 客户端
    /// 应下发 `1302 cmd=13` 驻车，停留结束用 `1302 cmd=10` 站立解锁。
    slip_while_idle: bool,
    /// 导航任务受理后多久自行失败（见 [`MockOptions::navigation_fail_after`]）。
    navigation_fail_after: Option<Duration>,
}

/// 假本体收到的「关键报文」序列（联调 / 回归用）。
///
/// 元素形如 `"1302:62"`（切导航模式）/ `"4030"`（载图定位）/ `"4024"`（写路径）/
/// `"5000:4"`（巡检任务）。用来断言**顺序**：例如「4030 收敛之后不许再发
/// `1302 cmd=62`」——那一发会把刚收敛的定位上下文重置掉。
pub type EventLog = Arc<Mutex<Vec<String>>>;

impl MockState {
    fn new(step: Duration, map_dirs: Vec<String>, route_exist: bool, options: MockOptions) -> Self {
        Self {
            boot_id: format!("mock-boot-{}", now_ms()),
            snapshot_seq: 0,
            task_seq: 0,
            current: None,
            terminals: VecDeque::new(),
            loc_status: options.initial_loc_status.unwrap_or(100),
            loc_pending: 0,
            mode: "remote".to_string(),
            motion_status: "stand".to_string(),
            ctrl_source: options.ctrl_source.unwrap_or(2),
            owner: options.owner_client_id,
            map_dirs,
            paths: std::collections::HashMap::new(),
            route_exist,
            step,
            battery: 86.0,
            odometer: 12.4,
            pose: (0.0, 0.0),
            stall_patrol: options.stall_patrol,
            stall_navigation: options.stall_navigation,
            busy_patrol_left: options.busy_patrol_creates,
            ignore_cancel_while_paused: options.ignore_cancel_while_paused,
            task_frames_require_control: options.task_frames_require_control,
            lose_control_after_pause: options.lose_control_after_pause,
            hijacked: false,
            mode_switch_resets_loc: options.mode_switch_resets_loc,
            mode_switch_reset_delay: options.mode_switch_reset_delay,
            mode_switch_reset_status: options.mode_switch_reset_status,
            pending_mode_reset: None,
            mode_switch_requires_localization: options.mode_switch_requires_localization,
            navigation_mode_switch_ignored: options.navigation_mode_switch_ignored,
            navigation_slips_while_stalled: options.navigation_slips_while_stalled,
            slip_while_idle: options.slip_while_idle,
            navigation_fail_after: options.navigation_fail_after,
        }
    }

    /// 空闲（无任务）且在坡上溜：`slip_while_idle` 打开且没被锁定
    fn slipping_idle(&self) -> bool {
        self.slip_while_idle && self.current.is_none() && self.motion_status != "locked"
    }

    fn next_task_id(&mut self, prefix: &str) -> String {
        self.task_seq += 1;
        format!("{prefix}-{}", self.task_seq)
    }

    /// 推进一步：到点结束当前任务，并按航线进度推进
    fn tick(&mut self) {
        // 空闲时溜车（到点停留期）：没任务在跑也在滑，直到被 `1302 cmd=13` 锁定
        if self.slipping_idle() {
            self.odometer += MOCK_METERS_PER_TICK;
        }
        let fail_after = self.navigation_fail_after;
        let mut failed_now = false;
        {
            let Some(task) = self.current.as_mut() else {
                return;
            };
            let now = tokio::time::Instant::now();
            if let Some(limit) = fail_after
                && task.kind == 2
                && task.lifecycle == "running"
                && now.saturating_duration_since(task.started_at) >= limit
            {
                task.lifecycle = "failed".to_string();
                task.stage = "navigation.error".to_string();
                task.event_seq += 1;
                failed_now = true;
            } else {
                // 溜车：控制权没交回本体任务，但车在坡上往下滑 → 5009 `progress` 与 1315
                // 里程都会变（`MotionWatch` 会判成 `moved`）。任务本身没有推进，也不结束。
                if task.kind == 2
                    && task.lifecycle == "running"
                    && task.ends_at.is_none()
                    && self.navigation_slips_while_stalled
                {
                    task.progress = (task.progress + 5.0).min(95.0);
                    self.odometer += MOCK_METERS_PER_TICK;
                    return;
                }
                let Some(ends_at) = task.ends_at else {
                    return;
                };
                // 逐目标推进：每个 goal_step 到点一次，发 navigation.goal_arrived（index/total）
                let goals = task.total.max(1);
                let elapsed = now.saturating_duration_since(task.started_at);
                let done = (elapsed.as_secs_f64() / task.goal_step.as_secs_f64()).floor() as i64;
                let done = done.clamp(0, goals);
                if done > task.index {
                    task.index = done;
                    task.event_seq += 1;
                    task.stage = if task.kind == 4 {
                        // 巡检：0-based 的 last_arrived_point.index，阶段名也不同
                        "patrol.point_arrived".to_string()
                    } else {
                        "navigation.goal_arrived".to_string()
                    };
                }
                if now < ends_at {
                    task.progress = (task.index as f64 / goals as f64 * 100.0).min(99.0);
                    // 真的在跑：里程（1315 `mile_data`）跟着涨，客户端的「到底动没动」看门狗据此放行
                    self.odometer += MOCK_METERS_PER_TICK;
                    return;
                }
                task.lifecycle = "success".to_string();
                task.stage = format!(
                    "{}.completed",
                    task.stage.split('.').next().unwrap_or("task")
                );
                task.progress = 100.0;
                task.event_seq += 1;
            }
        }
        let done = self.current.take().expect("current task exists");
        self.terminals.push_front(done);
        while self.terminals.len() > 3 {
            self.terminals.pop_back();
        }
        if !failed_now {
            self.pose = (self.pose.0 + 1.0, self.pose.1);
        }
    }

    fn snapshot(&mut self) -> Value {
        self.snapshot_seq += 1;
        // 延迟的切模式重置到点了：在下一帧 5009 里把定位状态改掉（复刻真机延迟上报）
        if let Some((at, status)) = self.pending_mode_reset
            && tokio::time::Instant::now() >= at
        {
            self.pending_mode_reset = None;
            self.loc_status = status;
            self.loc_pending = 0;
        }
        // 4030 之后按真机的节奏推进：120（载图中）→ 121（重定位中）→ 100。
        // 少了这一段，客户端会拿载图前那一帧旧 `100` 当收敛（现场 2026-12-04 11:37:09）。
        if self.loc_pending > 0 {
            self.loc_pending -= 1;
            self.loc_status = if self.loc_pending == 1 { 121 } else { 100 };
        }
        json!({
            "schema_version": 2,
            "boot_id": self.boot_id,
            "snapshot_seq": self.snapshot_seq,
            "revision": self.snapshot_seq,
            "reason": "heartbeat",
            "robot": {
                "task_state": if self.current.is_some() { "running" } else { "idle" },
                "loc_state": { "status": self.loc_status, "fresh": true, "age_ms": 12 }
            },
            "current_task": self.current.as_ref().map(MockTask::to_value),
            "pending_task": Value::Null,
            "recent_terminal_tasks": self.terminals.iter().map(MockTask::to_value).collect::<Vec<_>>()
        })
    }

    fn robot_status(&mut self) -> Value {
        self.battery = (self.battery - 0.01).max(5.0);
        json!({
            "battery": {
                "power1": self.battery,
                "power2": 0.0,
                "present2": false,
                "power_supply_status1": 2,
                "temperature1": 31.5
            },
            "temp": 32.0,
            "mile_data": self.odometer,
            "mode": self.mode,
            "ctrl_source": self.ctrl_source,
            "motion_status": self.motion_status,
            // 溜车时 1315 `speed` 非零（客户端停留期溜车判据用）
            "speed": if self.slipping_idle() {
                json!({ "x": 0.25, "y": 0.0, "yaw": 0.0 })
            } else {
                json!({ "x": 0.0, "y": 0.0, "yaw": 0.0 })
            },
            "estop": { "software": false },
            "charging_pile_connect": false,
            "fill_light": { "front": false },
            "pose": {
                "position": { "x": self.pose.0, "y": self.pose.1 },
                "orientation": { "x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0 }
            }
        })
    }

    fn map_list(&self) -> Value {
        let items: Vec<Value> = self
            .map_dirs
            .iter()
            .map(|dir| {
                json!({
                    "path": format!("{MAP_ROOT}/history_map/{dir}"),
                    "map_name": dir,
                    "map_route_exist": self.route_exist,
                    "charge_point_exist": true,
                    "modify_time": "2026-11-10 16:15:06"
                })
            })
            .collect();
        json!({
            "code": 0,
            "msg": "ok",
            "map_dir_prefix": MAP_ROOT,
            "map_path_list": items
        })
    }
}

fn src_for(req_type: u32) -> u32 {
    match req_type {
        1200..=1299 => SRC_GATEWAY,
        1300..=1399 => SRC_MACHINE,
        _ => SRC_ALG,
    }
}

fn response(req_type: u32, msg_id: Option<u32>, data: Value) -> Message {
    let env = Envelope {
        head: Head {
            msg_type: req_type + 1,
            time: now_ms(),
            src: src_for(req_type),
            msg_id,
        },
        data,
    };
    Message::Text(env.to_text())
}

fn notify(msg_type: u32, src: u32, data: Value) -> Message {
    let env = Envelope {
        head: Head {
            msg_type,
            time: now_ms(),
            src,
            msg_id: None,
        },
        data,
    };
    Message::Text(env.to_text())
}

fn ok_ack(req_type: u32, msg_id: Option<u32>) -> Message {
    response(req_type, msg_id, json!({ "code": 0, "msg": "ok" }))
}

/// control 通道：握手 → 收请求 → 推 1315/5009
async fn run_control<S>(
    ws: tokio_tungstenite::WebSocketStream<S>,
    peer: String,
    client_id: u32,
    state: Arc<Mutex<MockState>>,
    events: EventLog,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let session_id = format!("mock-session-{client_id}-{}", now_ms());
    let token = format!("mock-token-{client_id}-{}", now_ms());
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::channel::<Message>(256);

    // 建链第一帧必须是 1201，客户端只等这一条
    let hello = notify(
        T_HANDSHAKE_ACK,
        SRC_GATEWAY,
        json!({
            "client_id": client_id,
            "session_id": session_id,
            "bulkdata_bind_token": token,
            "control_path": "/control",
            "bulkdata_path": "/bulkdata",
            "bind_timeout_ms": 30_000,
            "type": "ZSL-2-Ultra(MOCK)"
        }),
    );
    if sink.send(hello).await.is_err() {
        return;
    }
    info!("假本体: control 已建立 client_id={client_id}（{peer}）");

    // 写循环。发出的帧同样打出来（与客户端侧 `← 智航完整帧` 是同一条报文的两端），
    // 1Hz 的 1315 和 500ms 的 5009 太吵，只在 TRACE 打。
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Message::Text(text) = &msg {
                let high_freq = ["\"type\":1315", "\"type\":5009"]
                    .iter()
                    .any(|needle| text.contains(needle));
                if high_freq {
                    tracing::trace!("假本体: → {text}");
                } else {
                    debug!("假本体: → {text}");
                }
            }
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    // 状态推送：1315 每 1s、5009 每 500ms、1207 建链后立即一条
    let ticker_tx = tx.clone();
    let ticker_state = state.clone();
    let ticker = tokio::spawn(async move {
        let module = notify(
            T_MODULE_NOTIFY,
            SRC_GATEWAY,
            json!({ "modules": [
                { "name": "sdk_node", "available": true },
                { "name": "slam", "available": true },
                { "name": "planner", "available": true }
            ]}),
        );
        if ticker_tx.send(module).await.is_err() {
            return;
        }
        // 「owner 一开始就是别的客户端」的场景：建链 500ms 后广播一次 `1205`。
        // 不能紧跟在 1201 后面发：客户端那一刻还没订阅推送通道（broadcast 没有接收方，直接丢）。
        if let Some(owner) = ticker_state.lock().await.owner
            && owner != client_id
        {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = ticker_tx
                .send(notify(
                    T_TAKE_CONTROL_NOTIFY,
                    SRC_GATEWAY,
                    json!({ "status_code": 0, "client_id": owner, "message": "ok" }),
                ))
                .await;
        }
        let mut ticker = tokio::time::interval(SNAPSHOT_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick: u32 = 0;
        loop {
            ticker.tick().await;
            tick += 1;
            let (snapshot, status) = {
                let mut guard = ticker_state.lock().await;
                guard.tick();
                let snapshot = guard.snapshot();
                let status = if tick.is_multiple_of(STATUS_INTERVAL_TICKS) {
                    Some(guard.robot_status())
                } else {
                    None
                };
                (snapshot, status)
            };
            if ticker_tx
                .send(notify(T_TASK_STATUS, SRC_ALG, snapshot))
                .await
                .is_err()
            {
                break;
            }
            if let Some(status) = status
                && ticker_tx
                    .send(notify(T_ROBOT_STATUS, SRC_MACHINE, status))
                    .await
                    .is_err()
            {
                break;
            }
        }
    });

    // 读循环
    let mut heartbeats: u64 = 0;
    let mut teleop_frames: u64 = 0;
    while let Some(frame) = stream.next().await {
        let Ok(frame) = frame else { break };
        let Some(text) = frame.to_text().ok() else {
            continue;
        };
        let Ok(env) = serde_json::from_str::<Envelope>(text) else {
            warn!("假本体: 收到无法解析的报文: {text}");
            continue;
        };
        let req_type = env.head.msg_type;
        let msg_id = env.head.msg_id;
        // 心跳 / 摇杆太吵，只按次数打，其余报文一律原样打出来
        match req_type {
            T_HEARTBEAT => {
                heartbeats += 1;
                if heartbeats % 30 == 1 {
                    debug!("假本体: ← 1300 心跳（第 {heartbeats} 帧）");
                }
                // 1301 按文档只带 type/time/src，**不回显 msg_id**：回显会撞上
                // 客户端正在等 5001 的号段，把 1301 误投给任务调用方。
                let _ = tx
                    .send(notify(T_HEARTBEAT_ACK, SRC_GATEWAY, json!({})))
                    .await;
                continue;
            }
            T_REMOTE_CONTROL => {
                teleop_frames += 1;
                if teleop_frames % 50 == 1 {
                    debug!("假本体: ← 1304 摇杆（第 {teleop_frames} 帧）{}", env.data);
                }
                continue;
            }
            _ => {
                info!("假本体: ← {req_type} {text}");
            }
        }

        let mut guard = state.lock().await;
        // 把会互相影响的几条记下来（见 [`EventLog`]）：切模式 / 载图定位 / 写路径 / 建任务。
        // 顺序能说明问题：`4030` 之后再来一条 `1302:62`，定位就白热了。
        let recorded = match req_type {
            T_COMMAND => env
                .data
                .get("cmd")
                .and_then(Value::as_u64)
                .map(|cmd| format!("1302:{cmd}")),
            // 取 RoamerX 控制权：`4030` / `5000` 没它会被网关静默丢弃，顺序要能对账
            T_TAKE_CONTROL => Some("1204".to_string()),
            T_LOCATE => Some("4030".to_string()),
            T_PATH_ADD => Some("4024".to_string()),
            T_PATH_MODIFY => Some("4028".to_string()),
            T_TASK_CREATE => env
                .data
                .get("kind")
                .and_then(Value::as_u64)
                .map(|kind| format!("5000:{kind}")),
            T_TASK_CANCEL => Some(match env.data.get("task_id").and_then(Value::as_str) {
                Some(task_id) => format!("5002:{task_id}"),
                None => "5002".to_string(),
            }),
            T_TASK_PAUSE => Some("5004".to_string()),
            T_TASK_RESUME => Some("5006".to_string()),
            // 召回充电：低电中断按计划结束动作走 5014 时回归用例要能看到
            T_RETURN_TO_CHARGE => Some("5014".to_string()),
            _ => None,
        };
        if let Some(event) = recorded {
            let mut log = events.lock().await;
            // `5000` 的 `params.goals` 单独记一条：回归用例要能断言「这一段要去哪」
            // （导航模式「返回起点」回的是起步位姿，不是路线 P1）。
            if req_type == T_TASK_CREATE
                && let Some(goals) = env.data.pointer("/params/goals")
            {
                log.push(format!("goals:{goals}"));
            }
            log.push(event);
            if log.len() > 256 {
                log.remove(0);
            }
        }
        // 网关门禁：不是 RoamerX owner 的客户端发来的任务类帧**静默丢弃**
        // （一个应答都不回 —— 真机现场客户端只等到「5003 超时」）。
        if guard.task_frames_require_control
            && requires_control(req_type)
            && guard.owner != Some(client_id)
        {
            warn!(
                "假本体: 丢弃无 RoamerX 控制权消息 type={req_type} client_id={client_id} \
                 owner={:?}",
                guard.owner
            );
            let mut log = events.lock().await;
            log.push(format!("dropped:{req_type}"));
            if log.len() > 256 {
                log.remove(0);
            }
            continue;
        }
        match req_type {
            T_HANDSHAKE => {
                let _ = tx
                    .send(notify(
                        T_HANDSHAKE_ACK,
                        SRC_GATEWAY,
                        json!({
                            "client_id": client_id,
                            "session_id": guard.boot_id,
                            "bulkdata_bind_token": "mock-rebind",
                            "control_path": "/control",
                            "bulkdata_path": "/bulkdata"
                        }),
                    ))
                    .await;
            }
            T_TAKE_CONTROL => {
                guard.owner = Some(client_id);
                guard.ctrl_source = 1;
                // 1205 是广播，客户端按 client_id 判定「是不是自己拿到了」
                let _ = tx
                    .send(notify(
                        T_TAKE_CONTROL_NOTIFY,
                        SRC_GATEWAY,
                        json!({ "status_code": 0, "client_id": client_id, "message": "ok" }),
                    ))
                    .await;
                let _ = tx
                    .send(notify(
                        T_ROAMER_CONTROL_NOTIFY,
                        SRC_GATEWAY,
                        json!({ "client_id": client_id }),
                    ))
                    .await;
            }
            T_COMMAND => {
                // 1302：固件实测不回 1303，这里按文档回一条不带 msg_id 的受理通知
                // （客户端的 1302 走 send，不等人，所以这条只是日志价值）
                let cmd = env.data.get("cmd").and_then(Value::as_u64).unwrap_or(0);
                match cmd {
                    // 1302 姿态类：站立 10 / 卧倒 12 / 锁定 13。真机不回 1303，
                    // 效果只能看 1315 的 motion_status；假本体就改这个字段，
                    // 供「锁定 → 站立解锁」链路的回归用。
                    10 => guard.motion_status = "stand".to_string(),
                    12 => guard.motion_status = "lie_down".to_string(),
                    13 => guard.motion_status = "locked".to_string(),
                    19 => guard.motion_status = "gait".to_string(),
                    _ => {}
                }
                if cmd == 62 {
                    // 有些固件在「还没载图 / 没定位」时会把切模式直接丢掉
                    // （见 `MockOptions::mode_switch_requires_localization`）。
                    // 另一种是无论何时都不采纳（`navigation_mode_switch_ignored`）：
                    // 遥控器模式下 1204 拿到 owner、1302 也发出去了，本体就是不变 ——
                    // 只有「暂停 → 继续」那一下能把它拉回任务里（`T_TASK_RESUME`）。
                    let ignored = (guard.mode_switch_requires_localization
                        && guard.loc_status != 100)
                        || guard.navigation_mode_switch_ignored;
                    if ignored {
                        debug!(
                            "假本体: 1302 cmd=62 被忽略（mode 保持 {:?}，ctrl_source={}）",
                            guard.mode, guard.ctrl_source
                        );
                    } else {
                        guard.mode = "navigation".to_string();
                        // 真机切导航模式后会报 `ctrl_source=3`（本体内部任务）；
                        // 只发 `1204` 时这里仍是 1（`T_TAKE_CONTROL` 里写的），正好复刻
                        // 「1204 回了 1205 但控制权没真生效」的现场。
                        guard.ctrl_source = 3;
                        if guard.mode_switch_resets_loc {
                            // 固定固件行为：切模式把已收敛的定位上下文清掉
                            // （见 `MockOptions::mode_switch_resets_loc`）
                            if let Some(delay) = guard.mode_switch_reset_delay {
                                guard.pending_mode_reset = Some((
                                    tokio::time::Instant::now() + delay,
                                    guard.mode_switch_reset_status,
                                ));
                            } else {
                                guard.loc_status = guard.mode_switch_reset_status;
                                guard.loc_pending = 0;
                            }
                        }
                    }
                }
                let _ = tx
                    .send(notify(
                        T_COMMAND_ACK,
                        SRC_MACHINE,
                        json!({ "status_code": 0, "message": "ok", "cmd": cmd }),
                    ))
                    .await;
            }
            T_MAP_LIST => {
                let list = guard.map_list();
                let _ = tx.send(response(T_MAP_LIST, msg_id, list)).await;
            }
            T_LOCATE => {
                // 4030 op=1 载图定位。把 `initial_pose` 的语义打到日志里：
                // 零四元数 = 「不指定初始位姿」，本体 SLAM 读上一份位姿文件做完整重定位；
                // 非零 = 被显式种在某一位姿上（常见坑：单位四元数 + 原点）。
                let map_path = env
                    .data
                    .get("map_path")
                    .and_then(|path| path.as_str())
                    .unwrap_or("<未指定>");
                info!(
                    "← 4030 载图定位: map={map_path} {}",
                    describe_initial_pose(env.data.get("initial_pose"))
                );
                guard.loc_status = 120;
                guard.loc_pending = 2;
                let _ = tx.send(ok_ack(T_LOCATE, msg_id)).await;
            }
            T_SET_AVOID_LEVEL => {
                let level = env.data.get("level").and_then(Value::as_u64).unwrap_or(40);
                let _ = tx
                    .send(response(
                        T_SET_AVOID_LEVEL,
                        msg_id,
                        json!({ "code": 0, "msg": "ok", "effective_level": level, "reason": "" }),
                    ))
                    .await;
            }
            T_PATH_ADD | T_PATH_MODIFY => {
                // 4024 add_nav_path = [map_id, path_id, points, fences]
                // 4028 modify_nav_path = [map_id, old, new, points, fences]
                let tuple_name = if env.head.msg_type == T_PATH_ADD {
                    "add_nav_path"
                } else {
                    "modify_nav_path"
                };
                let tuple = env
                    .data
                    .get(tuple_name)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let path_index = if env.head.msg_type == T_PATH_ADD {
                    1
                } else {
                    2
                };
                let points_index = if env.head.msg_type == T_PATH_ADD {
                    2
                } else {
                    3
                };
                let path_id = tuple
                    .get(path_index)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let count = tuple
                    .get(points_index)
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                if !path_id.is_empty() {
                    guard.paths.insert(path_id.clone(), count);
                }
                debug!(
                    "假本体: ← {} path_id={path_id} points={count}",
                    env.head.msg_type
                );
                // ⚠️ 传**请求**类型，`response()` 自己会 +1：以前这里先 +1 再传进去，
                // 回的是 4026 / 4030（应为 4025 / 4029），客户端一直等到超时——
                // 所以 `--robot mock` 下从来没真正跑通过一条巡检下发。
                let _ = tx
                    .send(response(
                        env.head.msg_type,
                        msg_id,
                        json!({ "code": 0, "msg": "ok" }),
                    ))
                    .await;
            }
            T_TASK_CREATE => {
                let kind = env.data.get("kind").and_then(Value::as_u64).unwrap_or(0) as u32;
                // 真机上一条任务没结束就再下发会回 13897（capability busy）
                // 回归用：先按 `MockOptions::busy_patrol_creates` 拒几次，不看本体状态。
                let forced_busy = kind == 4 && guard.busy_patrol_left > 0;
                if forced_busy {
                    guard.busy_patrol_left -= 1;
                }
                if forced_busy || guard.current.as_ref().is_some_and(MockTask::is_running) {
                    let _ = tx
                        .send(response(
                            T_TASK_CREATE,
                            msg_id,
                            json!({ "code": 13897, "msg": "resource conflict (capability busy)" }),
                        ))
                        .await;
                    debug!("假本体: ← 5000 被拒（能力忙）");
                } else {
                    let (task_type, stage) = match kind {
                        1 => ("mapping", "mapping.running"),
                        3 => ("recharge", "recharge.charging"),
                        4 => ("patrol", "patrol.navigating"),
                        5 => ("undock", "undock.driving"),
                        _ => ("navigation", "navigation.navigating"),
                    };
                    let id = guard.next_task_id("mock");
                    let name = env
                        .data
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("mock task")
                        .to_string();
                    // 真机一段任务可以带多个 goals（`params.goals` 有序数组），
                    // 逐点到点发 `navigation.goal_arrived`；假本体要照着模拟，
                    // 否则本地联调看不到多航点进度。
                    let total = if kind == 4 {
                        // 巡检的航点在 4024 写入的路径里，5000 只带 path_id
                        let path_id = env
                            .data
                            .get("params")
                            .and_then(|p| p.get("path_id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        guard.paths.get(path_id).copied().unwrap_or(1).max(1) as i64
                    } else {
                        env.data
                            .get("params")
                            .and_then(|p| p.get("goals"))
                            .and_then(Value::as_array)
                            .map(|goals| goals.len().max(1))
                            .unwrap_or(1) as i64
                    };
                    let goal_step = guard.step;
                    let started_at = tokio::time::Instant::now();
                    // 「受理了但不动底盘」模式：巡检停在 `lifecycle=pending`，导航段
                    // 则与健康任务**长得一样**（`lifecycle=running` + `navigating`），
                    // 只是永远不会推进（`ends_at = None`）。
                    let stalled_patrol = kind == 4 && guard.stall_patrol;
                    let stalled_navigation =
                        kind == 2 && guard.stall_navigation != StallNavigation::Normal;
                    let stalled = stalled_patrol || stalled_navigation;
                    let ends_at = if kind == 1 || stalled {
                        None
                    } else {
                        Some(started_at + goal_step * total as u32)
                    };
                    guard.current = Some(MockTask {
                        id: id.clone(),
                        name,
                        task_type,
                        kind,
                        lifecycle: if stalled_patrol { "pending" } else { "running" }.to_string(),
                        stage: if stalled_patrol {
                            "patrol.preparing".to_string()
                        } else {
                            stage.to_string()
                        },
                        progress: 0.0,
                        index: 0,
                        total,
                        event_seq: 1,
                        ends_at,
                        started_at,
                        goal_step,
                    });
                    let _ = tx
                        .send(response(
                            T_TASK_CREATE,
                            msg_id,
                            json!({ "code": 0, "msg": "ok", "task_id": id }),
                        ))
                        .await;
                }
            }
            T_TASK_CANCEL => {
                // 暂停态对 5002 只回回执、不动手（真机 `TK-1208-34`）：回归「按 5009
                // 任务号清理」的阶梯必须靠 5004 / 5006 换一拍状态机才收得掉。
                if guard.ignore_cancel_while_paused
                    && guard
                        .current
                        .as_ref()
                        .is_some_and(|task| task.lifecycle == "paused")
                {
                    let _ = tx.send(ok_ack(T_TASK_CANCEL, msg_id)).await;
                    debug!("假本体: ← 5002 收到（任务暂停中，只回回执不动作）");
                    continue;
                }
                let cancelled = guard.current.take();
                let _ = tx.send(ok_ack(T_TASK_CANCEL, msg_id)).await;
                match cancelled {
                    Some(mut task) if task.kind == 1 => {
                        // 建图取消后真机会回 4001 保存结果，客户端据此拿目录名
                        let dir = format!("mock_map_{}", now_ms());
                        guard.map_dirs.insert(0, dir.clone());
                        task.lifecycle = "cancelled".to_string();
                        task.stage = "mapping.saved".to_string();
                        task.progress = 100.0;
                        let _ = tx
                            .send(notify(
                                T_MAP_SAVED,
                                SRC_ALG,
                                json!({
                                    "code": 0,
                                    "msg": "ok",
                                    "map_path": format!("{MAP_ROOT}/history_map/{dir}"),
                                    "map_name": dir
                                }),
                            ))
                            .await;
                    }
                    Some(mut task) => {
                        task.lifecycle = "cancelled".to_string();
                        task.stage = "navigation.cancelled".to_string();
                        task.ends_at = None;
                        guard.terminals.push_front(task);
                        while guard.terminals.len() > 3 {
                            guard.terminals.pop_back();
                        }
                    }
                    None => {}
                }
            }
            T_TASK_PAUSE => {
                if let Some(task) = guard.current.as_mut() {
                    task.lifecycle = "paused".to_string();
                    task.stage = "navigation.paused".to_string();
                }
                // 现场时序：暂停那一刻平台还是 owner，几秒后官方 App 把控制权抢走。
                // 发一条 `1205` 让客户端把本地「已持有」标记作废（否则下一次
                // `ensure_control` 会以为已经持有，一条 `1204` 都不发）。
                if guard.lose_control_after_pause && !guard.hijacked {
                    guard.hijacked = true;
                    guard.owner = Some(9);
                    guard.ctrl_source = 1;
                    warn!("假本体: 控制权被另一个客户端（client_id=9）抢走");
                    let _ = tx
                        .send(notify(
                            T_TAKE_CONTROL_NOTIFY,
                            SRC_GATEWAY,
                            json!({ "status_code": 0, "client_id": 9, "message": "ok" }),
                        ))
                        .await;
                    let _ = tx
                        .send(notify(
                            T_ROAMER_CONTROL_NOTIFY,
                            SRC_GATEWAY,
                            json!({ "client_id": 9 }),
                        ))
                        .await;
                }
                let _ = tx.send(ok_ack(T_TASK_PAUSE, msg_id)).await;
            }
            T_TASK_RESUME => {
                let step = guard.step;
                let nav_stall = guard.stall_navigation;
                let mut unstalled = false;
                if let Some(task) = guard.current.as_mut() {
                    // `lifecycle=pending` = 「巡检受理了但一直没驱动底盘」（见
                    // [`MockOptions::stall_patrol`]）：恢复才真正起步 —— 现场「点暂停 →
                    // 继续」立刻变绿运动就是这个语义。
                    let was_pending = task.lifecycle == "pending";
                    // 导航段的「受理了但不动」：`lifecycle` 本来就是 running、阶段也是
                    // `navigation.navigating`，只是 `ends_at` 为 None、从来不推进。
                    // 补一次暂停 / 恢复就真的起步（与现场人工操作效果一致）。
                    let nav_never_moved = task.kind == 2
                        && task.ends_at.is_none()
                        && nav_stall == StallNavigation::UntilNudge;
                    task.lifecycle = "running".to_string();
                    task.stage = if was_pending && task.kind == 4 {
                        "patrol.navigating".to_string()
                    } else {
                        "navigation.navigating".to_string()
                    };
                    if was_pending || nav_never_moved {
                        unstalled = true;
                        task.started_at = tokio::time::Instant::now();
                        task.ends_at = Some(task.started_at + task.goal_step * task.total as u32);
                    } else if task.kind != 2 || nav_stall != StallNavigation::Forever {
                        task.ends_at = Some(tokio::time::Instant::now() + step);
                    }
                }
                if unstalled {
                    guard.stall_patrol = false;
                    guard.stall_navigation = StallNavigation::Normal;
                    // 真机现场：补了「暂停 → 继续」之后 5009 的 `ctrl_source` 才变 3
                    // （2026-12-14 `TK-1208-34` 11:16:20.80，`5006` 之后 0.5s）——
                    // 切模式那一发（`1302 cmd=62`）在遥控模式下根本不被采纳。
                    guard.mode = "navigation".to_string();
                    guard.ctrl_source = 3;
                }
                let _ = tx.send(ok_ack(T_TASK_RESUME, msg_id)).await;
            }
            T_RETURN_TO_CHARGE => {
                let id = guard.next_task_id("mock-rc");
                guard.current = Some(MockTask {
                    id: id.clone(),
                    name: "返航充电".to_string(),
                    task_type: "return_to_charge",
                    kind: 3,
                    lifecycle: "running".to_string(),
                    stage: "return_to_charge.navigating".to_string(),
                    progress: 0.0,
                    index: 0,
                    total: 1,
                    event_seq: 1,
                    ends_at: Some(tokio::time::Instant::now() + guard.step),
                    started_at: tokio::time::Instant::now(),
                    goal_step: guard.step,
                });
                let _ = tx
                    .send(response(
                        T_RETURN_TO_CHARGE,
                        msg_id,
                        json!({ "code": 0, "msg": "ok", "task_id": id }),
                    ))
                    .await;
            }
            other => {
                warn!("假本体: 未实现的请求 {other}，回一条 ok 兜底");
                if msg_id.is_some() {
                    let _ = tx.send(ok_ack(other, msg_id)).await;
                }
            }
        }
    }

    info!("假本体: control 断开 client_id={client_id}（{peer}）");
    ticker.abort();
    drop(tx);
    let _ = writer.await;
}

/// bulkdata 通道：首帧 1202 → 回 1203，之后只保持连接
async fn run_bulkdata<S>(ws: tokio_tungstenite::WebSocketStream<S>, peer: String)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let Some(Ok(first)) = stream.next().await else {
        return;
    };
    let Some(text) = first.to_text().ok() else {
        return;
    };
    let Ok(env) = serde_json::from_str::<Envelope>(text) else {
        return;
    };
    if env.head.msg_type != T_BIND_BULKDATA {
        warn!("假本体: bulkdata 首帧不是 1202，而是 {}", env.head.msg_type);
        return;
    }
    debug!("假本体: ← 1202 绑定请求 {}", env.data);
    if sink
        .send(response(
            T_BIND_BULKDATA,
            env.head.msg_id,
            json!({ "code": 0, "msg": "ok", "channel": "bulkdata" }),
        ))
        .await
        .is_err()
    {
        return;
    }
    info!("假本体: bulkdata 已绑定（{peer}）");
    // 真机的 1401/1403/1405/1407 是**可选**推送，这里只保持连接。
    //
    // 也就意味着跑模拟器时任务监控地图上没有「本体规划路径」那条线（全局 1407 /
    // 局部 1405），页面会显示「本体还没上报规划路径」——那是预期行为，不是回归
    // （见 `business/docs/body-planned-path.md`）。要看那条线得接真机。
    while let Some(frame) = stream.next().await {
        if frame.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> MockState {
        MockState::new(
            Duration::from_millis(1500),
            vec![DEFAULT_MAP_DIR.to_string()],
            true,
            MockOptions::default(),
        )
    }

    #[test]
    fn mock_alias_matches_only_dev_values() {
        assert!(is_mock_alias("mock"));
        assert!(is_mock_alias(" MOCK "));
        assert!(!is_mock_alias("192.168.234.234"));
        assert!(!is_mock_alias("sim"));
    }

    #[test]
    fn map_list_uses_body_directory_names() {
        let list = state().map_list();
        let items = list["map_path_list"].as_array().unwrap();
        assert_eq!(
            items[0]["path"],
            json!(format!("{MAP_ROOT}/history_map/{DEFAULT_MAP_DIR}"))
        );
        assert_eq!(items[0]["charge_point_exist"], json!(true));
    }

    #[test]
    fn initial_pose_log_distinguishes_zero_quaternion() {
        // 零四元数 = 「不指定初始位姿」，由 SLAM 读上一份位姿文件做完整重定位
        let zero = json!({
            "position": {"x": 0.0, "y": 0.0, "z": 0.0},
            "orientation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 0.0}
        });
        assert!(describe_initial_pose(Some(&zero)).contains("读上一份位姿文件"));

        // 单位四元数 + 原点是一个**合法位姿**（= 把机器人种在地图原点），不能当成「没给」
        let origin = json!({
            "position": {"x": 0.0, "y": 0.0, "z": 0.0},
            "orientation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}
        });
        assert!(describe_initial_pose(Some(&origin)).contains("显式初始位姿"));
        assert!(describe_initial_pose(None).contains("未带 initial_pose"));
    }

    #[test]
    fn snapshot_reports_localized_and_idle() {
        let mut st = state();
        let frame = st.snapshot();
        assert_eq!(frame["schema_version"], json!(2));
        assert_eq!(frame["robot"]["loc_state"]["status"], json!(100));
        assert_eq!(frame["current_task"], Value::Null);
    }

    #[test]
    fn patrol_task_uses_point_detail_and_stage() {
        let mut st = state();
        st.paths.insert("平台-TK-1".to_string(), 3);
        st.current = Some(MockTask {
            id: "mock-4".to_string(),
            name: "巡检".to_string(),
            task_type: "patrol",
            kind: 4,
            lifecycle: "running".to_string(),
            stage: "patrol.navigating".to_string(),
            progress: 0.0,
            index: 0,
            total: 3,
            event_seq: 1,
            ends_at: Some(tokio::time::Instant::now() + Duration::from_secs(60)),
            // 让 tick 判定「已经过了一个点」：起点回拨 50 ms、每点 1 ms
            started_at: tokio::time::Instant::now() - Duration::from_millis(50),
            goal_step: Duration::from_millis(1),
        });
        st.tick();
        let task = st.current.as_ref().expect("patrol task still running");
        // 巡检到点用 last_arrived_point + patrol.point_arrived（客户端按 0-based +1 推进度）
        assert_eq!(task.stage, "patrol.point_arrived");
        let value = task.to_value();
        assert_eq!(value["detail"]["last_arrived_point"]["index"], json!(3));
        assert_eq!(value["detail"]["last_arrived_point"]["total"], json!(3));
        assert!(value["detail"].get("last_arrived_goal").is_none());
    }

    #[test]
    fn patrol_paths_are_tracked_by_4024() {
        let mut st = state();
        assert!(st.paths.is_empty());
        st.paths.insert("平台-TK-9".to_string(), 4);
        assert_eq!(st.paths.get("平台-TK-9"), Some(&4));
    }

    #[test]
    fn task_finishes_after_step() {
        let mut st = state();
        st.step = Duration::from_millis(0);
        st.current = Some(MockTask {
            id: "mock-1".to_string(),
            name: "前往 航点".to_string(),
            task_type: "navigation",
            kind: 2,
            lifecycle: "running".to_string(),
            stage: "navigation.navigating".to_string(),
            progress: 0.0,
            index: 0,
            total: 1,
            event_seq: 1,
            ends_at: Some(tokio::time::Instant::now()),
            started_at: tokio::time::Instant::now(),
            goal_step: Duration::from_millis(0),
        });
        st.tick();
        assert!(st.current.is_none());
        assert_eq!(st.terminals[0].lifecycle, "success");
        assert_eq!(st.terminals[0].stage, "navigation.completed");
    }

    /// 一段任务带多个 goals 时，假本体要逐个到点（真机发 `navigation.goal_arrived`）。
    #[test]
    fn multi_goal_task_advances_goal_by_goal() {
        let mut st = state();
        st.current = Some(MockTask {
            id: "mock-5".to_string(),
            name: "5 个航点".to_string(),
            task_type: "navigation",
            kind: 2,
            lifecycle: "running".to_string(),
            stage: "navigation.navigating".to_string(),
            progress: 0.0,
            index: 0,
            total: 5,
            event_seq: 1,
            ends_at: Some(tokio::time::Instant::now() + Duration::from_secs(10)),
            started_at: tokio::time::Instant::now() - Duration::from_secs(2),
            goal_step: Duration::from_secs(1),
        });
        st.tick();
        let task = st.current.as_ref().expect("任务还在跑");
        assert_eq!(task.index, 2, "2s / 每点 1s → 已到第 2 点");
        assert_eq!(task.stage, "navigation.goal_arrived");
        assert!(
            (task.progress - 40.0).abs() < 0.01,
            "2/5 = 40%: {}",
            task.progress
        );
        assert!(task.is_running());
    }

    #[test]
    fn responses_pair_on_msg_id() {
        let Message::Text(text) = response(T_MAP_LIST, Some(7), json!({"code": 0})) else {
            panic!("response must be text");
        };
        let env: Envelope = serde_json::from_str(&text).unwrap();
        assert_eq!(env.head.msg_type, T_MAP_LIST_ACK);
        assert_eq!(env.head.msg_id, Some(7));
        assert!(env.is_ok());
    }
}
