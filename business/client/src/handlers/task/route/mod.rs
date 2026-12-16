//! 巡检 / 导航（`TaskMode::Route`）：解析飞行计划 → 收掉上一轮 → 校地图 → 定位守卫
//! → 建 runner → 后台跑。
//!
//! 这一段是整个下发链路里**最慢的那一段**（定位守卫真要重定位时 10~60s），而整个下发
//! 是抛到后台跑的（`handlers::dispatch_gate`）：平台在这段里点取消时 `local_runner`
//! 还是上一轮的、甚至还没有，`Control::Cancel` 会落到别人头上 —— 所以先标「这条正在
//! 下发」（`begin_dispatch`），取消由 `control` 记一笔、这里在每个检查点自己收口。
//!
//! 拆成四块：本文件是流程本身，[`body_map`] 校地图 / 定地图类型，[`release`] 收掉上一轮，
//! [`finish`] 是 runner 跑起来之后的绑定与收尾。

use crate::body::locate::LOCATE_ATTEMPTS;
use crate::body::locate::ensure_localized;
use crate::body::locate::parse_initial_pose;
use crate::task::dispatch::parse_flight_plan;
use crate::task::report::report_abnormal;
use crate::task::report::report_progress;
use crate::task::state::clear_active_task;
use crate::task::state::clear_active_task_if;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::route::FlightPlan;
use crate::zhpro::route::RouteRunner;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;
use tracing::warn;

use super::Deps;
use super::TaskMeta;
use super::gates;

mod body_map;
mod finish;
mod release;

pub(super) async fn run(
    deps: &Deps<'_>,
    client: &Arc<ZhProClient>,
    payload: &Value,
    meta: &TaskMeta<'_>,
) {
    let code = meta.code;
    let Some(mut plan) = parse_flight_plan(payload, &deps.config.map_root) else {
        warn!("任务 {code} 缺少可执行的航点数据");
        report_progress(
            deps.out_tx,
            code,
            "异常",
            0,
            Some("任务缺少航点数据（routeData.points 为空）".to_string()),
            None,
            None,
            None,
        )
        .await;
        clear_active_task(deps.active, deps.state).await;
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

    // 从 runner 建出来之前都是「这条正在下发」：平台点取消时 `Control::Cancel`
    // 没有 runner 可落，只能由 `state.cancel_while_dispatching` 记账，这里自己收口。
    deps.state.lock().await.begin_dispatch(code);
    if cancelled(deps, meta).await {
        return;
    }

    release::previous_runner(deps, client, meta).await;

    // 前置校验：业务 `mapId` 不是本体目录名，必须用 4013 列表解析出真实目录。
    // 对不上就不发 5000——否则本体只会回 13898 missing map.yaml。
    if let Err(note) = body_map::prepare(deps, client, &mut plan, meta).await {
        // 已经点了取消 / 又有更新的下发：别报这条「地图…」的异常（同样的理由见
        // [`cancelled`]：旧那一次的收尾不能盖掉新一次）
        if cancelled(deps, meta).await {
            return;
        }
        report_progress(deps.out_tx, code, "异常", 0, Some(note), None, None, None).await;
        clear_active_task(deps.active, deps.state).await;
        deps.state.lock().await.finish_dispatch(code);
        return;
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
        warn!("任务 {code} 取 RoamerX 控制权失败（4030/5000 可能被网关丢弃）: {e}");
    }
    let map_path = plan.resolve_map_path(&deps.config.map_root);
    let initial_pose = parse_initial_pose(payload.get("initialPose"));
    // 计划级定位超时：单次载图重定位等收敛的上限（缺省 / 老平台 = 60s，
    // 与历史硬编码一致）。范围在服务端已校验，这里再夹一次防脏载荷。
    let locate_timeout = Duration::from_secs(
        payload["locateTimeoutSecs"]
            .as_u64()
            .unwrap_or(60)
            .clamp(10, 600),
    );
    match ensure_localized(
        client,
        deps.state,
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
            deps.config.task_mode.as_str(),
            if deps.config.task_mode.is_navigation() {
                "5000 kind=2 导航任务，按段下发 goals"
            } else {
                "5000 kind=4 巡检，航点与到点动作由本体 nav_paths 里的路径执行"
            },
            meta.started.elapsed().as_millis()
        ),
        Err(e) => {
            // 下发途中被取消就别报「定位未就绪」：那会带 `localization` 标记，
            // 平台会按计划级「定位重试」自动再派一轮，反而是取消了还跑
            if cancelled(deps, meta).await {
                return;
            }
            warn!("任务 {code} 定位未就绪，拒绝下发: {e}");
            // 带 `localization` 标记：平台会按计划级「定位重试」预算自动
            // 从断点（没有断点则从起点）重新派单
            report_abnormal(
                deps.out_tx,
                code,
                format!(
                    "定位未就绪：{e}（单次上限 {}s，已自动重定位 {LOCATE_ATTEMPTS} 次）。\
                     请远程接管把设备移回地图覆盖范围，或下发「重新定位」\
                     并给出初始位姿后重试",
                    locate_timeout.as_secs()
                ),
                0,
                None,
                Some("localization"),
                // 定位未就绪不是某个航点的作业失败，没有失败点
                None,
            )
            .await;
            clear_active_task(deps.active, deps.state).await;
            deps.state.lock().await.finish_dispatch(code);
            return;
        }
    }

    // 定位守卫是这里最慢的一段（真要重定位时 10~60s）：跑完再看一次取消，
    // 别让「定位都等完了才发现人家早点了取消」变成白发一条 5000。
    if cancelled(deps, meta).await {
        return;
    }

    let (runner, total_points) = prepare_runner(deps, client, plan, locate_timeout, meta).await;
    // `prepare_runner` 里还会等电量（最多 5s）：这期间平台可能已经点了取消 / 又下发
    // 了一条。再核一次，别让「取消早就在路上」的那一条仍然把 5000 发出去。
    if cancelled(deps, meta).await {
        return;
    }
    *deps.local_runner.lock().await = Some(runner.clone());
    // runner 已在槽位里：之后平台点取消会直接落到它身上（`Control::Cancel`）
    deps.state.lock().await.finish_dispatch(code);

    finish::bind_watcher(deps, &runner, code);
    finish::spawn(deps, runner, code.to_string(), total_points);
}

/// 下发途中该收口了吗（收到取消，或这次下发已被更新的下发顶替），返回 `true` 表示
/// 调用方必须直接 return。
///
/// 被顶替时**什么都不报**：同一条任务的旧那次下发（比如 15:59:06 的定位失效自动重试）
/// 在 `ensure_localized` 里等 10~60s 才醒来，那期间用户可能已经取消并重新下发了一次
/// （15:59:44）。旧那一次如果照旧上报「任务已取消（下发途中收到，尚未下发给本体）」，
/// 平台按同一个 `taskCode` 记下来就把新一次已经跑起来的进度全盖成异常 ——
/// 2026-12-16 `TK-1215-38`：16:00:24 报「已取消」，16:01 新的已经到 P1 并检出告警。
async fn cancelled(deps: &Deps<'_>, meta: &TaskMeta<'_>) -> bool {
    if super::superseded(deps.state, meta).await {
        info!(
            "任务 {}：这次下发（#{}）已被同一条任务更新的下发顶替，不再下发 5000、也不再上报",
            meta.code, meta.dispatch_gen
        );
        // 取消标记属于这一次下发，一并清掉（新的那一次 `begin_dispatch` 也会清，
        // 但新的如果被门禁拦下就不会走到那里）
        let _ = deps.state.lock().await.take_dispatch_cancel(meta.code);
        clear_active_task_if(deps.active, deps.state, meta.code).await;
        deps.state.lock().await.finish_dispatch(meta.code);
        return true;
    }
    if !deps.state.lock().await.take_dispatch_cancel(meta.code) {
        return false;
    }
    gates::abort_cancelled_dispatch(meta.code, deps.out_tx, deps.state, deps.active).await;
    true
}

/// 建 runner 并灌入下发给它的一切
///
/// 软件急停 / sdk_node / ctrl_source / 卧倒姿态已由 [`super::gates`] 统一拦过，
/// 这里不再重复检查。
async fn prepare_runner(
    deps: &Deps<'_>,
    client: &Arc<ZhProClient>,
    plan: FlightPlan,
    locate_timeout: Duration,
    meta: &TaskMeta<'_>,
) -> (Arc<RouteRunner>, i64) {
    let runner = Arc::new(RouteRunner::new(client.clone()));
    // 状态快照（5009）接进去：`wait_body_idle` 能拿「最近一帧说本体空闲」直接过，
    // 不必每次下发都为了等下一帧白花 0.5~1s。
    runner.set_state(deps.state.clone()).await;
    // 业务任务上下文：导航模式（`5000 kind=2`）按段下发时，段起点 / 最后一段 /
    // 本体任务号要实时写给 5009 pump（航点 AI / 灯光 / 录像 / 播报 / 拍照 / 测温）。
    runner.set_active(deps.active.clone()).await;
    // 下发形态：`[robot] task_mode` / `--task-mode` / `ROBODOG_TASK_MODE`（默认 navigation）
    runner.set_mode(deps.config.task_mode).await;
    // 起步一直不动 / 拿不到完整控制权时的强制恢复（现场口径 2026-12-03）：
    // 先强制拿控制权（1204 + 切导航模式），还不动就重启 `.1` 的 `dog_task`
    // 并重发本段（`[body] force_control` / `auto_restart`，默认都开）。
    runner
        .set_recovery(RouteRunner::recovery_from_config(
            deps.config,
            locate_timeout,
        ))
        .await;
    runner.set_dispatch_started(meta.started).await;
    // 巡检下发前用它和 min_recharge_battery 做低电守卫（双电池取较低那节）；
    // 只认**可信**读数：坏帧 / 过期最多等 [`gates::wait_for_battery`] 的窗口，仍拿不到
    // 就放行（`RouteRunner::set_battery_percent`）。
    let battery_percent = gates::wait_for_battery(deps.state).await;
    runner.set_battery_percent(battery_percent).await;
    runner
        .set_patrol_options(
            &deps.config.patrol_path_prefix,
            deps.config.min_recharge_battery,
        )
        .await;
    // 巡检的总点数 = 路径点数（本体按 nav_paths 里的点算，不做「闭环补点」）
    let total_points = plan.waypoints.len() as i64;
    runner.prepare(plan).await;
    info!(
        "任务 {} 下发准备完成：收到 task_dispatch 后 {}ms（地图解析 / 定位守卫 / \
         电量检查全部走完，形态={}，接下来{}）",
        meta.code,
        meta.started.elapsed().as_millis(),
        deps.config.task_mode.as_str(),
        if deps.config.task_mode.is_navigation() {
            "按段下发 5000 kind=2 导航任务"
        } else {
            "写本体路径 + 5000 kind=4 巡检任务"
        }
    );
    (runner, total_points)
}
