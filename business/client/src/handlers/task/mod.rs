//! 任务下发：按 `task_dispatch` 载荷建图 / 巡检 / 回充。
//!
//! 一条下发固定分四段（[`dispatch`] 里就是这四段，别打乱顺序）：
//!
//! 1. **解析**（[`plans`]）：把 `routeData` 里的 AI / 灯光 / 录像 / 播报 / 拍照 / 测温
//!    动作全部纯解析出来 —— **一个状态都不动**；
//! 2. **门禁**（[`gates`]）：本体连着吗 → 是不是同一条任务重复下发 → 本体还在忙吗 →
//!    `ctrl_source` 抢权 / 急停 / 姿态；被拒的下发绝不能改 `active` / `local_runner`；
//! 3. **上下文**：门禁全过才 `start_task` + 写 `active`（提前写会把正在跑的那一轮
//!    顶掉，5009 不再跟随、平台看门狗判「已下发却没进度」）；
//! 4. **按形态分派**：[`mapping`] 建图 / [`return_charge`] 返航充电 /
//!    [`body_task`] 回充与出桩 / [`route`] 巡检导航（最重的一条，自己再拆）。

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::lights::PointLights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::net::wire::WsMessage;
use crate::task::dispatch::TaskMode;
use crate::task::report::report_progress;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::task::state::clear_active_task_if;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::RouteRunner;
use robodog_device_client::core::config::Config;
use serde_json::Value;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tracing::info;
use tracing::warn;

mod body_task;
mod gates;
mod mapping;
mod plans;
mod return_charge;
mod route;

pub(crate) use gates::BUSY_MARKER;

/// 下发链路共用的一堆依赖。
///
/// 放在一个结构里而不是十几个函数参数：每个子模块只 `deps.xxx` 取自己真正用的那几个
/// （扫描一眼就知道这条分支碰了谁），也不会再触发 `too_many_arguments`。
pub(super) struct Deps<'a> {
    pub(super) config: &'a Config,
    pub(super) out_tx: &'a mpsc::Sender<WsMessage>,
    pub(super) state: &'a Shared<RobotState>,
    pub(super) active: &'a Shared<Option<ActiveTask>>,
    pub(super) local_runner: &'a Shared<Option<Arc<RouteRunner>>>,
    pub(super) local_mapping: &'a Shared<Option<Arc<MappingSession>>>,
    pub(super) ai: &'a Arc<AiPatrol>,
    pub(super) lights: &'a Arc<PointLights>,
    pub(super) recorder: &'a Arc<Recorder>,
    pub(super) speaker: &'a Arc<Speaker>,
    pub(super) photographer: &'a Arc<Photographer>,
    pub(super) thermal: &'a Arc<Thermal>,
}

/// 本条下发的身份与耗时起点
pub(super) struct TaskMeta<'a> {
    /// 业务任务号（`task_dispatch.taskCode`）
    pub(super) code: &'a str,
    pub(super) name: &'a str,
    pub(super) mode: TaskMode,
    /// 现场「点了开始执行、好久才动」的耗时统计起点：每个阶段都拿它算一笔
    pub(super) started: Instant,
    /// 这次下发的编号（`RobotState::next_dispatch_generation`）：
    /// 同一条任务有更新的 `task_dispatch` 到达后，这次下发就「被顶替」了 ——
    /// 不报任何状态、也不发 5000（否则旧那一次的迟到收尾会把新一次盖成异常）
    pub(super) dispatch_gen: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch(
    config: &Config,
    msg: WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    active: &Shared<Option<ActiveTask>>,
    zhpro: &Option<Arc<ZhProClient>>,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
    local_mapping: &Shared<Option<Arc<MappingSession>>>,
    ai: &Arc<AiPatrol>,
    lights: &Arc<PointLights>,
    recorder: &Arc<Recorder>,
    speaker: &Arc<Speaker>,
    photographer: &Arc<Photographer>,
    thermal: &Arc<Thermal>,
    dispatch_gen: u64,
) {
    let task_code = msg.payload["taskCode"].as_str().unwrap_or("").to_string();
    let task_name = msg.payload["taskName"]
        .as_str()
        .unwrap_or("未命名任务")
        .to_string();
    let task_type = msg.payload["taskType"].as_str().unwrap_or("巡检");
    let meta = TaskMeta {
        code: &task_code,
        name: &task_name,
        mode: TaskMode::parse(task_type),
        started: Instant::now(),
        dispatch_gen,
    };
    let payload: &Value = &msg.payload;
    info!(
        "收到任务: [{}] {} 类型={task_type} 模式={:?}",
        meta.code, meta.name, meta.mode
    );
    // 排障最有用的一行：把业务侧下发的整份任务载荷原样打出来（含 routeData.points /
    // map / initialPose）。整条链路的信息默认可见：服务端 `task_dispatch 下发载荷`
    // → 客户端这行 → 客户端的 `5000` 完整帧 → 本体的 `5001` / `5009`。
    // （模拟模式下同样会打，用来核对 map / routeData 是否与平台一致）
    info!("task_dispatch 载荷: {payload}");

    // 同一条任务在排队期间又收到了一次更新的下发：这一条已经落后，直接放过，
    // 一个状态、一个动作都不动（新那一次会拿到 `dispatch_gate` 接着跑）。
    if superseded(state, &meta).await {
        info!(
            "任务 {}：这次下发（#{}）已被同一条任务更新的下发顶替，忽略",
            meta.code, meta.dispatch_gen
        );
        return;
    }

    // ① 先把动作表解析出来（纯解析，不改状态）
    let plans::TaskPlans {
        ai_points,
        ai_legs,
        light_points,
        plan_lights,
        light_night_only,
        light_window,
        start_index,
        record,
        speak,
        photo,
        thermal: thermal_plan,
    } = plans::parse(meta.code, payload);

    let deps = Deps {
        config,
        out_tx,
        state,
        active,
        local_runner,
        local_mapping,
        ai,
        lights,
        recorder,
        speaker,
        photographer,
        thermal,
    };

    let Some(client) = zhpro.clone() else {
        warn!("未连接本体，任务仅记录不执行");
        report_progress(
            out_tx,
            meta.code,
            "异常",
            0,
            Some("未连接机器人本体".to_string()),
            None,
            None,
            None,
        )
        .await;
        return;
    };

    // ② 门禁：本体状态可信 / 重复下发 / 本体还在忙 / 抢权与急停
    gates::wait_body_status(state).await;
    if superseded(state, &meta).await {
        info!(
            "任务 {}：这次下发（#{}）在等待本体状态期间被更新的下发顶替，忽略",
            meta.code, meta.dispatch_gen
        );
        return;
    }

    let running = gates::Running::observe(local_runner, active).await;
    // 同一条任务已经在跑：平台重复下发 → 忽略（不换上下文、不报异常）。
    //
    // 这条任务在平台上本来就是「执行中」，5009 跟随 / AI / 灯光 / 录像 / 播报都挂在
    // 正在跑的那一轮上。以前这里会把上下文整个换成新的、再在下面的 `ctrl_source=3`
    // 门禁处报一次「异常」—— 一条正在跑的任务就这样被翻成异常，还可能触发自动重派
    // （2026-11-27 `TK-1127-22`：同一条任务 17:12 / 17:15 / 17:23 各被下发一次）。
    if running.is_duplicate(meta.code) {
        info!(
            "任务 {} 已在执行中（本体任务 {}），本次重复下发忽略：不换上下文、不报异常",
            meta.code,
            running.nav_task.as_deref().unwrap_or("待建")
        );
        return;
    }
    if let Some(detail) = running
        .busy_detail(&client, state, local_mapping, meta.code)
        .await
    {
        if superseded(state, &meta).await {
            info!(
                "任务 {}：这次下发（#{}）在门禁检查期间被更新的下发顶替，忽略",
                meta.code, meta.dispatch_gen
            );
            return;
        }
        refuse_busy(&deps, &meta, &detail).await;
        return;
    }
    if let Some(reason) = gates::wait_only_ctrl_preempt(state).await {
        if superseded(state, &meta).await {
            info!(
                "任务 {}：这次下发（#{}）在等待控制权回落期间被更新的下发顶替，忽略",
                meta.code, meta.dispatch_gen
            );
            return;
        }
        let note = gates::refusal_note(&reason);
        warn!("任务 {} 拒绝下发: {note}", meta.code);
        report_progress(out_tx, meta.code, "异常", 0, Some(note), None, None, None).await;
        clear_active_task_if(active, state, meta.code).await;
        return;
    }

    // ③ 门禁全部通过，到这里才动上下文（理由见 `plans` 模块文档）
    //
    // 先探一眼板端能不能**同时**识别多个模型：行程里 `hold_at_point` 按它决定
    // 「一个点配了几个 AI 动作要不要把停留翻 N 倍」（新板端不用，老板端要）。
    // 失败只影响停留时长（多等一会儿），不影响任何结论，所以不要等它、也不要报错。
    let _ = ai.refresh_parallel().await;
    recorder.start_task(meta.code, record).await;
    speaker.start_task(meta.code, speak).await;
    photographer.start_task(meta.code, photo).await;
    thermal.start_task(meta.code, thermal_plan).await;
    *active.lock().await = Some(ActiveTask {
        task_code: task_code.clone(),
        task_name: task_name.clone(),
        nav_task_id: None,
        stage: None,
        point_index: None,
        start_index,
        ai_points,
        ai_legs,
        light_points,
        light_night_only,
        plan_lights,
        light_window,
        // 下发形态由 `RouteRunner::set_mode` / `mark_active_nav` 在发 5000 前写
        nav_mode: false,
        nav_offset: 0,
        nav_total: 0,
        nav_final_segment: false,
        nav_return_trip: false,
        // 还没起步，谈不上「停在航点上」（导航段到点后由 runner 置 true）
        holding_point: false,
        // 本机自动补「暂停 → 继续」的时刻：起步卡住的看门狗写，pump 据此不报「已暂停」
        nudging_since: None,
        ai_parallel: false,
    });
    state.lock().await.current_task = Some(task_name.clone());
    // 新任务开始：清掉上一轮同 taskCode 的「已请求 / 已收尾」痕迹，否则计划灯不亮
    lights.start_task(meta.code).await;

    // ④ 按形态分派
    match meta.mode {
        TaskMode::Mapping => mapping::run(&deps, &client, &meta).await,
        TaskMode::ReturnToCharge => return_charge::run(&deps, &client, payload, &meta).await,
        TaskMode::Recharge | TaskMode::Undock => body_task::run(&deps, &client, &meta).await,
        TaskMode::Route => route::run(&deps, &client, payload, &meta).await,
    }
}

/// 这次下发是不是已经被同一条任务更新的 `task_dispatch` 顶替了
pub(super) async fn superseded(state: &Shared<RobotState>, meta: &TaskMeta<'_>) -> bool {
    state
        .lock()
        .await
        .dispatch_is_superseded(meta.code, meta.dispatch_gen)
}

/// ③ 本体还在忙：按 [`BUSY_MARKER`] 的文案拒单。
///
/// 文案带 [`BUSY_MARKER`]，平台据此不当成航点异常去自动重派：这不是这条任务的错，
/// 重派只会在上一轮身上再撞一次。
async fn refuse_busy(deps: &Deps<'_>, meta: &TaskMeta<'_>, detail: &str) {
    warn!("任务 {} 拒绝下发: {BUSY_MARKER}（{detail}）", meta.code);
    report_progress(
        deps.out_tx,
        meta.code,
        "异常",
        0,
        Some(format!(
            "{BUSY_MARKER}（{detail}）：本条未下发给本体。\
             等上一轮结束 / 取消后再重新下发，不要重复点「开始执行」"
        )),
        None,
        None,
        None,
    )
    .await;
    // 只清「自己这条」的占位：`active` 里可能是**正在跑的另一条任务**，
    // 无条件 `*active = None` 会让它失去 5009 跟随（进度停报 → 看门狗再判异常）
    clear_active_task_if(deps.active, deps.state, meta.code).await;
}
