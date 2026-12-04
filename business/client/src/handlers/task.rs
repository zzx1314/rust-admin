//! 任务下发：按 `task_dispatch` 载荷建图 / 巡检 / 回充。

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::ai_patrol::parse_ai_legs;
use crate::actions::ai_patrol::parse_ai_points;
use crate::actions::lights;
use crate::actions::photo::Photographer;
use crate::actions::photo::parse_photo_plan;
use crate::actions::record::{Recorder, parse_record_plan};
use crate::actions::speak::Speaker;
use crate::actions::speak::parse_speak_plan;
use crate::actions::thermal::{Thermal, parse_thermal_plan};
use crate::body::locate::LOCATE_ATTEMPTS;
use crate::body::locate::ensure_localized;
use crate::body::locate::parse_initial_pose;
use crate::maps::clear_local_runner;
use crate::maps::is_current_runner;
use crate::net::wire::WsMessage;
use crate::task::dispatch;
use crate::task::report::report_abnormal;
use crate::task::report::report_progress;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::task::state::bind_nav_task;
use crate::task::state::clear_active_task;
use crate::task::state::clear_active_task_if;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MapManager;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::Control;
use crate::zhpro::route::RouteRunner;
use dispatch::TaskMode;
use dispatch::parse_flight_plan;
use dispatch::parse_map_binding;
use lights::PointLights;
use lights::parse_light_points;
use robodog_device_client::core::config::Config;
use robodog_device_client::core::config::RoadNetworkMode;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::error;
use tracing::info;
use tracing::warn;

use crate::zhpro::protocol::*;

/// `ctrl_source = 3` 的等待窗口与轮询步长（见 [`wait_only_ctrl_preempt`]）
const CTRL_PREEMPT_GRACE: Duration = Duration::from_secs(5);
const CTRL_PREEMPT_GRACE_STEP: Duration = Duration::from_millis(500);

/// 巡检下发前等一帧**可信**电量的窗口与步长（1315 是 1Hz，通常 1~2 帧就恢复）
const BATTERY_GRACE: Duration = Duration::from_secs(5);
const BATTERY_GRACE_STEP: Duration = Duration::from_millis(500);

/// 只为了日志好看：数一数航点灯 / 航段灯各有多少个（同一份 `light_points` 里的两种 scope）
fn count_light_scope(points: &[lights::LightPoint], scope: lights::LightScope) -> usize {
    points.iter().filter(|point| point.scope == scope).count()
}

/// 「本体还在执行上一轮任务」时上报给平台的文案前缀。
///
/// 服务端 `domain::waypoint::is_untouchable_failure` 认这个词：命中就**不按航点异常
/// 策略自动重派**——这条任务根本没下发，重派只会在上一轮身上再撞一次。
///
/// 下发门禁（本模块）与「段内 5000 一直回 13897、重试预算用完」
/// （`zhpro::route::capability_busy_give_up`）两处都要带：后者以前只写
/// 「本体上仍有未结束的任务」，平台认不出，把这次**下发级**失败当成第一点的作业失败，
/// 套了那个点的「跳过继续」——2026-12-04 10:48 `TK-1203-29` 就是这么把 P1（停车点，
/// 带 AI / 播报 / 测温）整点跳过的。
pub(crate) const BUSY_MARKER: &str = "本体正在执行上一轮任务";

/// 平台重复下发同一条任务的判定（见 `dispatch` 里的 ② 段）。
///
/// 「已经在跑」必须同时成立：`active` 里就是这条任务 + 本地 runner 还在槽位里。
/// 只比任务号会把「上一轮刚收尾、槽位还没清」当重复；只比槽位会把「另一条任务的
/// runner」当成本条。
fn is_duplicate_dispatch(
    running_code: Option<&str>,
    has_running_runner: bool,
    task_code: &str,
) -> bool {
    has_running_runner && running_code == Some(task_code)
}

/// 门禁拒单时给平台的文案。
///
/// 门禁原文是给**遥控页签**写的（「确认外部控制已断开后可点『强制接管』只放行摇杆」），
/// 但任务下发这条路没有 force 通道：服务端 `device::dispatch::device_block_reason` 与
/// 这里的 `motion_block_reason` 都只看 `ctrl_source`。照着点只会白折腾，所以补一句说清。
fn refusal_note(reason: &str) -> String {
    if reason.contains("强制接管") {
        format!(
            "{reason}。注意：「强制接管」只放行摇杆，不会让任务下发通过门禁；本条未下发给本体。"
        )
    } else {
        format!("{reason}。本条未下发给本体。")
    }
}

/// 「本体上那条任务是什么」：写进拒单文案 / 日志的那一截
///
/// 现场 2026-12-03：日志里只有一句「本体正在执行上一轮任务」，而本体上挂的其实是
/// **一条已删计划**的任务（`拒圾溢出…`）——没任务名和任务号就只能去抓 5009 全帧。
fn describe_busy_task(busy: Option<&(String, String)>) -> String {
    match busy {
        Some((id, name)) if !name.trim().is_empty() => format!("（{name} · {id}）"),
        Some((id, _)) => format!("（{id}）"),
        None => String::new(),
    }
}

/// 本体上挂着一条**孤儿任务**：本地没有任何执行上下文，但它占着导航能力。
/// 能确定是我们自己留下的就先发 `5002` 收尾，返回收尾后本体是否已空闲。
///
/// 只补发**登记簿里的那几条**（[`crate::body::orphan`]）：那些任务号是客户端自己起的，
/// 取消它们绝不会误伤「有人正在 APP 上跑的任务」。所以这里**不拿 5009 里的任务号去发
/// 5002**，只把它写进日志与拒单文案，让人一眼看出该去取消谁。
///
/// 为什么需要这一步：链路**没断**也会丢 5002（本体对暂停中的任务不回 `5003`），
/// 那条任务就一直挂在那。以前只能等人工去点取消，而现场看到的是“点了开始执行没用、
/// 一直报本体在忙”（`TK-1203-30` 连点五次全被拒、还把熔断计数刷满了）。
async fn clear_orphan_body_task(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    task_code: &str,
    busy_task: Option<&(String, String)>,
) -> bool {
    let pending = crate::body::orphan::len().await;
    if pending == 0 {
        return false;
    }
    info!(
        "任务 {task_code} 下发前发现本体上残留任务{}（登记簿 {pending} 条待补发 5002）：先补发取消再继续",
        describe_busy_task(busy_task)
    );
    crate::zhpro::route::flush_pending_cancels(client, crate::zhpro::route::IDLE_WAIT).await;
    let guard = state.lock().await;
    guard.status_fresh() && guard.body_idle
}

/// `ctrl_source = 3` 常常只是「上一轮本体任务刚结束、导航能力还没交回来」的瞬时状态：
/// 官方 App 里任务被本体接手后也会报 `3`（见 `deploy/robodog-body.md` §7.5），
/// 而平台台账（心跳 10s 一次）可能还停在上一次的 `1/2`，于是「平台已经派单、
/// 客户端当场拒单」——现场看到的就是「任务下发后狗永远不进任务状态」。
///
/// 所以这里给一个短窗口（[`CTRL_PREEMPT_GRACE`]）等它回落，其余门禁照旧即时拒绝。
/// 真的被物理遥控器占着时也只是晚几秒拒，不会在 `ctrl_source=3` 期间下发任何东西。
async fn wait_only_ctrl_preempt(state: &Shared<RobotState>) -> Option<String> {
    let mut block = state.lock().await.motion_block_reason(true);
    block.as_ref()?;
    let only_ctrl_preempt = |guard: &RobotState| {
        guard.ctrl_source == Some(3) && guard.motion_block_reason_with(true, true).is_none()
    };
    let started = std::time::Instant::now();
    while started.elapsed() < CTRL_PREEMPT_GRACE {
        if !only_ctrl_preempt(&*state.lock().await) {
            break;
        }
        tokio::time::sleep(CTRL_PREEMPT_GRACE_STEP).await;
        block = state.lock().await.motion_block_reason(true);
        if block.is_none() {
            info!("ctrl_source 已回落，任务继续下发");
            return None;
        }
    }
    block
}

/// 等一帧**可信**电量（`RobotState::battery_fresh`），最多 [`BATTERY_GRACE`]。
///
/// 巡检低电守卫只认可信读数：本体重连后的第一帧 1315 常常带 `power1 = power2 = 0`
/// （BMS / 算法节点还没出数，`ctrl_source` 同时是 0）。现场 2026-11-27 18:10 就是
/// 这一帧让平台落了「电量 0%」假告警；同一窗口内派单还会被低电守卫直接拒掉，
/// 任务 `0/N（100%）` 异常。这里先等几秒等它恢复正常；仍拿不到就返回 `None`，
/// 由 `RouteRunner` 跳过低电守卫、交给本体 `min_recharge_battery` 兜底。
async fn wait_for_battery(state: &Shared<RobotState>) -> Option<i64> {
    let started = std::time::Instant::now();
    loop {
        {
            let guard = state.lock().await;
            if guard.battery_fresh() {
                return Some(guard.battery_min);
            }
        }
        if started.elapsed() >= BATTERY_GRACE {
            break;
        }
        tokio::time::sleep(BATTERY_GRACE_STEP).await;
    }
    let guard = state.lock().await;
    warn!(
        "巡检下发前 {}s 内没拿到可信电量（当前 {}% / 可用 {}%，known={}）：\
         跳过低电守卫，由本体 min_recharge_battery 兜底",
        BATTERY_GRACE.as_secs(),
        guard.battery,
        guard.battery_min,
        guard.battery_known
    );
    None
}

/// 下发途中收到取消：不再往下发 5000，按「任务已取消」收口。
///
/// 下发是后台任务（`handlers::dispatch_gate`），取消消息不会排队等它跑完，所以这一段
/// 的取消必须自己接住（`RobotState::cancel_while_dispatching`）—— 否则现场点取消后
/// 狗照样把这一轮跑起来，平台却已经显示异常。
async fn abort_cancelled_dispatch(
    task_code: &str,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    active: &Shared<Option<ActiveTask>>,
) {
    info!("任务 {task_code}：下发途中收到取消，不再下发 5000（本轮未下发给本体）");
    report_progress(
        out_tx,
        task_code,
        "异常",
        0,
        Some("任务已取消（下发途中收到，尚未下发给本体）".to_string()),
        None,
        None,
        None,
    )
    .await;
    clear_active_task_if(active, state, task_code).await;
    state.lock().await.finish_dispatch(task_code);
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
) {
    let task_code = msg.payload["taskCode"].as_str().unwrap_or("").to_string();
    let task_name = msg.payload["taskName"]
        .as_str()
        .unwrap_or("未命名任务")
        .to_string();
    let task_type = msg.payload["taskType"].as_str().unwrap_or("巡检");
    let mode = TaskMode::parse(task_type);
    // 现场「点了开始执行、好久才动」的耗时统计起点：后面每个阶段都拿它算一笔
    let dispatch_started = std::time::Instant::now();
    info!("收到任务: [{task_code}] {task_name} 类型={task_type} 模式={mode:?}");
    // 排障最有用的一行：把业务侧下发的整份任务载荷原样打出来（含 routeData.points /
    // map / initialPose）。整条链路的信息默认可见：服务端 `task_dispatch 下发载荷`
    // → 客户端这行 → 客户端的 `5000` 完整帧 → 本体的 `5001` / `5009`。
    // （模拟模式下同样会打，用来核对 map / routeData 是否与平台一致）
    info!("task_dispatch 载荷: {}", msg.payload);

    // 本条路线里带「AI 识别」动作的航点：到点由 5009 的 detail_index 查表触发
    let ai_points = parse_ai_points(&msg.payload["routeData"]);
    if !ai_points.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个 AI 识别航点: {:?}",
            ai_points.len(),
            ai_points
                .iter()
                .map(|point| (point.index, point.name.as_str()))
                .collect::<Vec<_>>()
        );
    }
    // 航段「AI 识别」：起步（离开起点航点）开窗、到达下一个航点 / 终态收口。
    // 与航点 AI 同一套字段（场景 / 类别 / 阈值 / 数量核对），只是时机跟着「这一段」走。
    let ai_legs = parse_ai_legs(&msg.payload["routeData"]);
    if !ai_legs.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个 AI 识别航段: {:?}",
            ai_legs.len(),
            ai_legs
                .iter()
                .map(|leg| (leg.index, leg.name.as_str()))
                .collect::<Vec<_>>()
        );
    }
    // 灯光（与 AI 动作分开：有点只开灯不识别）+ 计划级「自动开灯 / 仅夜间」。
    // 同一份列表里有航点灯（scope=Point，离开航点关）和航段灯（scope=Leg，亮完整段），
    // 用起点航点下标索引，详见 `lights::parse_light_points`。
    let light_points = parse_light_points(&msg.payload["routeData"]);
    // 计划级自动开灯：配了就**以计划为准**。航点 / 航段动作里的开灯、关灯全不生效
    // （现场要的是「整个计划期间灯亮着」，不是每个点翻一遍），夜间限制仍交给板端。
    let plan_fill = msg.payload["lightFill"].as_bool().unwrap_or(false);
    let plan_led = msg.payload["lightLed"].as_bool().unwrap_or(false);
    let plan_lights = (plan_fill || plan_led).then_some(lights::LightPoint {
        index: lights::PLAN_LIGHT_INDEX,
        scope: lights::LightScope::Point,
        fill: plan_fill,
        led: plan_led,
    });
    if let Some(plan) = plan_lights.as_ref() {
        info!(
            "任务 {task_code} 计划级自动开灯（补光={} LED={}）：以计划为准，航点 / 航段动作里的 \
             开灯 / 关灯不生效（{} 个灯光航点 + {} 个灯光航段被忽略）",
            plan.fill,
            plan.led,
            count_light_scope(&light_points, lights::LightScope::Point),
            count_light_scope(&light_points, lights::LightScope::Leg)
        );
    } else if !light_points.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个灯光航点，{} 个灯光航段: {:?}",
            count_light_scope(&light_points, lights::LightScope::Point),
            count_light_scope(&light_points, lights::LightScope::Leg),
            light_points
                .iter()
                .map(|point| (point.scope.label(), point.index, point.fill, point.led))
                .collect::<Vec<_>>()
        );
    }
    // 老平台不发 `lightNightOnly`：按「到点就开」跑（历史行为=不开灯）
    let light_night_only = msg.payload["lightNightOnly"].as_bool().unwrap_or(false);
    // 计划里自定义的夜间时段（HH:MM）：只搬运给板端判夜，客户端不自己算
    let light_window = lights::NightWindow::from_payload(&msg.payload);
    if let Some(window) = light_window.as_ref() {
        info!(
            "任务 {task_code} 夜间时段：{}-{}（板端按板子本地时间判定）",
            window.start, window.end
        );
    }
    // 断点续跑起点（0 基）：业务平台「从断点继续」时下发 `startIndex`，本轮本体路径里
    // 只有这之后的航点。5009 的 `detail_index` 是本轮下标，后面所有按航点下标查表的地方
    // （AI / 灯光 / 录像 / 播报 / 拍照）与上报平台的 `waypointIndex` 都要加回这个偏移。
    let start_index = msg.payload["startIndex"].as_i64().unwrap_or(0).max(0);
    if start_index > 0 {
        info!(
            "任务 {task_code} 断点续跑：从 P{} 开始，前 {start_index} 个航点不再执行",
            start_index + 1
        );
    }
    // 航点 / 航段「录像采集」：与 AI / 灯光同源（路线动作），
    // 但起停时机在 5009 上（航点：到点 / 离开；航段：起步 / 下一个航点；终态兜底），
    // 见 `record` 模块。
    let record_plan = parse_record_plan(&msg.payload["routeData"]);
    if !record_plan.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个录像航点，{} 段录像航段",
            record_plan.points.len(),
            record_plan.legs.len()
        );
    }
    // 下面这些 `parse_*` 都是**纯解析**（不改任何状态）：真正的 `start_task` / `active`
    // 赋值统一放在门禁之后（见下方 ④ 段）—— 排在门禁前面的话，被拒掉的那次下发会先把
    // **正在跑的那一轮**的上下文（含 `nav_task_id`）整个换掉，5009 从此不再跟随它、进度
    // 定时器停报，平台看门狗再判一次「异常」（现场看到的就是「报了异常，狗还在跑」）。
    //
    // 航点「语音播报」+ 航段「语音播报」：与 AI / 灯光 / 录像同源（路线动作），
    // 起停时机同样在 5009 上（到点 / 离开 / 终态），见 `speak` 模块。
    let speak_plan = parse_speak_plan(&msg.payload["routeData"]);
    if !speak_plan.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个播报航点，{} 个播报航段",
            speak_plan.points.len(),
            speak_plan.legs.len()
        );
    }
    // 航点「可见光拍照」：到点由客户端调板端 Agent 抓 JPEG，任务终态回传平台。
    let photo_plan = parse_photo_plan(&msg.payload["routeData"]);
    if !photo_plan.is_empty() {
        info!("任务 {task_code} 含 {} 个拍照航点", photo_plan.points.len());
    }
    // 航点「红外测温」：到点由客户端读板端热成像模组（`thermal` 模块），
    // 超阈值上报平台告警；模组不在线只记日志，不影响巡检。
    let thermal_plan = parse_thermal_plan(&msg.payload["routeData"]);
    if !thermal_plan.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个测温航点",
            thermal_plan.points.len()
        );
    }
    let Some(client) = zhpro.clone() else {
        warn!("未连接本体，任务仅记录不执行");
        report_progress(
            out_tx,
            &task_code,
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

    // 官方 App 在 sdk_node 未就绪 / 急停未解除 / 控制权被外部抢占 /
    // 未站立时不会创建任务；这里在发 5000 之前统一拦掉，避免
    // “5000 受理但本体不执行，最后等 600s 超时”。
    //
    // 客户端刚启动/刚重连时，平台会立刻补发 pending 任务，而第一条
    // 1315 可能还没到；先等最多 3s，避免把“初始化中”误判成“离线”。
    if !state.lock().await.body_status_fresh() {
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if state.lock().await.body_status_fresh() {
                break;
            }
        }
    }
    // ② 同一条任务已经在跑：平台重复下发 → 忽略（不换上下文、不报异常）。
    //
    // 这条任务在平台上本来就是「执行中」，5009 跟随 / AI / 灯光 / 录像 / 播报都挂在
    // 正在跑的那一轮上。以前这里会把上下文整个换成新的、再在下面的 `ctrl_source=3`
    // 门禁处报一次「异常」—— 一条正在跑的任务就这样被翻成异常，还可能触发自动重派
    // （2026-11-27 `TK-1127-22`：同一条任务 17:12 / 17:15 / 17:23 各被下发一次）。
    let (has_running_runner, running_nav_task) = match local_runner.lock().await.clone() {
        Some(runner) => (true, runner.current_nav_task().await),
        None => (false, None),
    };
    let running_code = active
        .lock()
        .await
        .as_ref()
        .map(|task| task.task_code.clone());
    if is_duplicate_dispatch(running_code.as_deref(), has_running_runner, &task_code) {
        info!(
            "任务 {task_code} 已在执行中（本体任务 {}），本次重复下发忽略：不换上下文、不报异常",
            running_nav_task.as_deref().unwrap_or("待建")
        );
        return;
    }

    // ③ 本体还在忙（上一轮任务占着导航能力）：现在下发一定会被拒。
    //
    // 这时的 `ctrl_source=3` 是**我们自己那条任务**造成的（本体接手导航能力后就会报 3，
    // 官方 App 也一样，见 `deploy/robodog-body.md` §7.5），既不是抢权也不是残留任务 ——
    // 所以文案写「等上一轮结束」，并且**不能**让人去点「强制接管」（只放行摇杆，任务
    // 下发这条路没有 force 通道）。文案带 [`BUSY_MARKER`]，平台据此不当成航点异常
    // 去自动重派：这不是这条任务的错，重派只会在上一轮身上再撞一次。
    let (body_idle, status_fresh, busy_task) = {
        let guard = state.lock().await;
        (
            guard.body_idle,
            guard.status_fresh(),
            guard.busy_body_task(),
        )
    };
    // ③-a 本体上挂着一条**孤儿任务**：本地既没有 runner 也没有 `active` 上下文
    //（计划被删 / 上一轮 5002 没送达 / 客户端重启过）。它占着导航能力，不先收掉的话
    // 下面那条门禁会把每一次下发都拒掉。能确定是我们自己留下的才动手，判定见
    // [`clear_orphan_body_task`]。
    let orphan_busy = status_fresh
        && !body_idle
        && running_nav_task.is_none()
        && running_code.is_none()
        && local_mapping.lock().await.is_none();
    let body_idle = if orphan_busy {
        clear_orphan_body_task(&client, state, &task_code, busy_task.as_ref()).await
    } else {
        body_idle
    };
    if running_nav_task.is_some() || (status_fresh && !body_idle) {
        let detail = if running_nav_task.is_some() {
            "本地仍有正在执行的本体任务".to_string()
        } else {
            format!(
                "5009 显示本体 task_state 非 idle{}",
                describe_busy_task(busy_task.as_ref())
            )
        };
        warn!("任务 {task_code} 拒绝下发: {BUSY_MARKER}（{detail}）");
        report_progress(
            out_tx,
            &task_code,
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
        clear_active_task_if(active, state, &task_code).await;
        return;
    }

    let task_block = wait_only_ctrl_preempt(state).await;
    if let Some(reason) = task_block {
        let note = refusal_note(&reason);
        warn!("任务 {task_code} 拒绝下发: {note}");
        report_progress(out_tx, &task_code, "异常", 0, Some(note), None, None, None).await;
        clear_active_task_if(active, state, &task_code).await;
        return;
    }

    // ④ 门禁全部通过，到这里才动上下文（理由见上面解析区那段 ⚠️）。
    recorder.start_task(&task_code, record_plan).await;
    speaker.start_task(&task_code, speak_plan).await;
    photographer.start_task(&task_code, photo_plan).await;
    thermal.start_task(&task_code, thermal_plan).await;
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
    });
    state.lock().await.current_task = Some(task_name.clone());
    // 新任务开始：清掉上一轮同 taskCode 的「已请求 / 已收尾」痕迹，否则计划灯不亮
    lights.start_task(&task_code).await;

    match mode {
        TaskMode::Mapping => {
            let session = Arc::new(MappingSession::new(client.clone()));
            *local_mapping.lock().await = Some(session.clone());
            let kind = match config.map_kind.as_str() {
                "indoor" => crate::zhpro::protocol::MappingType::Indoor,
                _ => crate::zhpro::protocol::MappingType::Outdoor,
            };
            match session.start(&task_name, kind).await {
                Ok(task_id) => {
                    report_progress(
                        out_tx,
                        &task_code,
                        "执行中",
                        0,
                        Some("建图任务已下发".to_string()),
                        Some("mapping.preparing".to_string()),
                        Some(task_id),
                        None,
                    )
                    .await;
                }
                Err(e) => {
                    error!("建图任务下发失败: {e}");
                    report_progress(
                        out_tx,
                        &task_code,
                        "异常",
                        0,
                        Some(format!("建图任务下发失败: {e}")),
                        None,
                        None,
                        None,
                    )
                    .await;
                    // 建图没起来：别留着「正在建图」的占位，否则进度定时器会拿它刷假状态
                    *local_mapping.lock().await = None;
                    clear_active_task(active, state).await;
                }
            }
        }

        TaskMode::ReturnToCharge => {
            let binding = parse_map_binding(&msg.payload);
            // 5014 的 `map_id` 是本体目录名（4013 `path` 最后一段），不是业务 ID
            let manager = MapManager::new(client.clone());
            let robot_map = match manager
                .resolve(&[&binding.map_dir, &binding.map_path, &binding.map_id])
                .await
            {
                Ok(map) => map,
                Err(e) => {
                    warn!("任务 {task_code} 的地图不在本体上，拒绝返充: {e}");
                    report_progress(out_tx, &task_code, "异常", 0, Some(e), None, None, None).await;
                    clear_active_task(active, state).await;
                    return;
                }
            };
            match client
                .call(T_RETURN_TO_CHARGE, json!({ "map_id": robot_map.map_id }))
                .await
            {
                Ok(data) => {
                    let robot_task = data
                        .get("task_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Some(a) = active.lock().await.as_mut() {
                        a.nav_task_id = robot_task.clone();
                    }
                    report_progress(
                        out_tx,
                        &task_code,
                        "执行中",
                        0,
                        Some("返回充电点任务已受理".to_string()),
                        Some("return_to_charge.preparing".to_string()),
                        robot_task,
                        None,
                    )
                    .await;
                }
                Err(e) => {
                    report_progress(
                        out_tx,
                        &task_code,
                        "异常",
                        0,
                        Some(format!("返回充电点失败: {e}")),
                        None,
                        None,
                        None,
                    )
                    .await;
                }
            }
        }

        TaskMode::Recharge | TaskMode::Undock => {
            let kind = if mode == TaskMode::Recharge {
                TaskKind::Recharge
            } else {
                TaskKind::Undock
            };
            let data = json!({
                "kind": kind.code(),
                "name": task_name,
                "schedule": 0,
                "execute_at": now_ms().to_string(),
                "priority": 0,
                "record": false,
                "params": Value::Null
            });
            match client.call(T_TASK_CREATE, data).await {
                Ok(reply) => {
                    let robot_task = reply
                        .get("task_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Some(a) = active.lock().await.as_mut() {
                        a.nav_task_id = robot_task.clone();
                    }
                    report_progress(
                        out_tx,
                        &task_code,
                        "执行中",
                        0,
                        Some(format!("{}任务已受理", kind.as_str())),
                        None,
                        robot_task,
                        None,
                    )
                    .await;
                }
                Err(e) => {
                    report_progress(
                        out_tx,
                        &task_code,
                        "异常",
                        0,
                        Some(format!("任务下发失败: {e}")),
                        None,
                        None,
                        None,
                    )
                    .await;
                }
            }
        }

        TaskMode::Route => {
            let Some(mut plan) = parse_flight_plan(&msg.payload, &config.map_root) else {
                warn!("任务 {task_code} 缺少可执行的航点数据");
                report_progress(
                    out_tx,
                    &task_code,
                    "异常",
                    0,
                    Some("任务缺少航点数据（routeData.points 为空）".to_string()),
                    None,
                    None,
                    None,
                )
                .await;
                clear_active_task(active, state).await;
                return;
            };
            info!(
                "航线计划: {} 个航点, 地图={} (路径 {}), 结束动作={}",
                plan.waypoints.len(),
                plan.map_id,
                plan.map_path,
                plan.end_task_label()
            );
            // 注意：**不要**在这里把 `active_map` 改成计划里的地图。那个字段表示
            // 「本体当前真的载着哪张图」，是定位守卫判断「要不要重新载图」的依据；
            // 提前写进去会让守卫误以为已载好，从而跳过自动重定位。
            // 定位成功后由 `ensure_localized` 写回。

            // 从这里到 runner 建出来之间是**慢的那一段**（定位守卫可能要全量重定位
            // 10~60s），而整个下发是抛到后台跑的（`handlers::dispatch_gate`）。
            // 平台在这一段里点取消时 `local_runner` 还是上一轮的、甚至还没有，
            // `Control::Cancel` 会落到别人头上 —— 所以先标「这条正在下发」，
            // 取消由 `control` 记一笔、这里在每个检查点自己收口。
            state.lock().await.begin_dispatch(&task_code);

            if state.lock().await.take_dispatch_cancel(&task_code) {
                abort_cancelled_dispatch(&task_code, out_tx, state, active).await;
                return;
            }

            // 上一轮遗留的本体任务必须先收尾：本体对「已有一个未结束任务」回
            // 13897 resource conflict (capability busy)，而任务被暂停（5004）后
            // 不会自动结束——平台直接重新下发时第一个 5000 必然被拒。
            if let Some(previous) = local_runner.lock().await.take() {
                // 先标「被顶替」再取消：上一轮的收尾会异步跑完，那时它**不能**再上报
                // 「任务已取消」—— 否则会把平台刚下发的这一轮翻成异常，
                // 新一轮的「执行中」上报又被终态不可回退的守卫丢掉
                // （2026-11-27 `TK-1127-22`：17:12:30 旧 runner 报「任务已取消」，
                // 平台 17:12~17:16 一条进度都没有）。
                previous.mark_superseded();
                let had_robot_task = previous.current_nav_task().await.is_some();
                match previous.control(Control::Cancel).await {
                    Ok(()) => {
                        if had_robot_task {
                            info!(
                                "任务 {task_code}：已 5002 取消上一轮本体导航任务，等本体释放导航能力"
                            );
                            // 以前是硬睡 2s：本体其实几百毫秒就回 idle 了，白等 1.5s。
                            // 改成「等到本体 task_state=idle，最多 2s」——上限不变，
                            // 快了就立刻走（5000 会被 13897 拒的原因就是能力没释放）。
                            const RELEASE_WAIT: Duration = Duration::from_secs(2);
                            let wait = std::time::Instant::now();
                            if crate::zhpro::route::wait_body_idle(&client, RELEASE_WAIT).await {
                                info!(
                                    "任务 {task_code}：本体已释放导航能力（{}ms）",
                                    wait.elapsed().as_millis()
                                );
                            } else {
                                warn!(
                                    "任务 {task_code}：{}s 内没等到本体回 idle，仍然继续下发",
                                    RELEASE_WAIT.as_secs()
                                );
                            }
                        }
                    }
                    Err(e) => warn!("取消上一轮本体导航任务失败: {e}"),
                }
            }

            // 前置校验：业务 `mapId` 不是本体目录名，必须用 4013 列表解析出真实目录。
            // 对不上就不发 5000——否则本体只会回 13898 missing map.yaml。
            let stage = std::time::Instant::now();
            let manager = MapManager::new(client.clone());
            let robot_map = match manager.resolve(&[&plan.map_path, &plan.map_id]).await {
                Ok(map) => map,
                Err(e) => {
                    warn!("任务 {task_code} 的地图不在本体上，拒绝下发: {e}");
                    report_progress(out_tx, &task_code, "异常", 0, Some(e), None, None, None).await;
                    clear_active_task(active, state).await;
                    state.lock().await.finish_dispatch(&task_code);
                    return;
                }
            };
            info!(
                "机器人地图就绪: {} 目录={} 路网={} 回充点={}（4013 耗时 {}ms，收到任务后 {}ms）",
                plan.map_id,
                robot_map.map_id,
                robot_map.route_exist,
                robot_map.charge_point_exist,
                stage.elapsed().as_millis(),
                dispatch_started.elapsed().as_millis()
            );
            if plan.end_task() == crate::zhpro::route::EndTask::ReturnToCharge
                && !robot_map.charge_point_exist
            {
                // 官方 App 在 charge_point_exist=false 时直接置灰返充入口；
                // 这里提前失败，避免跑完整条航线才在 5014 收到 0x3672。
                warn!("任务 {task_code} 拒绝下发：地图未设置回充点");
                report_progress(
                    out_tx,
                    &task_code,
                    "异常",
                    0,
                    Some(
                        "该地图未设置回充点（charge_point_exist=false），无法返航充电；\
                                 请先在本体设置回充点（4018）或把结束动作改为「原地」"
                            .to_string(),
                    ),
                    None,
                    None,
                    None,
                )
                .await;
                clear_active_task(active, state).await;
                state.lock().await.finish_dispatch(&task_code);
                return;
            }
            // 用本体上报的真实目录路径（L2/M1 地图根不同，不能靠平台拼）
            plan.map_path = robot_map.path.clone();

            // 对齐官方 cruise_mode：服务端判这张图有路网（mapType=3）且本体地图
            // 有 map.geojson 时才用路网（map_type=3）；否则一律 2D 栅格（1）。
            // （以前还要求「航段全是沿道路」，那个字段已从路线编辑器移除，
            // 见 dispatch.rs::parse_flight_plan 的 road_network。）
            // `--road-network on/off` 可强制。
            let target_map_type = config
                .road_network
                .map_type(plan.road_network, robot_map.route_exist);
            info!(
                "地图类型：本体能力 map_type={target_map_type}（导航枚举 1/3）→ {}\
                 （road_network 策略={}，这张图有路网={}，本体 map.geojson={}）",
                if config.task_mode.is_navigation() {
                    format!("导航 5000 kind=2 直接发 {target_map_type}（1=2D 栅格 / 3=路网）")
                } else {
                    format!(
                        "巡检 5000 kind=4 会发 {}（0=2D 栅格 / 1=路网）",
                        if target_map_type == 3 { 1 } else { 0 }
                    )
                },
                config.road_network.as_str(),
                plan.road_network,
                robot_map.route_exist
            );
            if config.road_network == RoadNetworkMode::Auto
                && plan.road_network
                && !robot_map.route_exist
                && target_map_type == 1
            {
                warn!("航线请求路网导航，但本体地图没有 map.geojson，回退 2D 栅格");
            }
            if plan.map_type != target_map_type {
                info!(
                    "5000 地图类型: 服务端下发 {} → 实际按本体能力用 {target_map_type}",
                    plan.map_type
                );
                plan.map_type = target_map_type;
            }

            // 官方链路是「1204 取控制权 → 1302 cmd=62 切导航模式 → 选图/定位 → 建任务」。
            // 巡检（kind=4）由本体自己走 `load_localization_map` + `capture_origin_pose`，
            // 这里保留一次起步前定位守卫：地图不在本体上 / 载的不是这张图 / 定位丢失时
            // **自动**载图重定位，无需人工点「重新定位」。
            //
            // ⛔ 这里**不再**无条件切导航模式：`1302 cmd=62` 会把已收敛的定位上下文重置，
            // 「同一张图 + 100」的现场于是每轮重新下发都要白花 10~30s 全量重定位一次，
            // 设备页/任务监控一直挂着「重定位中」（2026-12 现场反馈）。切模式改由
            // `ensure_localized` 在**确定要走 4030** 时才发，顺序仍是「先切模式、再载图定位」。
            // 这里只补 1204（幂等）：4030 / 5000 都在 4000~5999 非白名单区间，
            // 没控制权会被网关静默丢弃。
            if let Err(e) = client.ensure_control().await {
                warn!("任务 {task_code} 取 RoamerX 控制权失败（4030/5000 可能被网关丢弃）: {e}");
            }
            let map_path = plan.resolve_map_path(&config.map_root);
            let initial_pose = parse_initial_pose(msg.payload.get("initialPose"));
            // 计划级定位超时：单次载图重定位等收敛的上限（缺省 / 老平台 = 60s，
            // 与历史硬编码一致）。范围在服务端已校验，这里再夹一次防脏载荷。
            let locate_timeout = Duration::from_secs(
                msg.payload["locateTimeoutSecs"]
                    .as_u64()
                    .unwrap_or(60)
                    .clamp(10, 600),
            );
            match ensure_localized(
                &client,
                state,
                &plan.map_id,
                &map_path,
                initial_pose,
                locate_timeout,
            )
            .await
            {
                Ok((status, loaded)) => info!(
                    "定位已就绪（status={status}，本次{}，单次上限 {}s），开始下发任务\
                     （task_mode={}：{}）；收到任务后 {}ms",
                    if loaded {
                        "载图重定位"
                    } else {
                        "未触发载图重定位（已是「本任务地图 + 100」；被人工遥控过时\
                         只补一发 1302 cmd=62 切回导航模式）"
                    },
                    locate_timeout.as_secs(),
                    config.task_mode.as_str(),
                    if config.task_mode.is_navigation() {
                        "5000 kind=2 导航任务，按段下发 goals"
                    } else {
                        "5000 kind=4 巡检，航点与到点动作由本体 nav_paths 里的路径执行"
                    },
                    dispatch_started.elapsed().as_millis()
                ),
                Err(e) => {
                    // 下发途中被取消就别报「定位未就绪」：那会带 `localization` 标记，
                    // 平台会按计划级「定位重试」自动再派一轮，反而是取消了还跑
                    if state.lock().await.take_dispatch_cancel(&task_code) {
                        abort_cancelled_dispatch(&task_code, out_tx, state, active).await;
                        return;
                    }
                    warn!("任务 {task_code} 定位未就绪，拒绝下发: {e}");
                    // 带 `localization` 标记：平台会按计划级「定位重试」预算自动
                    // 从断点（没有断点则从起点）重新派单
                    report_abnormal(
                        out_tx,
                        &task_code,
                        format!(
                            "定位未就绪：{e}（单次上限 {}s，已自动重定位 {LOCATE_ATTEMPTS} 次）。\
                                     请远程接管把设备移回地图覆盖范围，或下发「重新定位」\
                                     并给出初始位姿后重试",
                            locate_timeout.as_secs()
                        ),
                        0,
                        None,
                        Some("localization"),
                    )
                    .await;
                    clear_active_task(active, state).await;
                    state.lock().await.finish_dispatch(&task_code);
                    return;
                }
            }

            // 定位守卫是这里最慢的一段（真要重定位时 10~60s）：跑完再看一次取消，
            // 别让「定位都等完了才发现人家早点了取消」变成白发一条 5000。
            if state.lock().await.take_dispatch_cancel(&task_code) {
                abort_cancelled_dispatch(&task_code, out_tx, state, active).await;
                return;
            }

            // 软件急停 / sdk_node / ctrl_source / 卧倒姿态已由上面的
            // `motion_block_reason(true)` 统一拦过，这里不再重复检查
            let runner = Arc::new(RouteRunner::new(client.clone()));
            // 状态快照（5009）接进去：`wait_body_idle` 能拿「最近一帧说本体空闲」直接过，
            // 不必每次下发都为了等下一帧白花 0.5~1s。
            runner.set_state(state.clone()).await;
            // 业务任务上下文：导航模式（`5000 kind=2`）按段下发时，段起点 / 最后一段 /
            // 本体任务号要实时写给 5009 pump（航点 AI / 灯光 / 录像 / 播报 / 拍照 / 测温）。
            runner.set_active(active.clone()).await;
            // 下发形态：`[robot] task_mode` / `--task-mode` / `ROBODOG_TASK_MODE`（默认 navigation）
            runner.set_mode(config.task_mode).await;
            // 起步一直不动 / 拿不到完整控制权时的强制恢复（现场口径 2026-12-03）：
            // 先强制拿控制权（1204 + 切导航模式），还不动就重启 `.1` 的 `dog_task`
            // 并重发本段（`[body] force_control` / `auto_restart`，默认都开）。
            runner
                .set_recovery(RouteRunner::recovery_from_config(config, locate_timeout))
                .await;
            runner.set_dispatch_started(dispatch_started).await;
            // 巡检下发前用它和 min_recharge_battery 做低电守卫（双电池取较低那节）；
            // 只认**可信**读数：坏帧 / 过期最多等 [`BATTERY_GRACE`]，仍拿不到就放行
            // （见 `wait_for_battery` / `RouteRunner::set_battery_percent`）。
            let battery_percent = wait_for_battery(state).await;
            runner.set_battery_percent(battery_percent).await;
            runner
                .set_patrol_options(&config.patrol_path_prefix, config.min_recharge_battery)
                .await;
            // 巡检的总点数 = 路径点数（本体按 nav_paths 里的点算，不做「闭环补点」）
            let total_points = plan.waypoints.len() as i64;
            runner.prepare(plan).await;
            info!(
                "任务 {task_code} 下发准备完成：收到 task_dispatch 后 {}ms（地图解析 / 定位守卫 / \
                 电量检查全部走完，形态={}，接下来{}）",
                dispatch_started.elapsed().as_millis(),
                config.task_mode.as_str(),
                if config.task_mode.is_navigation() {
                    "按段下发 5000 kind=2 导航任务"
                } else {
                    "写本体路径 + 5000 kind=4 巡检任务"
                }
            );
            *local_runner.lock().await = Some(runner.clone());
            // runner 已在槽位里：之后平台点取消会直接落到它身上（`Control::Cancel`）
            state.lock().await.finish_dispatch(&task_code);

            // 把 runner 拿到的本体任务号补进 `active`：5009 的跟随（航点 AI / 航点灯光 /
            // 阶段与终态上报）都要求先有 `nav_task_id`，而巡检的 5000 是 runner 自己
            // 发的（见 `state::bind_nav_task`）。**不能**再靠 5009 的 `current_task` 猜
            // ——那可能是上一轮还没交还的任务。200ms 一轮，跑到就退出。
            {
                let watcher_runner = runner.clone();
                let slot = local_runner.clone();
                let active = active.clone();
                let code = task_code.clone();
                tokio::spawn(async move {
                    for _ in 0..300 {
                        // 任务已经收尾（runner 被摘掉）或已被新一轮替换：不再等。
                        // 同一个 taskCode 会被反复下发（现场反复点「开始执行」），只比
                        // taskCode 会把上一轮的任务号绑到新一轮上。
                        if !is_current_runner(&slot, &watcher_runner).await {
                            return;
                        }
                        if let Some(id) = watcher_runner.current_nav_task().await {
                            if bind_nav_task(&active, &code, &id).await {
                                info!(
                                    "任务 {code} 绑定本体任务号 {id}：5009 的航点 AI / 航点灯光从此生效"
                                );
                            }
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    warn!("任务 {code} 60s 内没有拿到本体任务号：5009 不会跟随这条任务");
                });
            }

            let out = out_tx.clone();
            let code = task_code.clone();
            let state = state.clone();
            let active = active.clone();
            let runner_slot = local_runner.clone();
            let ai = ai.clone();
            let lights = lights.clone();
            let speaker = speaker.clone();
            let photographer = photographer.clone();
            let thermal = thermal.clone();
            let recorder = recorder.clone();
            tokio::spawn(async move {
                let outcome = runner.run().await;
                // 已被同一 taskCode 的新一轮顶替：这一轮的结论、以及按 taskCode 共享的
                // AI / 灯光 / 播报 / 拍照状态**全部归新一轮**，这里一个都不能动。
                // 以前照常上报，于是平台先收到「任务已取消」→ 任务翻成异常，
                // 新一轮的进度上报再被「终态不可回退」全部丢掉。
                if runner.is_superseded() {
                    info!(
                        "任务 {code}：本轮已被新一轮下发顶替，不再上报终态（结果：{:?}）",
                        outcome.as_ref().map(|o| o.success)
                    );
                    clear_local_runner(&runner_slot, &runner).await;
                    return;
                }
                let (status, message) = match outcome {
                    Ok(o) if o.success => (
                        "已完成",
                        format!(
                            "{}（{}/{} 航点）",
                            o.message, o.completed_points, o.total_points
                        ),
                    ),
                    Ok(o) => ("异常", format!("{}（{}）", o.message, o.skipped)),
                    Err(e) => ("异常", format!("执行失败: {e}")),
                };
                // 定位类失败：只发一条带 `failureKind` 的异常上报，平台据此按计划级
                // 「定位重试」预算自动从断点重派（见服务端
                // `gateway::tasks::is_localization_failure`）。老平台忽略这个字段。
                if status == "异常" && crate::zhpro::route::is_localization_failure(&message) {
                    report_abnormal(
                        &out,
                        &code,
                        message,
                        100,
                        Some(total_points),
                        Some("localization"),
                    )
                    .await;
                } else {
                    report_progress(
                        &out,
                        &code,
                        status,
                        100,
                        Some(message),
                        None,
                        None,
                        Some(total_points),
                    )
                    .await;
                }
                // 本地跑的路子同样要在任务收尾时清掉整个计划的板端存证
                // 先关识别窗口（导航模式最后一段的终态不算业务终态，pump 不会替我们关）
                ai.stop("本地任务结束").await;
                ai.finish_plan(&code, "本地任务结束").await;
                // 本地跑不一定会走到 5009 的「离开航点」，这里直接收灯
                lights.finish_task(&code, "本地任务结束").await;
                // 语音播报同理：循环播报不能跟着狗回家
                speaker.finish_task(&code, "本地任务结束").await;
                // 录像：停掉航点 / 航段 / 全两路 ffmpeg。巡检靠 5009 终态帧收口，
                // 但导航模式（`5000 kind=2`）的路线段终态不算业务终态（段尾还要停住
                // 做作业），这单最后一段不会触发 pump 的终态清理 —— 必须在这里收。
                recorder.finish_task(&code, "本地任务结束").await;
                // 照片：停拍 + 回传（本地跑不一定会走到 5009 的终态帧）
                photographer.finish_task(&code, "本地任务结束").await;
                // 红外测温：本轮状态收掉（没有积压要回传，只防迟到的到点帧再测）
                thermal.finish_task(&code, "本地任务结束").await;
                // 收尾必须把槽位里的 runner 摘掉：业务侧的下发地图 / 继续任务等
                // 门禁都看这个槽位，残留的 runner 会让设备在任务早已结束（甚至
                // 取消）之后仍报「设备正在执行任务」（2026-11-19 现场事故）。
                let still_current = clear_local_runner(&runner_slot, &runner).await;
                // 同理，`active` 也只能摘「自己这一份」：上一轮 runner 的收尾是异步的，
                // 跑到这里时平台可能已经下发了新任务；无条件 `*active = None` 会把新
                // 任务的上下文清掉（5009 不再跟随、进度定时器停报、AI/灯光全失效），
                // 平台看到的是「已下发但没有进度」，狗其实已经在跑。
                //
                // 只比 `taskCode` 还不够：同一个任务会被反复下发（2026-11-27
                // `TK-1127-22` 在 17:12 / 17:15 / 17:23 各下发一次），旧 runner 的收尾
                // 会把新一轮的上下文一起清掉——只有当槽位里**还是自己这一份**时才允许清。
                if still_current {
                    clear_active_task_if(&active, &state, &code).await;
                } else {
                    info!("任务 {code}：槽位已换成新一轮 runner，本次收尾不动 active 上下文");
                }
            });
        }
    }
}

#[cfg(test)]
mod dispatch_gate_tests {
    use super::*;

    /// 同一条任务 + runner 还在槽位里 = 平台重复下发，必须忽略
    /// （否则会把正在跑的那一轮的 `active` 换掉、再报一次「异常」）。
    #[test]
    fn same_task_with_a_live_runner_is_a_duplicate() {
        assert!(is_duplicate_dispatch(Some("TK-1"), true, "TK-1"));
    }

    /// 换了任务号、或 runner 已经收尾，都不是重复下发：
    /// 前者要按「上一轮还在忙」拒单，后者是正常的重新下发。
    #[test]
    fn another_task_or_a_finished_runner_is_not_a_duplicate() {
        assert!(!is_duplicate_dispatch(Some("TK-2"), true, "TK-1"));
        assert!(!is_duplicate_dispatch(Some("TK-1"), false, "TK-1"));
        assert!(!is_duplicate_dispatch(None, true, "TK-1"));
    }

    /// 门禁原文里提到「强制接管」时，文案必须说明它救不了任务下发
    /// —— 服务端与客户端的下发门禁都没有 force 通道。
    #[test]
    fn refusal_note_says_forced_takeover_does_not_unblock_dispatch() {
        let note = refusal_note(
            "本体控制权不在平台（ctrl_source=3）：…确认外部控制已断开后可点「强制接管」只放行摇杆",
        );
        assert!(
            note.contains("只放行摇杆，不会让任务下发通过门禁"),
            "{note}"
        );
        assert!(note.ends_with("本条未下发给本体。"), "{note}");
    }

    /// 其他门禁原因（急停 / sdk_node …）原样带出，只补「未下发」这句。
    #[test]
    fn refusal_note_keeps_other_reasons_intact() {
        let note = refusal_note("本体软件急停已触发，请先点「解除急停」");
        assert!(note.starts_with("本体软件急停已触发"), "{note}");
        assert!(note.ends_with("本条未下发给本体。"), "{note}");
    }

    /// 服务端 `waypoint::is_untouchable_failure` 靠这个词识别「不是任务的错」。
    #[test]
    fn busy_marker_is_the_word_the_platform_looks_for() {
        assert!(BUSY_MARKER.contains("正在执行上一轮任务"), "{BUSY_MARKER}");
    }

    /// 「本体忙」的文案要能直接看出本体上是哪条任务在占导航能力。
    ///
    /// 2026-12-03 现场：一条**已删计划**的暂停任务把后续下发全堵住，日志里只有的
    /// 「本体正在执行上一轮任务」这句，得去抓 5009 全帧才知道是谁。
    #[test]
    fn busy_detail_names_the_body_task() {
        let busy = (
            "d033a775-df33-4f32-be33-250799fa88f9".to_string(),
            "拒圾溢出、路上拒圾-广汇二期-标注 · 前往 新航点 3".to_string(),
        );
        let text = describe_busy_task(Some(&busy));
        assert!(text.contains("前往 新航点 3"), "{text}");
        assert!(text.contains("d033a775"), "{text}");
        // 只拿到任务号（旧版本体没给名字）也要能用
        let only_id = ("body-task-1".to_string(), String::new());
        assert_eq!(describe_busy_task(Some(&only_id)), "（body-task-1）");
        assert_eq!(describe_busy_task(None), "");
    }
}
