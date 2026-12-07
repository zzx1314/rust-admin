//! 本体推送泵：5009/1315/4001 等帧的分发与状态帧处理。
//!
//! [`spawn_zhpro_pump`] 只做两件事：把运行期句柄收进一个 [`Pump`]，然后
//! `tokio::spawn(pump.run())`。每类帧的处理各占一个文件，方法名就是帧的含义：
//!
//! | 帧 | 文件 |
//! |------|------|
//! | `5009` 任务状态 | [`task_status`] |
//! | `1315` 本体状态 / `1207` 模块可用性 | [`robot_status`] |
//! | `1401` 位姿 / `1405`·`1407` 规划路径 | [`pose`] |
//! | `4001` 建图收尾 | [`map_saved`] |
//! | `4021` 故障 / `1317` 故障状态 / `5019` 充电结果 | [`faults`] |
//! | `5009` 快照翻译（进度 / 动作收口） | [`status_frame`] |
//!
//! 为什么要有 [`Pump`] 这个结构体：每帧之间要留着的那些东西（事件去重窗口、上一条
//! 定位状态、上一份任务快照、规划路径的节流与去重、5009 进度的上报节流）以前是
//! `tokio::spawn` 里 500 行的局部变量 —— 想按帧类型拆开就只能把它们一路当参数传。

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::lights::PointLights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::net::wire::WsMessage;
use crate::task::body_path::BodyPathReporter;
use crate::task::report::EventDedup;
use crate::task::report::ProgressReporter;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::status::TaskMonitor;
use crate::zhpro::teleop::SharedTeleop;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::sync::mpsc;

use crate::zhpro::protocol::*;
use robodog_device_client::core::config::Config;
use std::time::Duration;

mod faults;
mod map_saved;
mod pose;
mod robot_status;
#[cfg(test)]
mod snapshot_record_tests;
mod status_frame;
mod task_status;
#[cfg(test)]
mod tests;

pub(crate) struct Pump {
    // ── 运行期句柄（与 `spawn_zhpro_pump` 的入参一一对应）──
    client: Arc<ZhProClient>,
    out_tx: mpsc::Sender<WsMessage>,
    state: Shared<RobotState>,
    active: Shared<Option<ActiveTask>>,
    monitor: Arc<Mutex<TaskMonitor>>,
    local_mapping: Shared<Option<Arc<MappingSession>>>,
    teleop: SharedTeleop,
    config: Arc<Config>,
    ai: Arc<AiPatrol>,
    lights: Arc<PointLights>,
    recorder: Arc<Recorder>,
    speaker: Arc<Speaker>,
    photographer: Arc<Photographer>,
    thermal: Arc<Thermal>,

    // ── 帧之间要留着的东西 ──
    /// 4021 / 1317 / 5019 的去重窗口（同一条故障每 5s 重推一次）
    dedup: Arc<Mutex<EventDedup>>,
    /// 只在任务快照的 lifecycle/stage/error 变化时打一条，避免 5009 500ms 心跳刷屏
    last_task_log: Option<String>,
    /// 定位状态时间线：同样只在变化时打一条
    last_loc_status: Option<i64>,
    /// 5009 驱动的任务进度（本体任务 / 返充出桩）：自己一套去重窗口，
    /// 不能真按 500ms 原样上报，也不能傻到一帧不漏地刷日志
    progress_reporter: ProgressReporter,
    /// 本体规划路径（1405/1407）+ 执行期位姿（1401，1Hz）：节流 / 去重都在里面，
    /// 见 `task/body_path.rs`（监控地图上那条「本体打算怎么走」的线）
    body_path: BodyPathReporter,
}

/// 规划路径的「补发 / 保活」节拍（1Hz，与客户端的节流窗口同量级）。
///
/// 1405 / 1407 是**事件驱动**推送（协议 §2.2.2.4：只在「规划更新时」发），一条规划
/// 可能整段都不变；平台侧 60 s 没更新就不再返回，地图上那条线会凭空消失。
/// 见 `task/body_path.rs::BodyPathReporter::tick`。
const PATH_TICK: Duration = Duration::from_secs(1);

impl Pump {
    /// 收帧 → 按帧类型分发。每个分支只碰自己那一类帧，没有交叉状态。
    async fn run(mut self) {
        let mut rx = self.client.subscribe();
        let mut ticker = tokio::time::interval(PATH_TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                received = rx.recv() => {
                    let Ok(env) = received else { break };
                    match env.head.msg_type {
                        T_TASK_STATUS => self.on_task_status(&env).await,
                        T_ROBOT_STATUS => self.on_robot_status(&env).await,
                        T_MODULE_NOTIFY => self.on_module_notify(&env).await,
                        T_CURRENT_POSE => self.on_pose(&env).await,
                        T_GLOBAL_PATH | T_LOCAL_PATH => self.on_path(&env).await,
                        T_MAP_SAVED => self.on_map_saved(&env).await,
                        T_FAULT_CODE => self.on_faults(&env).await,
                        T_FAULT_STATUS => self.on_fault_status(&env).await,
                        T_CHARGE_RESULT => self.on_charge_result(&env).await,
                        _ => {}
                    }
                }
                _ = ticker.tick() => self.keepalive_paths().await,
            }
        }
    }
}

/// 本体推送处理：5009 状态、1315 本体状态、1401 位姿、1405/1407 规划路径、
/// 4001 建图收尾、4021 故障
///
/// 参数都是运行期共享句柄（含 `teleop`：控制权丢失时要在同一处复位接管态）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_zhpro_pump(
    client: Arc<ZhProClient>,
    out_tx: mpsc::Sender<WsMessage>,
    state: Shared<RobotState>,
    active: Shared<Option<ActiveTask>>,
    monitor: Arc<Mutex<TaskMonitor>>,
    local_mapping: Shared<Option<Arc<MappingSession>>>,
    teleop: SharedTeleop,
    config: Arc<Config>,
    ai: Arc<AiPatrol>,
    lights: Arc<PointLights>,
    recorder: Arc<Recorder>,
    speaker: Arc<Speaker>,
    photographer: Arc<Photographer>,
    thermal: Arc<Thermal>,
) -> tokio::task::JoinHandle<()> {
    let pump = Pump {
        client,
        out_tx,
        state,
        active,
        monitor,
        local_mapping,
        teleop,
        config,
        ai,
        lights,
        recorder,
        speaker,
        photographer,
        thermal,
        dedup: Arc::new(Mutex::new(EventDedup::default())),
        last_task_log: None,
        last_loc_status: None,
        progress_reporter: ProgressReporter::default(),
        body_path: BodyPathReporter::default(),
    };
    tokio::spawn(pump.run())
}
