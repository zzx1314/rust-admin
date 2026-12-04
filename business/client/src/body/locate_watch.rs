//! 定位看门狗：启动自检 + 运行期盯 `loc_state`，不健康就自动重新载图定位。
//!
//! 现场背景：定位是巡检的**前置条件**，而它只在我们自己的内存里跟计划地图对得上
//! （5009 没有地图字段）。所以「客户端刚起来 / 本体重启过 / 跑着跑着 SLAM 漂了」这些
//! 情况下，**第一个点「开始执行」的人**要替所有人吃一次 10~30s（走廊 90s+）的全量重定位，
//! 有时候还会直接报「定位未就绪」失败、等平台 20s 后自动重派。
//!
//! 这里把这件事从「派单路径」挪到「没人等的时刻」：
//!
//! | 时机 | 动作 |
//! | --- | --- |
//! | 客户端启动（[`STARTUP_DELAY`] 后） | 定位正常但**确认不了载的哪张图**（本体重启过 / 没有留痕）→ 按目标图主动载一次 |
//! | 运行期每 [`WATCH_INTERVAL`] | 定位**持续**不健康（[`BAD_GRACE`]）→ 按目标图重新载图定位，失败指数退避；**本体自己在载图 / 重定位（`120/121`）一律不动** |
//!
//! 四条硬约束（改之前先读完）：
//!
//! 1. **绝不打断正在跑的任务 / 建图 / 派单**：那几段时间本体会自己
//!    `load_localization_map` + `capture_origin_pose`（5009 上看得见 `patrol.localizing`），
//!    我们在旁边再发一条 `4030` 只会把它的定位上下文重置。所以 `busy` 时一律旁观。
//! 2. **本体自己在载图 / 重定位（`120`/`121`）一律不动**：那是「已经有一份地图在进内存」的
//!    权威信号（`robot-launch` 重启定位节点后，节点自己会按 `prior_pose` 再载一遍，那一次
//!    我们根本没发过 `4030`）。这时候再发一条 = 本体同时载两份，现场 5.9 GB 的图两下就把
//!    16 GB 的算法机打进 OOM，而 OOM 风暴里 GPS / 相机 USB 一起掉，看起来像「传感器坏了」。
//! 3. **遥控器 / 人正在开（`ctrl_source = 3`，或里程在涨）不动手**：`4030` 会重置位姿，
//!    而且 `1204` 会把 RoamerX 控制权从 APP / 遥控器手里抢过来、`1302 cmd=62` 又把本体
//!    切成导航模式 —— 人正遥控时这一套下去狗会**当场停住**，操作员还得重新去拿控制权
//!    （现场 2026-12 反馈的「没有任务、走着走着就停了」）。⚠️ `ctrl_source = 1`（APP /
//!    平板）在**待命时也是 1**，光看控制源分不出「人正在开」和「App 只是挂着」，所以
//!    还要看里程：每次移动后 [`MOVED_GRACE`] 内一律不动手。
//! 4. **和派单守卫共用一把锁**（`RobotState::locate_lock`）：两边同时发 `4030` 会互相
//!    推翻（现场表现是「重定位两次、还是没收敛」）。
//! 5. **同一时刻只允许一次载图在飞**（`RobotState::locate_flight`，全局唯一、不按图分）：
//!    锁只挡「同时」，挡不住「一前一后各发一条」。现场 2026-12-02 就是这么把同一张
//!    5.9 GB / 409 万点的图连载了 19 遍，`robot_localization` 吃到 8.8 GB 后被 OOM 杀掉。
//!    所以发之前**登记**（登记先占位置、再重启节点），看到已有在飞的就等它收敛。
//!
//! 目标图从哪来：`RobotState::locate_target`（派单时的计划地图 / 上次确认载入的图），
//! 随留痕落盘（见 `task::body_map_state`）。没有目标图就不动手——我们不知道要载哪张。
//!
//! 关掉：`ROBODOG_LOCATE_WATCH=0`（现场排查时不想让它插手）。

use crate::task::state::ActiveTask;
use crate::task::state::LocateSource;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping;
use crate::zhpro::mapping::MappingSession;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tracing::debug;
use tracing::info;
use tracing::warn;

/// 启动自检前的等待：让 1315 / 5009 首帧到齐，也给本体自己开机后的收敛留点时间
pub(crate) const STARTUP_DELAY: Duration = Duration::from_secs(8);

/// 常规巡检间隔
pub(crate) const WATCH_INTERVAL: Duration = Duration::from_secs(15);

/// 定位持续不健康多久才动手（躲开瞬时抖动）
pub(crate) const BAD_GRACE: Duration = Duration::from_secs(10);

/// 本体自己在载图 / 重定位（`120/121`）时**永远不动手**，这句就是原因（只进日志）
pub(crate) const BODY_LOADING: &str = "本体自己在载图 / 重定位（120/121），不抢它";

/// 本体自己已判「重定位失败」（`210`）/「定位异常」（`203`）：**不再自动重载**
///
/// 这两个状态的意思是「图载进去了、但 SLAM 在这张图上认不出自己在哪」——狗不在建图时的
/// 位姿 / 地图与现场对不上。同一张图再载一遍只会复现（`120 → 121 → 210`），每次都要
/// 再吃一份 6.5~8.8 GB：2026-12-04 18:04–18:16 现场就是这样每 2~3 分钟重载一次，把算法机
/// 推到 OOM 边上（那张图载一次就常驻 6.9 GB）。
///
/// 所以只交给人工：把狗摆回地图覆盖范围内，或者用遥控器摆好位姿后点「重新定位」
/// （平台指令那条路走 `body::locate::ensure_localized`，不受这里限制）。
pub(crate) const LOCALIZE_FAILED: &str =
    "本体报定位失败（Relocalization failed）——重载同一张图解决不了，等人工摆位 / 重新定位";

/// 本体动过（1315 里程在涨）之后多久内不碰定位
///
/// `ctrl_source = 1` 是 APP / 平板，**待命时也是 1**，分不出「人正在遥控」和「App 挂着」；
/// 里程在涨才是真的有人在开。人开车时定位本来就会掉（开出地图 / SLAM 漂），那正是以前
/// 看门狗最想动手、也最容易把人家的控制权抢掉的时刻。停下来这么久都没再动，才认为
/// 「这一轮人工操作已经收手」，后台自愈再动手。
pub(crate) const MOVED_GRACE: Duration = Duration::from_secs(120);

/// 失败后的退避：`20s → 40s → 80s …`，封顶 [`RETRY_BACKOFF_MAX`]
pub(crate) const RETRY_BACKOFF_START: Duration = Duration::from_secs(20);
pub(crate) const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(600);

/// 「让路给派单」之后自己的冷却：别在人家刚接手 15s 后又插一脚
///
/// 让路时我们既不算成功也不算失败（不进退避），但下一轮巡检（[`WATCH_INTERVAL`]）
/// 看到 `121` 又会想动手；这段冷却期由派单守卫自己把那张图载完。
pub(crate) const GAVE_WAY_COOLDOWN: Duration = Duration::from_secs(30);

/// 单次载图定位等收敛的上限（与 `body::locate::LOCATE_TIMEOUT` 一致；这里不用计划级的
/// `locateTimeoutSecs`——看门狗是后台修复，长一点没有副作用）
pub(crate) const LOCATE_TIMEOUT: Duration = crate::body::locate::LOCATE_TIMEOUT;

/// 启动自检的有效窗口：这么久还没确认下来就不再当成「启动自检」（回到常规巡检）
const STARTUP_PASS_WINDOW: Duration = Duration::from_secs(180);

/// 看门狗总开关（`ROBODOG_LOCATE_WATCH=0` / `off` / `false` 关闭）
pub(crate) fn enabled() -> bool {
    match std::env::var("ROBODOG_LOCATE_WATCH") {
        Ok(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
        Err(_) => true,
    }
}

/// 起一个看门狗（每次本体链路重建都会重新起一个，旧的由 [`crate::body::link::BodyLink`] abort）
pub(crate) fn spawn(
    client: Arc<ZhProClient>,
    state: Shared<RobotState>,
    active: Shared<Option<ActiveTask>>,
    local_mapping: Shared<Option<Arc<MappingSession>>>,
    map_root: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        run(client, state, active, local_mapping, map_root).await;
    })
}

/// 一次巡检看到的现场（全部能从 `RobotState` 取到，抽出来是为了能单测判定）
#[derive(Debug, Clone, Default)]
pub(crate) struct WatchInput {
    /// 5009 里的 `loc_state.status`
    pub loc_status: i64,
    /// 最近一帧 5009 是否新鲜（`RobotState::status_fresh`）
    pub snapshot_fresh: bool,
    /// 本体 1315 是否新鲜（离线时一切判断都不作数）
    pub body_online: bool,
    /// 本体是否空闲（`task_state=idle` 且没有 current / pending）
    pub body_idle: bool,
    /// 谁在控制本体（`3` = 遥控器）
    pub ctrl_source: Option<i64>,
    /// 我们**确认**本体载着的那张图（`None` = 确认不了）
    pub active_map: Option<String>,
    /// 我们希望它载的那张图
    pub target: Option<String>,
    /// 目标图还在不在本体 4013 列表里（`None` = 列表还没刷新）
    pub target_on_body: Option<bool>,
    /// 任务 / 建图 / 派单正在进行：一律旁观
    pub busy: bool,
    /// 距离上次「本体自己在动」（1315 里程在涨）多久（`None` = 没见过它动）
    pub moved_for: Option<Duration>,
    /// 定位已经连续不健康多久
    pub bad_for: Option<Duration>,
    /// 这次巡检还算「启动自检」阶段
    pub startup_pass: bool,
    /// 同一张图的载图定位已经在飞（看门狗 / 派单守卫 / 平台指令发起的都算）
    pub flight_in_progress: bool,
    /// 距离下次允许重试还剩多久（`None` = 可以试）
    pub backoff_left: Option<Duration>,
}

/// 看门狗这一轮的决定
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    /// 定位正常（或这次不用管），什么都不做
    Ready,
    /// 还不到时候动手（原因只进 debug 日志）
    Wait(&'static str),
    /// 重新载图定位到这张图
    Relocalize { target: String, startup: bool },
}

/// 「还在宽限期内」时给现场的具体原因
pub(crate) const GRACE_REASON: &str = "短暂抖动不算，先观察满宽限窗口";

/// 连续失败 `failures` 次后的退避时长
pub(crate) fn backoff_for(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(8);
    let scaled = RETRY_BACKOFF_START.saturating_mul(1u32 << shift);
    scaled.min(RETRY_BACKOFF_MAX)
}

/// 能不能动定位：任务 / 建图 / 派单期间、本体不空闲、人在控制 / 正在动，一律不动
fn can_touch(input: &WatchInput) -> Result<(), &'static str> {
    if input.busy {
        return Err("任务 / 建图 / 派单进行中");
    }
    if !input.body_idle {
        return Err("本体不空闲（还有任务占着）");
    }
    if input.ctrl_source == Some(3) {
        return Err(CONTROL_HELD);
    }
    if input.moved_for.is_some_and(|ago| ago < MOVED_GRACE) {
        return Err(MOVING);
    }
    Ok(())
}

/// 控制权在遥控器 / 第三方 App 手里（`ctrl_source = 3`）
const CONTROL_HELD: &str = "遥控器 / 第三方 App 在控制（不抢权、不重位姿）";

/// 本体刚在动（人工遥控 / 未收尾的运动）
const MOVING: &str = "本体刚在动（人工遥控还没收手），不重位姿";

/// 拿锁之后 / 发 `1204` + `4030` 之前再确认一次「现场还是刚才那个现场」
///
/// [`decide`] 看到的是最多 3s 前的快照，而真正动手之前还要等锁（派单守卫 / 平台指令
/// 可能正占着）、甚至重启定位节点（`[body] restart_locate_before_load` 开着时 ~26s）。
/// 这一小会儿里人拿起遥控器 / APP 走了两步，我们再发 `1204`（抢 RoamerX 控制权）和
/// `1302 cmd=62`（切导航模式），狗就**当场停住**，操作员得重新去拿控制权。
fn takeover_guard(state: &RobotState) -> Result<(), &'static str> {
    if state.dispatching_task.is_some() {
        return Err("有派单进来");
    }
    if !state.body_status_fresh() {
        return Err("本体状态不新鲜（不知道是谁在控制）");
    }
    if state.status_fresh() && !state.body_idle {
        return Err("本体不空闲（还有任务占着）");
    }
    if state.ctrl_source == Some(3) {
        return Err(CONTROL_HELD);
    }
    if state.moved_for().is_some_and(|ago| ago < MOVED_GRACE) {
        return Err(MOVING);
    }
    Ok(())
}

/// 同一张图已经有载图在飞：**等它**，别再发第二条 `4030`
///
/// 每发一条都是一份完整的地图进内存（现场那张 5.9 GB），多发几条就是 OOM。
fn flight_busy(input: &WatchInput) -> Result<(), &'static str> {
    if input.flight_in_progress {
        return Err("同一张图的载图定位已经在飞，等它收敛");
    }
    Ok(())
}

/// 纯判定：给定现场，这一轮该做什么
///
/// 抽成纯函数是为了能单测每一条护栏（哪种状态等多久、什么情况不动手），
/// 不必起假本体等 15s 一轮。
pub(crate) fn decide(input: &WatchInput) -> Decision {
    if !input.snapshot_fresh || !input.body_online {
        return Decision::Wait("没有可信的 5009 快照 / 本体离线");
    }
    let ready = mapping::loc_status_ready(input.loc_status);
    let backoff = match input.backoff_left {
        Some(left) if !left.is_zero() => Some(left),
        _ => None,
    };
    if ready {
        // 定位正常：只有「启动自检 + 确认不了载的哪张图」这一种情况才主动载一次
        if !input.startup_pass || input.active_map.is_some() {
            return Decision::Ready;
        }
        let Some(target) = input.target.as_ref() else {
            return Decision::Ready;
        };
        if let Err(reason) = can_touch(input) {
            return Decision::Wait(reason);
        }
        if let Err(reason) = flight_busy(input) {
            return Decision::Wait(reason);
        }
        if backoff.is_some() {
            return Decision::Wait("上次失败还在退避");
        }
        if input.target_on_body == Some(false) {
            return Decision::Wait("目标图不在本体上");
        }
        return Decision::Relocalize {
            target: target.clone(),
            startup: true,
        };
    }
    // 不健康
    if let Err(reason) = can_touch(input) {
        return Decision::Wait(reason);
    }
    // 已经有载图在飞：等它（无论是谁发的、哪张图——换图也要再吃一份内存）
    if let Err(reason) = flight_busy(input) {
        return Decision::Wait(reason);
    }
    // 本体自己在载图 / 重定位（`120/121`）：**这是「已经有一份地图在进内存」的权威信号**，
    // 再发一条 `4030` 就是本体同时载两份（现场 5.9 GB 的图两下就把算法机打进 OOM）。
    // 不等宽限、也不升级——一直等到它出结论（`100` 或失败）为止。
    if mapping::loc_status_loading(input.loc_status) {
        return Decision::Wait(BODY_LOADING);
    }
    // 本体自己已判「重定位失败」：重载同一张图只会复现，不再自动重试（见 [`LOCALIZE_FAILED`]）
    if mapping::loc_status_fatal(input.loc_status) {
        return Decision::Wait(LOCALIZE_FAILED);
    }
    if input.bad_for.unwrap_or_default() < BAD_GRACE {
        return Decision::Wait(GRACE_REASON);
    }
    if backoff.is_some() {
        return Decision::Wait("上次失败还在退避");
    }
    let Some(target) = input.target.as_ref() else {
        return Decision::Wait("不知道要载哪张图（还没派过单 / 没有留痕）");
    };
    if input.target_on_body == Some(false) {
        return Decision::Wait("目标图不在本体上");
    }
    Decision::Relocalize {
        target: target.clone(),
        startup: false,
    }
}

async fn run(
    client: Arc<ZhProClient>,
    state: Shared<RobotState>,
    active: Shared<Option<ActiveTask>>,
    local_mapping: Shared<Option<Arc<MappingSession>>>,
    map_root: String,
) {
    let started = Instant::now();
    let mut startup_pass = true;
    let mut bad_since: Option<Instant> = None;
    let mut failures: u32 = 0;
    let mut next_attempt_at: Option<Instant> = None;
    let mut reported_ready = false;
    // 「本体报重定位失败」只提醒一次，不跟 15s 巡检刷屏
    let mut reported_locate_failed = false;
    let mut first = true;
    info!(
        "定位看门狗已启动：{}s 后做启动自检，之后每 {}s 巡检一次\
         （{}s 持续不健康才动手，{} 不算异常；任务 / 建图 / 派单期间与遥控器接管时一律旁观）",
        STARTUP_DELAY.as_secs(),
        WATCH_INTERVAL.as_secs(),
        BAD_GRACE.as_secs(),
        "120/121"
    );
    loop {
        let wait = if first { STARTUP_DELAY } else { WATCH_INTERVAL };
        tokio::time::sleep(wait).await;
        first = false;
        if *client.body_link().borrow() {
            // 本体链路断了：等重连（重连会换新 client，这个任务会被 abort 后重建）
            bad_since = None;
            continue;
        }
        let busy = active.lock().await.is_some() || local_mapping.lock().await.is_some();
        let input = {
            let mut guard = state.lock().await;
            let busy = busy || guard.dispatching_task.is_some();
            let snapshot_fresh = guard.status_fresh();
            let body_online = guard.body_status_fresh();
            let loc_status = guard.loc_status;
            let target = guard.locate_target.clone();
            // 已经有载图在飞（可能是派单守卫或平台指令刚发起的）：这轮就等它。
            // 不按图分：「载的是另一张图」同样要再吃一份内存（换图还不释放旧图）。
            let flight_in_progress = guard.locate_flight_active().is_some();
            WatchInput {
                loc_status,
                snapshot_fresh,
                body_online,
                body_idle: guard.body_idle,
                ctrl_source: guard.ctrl_source,
                active_map: guard.active_map.clone(),
                target_on_body: target.as_deref().and_then(|map| guard.body_has_map(map)),
                target,
                busy,
                bad_for: None,
                moved_for: guard.moved_for(),
                startup_pass: startup_pass && started.elapsed() < STARTUP_PASS_WINDOW,
                flight_in_progress,
                backoff_left: next_attempt_at
                    .map(|at| at.saturating_duration_since(Instant::now())),
            }
        };
        // 维护「连续不健康」的起点：正常 / 本体离线 / 忙的时候都清零
        let unhealthy = input.snapshot_fresh
            && input.body_online
            && !mapping::loc_status_ready(input.loc_status)
            && !input.busy;
        if unhealthy {
            bad_since.get_or_insert_with(Instant::now);
        } else {
            bad_since = None;
        }
        let input = WatchInput {
            bad_for: bad_since.map(|at| at.elapsed()),
            ..input
        };

        match decide(&input) {
            Decision::Ready => {
                if input.snapshot_fresh
                    && !reported_ready
                    && mapping::loc_status_ready(input.loc_status)
                {
                    info!(
                        "定位看门狗：定位正常（status={}，本体载的是 {}）",
                        input.loc_status,
                        input
                            .active_map
                            .as_deref()
                            .or(input.target.as_deref())
                            .unwrap_or("（未知）")
                    );
                    reported_ready = true;
                }
                if input.active_map.is_some() {
                    // 已经确认了载的是哪张图：启动自检没有意义了
                    startup_pass = false;
                }
                failures = 0;
                next_attempt_at = None;
            }
            Decision::Wait(reason) => {
                if reason == LOCALIZE_FAILED {
                    if !reported_locate_failed {
                        warn!(
                            "定位看门狗：本体报重定位失败（status={}）——狗多半不在建图时的位姿 / \
                             地图覆盖范围内。不再自动重载地图（每次常驻 6.5~8.8 GB，而且重载也\
                             解决不了这个问题）；请把狗摆回地图范围，或用遥控器摆好位姿后点\
                             「重新定位」",
                            input.loc_status
                        );
                        reported_locate_failed = true;
                    }
                } else {
                    reported_locate_failed = false;
                }
                debug!(
                    "定位看门狗：本轮不动作（{reason}；status={}，持续 {}ms）",
                    input.loc_status,
                    input.bad_for.unwrap_or_default().as_millis()
                );
                // 本体说 120/121 说明它自己在载图 / 重定位：等它，别当成失败
                if input.snapshot_fresh && !mapping::loc_status_ready(input.loc_status) {
                    reported_ready = false;
                }
            }
            Decision::Relocalize { target, startup } => {
                startup_pass = false;
                let outcome = relocalize(
                    &client,
                    &state,
                    &target,
                    &map_root,
                    startup,
                    input.loc_status,
                    // 同一张图已经失败过：**强制**重启一次定位节点，把上一份地图占的
                    // 6.5~8.8 GB 还回去（否则每失败一次就再叠一份，直到 OOM）
                    failures > 0,
                )
                .await;
                match outcome {
                    WatchOutcome::Settled => {
                        failures = 0;
                        next_attempt_at = None;
                        reported_ready = false;
                    }
                    WatchOutcome::GaveWay => {
                        // 派单接管了：既不记成功（没坐实 active_map）也不记失败（不退避）——
                        // 但我们登记的那次载图**不清**（就等着派单那边 join 进来等收敛），
                        // 只按冷却期歇一会，别在人家刚接手 15s 后又插一脚。
                        failures = 0;
                        next_attempt_at = Some(Instant::now() + GAVE_WAY_COOLDOWN);
                    }
                    WatchOutcome::Failed => {
                        failures = failures.saturating_add(1);
                        let backoff = backoff_for(failures);
                        next_attempt_at = Some(Instant::now() + backoff);
                        if failures == 1 {
                            warn!(
                                "定位看门狗：自动载图定位失败（map={target}），{}s 后重试；\
                                 之后每失败一次退避翻倍（封顶 {}s）",
                                backoff.as_secs(),
                                RETRY_BACKOFF_MAX.as_secs()
                            );
                        } else {
                            debug!(
                                "定位看门狗：第 {failures} 次自动载图定位失败（map={target}），\
                                 {}s 后重试",
                                backoff.as_secs()
                            );
                        }
                    }
                }
                // 无论成败都重新计「持续不健康」：下一轮至少再等一个宽限
                bad_since = None;
            }
        }
    }
}

/// 一次自动载图定位的结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchOutcome {
    /// 载进去了、定位也收敛了（`active_map` 已经坐实）
    Settled,
    /// 让路：
    ///
    /// - 中途有派单进来：**让路**给派单守卫（已发出去的 `4030` 本体照样继续收敛）；
    /// - 或者本想到动手时发现**同一张图已经有一次载图在飞**（别人发的）：等它，不发第二条。
    ///
    /// 既不算成功（不敢写 `active_map`）也不算失败（不进退避）——接下来由派单那边 / 那个
    /// 在飞的那次自己把结论坐实，我们不跟它抢。
    GaveWay,
    /// 失败（被拒 / 超时 / SLAM 报错）：按指数退避重试
    Failed,
}

/// 真的去载图定位。
async fn relocalize(
    client: &Arc<ZhProClient>,
    state: &Shared<RobotState>,
    target: &str,
    map_root: &str,
    startup: bool,
    loc_status: i64,
    force_restart: bool,
) -> WatchOutcome {
    let path = mapping::default_map_path(map_root, target);
    if startup {
        info!(
            "定位看门狗：启动自检——定位正常但确认不了本体载的哪张图（本体重启过 / 没有留痕），\
             按目标图主动载一次 map={target}"
        );
    } else {
        info!(
            "定位看门狗：定位持续不健康（status={loc_status}），自动重新载图定位 map={target} → {path}"
        );
    }
    // 与派单守卫串行：两边同时发 `4030` 会互相推翻
    let lock = state.lock().await.locate_lock.clone();
    let _guard = lock.lock().await;
    {
        // 拿到锁后再看一眼：这一小会儿里可能已经有人把定位弄好了
        let guard = state.lock().await;
        let ready = guard.status_fresh() && mapping::loc_status_ready(guard.loc_status);
        if startup {
            if guard.active_map.is_some() {
                info!(
                    "定位看门狗：启动自检不用做了（已经确认本体载的是 {}）",
                    guard.active_map.as_deref().unwrap_or_default()
                );
                return WatchOutcome::Settled;
            }
        } else if ready {
            info!("定位看门狗：定位已经恢复（status=100），跳过本次载图");
            return WatchOutcome::Settled;
        }
    }
    // 已经有载图在飞（派单守卫 / 平台指令 / 另一次自愈）：**等它收敛**，不再发第二条。
    // 锁只挡「同时发」，挡不住「一前一后各发一条」——每多发一条就是一份完整的地图
    // 进内存（现场那张 5.9 GB 的图被连载几次就把 16 GB 的算法机打爆）。
    // 不按图分：「载的是另一张图」同样要再吃一份内存，换图还不释放旧图。
    {
        let mut guard = state.lock().await;
        if let Some(flight) = guard.locate_flight_active() {
            info!(
                "定位看门狗：{} 已经在载图定位（map={}），等它收敛，不再重复发 4030",
                flight.source.label(),
                flight.map
            );
            return WatchOutcome::GaveWay;
        }
    }
    // 等锁的这段时间里人可能已经拿起遥控器 / APP 了：`1204` 会把控制权抢过来，
    // `1302 cmd=62` 又切成导航模式，狗当场停住（现场「走着走着就停了」）。再判一次。
    let now = { takeover_guard(&*state.lock().await) };
    if let Err(reason) = now {
        info!("定位看门狗：动手前现场变了（{reason}），这次不载图、不抢控制权（map={target}）");
        return WatchOutcome::GaveWay;
    }
    // ⚠️ 登记必须排在「重启定位节点」**之前**：那一步最长 26s + 5s 沉降，这段时间里
    // 派单守卫 / 平台指令若也来一次，它们看不到登记就会各自再发一条 `4030`。
    let Some(flight_id) = state.lock().await.begin_locate_flight(
        target,
        LocateSource::Watch,
        LOCATE_TIMEOUT
            + crate::body::locate::LOCATE_READY_TIMEOUT
            + crate::body::locate::LOCATE_READY_SETTLE,
    ) else {
        info!("定位看门狗：刚拿到锁就有人先登记了载图（map={target}），这次不载");
        return WatchOutcome::GaveWay;
    };
    // 载图前先把定位节点重启一次（`[body] restart_locate_before_load`，默认关）：
    // 一张图常驻 6.5~8.8 GB，不重启再载第二张就把 16 GB 的算法机顶到 OOM。
    // 「目标图」的业务 ID 可能没有（只拿到目录名）：map_matches 三种写法都认
    let target_id = state
        .lock()
        .await
        .locate_target_id
        .clone()
        .unwrap_or_default();
    if let Err(error) = crate::body::locate::restart_locate_node(
        client,
        state,
        &target_id,
        &path,
        &format!("map={target}"),
        force_restart,
    )
    .await
    {
        warn!("定位看门狗：{error}");
        state.lock().await.finish_locate_flight(flight_id);
        return WatchOutcome::Failed;
    }
    // 重启定位节点最长 ~26s（算法机起 TensorRT + 模型）：这段时间里人完全可能把遥控器
    // 拿起来。发 `1204` 之前再判一次，抢了人家的控制权比「这一轮没自愈」贵得多。
    let now = { takeover_guard(&*state.lock().await) };
    if let Err(reason) = now {
        warn!(
            "定位看门狗：等定位节点的这段时间里现场变了（{reason}），放弃这次载图（map={target}）"
        );
        state.lock().await.finish_locate_flight(flight_id);
        return WatchOutcome::GaveWay;
    }
    // 与派单守卫同一套前置（少一条就会被网关静默丢弃，现场表现为「4030 没回执、
    // 定位状态一直不动」）：
    //   ① `1302 cmd=62` 切导航模式（本体停在通用模式时载不了图；顺序必须是先切再载图）
    //   ② `1204` 取 RoamerX 控制权 —— `4030` 在 4000~5999 非白名单区间，没控制权直接丢
    if let Err(error) = crate::zhpro::teleop::enter_navigation_mode(client).await {
        warn!("定位看门狗：载图前切导航模式失败（本体可能停在通用模式）: {error}");
    }
    if let Err(error) = client.ensure_control().await {
        warn!("定位看门狗：取 RoamerX 控制权失败（4030 可能被网关丢弃）: {error}");
    }
    // 先订阅再发 4030：否则可能漏掉「120/121 → 100」那几帧
    let mut rx = client.subscribe();
    match mapping::load_map(client, &path, None).await {
        Ok(Some(_)) => debug!("定位看门狗：4030 已受理（4031 回执），等定位收敛"),
        Ok(None) => debug!("定位看门狗：4030 未在回执窗口内应答，继续等 5009 定位状态"),
        Err(error) => {
            warn!("定位看门狗：载图被本体拒绝（map={target}）：{error}");
            state.lock().await.finish_locate_flight(flight_id);
            return WatchOutcome::Failed;
        }
    }
    // 等收敛；一旦有派单进来立刻让路（别让人家卡在我们的锁上）
    let deadline = tokio::time::Instant::now() + LOCATE_TIMEOUT;
    // 4030 刚发出去时本体还会再推上一轮的 `100`（实测 400ms 就有一帧，比原来 300ms 的
    // 沉降窗口还晚），那一帧不能当「新图已经载好」——否则会把 `active_map` 写成错的那张，
    // 派单就会跳过重定位。与派单守卫共用同一套判据（见 `mapping::LocateSettle`）。
    let mut settle = mapping::LocateSettle::new(mapping::LOCATE_SETTLE_GRACE);
    let mut last = loc_status;
    let mut gate = crate::zhpro::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            warn!(
                "定位看门狗：重新载图定位超时（{}s，最后状态 {}，map={target}）",
                LOCATE_TIMEOUT.as_secs(),
                mapping::describe_loc_status(last)
            );
            state.lock().await.finish_locate_flight(flight_id);
            return WatchOutcome::Failed;
        }
        let env = match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => env,
            Ok(Err(_)) => {
                state.lock().await.finish_locate_flight(flight_id);
                return WatchOutcome::Failed;
            }
            Err(_) => continue,
        };
        if env.head.msg_type != crate::zhpro::protocol::T_TASK_STATUS {
            continue;
        }
        let Some(frame) = crate::zhpro::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if !gate.accept(&frame).accepted {
            continue;
        }
        last = frame.loc_status;
        if state.lock().await.dispatching_task.is_some() {
            info!("定位看门狗：有派单进来，让路（已发的 4030 由本体继续收敛，map={target}）");
            return WatchOutcome::GaveWay;
        }
        if settle.accept(last) {
            // 真载进去了才算数：目标图是目录名，但**上报给平台的图名**优先用业务 ID
            // （否则任务实时地图会一直提示「本体载图 ≠ 路线地图」）
            state.lock().await.mark_loaded_by_dir(target);
            state.lock().await.finish_locate_flight(flight_id);
            info!("定位看门狗：重新载图定位成功（map={target}，status={last}）");
            return WatchOutcome::Settled;
        }
        if mapping::loc_status_fatal(last) {
            warn!(
                "定位看门狗：本体报定位失败（{}，map={target}）——多半是狗不在建图时的位置、\
                 或位姿要重置（本体日志里常是 `13138 Relocalization failed, please reset`）。\
                 看门狗会按退避继续重试；现场也可以用遥控器摆好位姿后手动点「重新定位」",
                mapping::describe_loc_status(last)
            );
            state.lock().await.finish_locate_flight(flight_id);
            return WatchOutcome::Failed;
        }
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;

    fn ready_input() -> WatchInput {
        WatchInput {
            loc_status: 100,
            snapshot_fresh: true,
            body_online: true,
            body_idle: true,
            ctrl_source: Some(2),
            active_map: Some("MAP-ZJ-01@v2.1".to_string()),
            target: Some("MAP-ZJ-01@v2.1".to_string()),
            target_on_body: Some(true),
            busy: false,
            bad_for: None,
            moved_for: None,
            startup_pass: false,
            flight_in_progress: false,
            backoff_left: None,
        }
    }

    fn bad_input(status: i64, bad_for_s: u64) -> WatchInput {
        WatchInput {
            loc_status: status,
            bad_for: Some(Duration::from_secs(bad_for_s)),
            ..ready_input()
        }
    }

    /// 定位正常 + 确认得了载的是哪张图 → 什么都不做（这就是「派单时不再重定位」的判据）
    #[test]
    fn ready_and_confirmed_is_left_alone() {
        assert_eq!(decide(&ready_input()), Decision::Ready);
    }

    /// 启动自检：定位正常但确认不了载的哪张图 → 主动载一次目标图
    #[test]
    fn startup_pass_confirms_the_target_when_the_map_is_unknown() {
        let input = WatchInput {
            active_map: None,
            startup_pass: true,
            ..ready_input()
        };
        assert_eq!(
            decide(&input),
            Decision::Relocalize {
                target: "MAP-ZJ-01@v2.1".to_string(),
                startup: true
            }
        );
    }

    /// 启动自检不打断人工操作：遥控器在开 / 本体不空闲 / 有任务在跑都不动手
    #[test]
    fn startup_pass_never_interrupts_humans_or_tasks() {
        let base = WatchInput {
            active_map: None,
            startup_pass: true,
            ..ready_input()
        };
        for (label, input) in [
            (
                "遥控器在开",
                WatchInput {
                    ctrl_source: Some(3),
                    ..base.clone()
                },
            ),
            (
                "本体不空闲",
                WatchInput {
                    body_idle: false,
                    ..base.clone()
                },
            ),
            (
                "任务/派单进行中",
                WatchInput {
                    busy: true,
                    ..base.clone()
                },
            ),
        ] {
            assert!(
                matches!(decide(&input), Decision::Wait(_)),
                "{label} 时不该动定位"
            );
        }
        // 过了启动自检窗口（startup_pass=false）就更不会动
        assert_eq!(
            decide(&WatchInput {
                startup_pass: false,
                ..base
            }),
            Decision::Ready
        );
    }

    /// `120/121`（本体自己在载图 / 重定位）**永远不动手**：再发一条就是同时载两份地图
    ///
    /// 以前这里给 90s 宽限，超了就抢着发 `4030`。现场那张 5.9 GB 的图每载一次就要
    /// 8~13 GB，本体自己载着的时候我们再发一条 → `robot_localization` 直接被 OOM 杀掉，
    /// 杀掉后 `robot-launch` 重启节点又自己载一遍 → 又 120/121 → 又抢 → 死循环。
    #[test]
    fn a_body_that_is_loading_is_never_nudged() {
        // 刚进入 120/121：等
        assert_eq!(decide(&bad_input(121, 20)), Decision::Wait(BODY_LOADING));
        // 载了很久也不抢（不管多久都不升级成 Relocalize）
        assert_eq!(decide(&bad_input(120, 3600)), Decision::Wait(BODY_LOADING));
        // 105 定位丢失：10s 就动手
        assert_eq!(decide(&bad_input(122, 5)), Decision::Wait(GRACE_REASON));
        assert!(matches!(
            decide(&bad_input(122, 12)),
            Decision::Relocalize { .. }
        ));
    }

    /// 本体自己已判「重定位失败」（`210`/`203`）：**永不自动重载**
    ///
    /// 那是「图载进去了、但 SLAM 在这张图上认不出自己在哪」—— 重载同一张图只会复现
    /// （`120 → 121 → 210`），每次白吃一份 6.5~8.8 GB。2026-12-04 18:04–18:16 现场就是
    /// 这样每 2~3 分钟重载一次（`.234` 那张图载一次常驻 6.9 GB），把算法机推到 OOM 边上。
    /// 交给人：把狗摆回地图范围内，或摆好位姿后点「重新定位」。
    #[test]
    fn a_body_that_failed_to_relocalize_is_not_reloaded_over_and_over() {
        for status in [203, 210] {
            // 宽限到了也不动手
            assert_eq!(
                decide(&bad_input(status, 30)),
                Decision::Wait(LOCALIZE_FAILED),
                "status={status} 是「狗不在图上」，重载救不了"
            );
            // 已验证「等再久」也一样（不是「过一会儿就重试」）
            assert_eq!(
                decide(&bad_input(status, 3600)),
                Decision::Wait(LOCALIZE_FAILED),
                "status={status} 不该随时间升级成 Relocalize"
            );
        }
        // 对照：`0/1`（图没载）与 `122`（图在、定位丢了）仍然自愈
        for status in [0, 1, 122] {
            assert!(
                matches!(decide(&bad_input(status, 30)), Decision::Relocalize { .. }),
                "status={status} 属于可自愈的那一类"
            );
        }
    }

    /// 不健康时：没有目标图 / 目标图不在本体上 / 退避中都等，不硬发 4030
    #[test]
    fn unhealthy_waits_when_it_cannot_act() {
        let mut input = bad_input(122, 30);
        input.target = None;
        assert!(matches!(decide(&input), Decision::Wait(_)));

        let mut input = bad_input(122, 30);
        input.target_on_body = Some(false);
        assert!(matches!(decide(&input), Decision::Wait(_)));

        let mut input = bad_input(122, 30);
        input.backoff_left = Some(Duration::from_secs(20));
        assert!(matches!(decide(&input), Decision::Wait(_)));

        // 4030 会让狗当场顿一下：遥控器在开就不动手
        let mut input = bad_input(122, 30);
        input.ctrl_source = Some(3);
        assert!(matches!(decide(&input), Decision::Wait(_)));
    }

    /// 人正遥控着（里程在涨）就不动位姿
    ///
    /// 现场 2026-12：`ctrl_source = 1`（APP / 平板）在**待命时也是 1**，只挡 `3` 挡不住
    /// 人工遥控。以前看门狗就在这种时刻（人开着车、定位掉到 122）发了
    /// `1204` + `1302 cmd=62` + `4030`，狗当场停住，操作员得重新去拿控制权。
    #[test]
    fn a_body_that_just_moved_is_never_relocalized() {
        let input = WatchInput {
            moved_for: Some(Duration::from_secs(3)),
            ..bad_input(122, 120)
        };
        assert_eq!(decide(&input), Decision::Wait(MOVING));

        // 停下来超过宽限 = 这一轮人工操作收手了，后台自愈可以动手
        let input = WatchInput {
            moved_for: Some(MOVED_GRACE + Duration::from_secs(1)),
            ..bad_input(122, 120)
        };
        assert!(matches!(decide(&input), Decision::Relocalize { .. }));
    }

    /// 启动自检同样让路给正在动的人力
    #[test]
    fn startup_pass_does_not_interrupt_someone_driving() {
        let input = WatchInput {
            active_map: None,
            startup_pass: true,
            moved_for: Some(Duration::from_secs(10)),
            ..ready_input()
        };
        assert_eq!(decide(&input), Decision::Wait(MOVING));
    }

    /// `decide` 与真正发 `1204` 之间可能隔着等锁 / 重启定位节点：动手前再判一次
    #[test]
    fn the_last_check_before_taking_control_catches_a_human() {
        use std::time::Instant;

        assert_eq!(takeover_guard(&bare_state()), Ok(()));

        let mut state = bare_state();
        state.moved_at = Some(Instant::now());
        assert_eq!(takeover_guard(&state), Err(MOVING));

        let mut state = bare_state();
        state.ctrl_source = Some(3);
        assert_eq!(takeover_guard(&state), Err(CONTROL_HELD));

        let mut state = bare_state();
        state.body_idle = false;
        state.status_at = Some(Instant::now());
        assert_eq!(takeover_guard(&state), Err("本体不空闲（还有任务占着）"));

        let mut state = bare_state();
        state.dispatching_task = Some("TK-1".to_string());
        assert_eq!(takeover_guard(&state), Err("有派单进来"));

        // 本体离线（1315 断）：不知道谁在控制，宁可不动
        let mut state = bare_state();
        state.body_status_at = None;
        assert_eq!(
            takeover_guard(&state),
            Err("本体状态不新鲜（不知道是谁在控制）")
        );
    }

    /// `decide` 之后人拿起遥控器 / APP：`relocalize` 里那道复核必须拦住，
    /// 一个 `1204` / `1302 cmd=62` / `4030` 都不能发出去
    #[tokio::test]
    async fn a_human_who_picks_up_the_remote_before_the_4030_is_left_alone() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["2026_11_10_16_15_06".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let state = shared_state();
        // 人正开着狗（1315 里程刚在涨）
        state.lock().await.moved_at = Some(std::time::Instant::now());
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            relocalize(
                &client,
                &state,
                "2026_11_10_16_15_06",
                "/ota/alg_data/map",
                false,
                122,
                false,
            ),
        )
        .await
        .expect("不该超时");
        assert_eq!(outcome, WatchOutcome::GaveWay);
        let log = events.lock().await.clone();
        for forbidden in ["1204", "1302:62", "4030"] {
            assert!(
                !log.iter().any(|event| event == forbidden),
                "人在遥控时不该发 {forbidden}（会抢控制权 / 切导航模式）：{log:?}"
            );
        }
        // 也没登记「载图在飞」，否则派单守卫会白白等它
        assert!(
            state
                .lock()
                .await
                .locate_flight_in_progress("2026_11_10_16_15_06")
                .is_none()
        );
    }

    /// 本体离线 / 没有可信快照：一切判断都不作数
    #[test]
    fn offline_or_stale_snapshot_is_not_a_reason_to_relocalize() {
        let mut input = bad_input(122, 60);
        input.body_online = false;
        assert!(matches!(decide(&input), Decision::Wait(_)));

        let mut input = bad_input(122, 60);
        input.snapshot_fresh = false;
        assert!(matches!(decide(&input), Decision::Wait(_)));
    }

    fn bare_state() -> RobotState {
        use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, FileConfig};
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
        state.active_map_file = None; // 单元测试不碰真实留痕文件
        state.locate_target = Some("2026_11_10_16_15_06".to_string());
        // `relocalize` 动手前会再判一次「现场还是不是那个现场」（`takeover_guard`）：
        // 这里给一个「本体在线、空闲、没人在动」的干净现场。
        state.body_status_at = Some(std::time::Instant::now());
        state.body_idle = true;
        state
    }

    fn shared_state() -> Shared<RobotState> {
        Arc::new(tokio::sync::Mutex::new(bare_state()))
    }

    /// 真的载进去并收敛了，才写 `active_map`（派单之后就会「一致 → 直接放行」）
    #[tokio::test]
    async fn successful_self_heal_confirms_the_active_map() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["2026_11_10_16_15_06".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let state = shared_state();
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            relocalize(
                &client,
                &state,
                "2026_11_10_16_15_06",
                "/ota/alg_data/map",
                false,
                121,
                false,
            ),
        )
        .await
        .expect("不该超时");
        assert_eq!(outcome, WatchOutcome::Settled);
        assert_eq!(
            state.lock().await.active_map.as_deref(),
            Some("2026_11_10_16_15_06")
        );
        let log = events.lock().await.clone();
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .unwrap_or_else(|| panic!("应该发过 4030：{log:?}"));
        // `4030` 之前必须先切导航模式、拿 RoamerX 控制权，否则网关会静默丢弃
        // （现场 2026-12-02 首次上线就是这么「4030 没回执、loc 一直 0」的）
        let control = log
            .iter()
            .position(|event| event == "1204")
            .unwrap_or_else(|| panic!("4030 之前应取控制权：{log:?}"));
        assert!(control < locate, "取控制权要在 4030 之前：{log:?}");
        assert!(
            log[..locate].iter().any(|event| event == "1302:62"),
            "载图前要先切导航模式：{log:?}"
        );
    }

    /// 重定位途中来了派单：立刻让路（不写 `active_map`、不记失败），别让人家卡在我们的锁上
    #[tokio::test]
    async fn gives_way_when_a_dispatch_arrives_mid_relocalize() {
        let (host, _events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["2026_11_10_16_15_06".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let state = shared_state();
        state.lock().await.dispatching_task = Some("TK-1".to_string());
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            relocalize(
                &client,
                &state,
                "2026_11_10_16_15_06",
                "/ota/alg_data/map",
                false,
                121,
                false,
            ),
        )
        .await
        .expect("让路不该等到超时");
        assert_eq!(outcome, WatchOutcome::GaveWay);
        assert!(
            state.lock().await.active_map.is_none(),
            "让路时不能凭 4030 回执就写 active_map（还没坐实）"
        );
    }

    /// 别人已经在给这张图载图（派单守卫 / 平台指令）：看门狗不再发第二条 4030
    #[tokio::test]
    async fn joins_an_in_flight_load_instead_of_sending_another_4030() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["2026_11_10_16_15_06".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
        let state = shared_state();
        // 派单守卫刚发过一条 4030，还在等收敛
        assert!(
            state
                .lock()
                .await
                .begin_locate_flight(
                    "2026_11_10_16_15_06",
                    LocateSource::Guard,
                    Duration::from_secs(30),
                )
                .is_some()
        );
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            relocalize(
                &client,
                &state,
                "2026_11_10_16_15_06",
                "/ota/alg_data/map",
                false,
                121,
                false,
            ),
        )
        .await
        .expect("不该超时");
        assert_eq!(outcome, WatchOutcome::GaveWay);
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "4030"),
            "已经有载图在飞时不该再发 4030：{log:?}"
        );
        // 别人的登记不能被我们清掉（不然它等的那次就没人管了）
        assert!(
            state
                .lock()
                .await
                .locate_flight_in_progress("2026_11_10_16_15_06")
                .is_some()
        );
    }

    /// 退避：20s 起步，逐次翻倍，封顶 600s
    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_for(1), Duration::from_secs(20));
        assert_eq!(backoff_for(2), Duration::from_secs(40));
        assert_eq!(backoff_for(3), Duration::from_secs(80));
        assert_eq!(backoff_for(6), RETRY_BACKOFF_MAX);
        assert_eq!(backoff_for(100), RETRY_BACKOFF_MAX);
    }

    /// 同一张图已经有一次载图在飞：不再发第二条（每发一条就多一份地图进内存）
    ///
    /// 现场 2026-12-02：看门狗 8 次 + 派单守卫 5 次把同一张 5.9 GB / 409 万点的图
    /// 连载了 19 遍，`robot_localization` 吃到 8.8 GB 后被 OOM 杀掉，OOM 风暴里
    /// GPS 驱动 / RealSense 的 USB 链路一起掉 → `12672 传感器无数据` + 没有相机画面。
    #[test]
    fn a_load_already_in_flight_is_never_started_again() {
        // 不健康、宽限期早就过了：本来该动手，但在飞 → 等
        let input = WatchInput {
            flight_in_progress: true,
            ..bad_input(122, 120)
        };
        assert_eq!(
            decide(&input),
            Decision::Wait("同一张图的载图定位已经在飞，等它收敛")
        );

        // 启动自检同理：别人刚发起的载图已经在确认这张图了
        let input = WatchInput {
            active_map: None,
            startup_pass: true,
            flight_in_progress: true,
            ..ready_input()
        };
        assert_eq!(
            decide(&input),
            Decision::Wait("同一张图的载图定位已经在飞，等它收敛")
        );

        // 没有在飞时该动手就动手（基准线，证明上面两条不是“永远不动手”）
        assert!(matches!(
            decide(&bad_input(122, 120)),
            Decision::Relocalize { .. }
        ));
    }
}
