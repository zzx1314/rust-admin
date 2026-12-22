//! 定位门禁：载图定位、初始位姿解析与地图匹配。

use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use serde_json::Value;

use crate::zhpro::protocol::*;
use crate::*;

/// 定位收敛等待上限：设备被搬运后重定位通常 10~30s，超过就该判失败而不是干等
pub(crate) const LOCATE_TIMEOUT: Duration = Duration::from_secs(60);

/// 自动重定位最多试几次（含首次）
///
/// 现场 SLAM 有一定概率第一轮不收敛（贴着墙 / 特征太少），自动再试一次能消掉大部分
/// 「必须人工点重新定位」的情况；再多就只是把异常拖长，不如早点把原因报给运维。
pub(crate) const LOCATE_ATTEMPTS: u32 = 2;

/// 两次自动重定位之间的间隔：给本体把上一轮「重定位中」的现场清干净
pub(crate) const LOCATE_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// 载图前重启定位节点时，等它起来（`5009` 报 `0 Idle` / `1 Standby`）的上限
///
/// 实测 `robot-launch restart localization` 到节点能接 `4030` 约 26 s
/// （加载 TensorRT 引擎 + 模型），留 90 s 余量（`mapping` 一起重载时更慢）。
pub(crate) const LOCATE_READY_TIMEOUT: Duration = Duration::from_secs(90);

/// 节点报「就绪」之后再等一小会儿才发 `4030`
///
/// 现场（2026-12-02 11:43）：`localization` 刚起来就会推 `0 Idle`，但它的 `4030`
/// 订阅还没建立好——我们那条 `4030` 拿到了 `4031` 回执，本体却**没有开始载图**
/// （`loc` 一直停在 0，60 s 后判超时）。等几秒再发就正常了。
/// 这一段只在**真的重启过**之后付（换图才走这条路）。
pub(crate) const LOCATE_READY_SETTLE: Duration = Duration::from_secs(5);

/// 人工驾驶留痕「只切导航模式」之后，看多久的 `5009` 确认定位没被重置
///
/// `5009` 是 500ms 周期，切模式若会把定位上下文清掉，那几帧通常 1~2s 内就到；
/// 但 2026-12-22 现场（`.236` / 固件 `Hermes_M_v0.3.2`）实测 `1302 cmd=62` 发出去
/// 3.85s 后才把 `loc` 从 100 变成 121：3s 窗口会误判「定位没被重置」，放行 `5000`
/// 之后本体随即报 `localization not ready: not converged`。放到 5s（与载图沉降
/// `LOCATE_SETTLE_GRACE` 同宽）覆盖这个延迟，又不至于让派单在快路径上白等。
pub(crate) const LOCATE_MODE_SETTLE: Duration = Duration::from_secs(5);

/// 平台下发的初始位姿：`initialPose: { x, y, heading }`（heading 单位度，与路线航点一致）
///
/// 缺字段或未下发时返回 `None`，交给 SLAM 读取上一份位姿文件做完整重定位。
pub(crate) fn parse_initial_pose(value: Option<&Value>) -> Option<Pose> {
    let pose = value?;
    let x = pose.get("x").and_then(Value::as_f64)?;
    let y = pose.get("y").and_then(Value::as_f64)?;
    let heading = pose.get("heading").and_then(Value::as_f64).unwrap_or(0.0);
    Some(Pose::new(x, y, heading.to_radians()))
}

/// 巡检起步前的定位守卫（**自动**：执行计划时不依赖人工点「重新定位」）。
///
/// 判据是「**这条路线绑的那张图** + 定位收敛到 `100`」，缺一项就当场 `4030 op=1` 载图
/// 重定位：
/// - 定位没收敛（`121/122/203…`）→ 重定位；
/// - 已收敛但载的不是这张图（`active_map` 对不上）→ 也重定位，否则本体会在错的地图
///   坐标系里跑完整条航线才报错；
/// - 已经是「这张图 + 100」→ 直接放行，**不重载**（重载会把位姿重置回上一份位姿文件）。
///
/// 切导航模式（`1302 cmd=62`）也只在**确定要走 4030** 时才发（见下面第 2 段）：切模式会
/// 把已收敛的定位上下文重置，贴在前面无条件发的话，「这张图 + 100」这条短路永远命中不了——
/// 现场表现就是每轮重新下发都全量重定位一次，设备页一直挂着「重定位中」（2026-12）。
///
/// `active_map` 是**我们自己最后一次成功载入的图**（5009 里没有地图字段可查）。若有人在
/// 遥控器上换了图，这里看不出来——但巡检 `5000 kind=4` 起步时本体会按路线再
/// `load_localization_map` 一次，所以那里才是最终保障，这层只负责「别在错图上秒失败」。
///
/// 重定位默认下发**零四元数**（[`Pose::unspecified`]），由 SLAM 读上一份位姿文件做完整
/// 重定位——现场绝大多数「设备没动过，只是没载图 / 定位丢了」靠这条自愈。平台显式下发了
/// `initialPose` 时以平台为准（设备被搬动过的场景）。
///
/// 不收敛会再自动试一次（SLAM 有一定概率第一轮不收敛）；`203/210` 是 SLAM 明确失败，
/// 不白等第二轮。
///
/// `timeout` 是**单次**载图重定位等收敛的上限，来自计划级 `tasks.locate_timeout_secs`
/// （载荷 `locateTimeoutSecs`，默认 60s）。走廊 / 长直道这类特征重复的路段，完整
/// 重定位经常要 90~180s，固定 60s 会把「慢」当成「失败」（现场表现为定位连接超时）。
///
/// 判「定位现在好不好」优先用**缓存的那一帧 5009**（`RobotState::status_fresh`，3s 窗口）：
/// 派单时手上那帧就是 0.1~0.5s 前的，再为它等一次下一帧（最多 2s）纯属空转。
/// 快照过期（客户端刚启动 / 本体刚重连）才回去等下一帧。
///
/// 这一段同时是「问看门狗要状态」的那一步：`loc_state` + `active_map` 都是
/// [`crate::body::locate_watch`] 一直在维护的（它在启动时 / 空闲时已经把它修好了），
/// 所以这里的常见路径是「一致 → 直接放行」，不会再有 10~30s 的重定位。
/// 反过来，计划地图与本体载的图**不一致**时仍然必须重新载图：否则本体会在错的坐标系里
/// 跑完整条航线才报错。
///
/// 真要载图时先看 [`RobotState::locate_flight`]：已经有载图在飞（看门狗 / 平台指令发起的，
/// 甚至就是刚才让路给这次派单的那一次）就不再发第二条 `4030`——每多发一条本体就多载一份
/// 完整地图，现场那张 5.9 GB 的图连载几次就把算法机打爆（OOM 后 GPS / 相机链路一起掉，
/// 表现为 `12672 传感器无数据` + 没有画面）。同一张图 → **等它收敛**；载的是**另一张图**
/// → **放弃**（两份地图同时进内存更糟）。本体自己在载图（`120/121`，我们没登记过，多半是
/// `robot-launch` 重启节点后节点自己载的）也**放弃**：等它出结论，平台「定位重试」会重派。
///
/// ⚠️ **被人工遥控过（`manual_drive`）时只切导航模式、不重载地图**：人用遥控器 / APP /
/// 平台摇杆开过之后本体停在 `remote`（遥控 / 通用）模式，这个模式下它照样报 `loc=100`，
/// 但 nav2 的 `cmd_vel` 被运控丢掉（2026-12-03 `TK-1202-26`：受理了 `5000`、5009 一路
/// `running/navigating/loc=100`，底盘一厘米不动）。所以「同图 + 100 + 遥控过」仍然必须发
/// `1302 cmd=62`——但**不必**再 `4030` 重载地图：载一次就在 `robot_localization` 里常驻
/// 6.5~8.8 GB，2026-12-04 现场那张 5.9 GB 的图被「遥控留痕 → 强制重定位」来回载了几遍，
/// 第三次直接把 16 GB 的算法机打进 OOM（整栈重启、任务报「定位未就绪」）。
/// 切完模式用 [`crate::zhpro::mapping::loc_status_after_mode_switch`] 看一小段 `5009`：
/// 定位还是 `100` 就到此为止，真被重置了才退回下面那条全量载图重定位（不会回到
/// 「受理了任务却不动底盘」）。
///
/// 返回 `(定位状态, 本次是否真的载图定位过)`。
pub(crate) async fn ensure_localized(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    map_id: &str,
    map_path: &str,
    initial_pose: Option<Pose>,
    timeout: Duration,
) -> Result<(i64, bool), String> {
    // 与定位看门狗串行：两边同时发 `4030` 会互相推翻（现场表现是「重定位两次、
    // 还是没收敛」）。锁是按「谁先动定位」排队的，拿不到锁就说明看门狗正在载图，
    // 等它做完这里会重新读状态、多半直接放行。
    let locate_lock = state.lock().await.locate_lock.clone();
    let _locate_guard = locate_lock.lock().await;
    // 把计划地图记成「目标图」：这次定位万一失败，看门狗会拿着它在后台继续重试
    // （平台的「定位重试」重派过来时多半已经好了）。
    // ⚠️ 要记**本体目录名**（`mapPath` 的末段），不能记业务 ID：看门狗按
    // `<map_root>/history_map/<目标>` 推路径，业务 ID 合成出来的目录在本体上不存在。
    let target_dir_opt = crate::zhpro::mapping::candidate_dir_name(map_path)
        .or_else(|| Some(map_id.trim().to_string()).filter(|value| !value.is_empty()));
    if let Some(target) = target_dir_opt.as_deref()
        && !target.is_empty()
    {
        state.lock().await.set_locate_target(target);
    }
    // 4030 在 4000~5999 非白名单区间，必须先拿到 RoamerX 控制权，否则网关静默丢弃
    if let Err(e) = client.ensure_control().await {
        warn!("取 RoamerX 控制权失败（4030 可能被网关丢弃）: {e}");
    }
    // 先取快照再 await，避免把 state 的锁带过 await 点
    let (active_map, cached_status, manual_drive, manual_note) = {
        let guard = state.lock().await;
        (
            guard.active_map.clone(),
            // 最近一帧 5009 够新就直接用，别为了「等下一帧」白花 0~2s：
            // 5009 是 500ms 周期推送，派单时手上那帧通常就是 0.1~0.5s 前的。
            guard.status_fresh().then_some(guard.loc_status),
            // 自上次定位确认以来本体被人工驱动过（遥控器 / APP / 平台摇杆）
            guard.manual_drive_for(),
            // 留痕时的采样（连续第几帧 / 原始读数）：现场判「真开狗还是 1315 噪声」
            guard.manual_drive_note().map(str::to_string),
        )
    };
    let same_map = map_matches(active_map.as_deref(), map_id, map_path);
    let mut loc_status = match cached_status {
        Some(status) => {
            debug!("用缓存 5009 快照判定位（status={status}），不等下一帧");
            Some(status)
        }
        None => crate::zhpro::mapping::latest_loc_status(client, Duration::from_secs(2)).await,
    };
    // ── 人工驾驶留痕：**同图 + 定位已就绪 → 只切导航模式，不重载地图** ──────
    //
    // 「遥控过就必须切模式」这条不能松（见函数文档）：遥控模式下本体照样报 `loc=100`，
    // 但 nav2 的 `cmd_vel` 被运控丢掉。以前这里直接落到下面的全量重定位，代价是每轮
    // 多一次 `4030` = 再多一份 6.5~8.8 GB 的地图进内存（2026-12-04 现场就是这么 OOM 的）。
    //
    // 现在：切完模式看一小段 `5009`，定位还是 `100` 就到此为止；真被重置了才往下走。
    //
    // `mode_checked`：这条快路径已经切过模式、也核过定位了，后面全量载图收敛后**不许**
    // 再补一发 `1302` —— 有些固件切模式会把定位上下文清掉，刚载好的图会被打回 `0`
    // （`a_mode_switch_that_resets_localization_still_reloads_the_map` 回归）。
    let mut mode_checked = false;
    if manual_drive.is_some()
        && same_map
        && loc_status.is_some_and(crate::zhpro::mapping::loc_status_ready)
    {
        mode_checked = true;
        match switch_mode_keeping_localization(client, state, manual_drive, manual_note.as_deref())
            .await
        {
            ModeSwitchOutcome::StillReady(status) => {
                // 位姿没被动过、图还是那张：把上报给平台的图名对准本任务就收工
                let loaded = reported_map_name(map_id, map_path);
                state
                    .lock()
                    .await
                    .set_loaded_map(loaded.as_str(), target_dir_opt.as_deref());
                return Ok((status, false));
            }
            // 切模式把定位重置了：**别再用那份「切之前」的缓存快照**去命中下面
            // 「同图 + 100 直接放行」的短路（那份快照现在已经不成立了）。
            // 记下实际状态（120/121 要留给后面的 `body_loading` 门禁拦住，不能再发 4030）。
            ModeSwitchOutcome::Reset(status) => loc_status = Some(status),
            // 切模式本身失败 / 窗口内没等到 5009：保守按「定位未就绪」走全量载图重定位。
            ModeSwitchOutcome::Unknown => loc_status = Some(0),
        }
    }
    match loc_status {
        // ⚠️ 人工驾驶留痕在**上面**就已经处理过了（只切模式、不载图）；走到这里说明
        // 「没遥控过」或者「切模式之后定位真被重置了」，照旧判是否需要全量载图。
        Some(status) if crate::zhpro::mapping::loc_status_ready(status) && same_map => {
            info!(
                "定位已就绪（status={status}，本体载的就是 {}），跳过 1302 cmd=62 与 4030 载图重定位",
                active_map.as_deref().unwrap_or(map_path)
            );
            // 既然这轮已确认「本体载的就是本任务地图」，就把上报给平台的图名也对准本任务
            // （同一张本体图可能有多条已发布记录 v1.0/v1.1，各是一个业务 ID；心跳里的
            // `map_id` 是平台比对「本体载图 vs 路线地图」的唯一依据）
            let loaded = reported_map_name(map_id, map_path);
            state
                .lock()
                .await
                .set_loaded_map(loaded.as_str(), target_dir_opt.as_deref());
            return Ok((status, false));
        }
        Some(status) if crate::zhpro::mapping::loc_status_ready(status) => info!(
            "定位正常（status={status}）但本体载的不是本任务地图（当前 {}，需要 {}），\
             自动载图重定位 map={map_path}",
            active_map.as_deref().unwrap_or("<未知>"),
            reported_map_name(map_id, map_path)
        ),
        // 本体自己在载图 / 重定位（120/121）：不能再发 4030（会多载一份 6.5~8.8 GB
        // 的地图），交给后面的 `body_loading` 门禁直接放弃本次派单。
        Some(status) if crate::zhpro::mapping::loc_status_loading(status) => info!(
            "定位未就绪（{}，status={status}）：本体正在载图 / 重定位，本次不再重复发 4030（map={map_path}）",
            crate::zhpro::mapping::describe_loc_status(status)
        ),
        Some(status) => info!(
            "定位未就绪（{}，status={status}），自动载图重定位 map={map_path}",
            crate::zhpro::mapping::describe_loc_status(status)
        ),
        None => warn!(
            "没有可信的 5009 定位快照（最近 {}s 内没有新帧），直接尝试自动载图重定位 map={map_path}",
            crate::task::state::STATUS_FRESH.as_secs()
        ),
    }
    // 确定要重定位了，先看有没有**载图在飞**（看门狗 / 平台指令发起的，甚至就是刚才
    // 让路给这次派单的那一次）。
    //
    // 为什么不能“反正锁在我手上就自己发”：每发一条 `4030`，`robot_localization` 就再吃
    // 一份地图。现场 2026-12-02 那张 5.9 GB / 409 万点的图被两个自动重定位源来回载了 19 遍，
    // 内存叠到 8.8 GB 后被 OOM 杀掉，OOM 风暴里 GPS 驱动 / RealSense 的 USB 链路一起掉
    // （平台看到的是「12672 传感器无数据」+ 没有相机画面）。
    //
    // ⚠️ 先把锁的结果取出来再 `if let`：`if let Some(x) = state.lock().await.f()` 会把
    // 那个 `MutexGuard` 的临时值活到整个 `if let` 结束（含 body），后面 `wait_localized`
    // / 写状态就会自锁死（`tokio::sync::Mutex` 不可重入）。
    let in_flight = { state.lock().await.locate_flight_active() };
    if let Some(flight) = in_flight {
        let same_map = target_dir_opt
            .as_deref()
            .is_some_and(|dir| flight.map.trim() == dir.trim());
        if !same_map {
            // 载的是**另一张**图：再发一条就是两份完整地图同时进内存（换图还不释放旧图）。
            // 派单直接放弃，让平台重试（那时那张图多半已经载完了）。
            warn!(
                "{} 正在给另一张图 {} 载图定位，本次派单不再重复载图（map={map_path}）",
                flight.source.label(),
                flight.map
            );
            return Err(format!(
                "{}正在给地图 {} 载图定位，本体同一时刻只允许载一份地图，本次不再重复载图；\
                 请等它出结论后重试",
                flight.source.label(),
                flight.map
            ));
        }
        info!(
            "{} 已经在给这张图载图定位（map={}），等它收敛，不再重复发 4030",
            flight.source.label(),
            flight.map
        );
        let remaining = flight
            .deadline
            .saturating_duration_since(std::time::Instant::now())
            .max(Duration::from_secs(5));
        return match crate::zhpro::mapping::wait_localized(client, remaining).await {
            Ok(status) => {
                // 那一次是别人发的：只坐实结果，**不**替它收尾（`flight: None`）
                Ok(finish_locate(
                    client,
                    state,
                    map_id,
                    map_path,
                    None,
                    status,
                    mode_checked,
                    manual_drive,
                    manual_note.as_deref(),
                )
                .await)
            }
            // 等别人的那次超时了也不许清它的登记：清了下一个触发方就会再载一份
            Err(error) => Err(format!("等已发起的载图定位失败：{error}")),
        };
    }
    // 本体**自己**正在载图 / 重定位（`120/121`，而我们没有登记）：多半是 `robot-launch`
    // 刚重启过定位节点、节点自己在按 `prior_pose` 再载一遍，我们根本没有那次 `4030`。
    // 这时派单**直接放弃**，不重发——再发一条就是本体同时载两份地图（现场 5.9 GB 的图
    // 两下就把 16 GB 的算法机打进 OOM，OOM 风暴里 GPS / 相机 USB 一起掉）。
    // 平台 20s 后的「定位重试」会在它载完之后正常跑起来。
    //
    // ⚠️ 快照过期时**不能只看缓存**：上面为了判「定位好不好」已经读过一帧
    // （`latest_loc_status`，客户端刚启动 / 5009 断了几秒就会走到那条路），那一帧才是现场。
    // 只认 `status_fresh()` 的缓存会把「本体正在载图」漏成「不知道」→ 再发一条 `4030`，
    // 同一份地图并发载两份（这条缝的回归见
    // `a_stale_snapshot_does_not_miss_a_body_that_is_already_loading`）。
    let body_loading = {
        let guard = state.lock().await;
        guard
            .status_fresh()
            .then_some(guard.loc_status)
            .or(loc_status)
            .filter(|status| crate::zhpro::mapping::loc_status_loading(*status))
    };
    if let Some(status) = body_loading {
        let described = crate::zhpro::mapping::describe_loc_status(status);
        warn!(
            "本体正在载图 / 重定位（{described}，status={status}），本次派单不再重复载图\
             （map={map_path}）"
        );
        return Err(format!(
            "本体正在载图 / 重定位（{described}），本体同一时刻只允许载一份地图，\
             本次不再重复载图；请等它出结论（5009 回到 100 或报失败）后由平台\
             「定位重试」重新派单"
        ));
    }
    // ⚠️ 登记必须排在「重启定位节点」**之前**：那一步最长 26s + 5s 沉降，这段时间里
    // 看门狗 / 平台指令若也来一次，它们看不到登记就会各自再发一条 `4030`。
    let flight_id = match target_dir_opt.as_deref() {
        Some(dir) => match state.lock().await.begin_locate_flight(
            dir,
            crate::task::state::LocateSource::Guard,
            timeout.saturating_mul(LOCATE_ATTEMPTS)
                + LOCATE_RETRY_BACKOFF
                + LOCATE_READY_TIMEOUT
                + LOCATE_READY_SETTLE,
        ) {
            Some(id) => Some(id),
            // 拿锁到登记之间被别人抢了（极小概率）：不抢，放弃这一次
            None => {
                warn!("另一路载图定位刚刚开始（map={map_path}），本次派单不再重复载图");
                return Err(
                    "另一路载图定位刚刚开始，本体同一时刻只允许载一份地图，本次不再重复载图；\
                     请等它出结论后重试"
                        .to_string(),
                );
            }
        },
        None => None,
    };
    // 载图前先把定位节点重启一次（`[body] restart_locate_before_load`，默认关）：
    // 一次载图常驻 6.5~8.8 GB，不重启再载第二张就把 16 GB 的算法机顶到 OOM。
    // 重启失败 / 节点没就绪：把登记收掉，后面的重试才能再发。
    if let Err(error) = restart_locate_node(
        client,
        state,
        map_id,
        map_path,
        &format!("map={map_path}"),
        false,
    )
    .await
    {
        if let Some(id) = flight_id {
            state.lock().await.finish_locate_flight(id);
        }
        return Err(error);
    }
    // 确定要重定位了，才切导航模式（`1302 cmd=62`）——顺序必须「先切模式、再 4030」，反过来
    // 等于把刚定位好的位姿作废；而「同一张图 + 100」的现场在上面就返回了，那一发不会发出去。
    if let Err(e) = crate::zhpro::teleop::enter_navigation_mode(client).await {
        warn!("重定位前切导航模式失败（本体可能停在通用模式，5000 会被拒）: {e}");
    }
    let mut last_error = String::new();
    for attempt in 1..=LOCATE_ATTEMPTS {
        if attempt > 1 {
            // 本体还在载图 / 重定位：再发一条 `4030` 会把它正在做的重定位打断，从头再来
            // 一遍 = 又一份完整地图进内存（现场 5.9 GB × 2 就是 OOM 的直接推手）。
            // 这时只继续等，不重发。
            let (ours, loc_now) = {
                let mut guard = state.lock().await;
                // 「在飞的那次是不是我发起的」：不是我的话，`Wait` 等完也不许替它收尾
                let ours = flight_id
                    .is_some_and(|id| guard.locate_flight_active().is_some_and(|f| f.id == id));
                (ours, guard.status_fresh().then_some(guard.loc_status))
            };
            match locate_retry_plan(ours, loc_now) {
                // 本体还在载图：只等，不重发（再发会打断它、等于再来一份地图）
                LocateRetry::Wait => {
                    let status = loc_now.unwrap_or_default();
                    info!(
                        "自动重定位第 {attempt}/{LOCATE_ATTEMPTS} 次：本体还在载图（{}，{}），\
                         只继续等，不重发 4030",
                        crate::zhpro::mapping::describe_loc_status(status),
                        if ours {
                            "本次派单发起的"
                        } else {
                            "不是本次派单发起的（本体自己 / 别的来源）"
                        }
                    );
                    match crate::zhpro::mapping::wait_localized(client, timeout).await {
                        Ok(status) if ours => {
                            return Ok(finish_locate(
                                client,
                                state,
                                map_id,
                                map_path,
                                flight_id,
                                status,
                                mode_checked,
                                manual_drive,
                                manual_note.as_deref(),
                            )
                            .await);
                        }
                        Ok(status) => {
                            // 载图不是我们发起的、我们也不登记：收敛了也不能拿来冒充
                            // 「本任务的地图已载入」（载的可能是另一张）——确认不了就放弃。
                            let confirmed = {
                                let guard = state.lock().await;
                                map_matches(guard.active_map.as_deref(), map_id, map_path)
                            };
                            if let Some(id) = flight_id {
                                state.lock().await.finish_locate_flight(id);
                            }
                            if confirmed {
                                return Ok(finish_locate(
                                    client,
                                    state,
                                    map_id,
                                    map_path,
                                    None,
                                    status,
                                    mode_checked,
                                    manual_drive,
                                    manual_note.as_deref(),
                                )
                                .await);
                            }
                            return Err(format!(
                                "本体自己在载图 / 重定位（不是本次派单发起的），已等到它收敛\
                                 （status={status}），但确认不了载的是不是本计划的地图（{}）；\
                                 本次不重复载图，请稍后重试",
                                map_path
                            ));
                        }
                        Err(e) if crate::zhpro::mapping::is_fatal_locate_error(&e) => {
                            if let Some(id) = flight_id {
                                state.lock().await.finish_locate_flight(id);
                            }
                            return Err(e);
                        }
                        Err(e) => {
                            warn!("继续等定位收敛仍然失败: {e}");
                            last_error = e;
                            continue;
                        }
                    }
                }
                // 图已经在里面、只是定位丢了：**不再重复载图**（一条派单最多载一次）
                LocateRetry::RefuseLoaded => {
                    if let Some(id) = flight_id {
                        state.lock().await.finish_locate_flight(id);
                    }
                    warn!(
                        "定位丢失（status=122）但地图已经载在本体上：不再重复载图\
                         （每载一次常驻 6.5~8.8 GB）。请把狗摆回地图范围内再「重新定位」，\
                         或由平台「定位重试」重新派单"
                    );
                    return Err(format!(
                        "定位丢失（status=122）但地图已经载入本体，客户端不再重复载图\
                         （每载一次 6.5~8.8 GB）。上次错误：{last_error}"
                    ));
                }
                LocateRetry::Reload => {
                    info!("自动重定位第 {attempt}/{LOCATE_ATTEMPTS} 次（上次失败：{last_error}）");
                    tokio::time::sleep(LOCATE_RETRY_BACKOFF).await;
                }
            }
        }
        match crate::zhpro::mapping::relocalize(client, map_path, initial_pose, timeout).await {
            Ok(status) => {
                return Ok(finish_locate(
                    client,
                    state,
                    map_id,
                    map_path,
                    flight_id,
                    status,
                    mode_checked,
                    manual_drive,
                    manual_note.as_deref(),
                )
                .await);
            }
            // 203/210：SLAM 自己判了失败，再等一轮只是拖长异常
            Err(e) if crate::zhpro::mapping::is_fatal_locate_error(&e) => {
                if let Some(id) = flight_id {
                    state.lock().await.finish_locate_flight(id);
                }
                return Err(e);
            }
            Err(e) => {
                warn!(
                    "自动重定位第 {attempt}/{LOCATE_ATTEMPTS} 次失败（单次上限 {}s）: {e}",
                    timeout.as_secs()
                );
                last_error = e;
            }
        }
    }
    if let Some(id) = flight_id {
        state.lock().await.finish_locate_flight(id);
    }
    Err(last_error)
}

/// 这次载图要不要**跳过**「先重启定位节点」（纯判定，便于回归）
///
/// - 返回 `Some(原因)` = 不重启：**同图重载**是替换（RSS 不涨），或者本体手上本来就
///   没图（`loc=0/1`，刚重启完）；
/// - 返回 `None` = 该重启：要载的是**另一张图**，而换图不会释放上一张图的内存。
pub(crate) fn skip_locate_restart(
    active_map: Option<&str>,
    map_id: &str,
    map_path: &str,
    loc_status: i64,
    status_fresh: bool,
) -> Option<&'static str> {
    if map_matches(active_map, map_id, map_path) {
        return Some("本体载的就是这张图，同图重载是替换不是叠加");
    }
    if status_fresh && crate::zhpro::mapping::loc_status_idle(loc_status) {
        return Some("本体当前没载图（status=0/1），直接载即可");
    }
    None
}

/// 现在还能不能由**平台指令**发起一次载图定位（`4030`）：不能就给出给现场看的原因
///
/// 「重新定位」/「下发地图」这类指令条件不满足时**直接放弃**（不排队、不再发 `4030`）：
/// 每多发一条本体就再吃一份完整地图（现场那张 5.9 GB 的图两下就把 16 GB 的算法机打进
/// OOM，OOM 风暴里 GPS 驱动 / 相机 USB 一起掉，看起来像「传感器坏了」）。
///
/// 两种「已经在载」都拒：
/// - 客户端自己登记的载图在飞（看门狗 / 派单守卫 / 另一次指令）；
/// - 本体 5009 报 `120/121`：可能 `robot-launch` 刚重启定位节点、节点自己在按
///   `prior_pose` 载上一张图（这种我们根本没有登记）。
pub(crate) fn refuse_new_locate(guard: &mut RobotState, map_path: &str) -> Result<(), String> {
    if let Some(flight) = guard.locate_flight_active() {
        let left = flight
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        return Err(format!(
            "{}正在给地图 {} 载图定位（最迟 {}s 后作废），本体同一时刻只允许载一份地图，\
             本次不再重复载图；请等它出结论后再试",
            flight.source.label(),
            flight.map,
            left.as_secs()
        ));
    }
    if guard.status_fresh() && crate::zhpro::mapping::loc_status_loading(guard.loc_status) {
        return Err(format!(
            "本体正在载图 / 重定位（{}，status={}），本次不再重复载图；\
             请等它出结论（5009 回到 100 或报失败）后再试（map={map_path}）",
            crate::zhpro::mapping::describe_loc_status(guard.loc_status),
            guard.loc_status
        ));
    }
    Ok(())
}

/// 第一次载图失败后，第二次该干什么
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocateRetry {
    /// 本体还在载这张图（`120/121`）：**只继续等**，不重发 `4030`
    Wait,
    /// 图已经在里面了、只是定位丢了（`122`）：**不再重复载图**
    RefuseLoaded,
    /// 上一次的 `4030` 根本没生效（`0/1`）或状态不明：值得重发一次
    Reload,
}

/// 判「第二次要不要再载一次图」（纯函数，便于回归）
///
/// 一次载图就常驻 **6.5~8.8 GB**（实测），16 GB 的算法机上「同一张图载第二遍」就是
/// OOM 的推手。所以第二次只在「上一次根本没开始载」时才有意义：
///
/// - `120/121`：本体正在载 → 等它（**不分成是不是我们发起的**：再发一条会打断它、
///   或者干脆变成两份地图同时进内存）；
/// - `122`：图已经载着，只是定位丢了 → 再载一遍解决不了「狗不在图上」这种问题，
///   却要多吃一整份地图（选 A，2026-12-02 现场决定：**一条派单最多载一次图**，
///   剩下的交给平台「定位重试」/ 现场摆位）；
/// - `0/1` / 没有可信快照：`4030` 没生效，重发一次值得。
pub(crate) fn locate_retry_plan(ours: bool, loc_status: Option<i64>) -> LocateRetry {
    match loc_status {
        // 本体正在载图 / 重定位：**不管是谁发起的那次都只等、不重发**。
        // `ours = false` 时尤其危险——那说明载图不是我们发的（`robot-launch` 重启定位
        // 节点后节点自己按 `prior_pose` 再载一遍就是这种），我们再发一条 = 同时两份地图
        // 进内存（现场 5.9 GB 的图两下就把 16 GB 的算法机打进 OOM）。
        Some(status) if crate::zhpro::mapping::loc_status_loading(status) => LocateRetry::Wait,
        // 图已经在里面、只是定位丢了（我们发起的）：**不再重复载图**
        Some(122) if ours => LocateRetry::RefuseLoaded,
        _ => LocateRetry::Reload,
    }
}

/// 载图前把定位节点重启一次（**只在换图时做**：把上一张图占的内存还回去）
///
/// 实测（`.234`）：`2026_11_23_10_49_02` 载进去常驻 6.5 GB、`2026_11_27_09_54_17` 8.8 GB。
/// **同一张图**重复载是「替换」（RSS 不涨），**换图不释放**（11_27 → 11_23 那次 9.86 GB
/// 不降）。所以只在「本体手里有图、且不是要载的这张」时才值得花 ~26 s 重启：
///
/// | 现场 | 动作 |
/// | --- | --- |
/// | 已确认载的就是这张（同图重载 / 重试） | **不重启** |
/// | `5009` 报 `0 Idle` / `1 Standby`（刚重启完、手上没图） | **不重启** |
/// | 载的是别的图 / 不知道载的哪张（`loc=100`） | 重启 |
///
/// 开着 `[body] restart_locate_before_load` 才做（默认关）；关着时直接 `Ok(())`。
pub(crate) async fn restart_locate_node(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    map_id: &str,
    map_path: &str,
    reason: &str,
    // `force` = 同图**连续失败**后的重试：跳过「同图不重启」那条优惠，强制重启一次。
    // 实测同一张图重复载是「替换」（RSS 不涨），但**失败的那种载之后**（`120 → 121 → 210`）
    // 那一份 6.5~8.8 GB 就挂在 `robot_localization` 里了，不重启就会一份叠一份。
    // 看门狗第二次以后的尝试传 `true`（见 `body::locate_watch::relocalize`）。
    force: bool,
) -> Result<(), String> {
    let job = state.lock().await.locate_restart.clone();
    let Some(job) = job else {
        return Ok(());
    };
    // 判「要不要重启」：同图 / 手上根本没图 → 不重启（每次载图多 26 s，没必要就不付）。
    // `force`（同图已经失败过）是唯一的例外：那一份地图的内存必须还回去。
    let skipped = if force {
        None
    } else {
        let guard = state.lock().await;
        skip_locate_restart(
            guard.active_map.as_deref(),
            map_id,
            map_path,
            guard.loc_status,
            guard.status_fresh(),
        )
    };
    if let Some(skip_reason) = skipped {
        debug!("载图前不重启定位节点（{skip_reason}；本次 {reason}）");
        return Ok(());
    }
    info!(
        "载图前先重启定位节点（{reason}，{}）：{}",
        job.target(),
        if force {
            "同一张图上次载图定位失败，重启把那一份 6.5~8.8 GB 还回去"
        } else {
            "换图不会释放上一张图的内存（6.5~8.8 GB），不重启会 OOM"
        }
    );
    // 重启之后本体手上没有任何地图了：先作废 `active_map`，否则派单会以为「已经是这张图」
    // 直接放行，结果狗在没载图的坐标系里跑。
    state.lock().await.forget_loaded_map();
    match job.restart().await {
        Ok(output) => info!("定位节点已重启：{output}"),
        // ssh 不通不代表节点挂了（可能只是这套跳板配错）：继续载图，让本体自己说了算
        Err(error) => warn!("定位节点重启失败（继续载图，可能仍然 OOM）：{error}"),
    }
    // 节点刚起来时 `loc_state` 还是 255 / 甚至不推帧，这时发 4030 会被网关丢掉或吃 13897
    let status = crate::zhpro::mapping::wait_locate_ready(client, LOCATE_READY_TIMEOUT)
        .await
        .map_err(|error| format!("定位节点重启后没有就绪，暂不载图：{error}"))?;
    info!(
        "定位节点已就绪（status={status}），{}s 后再发 4030（等它的订阅建好）",
        LOCATE_READY_SETTLE.as_secs()
    );
    tokio::time::sleep(LOCATE_READY_SETTLE).await;
    Ok(())
}

/// 上报给平台的地图名：优先业务 ID，空则用路径（与 `set_loaded_map` 的入参一致）
fn reported_map_name(map_id: &str, map_path: &str) -> String {
    if map_id.trim().is_empty() {
        map_path.to_string()
    } else {
        map_id.trim().to_string()
    }
}

/// [`switch_mode_keeping_localization`] 的结果（调用方据此决定「放行 / 重定位 / 放弃」）
enum ModeSwitchOutcome {
    /// 切完模式定位仍然就绪（人工留痕已销账）
    StillReady(i64),
    /// 切完模式定位被重置成这个状态（120/121 由后面的 `body_loading` 门禁拦住）
    Reset(i64),
    /// 切模式失败 / 窗口内没等到 5009：保守按定位未就绪处理
    Unknown,
}

/// 人工驾驶留痕的**降级处理**：只切导航模式（`1302 cmd=62`），不重载地图
///
/// 返回 [`ModeSwitchOutcome`]：定位仍然就绪 → 人工留痕销账；被重置成 `120/121` →
/// 保留实际状态交给 `body_loading` 门禁（不再发 `4030`）；重置成别的未就绪状态 /
/// 切模式本身失败 → 调用方退回全量载图重定位（不能退回的是「本体受理了任务却不动底盘」）。
///
/// 为什么不直接重载：一次载图在 `robot_localization` 里常驻 6.5~8.8 GB。2026-12-04 现场
/// 那张 5.9 GB 的图一天里被「人工留痕 → 强制重定位」来回载了几遍，第三次把 16 GB 的
/// 算法机打进 OOM：`robot_localization` 被杀、`robot-launch` 整栈重启、任务报
/// 「定位未就绪」，连感知 / gateway / dog_task 一起断。
async fn switch_mode_keeping_localization(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    manual_drive: Option<Duration>,
    manual_note: Option<&str>,
) -> ModeSwitchOutcome {
    info!(
        "本体 {}s 前被人工遥控过（停在遥控模式，nav2 的速度指令会被丢）：同图 + 定位已就绪，\
         只切导航模式、不重载地图（载一次常驻 6.5~8.8 GB，现场因此 OOM）；留痕采样：{}",
        manual_drive.unwrap_or_default().as_secs(),
        manual_note.unwrap_or("（无：老版本记录 / 已销账）")
    );
    if let Err(error) = crate::zhpro::teleop::enter_navigation_mode(client).await {
        warn!("切导航模式失败（{error}）：改为全量载图重定位");
        return ModeSwitchOutcome::Unknown;
    }
    match crate::zhpro::mapping::loc_status_after_mode_switch(client, LOCATE_MODE_SETTLE).await {
        Some(status) if crate::zhpro::mapping::loc_status_ready(status) => {
            // 位姿没被重置、本体也回到导航模式了：人工留痕销账，下一次派单回到快路径
            state.lock().await.clear_manual_drive();
            info!("切导航模式后定位仍然就绪（status={status}），本次不载图（省下一次 6.5~8.8 GB）");
            ModeSwitchOutcome::StillReady(status)
        }
        Some(status) if crate::zhpro::mapping::loc_status_loading(status) => {
            // 实测固件切模式会把定位打回 121（本体自己开始重定位）。这时**绝不能**
            // 再补一条 4030（多载一份地图 = OOM），由 `body_loading` 门禁放弃本次派单。
            warn!(
                "切导航模式把定位重置了（status={status}，本体自己在载图 / 重定位）：\
                 本次派单不再重复载图，等它出结论后由平台重试"
            );
            ModeSwitchOutcome::Reset(status)
        }
        Some(status) => {
            warn!(
                "切导航模式把定位重置了（status={status}）：改为全量载图重定位\
                 （不重载的话本体会受理任务却不动底盘）"
            );
            ModeSwitchOutcome::Reset(status)
        }
        None => {
            warn!("切导航模式后没等到 5009 定位状态：保守起见改为全量载图重定位");
            ModeSwitchOutcome::Unknown
        }
    }
}

/// 载图收敛后的统一收口：先 [`settle_locate`]，再按需复核导航模式。
///
/// 为什么不能在 `settle_locate` 里做模式复核：`settle_locate` 会**清掉**人工驾驶留痕
/// （`clear_manual_drive`），而「要不要补发 `1302 cmd=62`」恰好靠那份留痕判断；所以
/// 这里把进入函数时拍下的 `manual_drive` 传进来（`Option<Duration>` 是 `Copy`）。
// 参数确实多（客户端 + 状态 + 地图 + 落地结果 + 模式复核开关 + 人工留痕），
// 但每一项都是「调用方手上已经有、又不能从别处重新算」的上下文；拆成结构体只会让
// 四个返回点更难对读。与仓库里其它 `too_many_arguments` 的写法一致。
#[allow(clippy::too_many_arguments)]
async fn finish_locate(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    map_id: &str,
    map_path: &str,
    flight: Option<u64>,
    status: i64,
    mode_checked: bool,
    manual_drive: Option<Duration>,
    manual_note: Option<&str>,
) -> (i64, bool) {
    let outcome = settle_locate(state, map_id, map_path, flight, status).await;
    if !mode_checked {
        reassert_navigation_mode_after_load(client, state, outcome.0, manual_drive, manual_note)
            .await;
    }
    outcome
}

/// 载图定位收敛后**再核对一次导航模式**：本体是不是还停在 `remote`（遥控 / 通用）模式？
///
/// 2026-12-09 `TK-1209-36` 现场：派单前 1 分钟刚有人用遥控器 / APP 开过狗
/// （`1315 speed≈1.0 m/s`，`mode=remote`、`ctrl_source=1`、`loc=0`），派单守卫走了
/// 全量载图重定位。载图前那发 `1302 cmd=62` 在 `loc=0` 时被固件丢掉；`4030` 收敛到
/// `100` 之后本体**仍然停在 `remote`**，nav2 的 `cmd_vel` 全被运控丢弃：
///
/// - `5009` 一路 `running / navigation.navigating`，平台显示「前往航点」；
/// - 底盘从 14:56:53 到 15:00:45 一厘米没动（约 4 分钟）；
/// - 60s 看门狗第一次补 `1204 + 1302 cmd=62` 也没生效，直到 150s 重启 `.1` 的
///   `dog_task` + 第二次强制恢复才真的起步。
///
/// 这条路径以前只在「同图 + 定位已就绪 + 人工留痕」的快路径里核模式
/// （[`switch_mode_keeping_localization`]）；「定位没就绪 → 全量载图」这条路载完就直接
/// 放行，于是把那一发丢掉的 `1302` 永远漏了。这里只补模式、**不重载地图**：
/// 载图收敛后定位已经是 `100`，切模式若没重置定位就到此为止（省 6.5~8.8 GB）。
///
/// 三条守卫：
/// - 只有**人工驾驶留痕**才补（正常载图 / 换图不碰，避免在「切模式会重置定位」的固件上
///   把刚载好的图又打回 `0`，见 `a_body_that_failed_to_relocalize_is_not_reloaded_over_and_over`）；
/// - 本体已经报「导航模式」就不再发（`body_mode_needs_navigation`）；
/// - `ctrl_source=3`（本体内部任务）绝不打断。
async fn reassert_navigation_mode_after_load(
    client: &ZhProClient,
    state: &Shared<RobotState>,
    // 载图收敛时拿到的 `loc_status`（不读 `state`：测试 / 刚收敛那一瞬间缓存可能是旧的）
    loc_status: i64,
    manual_drive: Option<Duration>,
    manual_note: Option<&str>,
) {
    let Some(drive) = manual_drive else {
        return;
    };
    let (robot_mode, ctrl_source) = {
        let guard = state.lock().await;
        (guard.robot_mode.clone(), guard.ctrl_source)
    };
    if !crate::zhpro::mapping::loc_status_ready(loc_status) {
        // 刚收敛又掉了 / 还没写回：交给段内看门狗，别在这里又切一次
        return;
    }
    if !body_mode_needs_navigation(robot_mode.as_deref()) {
        return;
    }
    if ctrl_source == Some(3) {
        // 本体自己在跑任务：切模式会打断它
        return;
    }
    warn!(
        "载图收敛后本体仍停在 {:?} 模式（{}s 前被人工遥控过，采样：{}）：补发 1302 cmd=62 \
         切回导航模式（只切模式、不重载地图）。2026-12-09 TK-1209-36 就是载图前那一发在 \
         loc=0 时被丢掉，狗受理了 5000 却 4 分钟没动",
        robot_mode,
        drive.as_secs(),
        manual_note.unwrap_or("（无：老版本记录 / 已销账）")
    );
    if let Err(error) = crate::zhpro::teleop::enter_navigation_mode(client).await {
        warn!("载图后切导航模式失败（本体可能仍不会执行 nav2 的 cmd_vel）: {error}");
        return;
    }
    match crate::zhpro::mapping::loc_status_after_mode_switch(client, LOCATE_MODE_SETTLE).await {
        Some(status) if crate::zhpro::mapping::loc_status_ready(status) => {
            info!("载图后切导航模式完成（status={status}），定位没有被重置");
        }
        Some(status) => warn!(
            "载图后切导航模式把定位重置了（{}）：本段若不动，由起步看门狗接手",
            crate::zhpro::mapping::describe_loc_status(status)
        ),
        None => warn!("载图后切导航模式没等到 5009 定位状态（保守起见不再重载地图）"),
    }
}

/// 1315 `mode` 是否表示「本体不在导航模式」。
///
/// 现场实测固件报字符串 `remote`（遥控 / 通用）；文档里还有 `manual` / `general`
/// 这两种写法。`None` / 空 / 未知一律**不算**——宁可少切一次，也不要在不知道模式时
/// 把已收敛的定位重置掉。
pub(crate) fn body_mode_needs_navigation(mode: Option<&str>) -> bool {
    let Some(mode) = mode.map(str::trim).filter(|mode| !mode.is_empty()) else {
        return false;
    };
    mode.eq_ignore_ascii_case("remote")
        || mode.eq_ignore_ascii_case("manual")
        || mode.eq_ignore_ascii_case("general")
}

/// 载图收敛后收口：写回 `active_map`（业务 ID）+ 目标图（本体目录名），清掉「载图在飞」
///
/// 三条路径（等别人 / 自己载 / 只继续等）都收口到这里，免得漏一处把
/// [`RobotState::locate_flight`] 留成脏登记、把后面的重试全堵住。
async fn settle_locate(
    state: &Shared<RobotState>,
    map_id: &str,
    map_path: &str,
    flight: Option<u64>,
    status: i64,
) -> (i64, bool) {
    // 只有真的载进去了才更新（它同时被心跳的 map_id、「召回充电」5014 的校验参数复用）。
    // `set_loaded_map` 还顺手落盘一份：客户端重启后据此跳过无谓的全量重定位
    // （见 `task::body_map_state`），并把**目录名**留作看门狗的目标。
    // 目标图**存本体目录名**（看门狗按它推 4030 路径）；拿不到目录名才退回业务 ID
    let dir = crate::zhpro::mapping::candidate_dir_name(map_path)
        .or_else(|| Some(map_id.trim().to_string()).filter(|value| !value.is_empty()));
    let loaded = reported_map_name(map_id, map_path);
    state
        .lock()
        .await
        .set_loaded_map(loaded.as_str(), dir.as_deref());
    // 位姿刷新完、本体也回到导航模式了：人工驱动留痕到此销账（下一次派单回到快路径）
    state.lock().await.clear_manual_drive();
    // 只收自己那次登记（`None` = 这次是等别人发的，不许替它收尾）
    if let Some(id) = flight {
        state.lock().await.finish_locate_flight(id);
    }
    (status, true)
}

/// `active_map` 是否就是本任务要用的地图。
///
/// `active_map` 绝大多数时候存的是**业务地图 ID**（`MAP-ZJ-01@v2.1`），但也可能被写成
/// 本体目录名，所以三种写法都认：业务 ID、`to_map_dir_name(业务 ID)`、`map_path` 最后一段。
pub(crate) fn map_matches(active_map: Option<&str>, map_id: &str, map_path: &str) -> bool {
    let Some(active) = active_map.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let map_id = map_id.trim();
    let dir = crate::zhpro::mapping::candidate_dir_name(map_path).unwrap_or_default();
    active == map_id
        || (!map_id.is_empty() && active == crate::zhpro::mapping::to_map_dir_name(map_id))
        || (!dir.is_empty() && active == dir)
}

#[cfg(test)]
mod locate_guard_tests {
    use super::map_matches;
    use super::*;
    use crate::task::state::Shared;
    use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, FileConfig};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    const MAP_ID: &str = "MAP-ZJ-01@v2.1";
    const MAP_PATH: &str = "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1";

    /// 测试用机器人状态：`active_map` 就是「本体此刻真的载着哪张图」
    fn test_state(active_map: Option<&str>) -> Shared<RobotState> {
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
        state.active_map = active_map.map(str::to_string);
        Arc::new(Mutex::new(state))
    }

    /// 业务地图 ID / 本体目录名两种写法都算「同一张图」
    #[test]
    fn recognises_business_id_and_dir_name() {
        assert!(map_matches(
            Some("MAP-ZJ-01@v2.1"),
            "MAP-ZJ-01@v2.1",
            MAP_PATH
        ));
        assert!(map_matches(
            Some("MAP-ZJ-01_v2.1"),
            "MAP-ZJ-01@v2.1",
            MAP_PATH
        ));
        assert!(map_matches(
            Some("  MAP-ZJ-01@v2.1 "),
            "MAP-ZJ-01@v2.1",
            MAP_PATH
        ));
    }

    /// 对不上 / 没有记录 → 必须当作「载的不是这张图」，让定位守卫重新载图
    #[test]
    fn rejects_other_or_unknown_map() {
        assert!(!map_matches(
            Some("MAP-ZJ-02@v2.1"),
            "MAP-ZJ-01@v2.1",
            MAP_PATH
        ));
        assert!(!map_matches(None, "MAP-ZJ-01@v2.1", MAP_PATH));
        assert!(!map_matches(Some("  "), "MAP-ZJ-01@v2.1", MAP_PATH));
    }

    /// 最近一帧 5009 说的定位状态是权威的：不再为它等下一帧
    ///
    /// 快照说「定位异常（203）」就当 203——即使本体随后的帧已经变回 100。
    /// 以前这里每次都要先等一帧（最多 2s），派单链路因此白白慢一截。
    #[tokio::test]
    async fn fresh_snapshot_is_used_without_waiting_for_the_next_frame() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(Some(MAP_ID));
        {
            // 快照新鲜，但定位没收敛（假本体随后的帧会报 100）。
            // 用 203 而不是 121：121 是「本体正在载图」，那条路现在会直接放弃（见下一条用例）
            let mut guard = state.lock().await;
            guard.loc_status = 203;
            guard.status_at = Some(std::time::Instant::now());
        }
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("应能自动载图重定位");
        assert_eq!(status, 100);
        assert!(loaded, "快照说没定位好就必须重定位，而不是等下一帧看运气");
        let log = events.lock().await.clone();
        assert!(
            log.iter().any(|event| event == "4030"),
            "应发 4030：{log:?}"
        );
    }

    /// 本体自己正在载图 / 重定位（`120/121`，我们没登记）：派单**放弃**，不再发 4030
    ///
    /// 现场 2026-12-04：`robot-launch` 重启定位节点后节点自己按 `prior_pose` 再载一遍，
    /// 卡里报 120/121；派单守卫（以及看门狗 / 「重新定位」）各自又发一条 `4030`，
    /// 结果那张 5.9 GB 的图被反复载，`robot_localization` 每次涨到 7~13 GB 就被 OOM
    /// 杀掉（31 分钟里 5 次），定位永远起不来，还带掉 GPS / 相机的 USB 链路。
    #[tokio::test]
    async fn a_body_that_is_already_loading_the_map_is_not_given_another_4030() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(None);
        {
            // 本体正在载图，而且这次载图不是我们发起的（没有 locate_flight 登记）
            let mut guard = state.lock().await;
            guard.loc_status = 120;
            guard.status_at = Some(std::time::Instant::now());
        }
        let error = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect_err("本体正在载图时派单必须放弃，不能再发一条 4030");
        assert!(
            error.contains("只允许载一份地图"),
            "文案要说清为什么放弃：{error}"
        );
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "4030"),
            "本体自己在载图时不许再发 4030：{log:?}"
        );
        assert!(
            !log.iter().any(|event| event == "1302:62"),
            "放弃时也不该切导航模式（那会把本体正在做的重定位重置）：{log:?}"
        );
    }

    /// 快照过期 + 本体自己在载图：**也不许**再发一条 `4030`
    ///
    /// 客户端刚启动 / 5009 断了几秒时缓存快照是过期的，守卫会退回「等一帧」
    /// （`latest_loc_status`）。修复前那一帧只用来判「定位好不好」，`120/121` 的门禁却只看
    /// 缓存 → 明明读到「本体正在载图」也照样往下发 `4030`，同一份地图并发载两份
    /// （现场 5.9 GB 的图两下就把 16 GB 的算法机打进 OOM）。
    #[tokio::test]
    async fn a_stale_snapshot_does_not_miss_a_body_that_is_already_loading() {
        let (host, events) = crate::body::mock_body::start_already_loading_map(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(None);
        {
            // 过期快照写的是「定位正常」（客户端刚启动时手上就是这种旧值），
            // 本体现在其实正在载图，而且这次载图不是我们发起的
            let mut guard = state.lock().await;
            guard.loc_status = 100;
            guard.status_at = Some(
                std::time::Instant::now()
                    - crate::task::state::STATUS_FRESH
                    - Duration::from_secs(1),
            );
        }
        let error = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect_err("刚读到的那一帧说本体正在载图时，派单必须放弃，不能再发一条 4030");
        assert!(
            error.contains("只允许载一份地图"),
            "文案要说清为什么放弃：{error}"
        );
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "4030"),
            "本体自己在载图时不许再发 4030（哪怕缓存快照过期）：{log:?}"
        );
        assert!(
            !log.iter().any(|event| event == "1302:62"),
            "放弃时也不该切导航模式：{log:?}"
        );
    }

    /// 快照过期（客户端刚启动 / 本体刚重连）→ 退回「等一帧 5009」的老路
    #[tokio::test]
    async fn stale_snapshot_falls_back_to_a_fresh_frame() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(Some(MAP_ID));
        {
            // 过期快照写的是「重定位中」，但本体现在其实已经 100 了
            let mut guard = state.lock().await;
            guard.loc_status = 121;
            guard.status_at = Some(
                std::time::Instant::now()
                    - crate::task::state::STATUS_FRESH
                    - Duration::from_secs(1),
            );
        }
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("应能用新到的 5009 帧判「已就绪」");
        assert_eq!(status, 100);
        assert!(!loaded, "过期快照不能信：新帧说已经就绪就不该重定位");
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "4030"),
            "不该载图：{log:?}"
        );
    }

    /// 已是「本任务地图 + 100」：**不切模式、不载图**，直接起步。
    ///
    /// 2026-12 现场：每轮重新下发都会出现「△ 定位状态「重定位中」」。根因不是定位坏了，
    /// 而是派单链路无条件先发 `1302 cmd=62`（切模式会把已收敛的定位上下文重置），
    /// 守卫每次都判「需要重定位」→ 全量重定位 10~30s。现在切模式只在真要走 4030 时发。
    #[tokio::test]
    async fn ready_localization_on_the_same_map_needs_neither_mode_switch_nor_map_load() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        // 本体此刻载着的就是这条路线绑的图（这里故意只记着**目录名**：心跳报上去会被平台
        // 判成「本体载图 ≠ 路线地图」），且假本体默认 `loc_state.status = 100`
        let state = test_state(Some("MAP-ZJ-01_v2.1"));
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("已经定位好就不该报错");
        assert_eq!(status, 100);
        assert!(!loaded, "定位已就绪且是同图时不该载图重定位");
        // 已确认「本体载的就是本任务地图」→ 上报给平台的图名对准本任务（业务 ID），
        // 目标图仍是目录名（看门狗按它推 4030 路径）
        {
            let guard = state.lock().await;
            assert_eq!(guard.active_map.as_deref(), Some(MAP_ID));
            assert_eq!(guard.locate_target.as_deref(), Some("MAP-ZJ-01_v2.1"));
        }

        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "1302:62"),
            "不该先切导航模式（会把已收敛的定位重置）：{log:?}"
        );
        assert!(
            !log.iter().any(|event| event == "4030"),
            "不该再载图定位：{log:?}"
        );
    }

    /// 刚被人工遥控过：**必须切导航模式，但定位已就绪 + 同图时不重载地图**
    ///
    /// 2026-12-03 18:04 `TK-1202-26` 现场：有人遥控开过一趟之后本体停在 `remote` 模式，
    /// 派单时判据只有「同图 + 100」，于是连 `1302 cmd=62` 一起跳过；本体在遥控模式下受理了
    /// `5000 kind=2`，5009 一路 `running/navigating/loc=100`、平台显示「前往航点」，
    /// 底盘一厘米没动，白等 60s 才被看门狗发现。——切模式这一步不能松。
    ///
    /// 2026-12-04 现场：这条路径以前还会接着发 `4030` 全量重载。那张 5.9 GB 的图每次载进
    /// `robot_localization` 就是 6.5~8.8 GB，一天里被「遥控留痕 → 强制重定位」载了几遍，
    /// 第三次直接把 16 GB 的算法机打进 OOM（整栈重启、任务报「定位未就绪」）。
    /// 现在只切模式：切完 `5009` 还报 `100` 就到此为止。
    #[tokio::test]
    async fn a_body_driven_by_hand_only_switches_the_navigation_mode() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(Some("MAP-ZJ-01_v2.1"));
        {
            let mut guard = state.lock().await;
            // 5 分钟前用遥控器开过：早已超过 moved 宽限窗口，但留痕不该过期
            guard.manual_drive_at = Some(std::time::Instant::now() - Duration::from_secs(300));
        }
        let started = std::time::Instant::now();
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("遥控过：切完模式、定位还在就该放行");
        assert_eq!(status, 100);
        assert!(
            !loaded,
            "同图 + 定位已就绪时不该再重载地图（一次 6.5~8.8 GB）"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "快路径不该等满 60s 的载图超时"
        );

        let log = events.lock().await.clone();
        assert!(
            log.iter().any(|event| event == "1302:62"),
            "遥控过就必须切导航模式（否则 nav2 的 cmd_vel 会被丢掉）：{log:?}"
        );
        assert!(
            !log.iter().any(|event| event == "4030"),
            "定位已就绪且同图，不该再载一份地图：{log:?}"
        );
        // 已经确认「本体载的就是本任务地图」→ 上报给平台的图名对准本任务（业务 ID）
        {
            let guard = state.lock().await;
            assert_eq!(guard.active_map.as_deref(), Some(MAP_ID));
            assert!(guard.manual_drive_for().is_none(), "人工留痕要销账");
        }
    }

    /// 切模式真把定位重置了（有些固件会）→ 仍然回去载图，不能拿 `loc=0` 去发 `5000`
    ///
    /// 这条是上一条的兑底：「只切模式」绝不能退回成「本体受理了任务却不动底盘」。
    #[tokio::test]
    async fn a_mode_switch_that_resets_localization_still_reloads_the_map() {
        let (host, events) = crate::body::mock_body::start_mode_switch_resets_loc(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(Some("MAP-ZJ-01_v2.1"));
        state.lock().await.manual_drive_at =
            Some(std::time::Instant::now() - Duration::from_secs(120));
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("切模式重置了定位时应该回去载图");
        assert_eq!(status, 100);
        assert!(loaded, "定位被重置了就必须重新载图，否则任务动不了");

        let log = events.lock().await.clone();
        let mode = log
            .iter()
            .position(|event| event == "1302:62")
            .unwrap_or_else(|| panic!("遥控过就该切导航模式：{log:?}"));
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .expect("定位被重置后必须载图定位");
        assert!(mode < locate, "顺序必须是先切模式、再载图：{log:?}");
        // 快路径已经切过模式并核过定位（`mode_checked`）：载图收敛后**不许**再补一发，
        // 否则在「切模式会重置定位」的固件上会把刚载好的图又打回 0。
        assert!(
            !log.iter().skip(locate + 1).any(|event| event == "1302:62"),
            "全量载图收敛后不该再补切模式：{log:?}"
        );
        assert!(
            state.lock().await.manual_drive_for().is_none(),
            "载图收敛后人工留痕要销账"
        );
    }

    /// 切模式把定位重置**晚了**（2026-12-22 现场 3.85s 后才从 100 变 121）也必须抓到
    ///
    /// 旧口径 `LOCATE_MODE_SETTLE`=3s 会在重置到来之前就判「定位没被重置」放行 `5000`，
    /// 随后本体报 `localization not ready: not converged`、任务 0% 异常；现在窗口放到 5s，
    /// 抓到重置后按未就绪走全量载图重定位。
    #[tokio::test]
    async fn a_late_mode_switch_reset_is_still_caught() {
        let (host, events) = crate::body::mock_body::start_mode_switch_resets_loc_after(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
            Duration::from_secs(4),
            0,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(Some("MAP-ZJ-01_v2.1"));
        state.lock().await.manual_drive_at =
            Some(std::time::Instant::now() - Duration::from_secs(120));
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("延迟重置也应在沉降窗口里被看到，然后重新载图");
        assert_eq!(status, 100);
        assert!(loaded, "延迟重置必须触发全量载图，不能直接放行 5000");
        let log = events.lock().await.clone();
        assert!(
            log.iter().any(|event| event == "4030"),
            "抓到延迟重置后必须发 4030：{log:?}"
        );
        assert!(
            state.lock().await.manual_drive_for().is_none(),
            "载图收敛后人工留痕要销账"
        );
    }

    /// 切模式把定位重置成 `121`（本体自己开始重定位）：**不再补发 4030**，直接放弃本次派单
    ///
    /// 现场 2026-12-22：重置后本体自己就在 `120/121`，再发一条 `4030` 等于同时载两份
    /// 6.5~8.8 GB 的地图（OOM）。文案也要说清「不再重复载图」，不能再说「改为全量载图」。
    #[tokio::test]
    async fn a_mode_switch_reset_to_loading_is_not_given_another_4030() {
        let (host, events) = crate::body::mock_body::start_mode_switch_resets_loc_after(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
            Duration::from_secs(4),
            121,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(Some("MAP-ZJ-01_v2.1"));
        state.lock().await.manual_drive_at =
            Some(std::time::Instant::now() - Duration::from_secs(120));
        let error = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect_err("本体自己在重定位（121）时本次派单必须放弃");
        assert!(
            error.contains("只允许载一份地图"),
            "文案要说清为什么放弃：{error}"
        );
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "4030"),
            "本体已经在重定位时不许再发 4030：{log:?}"
        );
    }

    /// 载的不是这张图（或定位没收敛）→ 仍然「先 `1302 cmd=62`、再 `4030`」
    #[tokio::test]
    async fn relocalizing_switches_navigation_mode_before_loading_the_map() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        // 不知道本体载的是哪张图 → 必须重定位
        let state = test_state(None);
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("应该能自动载图重定位");
        assert_eq!(status, 100);
        assert!(loaded, "载了另一张图 / 不知道载的是哪张时必须重定位");

        let log = events.lock().await.clone();
        let mode = log
            .iter()
            .position(|event| event == "1302:62")
            .unwrap_or_else(|| panic!("重定位前应该切导航模式：{log:?}"));
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .expect("应该发 4030 载图定位");
        assert!(mode < locate, "切模式必须在 4030 之前：{log:?}");
        // 只有真的载进去了才写回 active_map（业务 ID）与目标图（**本体目录名**，
        // 看门狗按它推 4030 的路径，业务 ID 合成的目录在本体上不存在）
        {
            let guard = state.lock().await;
            assert_eq!(guard.active_map.as_deref(), Some(MAP_ID));
            assert_eq!(guard.locate_target.as_deref(), Some("MAP-ZJ-01_v2.1"));
        }
    }

    /// 一条派单最多载一次图：`120/121` 只等、`122` 直接不载
    ///
    /// 一次载图常驻 6.5~8.8 GB，16 GB 的机器上「载第二遍」就是 OOM；而 `122`（定位丢失）
    /// 再载一遍也解决不了「狗不在图上」，只是白吃一份地图。回归 2026-12-02 现场。
    #[test]
    fn a_failed_load_is_only_retried_when_it_never_took_effect() {
        // 本体正在载（120/121）→ 只等
        for status in [120, 121] {
            assert_eq!(
                locate_retry_plan(true, Some(status)),
                LocateRetry::Wait,
                "status={status} 说明本体正在载这张图，只等不重发"
            );
        }
        // 图已经载着、只是定位丢了（122）→ 不再载
        assert_eq!(
            locate_retry_plan(true, Some(122)),
            LocateRetry::RefuseLoaded,
            "122 是「图在、定位丢」，再载一遍解决不了还白吃 6.5~8.8 GB"
        );
        // 上一次 4030 根本没生效（0/1）→ 值得重发一次
        for status in [0, 1, 255] {
            assert_eq!(
                locate_retry_plan(true, Some(status)),
                LocateRetry::Reload,
                "status={status} 说明上一次没载成功，重发有意义"
            );
        }
        // 没有可信快照 → 按「重发」处理（信息不足，不拿它当理由阻断）
        assert_eq!(locate_retry_plan(true, None), LocateRetry::Reload);
        // ⚠️ 在飞的那次**不是我们发起的**（ours=false）也不能重发：那多半是
        // `robot-launch` 重启定位节点后节点自己在按 prior_pose 载图，再发一条
        // 就是两份完整地图同时进内存（现场 5.9 GB 的图两下就 OOM）。
        for status in [120, 121] {
            assert_eq!(
                locate_retry_plan(false, Some(status)),
                LocateRetry::Wait,
                "status={status} 说明本体在载图（不管是谁发起的），只等不重发"
            );
        }
        // 122 且不是我们发起的：图不是我们的，重发一次有意义
        assert_eq!(locate_retry_plan(false, Some(122)), LocateRetry::Reload);
    }

    /// 「重新定位」/「下发地图」在已经有载图在飞（或本体自己在载图）时必须**放弃**
    ///
    /// 不排队、不再发 `4030`：每多发一条本体就再吃一份完整地图。现场那张 5.9 GB 的图
    /// 就是这么被「人工点一次 + 平台自动重试 + 看门狗」叠成 OOM 的。
    #[tokio::test]
    async fn platform_commands_give_up_while_a_load_is_in_flight() {
        let state = test_state(None);
        // 没有载图在飞、本体也没在载 → 允许
        {
            let mut guard = state.lock().await;
            assert!(refuse_new_locate(&mut guard, MAP_PATH).is_ok());
        }
        // 客户端自己登记的一次载图还在飞（不管是不是同一张图）
        assert!(
            state
                .lock()
                .await
                .begin_locate_flight(
                    "OTHER_MAP",
                    crate::task::state::LocateSource::Watch,
                    Duration::from_secs(60),
                )
                .is_some()
        );
        {
            let mut guard = state.lock().await;
            let error = refuse_new_locate(&mut guard, MAP_PATH).expect_err("载图在飞时必须放弃");
            assert!(
                error.contains("只允许载一份地图"),
                "文案要说清原因：{error}"
            );
            assert!(error.contains("定位看门狗"), "要写清是谁在载：{error}");
        }
        // 清掉登记后，改由「本体自己在载」挡住
        state.lock().await.locate_flight = None;
        {
            let mut guard = state.lock().await;
            guard.loc_status = 121;
            guard.status_at = Some(std::time::Instant::now());
        }
        {
            let mut guard = state.lock().await;
            let error = refuse_new_locate(&mut guard, MAP_PATH).expect_err("本体在载图时必须放弃");
            assert!(error.contains("本体正在载图"), "文案要说清原因：{error}");
        }
        // 不再载图（0/1）就放行
        state.lock().await.loc_status = 0;
        {
            let mut guard = state.lock().await;
            assert!(refuse_new_locate(&mut guard, MAP_PATH).is_ok());
        }
    }

    /// 只有**换图**才重启定位节点：同图重载 / 手上没图都不重启（省那 26 s）
    ///
    /// 实测：同图重载是替换（RSS 不涨），换图不释放（11_27 → 11_23 那次 9.86 GB 不降）。
    #[test]
    fn only_a_map_change_restarts_the_locate_node() {
        // 同图（业务 ID / 目录名两种写法）→ 跳过
        assert!(
            skip_locate_restart(Some(MAP_ID), MAP_ID, MAP_PATH, 100, true).is_some(),
            "同一个业务 ID 不该重启"
        );
        assert!(
            skip_locate_restart(Some("MAP-ZJ-01_v2.1"), MAP_ID, MAP_PATH, 100, true).is_some(),
            "同一张图写成目录名也不该重启"
        );
        // 载的是别的图 → 重启
        assert!(
            skip_locate_restart(Some("OTHER@v1.0"), MAP_ID, MAP_PATH, 100, true).is_none(),
            "换图必须清内存"
        );
        // 不知道载的哪张（active_map 为空 + 定位已 100）→ 保守重启
        assert!(skip_locate_restart(None, MAP_ID, MAP_PATH, 100, true).is_none());
        // 手上根本没图（刚重启完）→ 不用再重启一次
        for status in [0, 1] {
            assert!(
                skip_locate_restart(None, MAP_ID, MAP_PATH, status, true).is_some(),
                "status={status}（没载图）时不该多花 26s 重启"
            );
        }
        // 快照不新鲜就不信 `0/1`（可能只是没收到帧）→ 保守重启
        assert!(skip_locate_restart(None, MAP_ID, MAP_PATH, 0, false).is_none());
    }

    /// 已经有同一张图的载图在飞（看门狗 / 平台指令发起的）：**等它收敛**，
    /// 不再发第二条 `4030`。
    ///
    /// 现场 2026-12-02：看门狗 + 派单守卫把同一张 5.9 GB / 409 万点的图连载了 19 遍，
    /// `robot_localization` 内存叠到 8.8 GB → OOM → GPS / 相机链路一起掉。
    #[tokio::test]
    async fn joins_an_in_flight_load_instead_of_reloading_the_map() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(None);
        state.lock().await.active_map_file = None;
        // 看门狗刚发过一条 4030，还在等收敛
        assert!(
            state
                .lock()
                .await
                .begin_locate_flight(
                    "MAP-ZJ-01_v2.1",
                    crate::task::state::LocateSource::Watch,
                    Duration::from_secs(30),
                )
                .is_some()
        );

        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("应该等它收敛而不是自己再载一遍");
        assert_eq!(status, 100);
        assert!(loaded);
        let log = events.lock().await.clone();
        assert!(
            !log.iter().any(|event| event == "4030"),
            "已经有载图在飞时不该再发 4030：{log:?}"
        );
        assert_eq!(state.lock().await.active_map.as_deref(), Some(MAP_ID));
        // ⚠️ 别人的登记**不许**由我等完就清掉：清了下一个触发方立刻又发一条
        // `4030`，本体上那份地图还在载 = 又来一份（OOM 的直接推手）。
        // 登记由发起人自己收尾，或者超时（`deadline`）自动作废。
        assert!(
            state
                .lock()
                .await
                .locate_flight_in_progress("MAP-ZJ-01_v2.1")
                .is_some(),
            "等别人那次载图的人不许替它收尾"
        );
    }

    /// 载图前那一发 `1302 cmd=62` 被固件丢掉 → 载图收敛后必须补发一次。
    ///
    /// 2026-12-09 `TK-1209-36` 现场：派单前刚被人工驾驶过（`loc=0`、`mode=remote`），
    /// 客户端走了全量载图；载图前 `1302` 在 `loc=0` 时被丢，`4030` 收敛后本体仍停在
    /// `remote`，nav2 的 `cmd_vel` 全被运控丢弃，狗 4 分钟没动（重启 `dog_task` +
    /// 第二次强制恢复才起步）。
    #[tokio::test]
    async fn a_mode_switch_lost_while_loading_the_map_is_reasserted_after_it_settles() {
        let (host, events) = crate::body::mock_body::start_mode_switch_requires_map(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        // 不知道本体载的是哪张图 + `loc=0`：必须走全量载图（与现场 14:56:28 一样）
        let state = test_state(None);
        {
            let mut guard = state.lock().await;
            guard.manual_drive_at = Some(std::time::Instant::now() - Duration::from_secs(60));
            guard.robot_mode = Some("remote".to_string());
        }
        let (status, loaded) = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("人工驾驶过 + 定位没就绪：应当载图后补切导航模式");
        assert_eq!(status, 100);
        assert!(loaded, "这次必须真的载图");

        let log = events.lock().await.clone();
        assert_eq!(
            log.iter().filter(|event| *event == "4030").count(),
            1,
            "一条派单最多载一次图：{log:?}"
        );
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .expect("应该发 4030 载图定位");
        assert!(
            log.iter().skip(locate + 1).any(|event| event == "1302:62"),
            "载图收敛后必须补发 1302 cmd=62（否则本体停在 remote、nav2 的 cmd_vel 被丢）：{log:?}"
        );
        assert!(
            state.lock().await.manual_drive_for().is_none(),
            "补完模式后人工留痕要销账"
        );
    }

    /// 没被人工驾驶过的正常载图：**不许**在 `4030` 之后再补 `1302`。
    ///
    /// 有些固件切模式会重置已收敛的定位上下文；正常换图 / 载图已经由载图前的
    /// `1302` 切过了，再补一发只会把刚载好的图打回 `0`。
    #[tokio::test]
    async fn a_plain_map_load_does_not_reassert_the_navigation_mode() {
        let (host, events) = crate::body::mock_body::start_with_log(
            0,
            Duration::from_millis(100),
            vec!["MAP-ZJ-01_v2.1".to_string()],
            true,
        )
        .await
        .expect("假本体启动失败");
        let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
        let state = test_state(None);
        {
            let mut guard = state.lock().await;
            // 即使本体此刻报 remote，没有人工驾驶留痕也不许补切模式
            guard.robot_mode = Some("remote".to_string());
        }
        let _ = ensure_localized(
            &client,
            &state,
            MAP_ID,
            MAP_PATH,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("应该能自动载图重定位");

        let log = events.lock().await.clone();
        let locate = log
            .iter()
            .position(|event| event == "4030")
            .expect("应该发 4030 载图定位");
        assert!(
            !log.iter().skip(locate + 1).any(|event| event == "1302:62"),
            "没有人工驾驶留痕时不许在载图后补切模式（会重置刚收敛的定位）：{log:?}"
        );
    }

    /// 只有 `remote` / `manual` / `general` 算「不在导航模式」；未知 / 空不碰。
    #[test]
    fn only_manual_body_modes_need_a_navigation_switch() {
        assert!(body_mode_needs_navigation(Some("remote")));
        assert!(body_mode_needs_navigation(Some(" REMOTE ")));
        assert!(body_mode_needs_navigation(Some("manual")));
        assert!(body_mode_needs_navigation(Some("general")));
        assert!(!body_mode_needs_navigation(Some("navigation")));
        assert!(!body_mode_needs_navigation(Some("auto")));
        assert!(!body_mode_needs_navigation(Some("")));
        assert!(!body_mode_needs_navigation(None));
    }
}
