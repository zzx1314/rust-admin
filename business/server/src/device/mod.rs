//! 设备接入与任务运行时。
//!
//! - [`gateway`]：设备 WebSocket 网关（注册 / 心跳 / 下发 / 回执）
//! - [`dispatch`]：任务下发载荷组装
//! - [`schedule`]：计划时间窗与到点下发
//! - [`agent_tunnel`]：板端 Agent 隧道（平台 → 设备客户端 → 背包）
//! - [`body_path`]：本体规划路径（1405/1407）与执行期位姿的进程内缓存
//! - [`control_plane`] / [`zentai`]：中台对接（反向控制信道、台账同步）

pub mod agent_tunnel;
pub mod body_path;
pub mod control_plane;
pub mod dispatch;
pub mod gateway;
pub mod schedule;
pub mod zentai;
