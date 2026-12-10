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

mod cancel;
mod code;
mod failure;
mod payload;
mod plan;
mod stall;
mod timeout;
mod watch;

mod runner;

#[cfg(test)]
mod tests;

// 这些是 `zhpro::route::X` 的对外路径：有的只被测试 / 文档 / 运维脚本用，
// 本仓库里看不到调用方，但**不要删**——删了等于悄悄改了模块的 API。
#[allow(unused_imports)]
mod api {
    pub use super::cancel::CLEAR_STEP_WAIT;
    pub use super::cancel::clear_body_task;
    pub use super::cancel::clear_foreign_task_enabled;
    pub(crate) use super::cancel::flush_due_cancels;
    pub use super::cancel::flush_pending_cancels;
    pub use super::cancel::release_nav_capability;
    pub use super::cancel::wait_body_idle;
    pub use super::code::BODY_LINK_LOST;
    pub use super::code::BUSY_BACKOFF;
    pub use super::code::BUSY_RETRIES;
    pub use super::code::CODE_CAPABILITY_BUSY;
    pub use super::code::CODE_TASK_NOT_FOUND;
    pub use super::code::FINAL_POINT_STALL_FAULTS;
    pub use super::code::FINAL_POINT_STALL_WINDOW;
    pub use super::code::IDLE_WAIT;
    pub use super::code::LOCALIZATION_FAULT_CODES;
    pub use super::code::LOCALIZATION_FAULT_WINDOW;
    pub use super::code::LOCALIZATION_LOST_GRACE;
    pub use super::code::MAX_WAIT_TASKS;
    pub use super::code::NAV_MOVED_METERS;
    pub use super::code::NAV_MOVED_PROGRESS;
    pub use super::code::PATROL_EST_SPEED;
    pub use super::code::PATROL_FIXED_OVERHEAD;
    pub use super::code::PATROL_POINT_OVERHEAD;
    pub use super::code::PATROL_TIMEOUT_SLACK;
    pub use super::code::PENDING_TIMEOUT;
    pub use super::code::PLANNING_FAULT_CODES;
    pub use super::code::START_NUDGE_GAP;
    pub use super::code::START_STALL_GRACE;
    pub use super::code::START_STALL_TIMEOUT;
    pub use super::code::TERMINAL_SETTLE;
    pub use super::code::WAIT_TASK_SECONDS;
    pub use super::code::WAYPOINT_STALL_FAULTS;
    pub use super::code::WAYPOINT_STALL_WINDOW;
    pub use super::failure::describe_terminal_failure;
    pub use super::failure::in_patrol_start_stage;
    pub use super::failure::is_cancel_failure;
    pub use super::failure::is_capability_busy;
    pub use super::failure::is_localization_failure;
    pub(crate) use super::failure::is_no_drive_failure;
    pub use super::failure::is_task_not_found;
    pub use super::failure::loc_status_lost;
    pub(crate) use super::payload::add_nav_path_payload;
    pub(crate) use super::payload::modify_nav_path_payload;
    pub(crate) use super::payload::navigation_task_payload;
    pub(crate) use super::payload::patrol_task_payload;
    pub use super::plan::Control;
    pub use super::plan::EndTask;
    pub use super::plan::ExecutionOutcome;
    pub use super::plan::FlightPlan;
    pub use super::plan::Waypoint;
    pub use super::plan::WaypointAction;
    pub(crate) use super::plan::plan_segments;
    pub use super::runner::RouteRunner;
    pub use super::stall::final_point_stall_reason;
    pub use super::stall::waypoint_stall_reason;
    pub use super::timeout::patrol_timeout_secs;
    pub use super::timeout::patrol_timeout_secs_from;
    pub use super::timeout::route_length;
    pub(crate) use super::watch::Recovery;
}

pub use api::*;
