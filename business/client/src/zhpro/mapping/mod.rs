//! 地图构建与地图管理。
//!
//! 覆盖：
//! - 5000 `kind=1` 建图任务（`params.map_type` 0 室外 / 2 室内）
//! - 5009 `mapping.preparing|running|saving|success|error` 阶段跟踪
//! - 4035 建图位姿与里程遥测
//! - 4001 建图保存结果（无论成功失败都会推送一次）
//! - 4012/4013 地图列表、4014/4015 目录改名、4016/4017 删除地图
//! - 4018/4019 设置回充点、4036/4037 删除回充点
//! - 4030/4031 载图定位（导航与巡检的前置动作）
//!
//! 地图管理的增删改查与载图定位属于运维能力，不一定被主流程调用，
//! 因此本模块整体允许 dead_code，保留完整接口以便按文档逐条对接。

#![allow(dead_code)]

mod build;
mod locate;
mod manager;
mod util;

pub use build::MappingSaved;
pub use build::MappingSession;
// 下面这几条是「运维能力」接口：主流程不一定调用（见模块文档），
// 导出它们是为了让 `zhpro::mapping::X` 路径保持不变。
#[allow(unused_imports)]
pub use build::MappingTelemetry;
#[allow(unused_imports)]
pub use locate::LOCATE_ACK_WAIT;
pub use locate::LOCATE_SETTLE_GRACE;
pub(crate) use locate::LocateSettle;
pub use locate::is_fatal_locate_error;
pub use locate::latest_loc_status;
pub use locate::load_map;
#[allow(unused_imports)]
pub use locate::load_map_payload;
pub use locate::loc_status_after_mode_switch;
pub use locate::loc_status_fatal;
pub use locate::relocalize;
#[allow(unused_imports)]
pub use locate::robot_time_offset_ms;
pub use locate::wait_body_ready_after_restart;
pub use locate::wait_localized;
#[allow(unused_imports)]
pub use locate::wait_localized_after_load;
pub use locate::wait_locate_ready;
pub use manager::MapManager;
pub use manager::RobotMap;
pub use util::candidate_dir_name;
pub use util::default_map_path;
pub use util::describe_loc_status;
pub use util::loc_status_idle;
pub use util::loc_status_loading;
pub use util::loc_status_ready;
pub use util::to_map_dir_name;

#[cfg(test)]
mod tests;
