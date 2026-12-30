//! 任务状态机：进度上报、待执行补发、停滞/超时看门狗。

// 同一模块拆出来的几块共用一个词汇表（`DeviceConnections` / `ConnectionCtx` / `send_msg` …），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 任务看门狗：`执行中` 但长时间没有进度上报、或者进度长时间不推进的任务判定为中断，
/// 置「异常」。
///
/// 客户端只在本地持有任务上下文时每 5s 上报一次进度；遇到下面几种情况平台侧就
/// 再也收不到任何上报，任务会永久停在「执行中」：
/// - 客户端重启 / 掉线（WebSocket 断了，本地 runner 也没了）；
/// - 平台只发了 `task_control`（resume）没发 `task_dispatch`，客户端压根没有任务可跑；
/// - 客户端回了终态但上报丢失。
///
/// 还有一种更容易看错的情况：客户端还在周期性上报「执行中」，但进度一直是 0%——
/// 上报没断，`updated_at` 一直新鲜，只靠「有没有上报」永远判不出来。所以同时看
/// `progress_updated_at`（只在 progress 数值变化时刷新）。
///
/// 与心跳看门狗一样每 15s 扫一次。心跳看门狗先把设备置为离线，这里再用
/// `task_timeout_secs` 给任务上一道时间兜底。
pub fn spawn_task_watchdog(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(tokio::time::Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match sweep_stuck_tasks(&state).await {
                Ok(0) => {}
                Ok(count) => info!("任务看门狗：{count} 条任务超时未上报进度，已置为异常"),
                Err(error) => warn!("任务看门狗执行失败: {error}"),
            }
        }
    });
}

/// 看门狗扫描结果：
/// (task_pk, task_code, task_name, progress, device_pk, device_code, device_status,
///  last_waypoint_index, kind)，
/// `kind` 为 `silent`（没有上报）或 `stalled`（有上报但进度不动）。
pub(crate) type StuckTask = (
    i64,
    String,
    String,
    i64,
    i64,
    String,
    String,
    Option<i64>,
    String,
);

/// 扫描并处理「执行中但不再上报」的任务，返回本次置为异常的条数。
///
/// 只判定真机设备（`last_heartbeat` 是完整时间戳）：`seed.rs` 的演示任务写的是
/// 相对时间，不会被看门狗翻成异常。
pub async fn sweep_stuck_tasks(state: &AppState) -> Result<u64, AppError> {
    let timeout = state.config.task_timeout_secs;
    let stuck = state.config.task_stuck_secs;
    let silent_cutoff = (chrono::Local::now() - chrono::Duration::seconds(timeout))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let stalled_cutoff = (chrono::Local::now() - chrono::Duration::seconds(stuck))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // 两种「卡住」都要判：
    // - silent：超时没有任何上报（掉线 / 客户端重启）；
    // - stalled：还在报，但进度数值长时间不动（客户端没有执行上下文还在周期性
    //   上报「执行中」）。只看 `updated_at` 时，后一种会让任务永远停在执行中。
    let stale: Vec<StuckTask> = sqlx::query_as(
        "SELECT t.id, t.task_code, t.task_name, t.progress, d.id, d.device_id, d.status,
                t.last_waypoint_index,
                CASE WHEN t.updated_at < ?1 THEN 'silent' ELSE 'stalled' END
         FROM tasks t
         JOIN devices d ON d.id = t.device_id
         WHERE t.task_status = '执行中'
           AND d.last_heartbeat LIKE '____-__-__ __:__:__'
           AND (t.updated_at < ?1 OR COALESCE(t.progress_updated_at, t.updated_at) < ?2)",
    )
    .bind(&silent_cutoff)
    .bind(&stalled_cutoff)
    .fetch_all(&state.db)
    .await?;

    if stale.is_empty() {
        return Ok(0);
    }

    let timestamp = now();
    let mut affected = 0_u64;
    for (
        task_pk,
        task_code,
        task_name,
        progress,
        device_pk,
        device_code,
        device_status,
        last_waypoint,
        kind,
    ) in &stale
    {
        // 断点：看门狗手里没有阶段信息（客户端已经不报了），保守地从**最后一次到过的
        // 航点**继续——那个点的作业可能没做完，重跑一遍比漏检安全。
        let resume_index = resume_point_index(
            *last_waypoint,
            None,
            route_point_count(&state.db, task_code).await,
        );
        // 带上 task_status 条件：扫描期间客户端刚好补报终态时不要覆盖真实结果
        // `fail_streak` 一并累加：看门狗判的异常也是真失败，不记的话熔断只看得到
        // 客户端主动上报的那一半。
        let result = sqlx::query(
            "UPDATE tasks SET task_status = '异常', resume_index = ?3, updated_at = ?1,
                fail_streak = CASE WHEN fail_streak_started_at IS NULL
                    OR (julianday(?1) - julianday(fail_streak_started_at)) * 86400 >= ?4
                    THEN 1 ELSE fail_streak + 1 END,
                fail_streak_started_at = CASE WHEN fail_streak_started_at IS NULL
                    OR (julianday(?1) - julianday(fail_streak_started_at)) * 86400 >= ?4
                    THEN ?1 ELSE fail_streak_started_at END
             WHERE id = ?2 AND task_status = '执行中'",
        )
        .bind(&timestamp)
        .bind(task_pk)
        .bind(resume_index)
        .bind(breaker_window_secs())
        .execute(&state.db)
        .await?;
        if result.rows_affected() == 0 {
            continue;
        }
        affected += result.rows_affected();

        // 有断点时直接把「从哪继续」写进事件流：现场要的是可操作的一句话
        let resume_hint = resume_index.map_or_else(String::new, |index| {
            if index == 0 {
                "；本轮还没有航点执行完成，修复后可在任务详情点「从 P1 继续」（从第一个航点重新开始）"
                    .to_string()
            } else {
                format!(
                    "；断点 P{}（第 {} 个航点），修复后可在任务详情点「从 P{} 继续」，之前的航点不再执行",
                    index + 1,
                    index + 1,
                    index + 1
                )
            }
        });
        sqlx::query(
            "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
             VALUES ('status', ?1, ?2, ?3, ?4, ?5)",
        )
        .bind(format!("任务 {task_code} 执行中断"))
        .bind(format!(
            "{}{resume_hint}",
            if kind == "silent" {
                format!(
                    "超过 {timeout}s 未收到进度上报（设备 {device_code} {device_status}），已判定为异常；\
                     设备恢复后请重新下发任务"
                )
            } else {
                format!(
                    "进度停在 {progress}% 超过 {stuck}s 没有任何推进（设备 {device_code} {device_status}），\
                     已判定为异常；请检查本体定位/导航状态后重新下发任务"
                )
            }
        ))
        .bind(device_pk)
        .bind(task_pk)
        .bind(&timestamp)
        .execute(&state.db)
        .await
        .ok();

        // 设备离线导致的卡单按「严重」推：不是任务本身的问题，重启任务也没用
        let reason = if kind == "silent" {
            format!(
                "超过 {timeout}s 未收到进度上报（设备 {device_code} {device_status}），已判定为异常"
            )
        } else {
            format!(
                "进度停在 {progress}% 超过 {stuck}s 没有任何推进（设备 {device_code} {device_status}），已判定为异常"
            )
        };
        crate::alert::notify::task_abnormal(
            &state.notify(),
            task_code,
            if device_status == "离线" {
                crate::alert::notify::Level::Critical
            } else {
                crate::alert::notify::Level::Warning
            },
            &reason,
        )
        .await;

        // 设备端任务占用一并释放，避免设备页一直显示「执行任务 / 旧任务名」
        let released = sqlx::query(
            "UPDATE devices SET current_task_name = '—',
                status = CASE WHEN status = '执行任务' THEN '在线待命' ELSE status END,
                updated_at = ?1
             WHERE id = ?2 AND current_task_name = ?3",
        )
        .bind(&timestamp)
        .bind(device_pk)
        .bind(task_name)
        .execute(&state.db)
        .await
        .map(|result| result.rows_affected() > 0)
        .unwrap_or(false);
        if released {
            crate::device::zentai::try_sync_device_by_code(&state.config, &state.db, device_code)
                .await;
        }
    }

    Ok(affected)
}

/// 中断后从第几个航点继续（0 基下标，`None` = 没有可续跑的航点）。
///
/// 只有「已到达的航点下标」这一份事实来自客户端（5009 的 `detail_index`）：
///
/// - **在航点上中断**（`patrol.point_arrived` / `waiting` / `photographing` /
///   `point_completed`）→ 重跑这个点：作业（停留 / 拍照 / 识别）是否做完无法确认，
///   宁可多跑一个点，也不要漏检；
/// - **阶段未知**（老客户端 / 客户端一次性报的「异常」不带 stage）→ 同「在航点上」，
///   保守地重跑中断点；
/// - **正在路上中断**（前往下一个点 / 返航等）→ 从**下一个**点开始，因为当前点已经
///   到过、作业也做完了；
/// - 中断点已经是最后一个点（返程失败）→ 没有可续跑的点，`None`（界面只能从起点重跑）。
///
/// `total` 拿不到（任务没绑路线 / 路线数据坏了）时不作越界判断，交给下发前的
/// `dispatch::resolve_start_index` 拒绝。
pub(crate) fn resume_point_index(
    last_waypoint: Option<i64>,
    stage: Option<&str>,
    total: Option<usize>,
) -> Option<i64> {
    let last = last_waypoint.filter(|index| *index >= 0)?;
    let next = match stage {
        Some(stage) if !crate::ai_patrol::is_point_stage(stage) => last.saturating_add(1),
        _ => last,
    };
    if let Some(total) = total
        && (total == 0 || next as usize >= total)
    {
        return None;
    }
    Some(next)
}

/// 这一条进度上报里的 `waypointIndex` 能不能记成「最近到过的航点」。
///
/// `waypointIndex` 的语义是「狗此刻站在哪个航点」，但导航模式（`5000 kind=2`）
/// 在**段首**根本没有这个值：5009 的 `detail_index` 还是空，客户端只能拿
/// `nav_offset`（本段**要去的**目标点）顶上。落到库里就是「还没走到 P1，
/// `last_waypoint_index` 已经是 0（P1）」，于是「前往 P1 途中定位失败」被
/// `resume_point_index` 算成「已经离开 P1」→ 断点 / 自动重试从 P2 开始，
/// P1 一次都没执行（2026-12-04 `TK-1203-29`：自动重试那句还写着「从起点重试」，
/// 20s 后真正下发时却带了 `startIndex = 1`）。
///
/// 所以：**下标往前跳只认「到点」阶段**（`is_point_stage`：`point_arrived` /
/// `waiting` / `patrol.point_completed` / `navigation.goal_arrived` /
/// `navigation.settling` …）与**返程阶段**（`patrol.returning*`：巡检的返程帧里带的就是
/// 「最后一个到过的点」，那一步的到点上报可能被丢，前跳是合法的）。
/// 行进 / 定位 / 排队阶段报来的下标是「要去的那一点」，
/// 不前进（`None` = 沿用库里上一次到过的点）。
///
/// 三条边界：
/// 1. **不前进 / 往回退的上报照旧**：巡检（`kind=4`）行进中带的就是「刚离开的那个点」，
///    与库里一致，丢掉它没有任何影响；
/// 2. **不带 `stage` 的老客户端照旧**：它们只在真到点时上报 `waypointIndex`，没阶段
///    就分不出行进 / 到点，按老行为收下（宁可多跑一个点，不要漏检）；
/// 3. 到点阶段的下标可能**一次跳好几个**（段内多目标 / 丢帧），照收不误。
pub(crate) fn accept_waypoint_index(
    stored: Option<i64>,
    reported: i64,
    stage: Option<&str>,
) -> bool {
    let Some(stage) = stage else {
        return true;
    };
    if stored.is_some_and(|stored| reported <= stored) {
        return true;
    }
    crate::ai_patrol::is_point_stage(stage) || crate::domain::waypoint::is_return_stage(Some(stage))
}

/// 任务**实际下发**的航点数（`routeData.points`，已剔除 `skip=true` 的航点；
/// 优先读下发时冻结的 `route_snapshot`，与客户端上报的下标同口径）：
/// 没绑路线 / 解析失败返回 `None`。
async fn route_point_count(db: &SqlitePool, task_code: &str) -> Option<usize> {
    crate::domain::waypoint::task_route_points(db, task_code)
        .await
        .map(|points| points.len())
}

/// 该设备是否有**我们自己下发**的、正在执行的任务。
///
/// 本体在跑导航任务时会把自己报成 `ctrl_source = 3`（控制权在本体自己手里）。
/// 这是正常现象，不是遥控器抢占——拿它去告警/弹窗只会让运维每次跑任务都被吓一次。
pub(crate) async fn has_running_task(db: &SqlitePool, device_id: &str) -> bool {
    let running: Option<i64> = sqlx::query_scalar(
        "SELECT COUNT(*) FROM tasks t
           JOIN devices d ON d.id = t.device_id
          WHERE d.device_id = ?1 AND t.task_status = '执行中'",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    running.unwrap_or(0) > 0
}
/// 任务进度上报
///
/// 三条约束（都是现场卡单后补的）：
/// 1. **终态不可回退**：已完成 / 异常的任务不再被「执行中」的周期上报拉回去。
///    客户端没有执行上下文时仍会周期性上报，旧逻辑会把刚判定的异常刷回执行中，
///    看门狗又因为 `updated_at` 新鲜不触发，任务就永远停在「执行中」。
/// 2. **进度时间戳只随数值变化**：`progress_updated_at` 供看门狗判「进度停滞」；
///    `updated_at` 保持「最后一次收到上报」的含义。
/// 3. **状态没更新就不动设备台账**：避免一条过期上报把设备从「在线待命」改回
///    「执行任务」。
pub(crate) async fn handle_task_progress(
    state: &crate::app::AppState,
    device_id: &str,
    payload: &TaskProgressPayload,
) {
    let db = &state.db;
    let timestamp = now();
    if payload.task_code.is_empty() {
        return;
    }

    // 执行状态的合法集合只在 `status` 里配一份（以前这里、网关、ai_patrol 各一份，还抄歪了）
    let status = if crate::core::status::is_valid(&payload.status) {
        payload.status.as_str()
    } else {
        crate::core::status::RUNNING
    };

    // 任务真的结束（完成 / 异常 / 取消）就把本体规划路径缓存清掉：地图上不该再挂着
    // 上一轮那条线。`已暂停` 不清 —— 暂停后还要继续跑，那条路径依然有效。
    if [
        crate::core::status::DONE,
        crate::core::status::ABNORMAL,
        crate::core::status::CANCELLED,
    ]
    .contains(&status)
    {
        state.caches.body_path.clear(device_id);
    }

    // 航点到点 AI 识别：走到带「AI 识别」动作的航点时开识别窗口，终态时关窗口。
    // 与任务状态更新解耦——识别失败只打日志，不影响任务本身（见 ai_patrol 模块头）。
    state
        .ai_patrol
        .as_ref()
        .on_progress(state, device_id, payload)
        .await;

    // 断点续跑：把「最近一次到达的航点」落库；异常时据此算「下次从哪个点继续」。
    // 只认 `waypointIndex`（0 基下标，= 5009 的 `detail_index`）：老客户端不发就只能
    // 退回库里那一份（上一次上报的），两者都没有就一直从头跑。
    //
    // 上一状态（判「执行中 → 异常」跳变）与库里那一份一起取：两个查询合成一次。
    let (previous_status, stored_last): (Option<String>, Option<i64>) =
        sqlx::query_as("SELECT task_status, last_waypoint_index FROM tasks WHERE task_code = ?1")
            .bind(&payload.task_code)
            .fetch_optional(db)
            .await
            .ok()
            .flatten()
            .unwrap_or((None, None));
    let waypoint_index = payload
        .waypoint_index
        .filter(|index| *index >= 0)
        .filter(|index| accept_waypoint_index(stored_last, *index, payload.stage.as_deref()));
    let route_total = if status == crate::core::status::ABNORMAL {
        route_point_count(db, &payload.task_code).await
    } else {
        None
    };
    let resume_index = if status == crate::core::status::ABNORMAL {
        let total = route_total;
        // 客户端明确报了「失败的是哪个点」（`failedIndex`，0 基）时直接用它。
        //
        // runner 的终态上报不带 `stage` / `waypointIndex`（后者是「最近**到过**的航点」
        // 语义），平台光靠它只能算出「重跑最后一个到过的点」。导航模式一段里有多个目标
        // 时，狗到过 P3、在去 P4 的路上失败，`stored_last` 还是 P3 —— 套用 P3 的 `onFail`
        // 等于「P4 没配策略」，现场配了「跳过继续」却停在异常（2026-12-09 `TK-1209-36`：
        // P4 是段尾作业点，P3 只是路过）。
        //
        // 越界（路线被改短 / 客户端算错）不采信，退回老口径。
        let explicit = payload.failed_index.filter(|index| *index >= 0);
        match explicit {
            Some(failed) if total.is_none_or(|total| (failed as usize) < total) => Some(failed),
            _ => {
                // 客户端一次性报的「异常」往往不带 stage / waypointIndex，用库里最后一次到点兜底
                let last = waypoint_index.or(stored_last);
                resume_point_index(last, payload.stage.as_deref(), total)
            }
        }
    } else {
        None
    };
    // 老客户端（`report_abnormal` 曾经写死 `progress=100`）：异常时不能显示成
    // 100% / 全绿（2026-12-15 `TK-1208-34`：P4 没到、任务异常，进度 100%，实时地图
    // 把 4 个点全画绿了）。按断点（= 已完成的点数）折算，返程失败 / 拿不到点数不改。
    let progress = if status == crate::core::status::ABNORMAL {
        sanitize_abnormal_progress(payload.progress, resume_index, route_total)
    } else {
        payload.progress
    };

    // 定位自动重试只在「执行中 → 异常」这一跳触发：同一条失败会被 5009 pump 与
    // 客户端收尾各上报一次，若按「异常再报异常」也重试，一次故障就会把预算吃光。
    // 「这一次异常」= 状态真的从别的值跳到异常。只有这一跳才计一次连续失败
    // （同一轮的两条异常上报不能算两次，否则熔断阈值还没到就先翻倍了）。
    //
    // 但「根本不是这条任务的错」的那类不计数（`is_untouchable_failure`：本体在跑上一轮 /
    // 设备离线 / 急停未解除…）：它们**从不触发**自动重派，计进去只会让别人的问题吃掉
    // 这条计划的熔断预算——2026-12-03 `TK-1203-30` 被一条已删计划的孤儿任务连续拒了
    // 五次就熔断了，时间线上却写着「先排查本体定位/导航」。
    let counts_as_failure = status == crate::core::status::ABNORMAL
        && previous_status.as_deref() != Some(crate::core::status::ABNORMAL)
        && !crate::domain::waypoint::is_untouchable_failure(payload.message.as_deref());

    let result = sqlx::query(
        "UPDATE tasks SET task_status = ?1, progress = ?2, updated_at = ?3,
            progress_updated_at = CASE WHEN progress <> ?2 OR progress_updated_at IS NULL
                                       THEN ?3 ELSE progress_updated_at END,
            robot_task_id = COALESCE(?5, robot_task_id),
            robot_stage = COALESCE(?6, robot_stage),
            robot_updated_at = CASE WHEN ?5 IS NOT NULL OR ?6 IS NOT NULL THEN ?3
                                    ELSE robot_updated_at END,
            last_waypoint_index = COALESCE(?7, last_waypoint_index),
            -- 已完成 = 这一轮跑完了：下次（下一个执行日 / 重新下发）必须从起点跑
            -- 异常 = 记下断点，等人工确认修复后「从断点继续」
            resume_index = CASE WHEN ?1 = '已完成' THEN NULL
                                WHEN ?1 = '异常' THEN ?8
                                ELSE resume_index END,
            -- 定位自动重试的预算按「一轮任务」算：跑完了就清零
            locate_retry_count = CASE WHEN ?1 = '已完成' THEN 0 ELSE locate_retry_count END,
            -- 航点异常策略的预算同样按「一轮任务」算：跑完了就清零
            waypoint_retry_count = CASE WHEN ?1 = '已完成' THEN 0 ELSE waypoint_retry_count END,
            waypoint_retry_point = CASE WHEN ?1 = '已完成' THEN NULL ELSE waypoint_retry_point END,
            -- 连续失败计数（自动重试熔断用，迁移 044）：只有「执行中 → 异常」这一跳 +1；
            -- 超过熔断窗口重新从 1 算；跑完了清零。
            fail_streak = CASE
                WHEN ?1 = '已完成' THEN 0
                WHEN ?10 = 1 THEN CASE
                    WHEN fail_streak_started_at IS NULL
                      OR (julianday(?3) - julianday(fail_streak_started_at)) * 86400 >= ?9
                    THEN 1 ELSE fail_streak + 1 END
                ELSE fail_streak END,
            fail_streak_started_at = CASE
                WHEN ?1 = '已完成' THEN NULL
                WHEN ?10 = 1 THEN CASE
                    WHEN fail_streak_started_at IS NULL
                      OR (julianday(?3) - julianday(fail_streak_started_at)) * 86400 >= ?9
                    THEN ?3 ELSE fail_streak_started_at END
                ELSE fail_streak_started_at END,
            -- 本轮自动重派计数：完成即清零（人工下发在 REST 层清）
            auto_retry_count = CASE WHEN ?1 = '已完成' THEN 0 ELSE auto_retry_count END,
            auto_retry_at = CASE WHEN ?1 = '已完成' THEN NULL ELSE auto_retry_at END
         WHERE task_code = ?4
           AND (task_status NOT IN ('已完成', '异常') OR ?1 IN ('已完成', '异常'))",
    )
    .bind(status)
    .bind(progress)
    .bind(&timestamp)
    .bind(&payload.task_code)
    .bind(payload.robot_task_id.as_deref())
    .bind(payload.stage.as_deref())
    .bind(waypoint_index)
    .bind(resume_index)
    .bind(breaker_window_secs())
    .bind(i64::from(counts_as_failure))
    .execute(db)
    .await;

    if let Ok(r) = result
        && r.rows_affected() > 0
    {
        // 记录事件：优先用客户端给的中文描述，没有则用阶段名
        let message = payload
            .message
            .as_deref()
            .filter(|m| !m.is_empty())
            .or(payload.stage.as_deref())
            .unwrap_or("进度更新");
        let title = match payload.total_points {
            Some(total) if total > 0 => {
                // 终态 / 异常上报不带 `point_index`：按进度折算已完成点数，别写死 `0/N`。
                let done = payload
                    .point_index
                    .unwrap_or_else(|| (progress * total / 100).clamp(0, total));
                format!(
                    "任务 {} 进度 {}/{}（{}%）",
                    payload.task_code, done, total, progress
                )
            }
            _ => format!("任务 {} 进度更新: {}%", payload.task_code, progress),
        };
        // 进度事件去重：客户端 5s 一报，内容没变就不重复落事件。
        // 以前暂停/卡住时一小时能刷出上千条同样的「任务已暂停」，把
        // 「导航指令非法」「无有效绕障轨迹」这些真正要看的故障全冲掉了。
        let last_progress: Option<(String, String)> = sqlx::query_as(
            "SELECT title, description FROM task_events
              WHERE event_type = 'progress'
                AND task_id = (SELECT id FROM tasks WHERE task_code = ?1)
              ORDER BY id DESC LIMIT 1",
        )
        .bind(&payload.task_code)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();
        let unchanged = last_progress
            .as_ref()
            .is_some_and(|(prev_title, prev_desc)| {
                prev_title == &title && prev_desc.as_str() == message
            });
        if !unchanged {
            sqlx::query(
                "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
                 VALUES ('progress', ?1, ?2, (SELECT id FROM devices WHERE device_id = ?3),
                         (SELECT id FROM tasks WHERE task_code = ?4), ?5)",
            )
            .bind(title)
            .bind(message)
            .bind(device_id)
            .bind(&payload.task_code)
            .bind(&timestamp)
            .execute(db)
            .await
            .ok();
        }

        // 客户端自己报「异常」：把本体的失败原因原样带进群。
        // 看门狗也会判异常并推送，两处靠 `task:{task_code}` 去重合并，
        // 先到的是客户端原因（更有信息量），看门狗那条会被静默窗口吃掉。
        if status == "异常" {
            crate::alert::notify::task_abnormal(
                &state.notify(),
                &payload.task_code,
                crate::alert::notify::Level::Warning,
                &format!("客户端上报任务异常：{message}"),
            )
            .await;

            // 断点：在时间线里写清楚「从哪继续」，否则现场只知道断了、不知道能不能接上
            if let Some(index) = resume_index {
                sqlx::query(
                    "INSERT INTO task_events (event_type, title, description, device_id, task_id,
                        actor, created_at)
                     VALUES ('status', ?1, ?2, (SELECT id FROM devices WHERE device_id = ?3),
                             (SELECT id FROM tasks WHERE task_code = ?4), ?5, ?6)",
                )
                .bind(format!("任务 {} 中断于第 {} 个航点", payload.task_code, index + 1))
                .bind(if index == 0 {
                    "本轮还没有航点执行完成，修复后可在任务详情点「从 P1 继续」（从第一个航点重新开始），\
                     带的还是这个计划"
                        .to_string()
                } else {
                    format!(
                        "修复后可在任务详情点「从 P{} 继续」：第 {} 个航点之前的航点不再执行，\
                         带的还是这个计划",
                        index + 1,
                        index + 1
                    )
                })
                .bind(device_id)
                .bind(&payload.task_code)
                // 失败原因来自设备上报，但「记下断点」是平台算的
                .bind("系统")
                .bind(&timestamp)
                .execute(db)
                .await
                .ok();
            }
        }

        // 跑完了、但这一轮按「跳过继续」跳过了航点：**必须再写一行**，否则时间线最后
        // 只剩一句「已完成」，而那几个点的作业（AI / 播报 / 测温 / 拍照 / 录像）根本没做
        // ——现场 2026-12-04 的疑惑就是这么来的（迁移 045）。
        if status == crate::core::status::DONE
            && previous_status.as_deref() != Some(crate::core::status::DONE)
        {
            let (skipped, indexes): (i64, Option<String>) = sqlx::query_as(
                "SELECT skipped_waypoints, skipped_waypoint_indexes
                   FROM tasks WHERE task_code = ?1",
            )
            .bind(&payload.task_code)
            .fetch_optional(db)
            .await
            .ok()
            .flatten()
            .unwrap_or((0, None));
            if skipped > 0 {
                let points = crate::domain::models::skip_index_labels(indexes.as_deref());
                sqlx::query(
                    "INSERT INTO task_events (event_type, title, description, device_id, task_id,
                        actor, created_at)
                     VALUES ('status', ?1, ?2, (SELECT id FROM devices WHERE device_id = ?3),
                             (SELECT id FROM tasks WHERE task_code = ?4), '系统', ?5)",
                )
                .bind(format!(
                    "任务 {} 已完成（跳过 {skipped} 个航点）",
                    payload.task_code
                ))
                .bind(format!(
                    "这一轮按航点异常策略「跳过继续」跳过了 {skipped} 个航点{points}：                     这些点的作业（AI 识别 / 播报 / 测温 / 拍照 / 录像）没有执行，其余航点正常跑完。                     任务详情的实时地图上它们标成「已跳过」。要补跑就重新下发（或「从断点继续」）；                     如果那个点本身没问题（当时只是被临时挡住），建议把它的异常策略改成「重试 N 次」"
                ))
                .bind(device_id)
                .bind(&payload.task_code)
                .bind(&timestamp)
                .execute(db)
                .await
                .ok();
            }
        }

        // 任务完成时，更新设备当前任务
        let device_status_changed = if status == "已完成" || status == "异常" || status == "已暂停"
        {
            sqlx::query(
                "UPDATE devices SET current_task_name = '—', status = '在线待命', updated_at = ?1
                 WHERE device_id = ?2 AND current_task_name = (SELECT task_name FROM tasks WHERE task_code = ?3)",
            )
            .bind(&timestamp)
            .bind(device_id)
            .bind(&payload.task_code)
            .execute(db)
            .await
            .map(|result| result.rows_affected() > 0)
            .unwrap_or(false)
        } else if status == "执行中" {
            sqlx::query(
                "UPDATE devices SET status = '执行任务', updated_at = ?1 WHERE device_id = ?2",
            )
            .bind(&timestamp)
            .bind(device_id)
            .execute(db)
            .await
            .map(|result| result.rows_affected() > 0)
            .unwrap_or(false)
        } else {
            false
        };
        if device_status_changed {
            crate::device::zentai::try_sync_device_by_code(&state.config, db, device_id).await;
        }

        // 异常自愈：定位类失败按计划级预算重新派单，其余按航点「异常策略」
        // （`routeData.points[].onFail`）。只认「执行中 → 异常」这一跳，而且只是
        // **发起**：真正下发在延迟后重新确认状态（见 [`maybe_auto_redispatch`]）。
        if status == crate::core::status::ABNORMAL
            && previous_status.as_deref() != Some(crate::core::status::ABNORMAL)
        {
            // 人工「暂停」是现场明确意图：**暂停期间报上来的异常不自动重派**。
            //
            // 现场 2026-12-02 `TK-1127-21`：巡检员 16:05:45 点「暂停」，本体也确实停在
            // `navigation.paused`，但客户端仍按墙钟走导航段预算，16:08:22 发 `5002`、
            // 16:08:45 上报「导航任务超时」→ 这里把它当成一次普通失败，按 P1 的
            // 「跳过继续」 20 s 后重新派单（16:09:05），狗在暂停期间又跑了起来。
            // 新版客户端已冻结暂停期间的预算（`client/src/zhpro/route.rs::PauseClock`），
            // 但现场还有没升级的客户端，这一道必须留在平台侧。
            if previous_status.as_deref() == Some(crate::core::status::PAUSED) {
                record_status_event_by_code(
                    state,
                    &payload.task_code,
                    &format!("任务 {} 暂停期间的异常", payload.task_code),
                    &format!(
                        "任务处于人工暂停，客户端上报异常（{}）；平台不自动重派——\
                         需要继续请在任务详情点「继续」或「从断点继续」，确认不再执行请点「取消」",
                        payload.message.as_deref().unwrap_or("未带原因")
                    ),
                )
                .await;
            } else {
                maybe_auto_redispatch(state, payload).await;
            }
        }
    }
}

/// 定位类失败后，按计划级预算自动从断点重新派单。
///
/// 现场背景（2026-11/12）：长直道、广场、走廊这类**周边特征重复**的路段，SLAM 跑着
/// 跑着就丢了；在那种路段起步也会定位不收敛。以前只能在现场等任务报「异常」，
/// 再人工点「从断点继续」——无人值守的定时巡检就是直接停在半路。
///
/// 这里把重试做成**平台级重新派单**（不是客户端原地重发）：
/// - 有断点 → 载荷带 `startIndex`，只跑剩下的航点（与人工「从断点继续」完全同一条路径）；
/// - 没有断点（起步定位就没过）→ 从起点重跑；
/// - 预算 = `tasks.locate_retries`，用 `locate_retry_count` 计数，跑完 / 人工下发清零。
///
/// 三条边界：
/// 1. **只重试一次每条失败**：pump 与客户端收尾会各报一次「异常」，靠调用点的
///    「执行中→异常」跳变判定 + 这里的 CAS 双重收口；
/// 2. **返程失败不重派**（所有航点都走过、`resume_index` 为空）：再把整条巡检跑一遍
///    没有任何意义，只会浪费电量；
/// 3. **下发失败不影响任务本身**：设备离线 / 急停 / 被接管时只写一条事件，任务保持
///    「异常」等人工处理（不消耗更多预算）。
async fn maybe_auto_retry_localization(state: &AppState, task_code: &str) {
    #[derive(sqlx::FromRow)]
    struct RetryRow {
        id: i64,
        route_id: Option<i64>,
        locate_retries: i64,
        locate_retry_count: i64,
        resume_index: Option<i64>,
        last_waypoint_index: Option<i64>,
    }

    let row = sqlx::query_as::<_, RetryRow>(
        "SELECT id, route_id, locate_retries, locate_retry_count, resume_index,
                last_waypoint_index
           FROM tasks WHERE task_code = ?1",
    )
    .bind(task_code)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(row) = row else {
        return;
    };
    // 只对「有路线」的巡检计划做：建图 / 回充这类任务重派没有断点语义
    if row.route_id.is_none() || row.locate_retries <= 0 {
        return;
    }
    if row.locate_retry_count >= row.locate_retries {
        debug!(
            "任务 {task_code} 定位重试预算已用完（{}/{}），不再自动重派",
            row.locate_retry_count, row.locate_retries
        );
        return;
    }
    // 所有航点都走过了（失败在返程）：没有可续跑的点
    if row.last_waypoint_index.is_some() && row.resume_index.is_none() {
        debug!("任务 {task_code} 定位失败发生在返程（所有航点已到过），不自动重派");
        return;
    }

    let attempt = row.locate_retry_count + 1;
    // CAS：同一轮失败的两条上报 / 人工操作同时到达时只有一条能真正发起
    let claimed = sqlx::query(
        "UPDATE tasks SET locate_retry_count = locate_retry_count + 1, updated_at = ?1
          WHERE id = ?2 AND task_status = '异常' AND locate_retry_count = ?3",
    )
    .bind(now())
    .bind(row.id)
    .bind(row.locate_retry_count)
    .execute(&state.db)
    .await
    .map(|result| result.rows_affected() > 0)
    .unwrap_or(false);
    if !claimed {
        return;
    }

    let resume = row.resume_index.unwrap_or(0).max(0);
    let note = if resume > 0 {
        format!(
            "定位失效，自动从 P{} 继续（第 {attempt}/{} 次重试）",
            resume + 1,
            row.locate_retries
        )
    } else {
        format!(
            "定位失效（无断点），自动从起点重试（第 {attempt}/{} 次）",
            row.locate_retries
        )
    };
    let delay = retry_delay();
    info!("任务 {task_code} {note}：{}s 后重新下发", delay.as_secs());
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, actor,
            created_at)
         VALUES ('status', ?1, ?2, (SELECT device_id FROM tasks WHERE id = ?3), ?3, '系统', ?4)",
    )
    .bind(format!("任务 {task_code} 定位失效·自动重试"))
    .bind(format!(
        "{note}：{}s 后按计划级「定位重试」预算重新派单；可用任务详情「取消」中止",
        delay.as_secs()
    ))
    .bind(row.id)
    .bind(now())
    .execute(&state.db)
    .await
    .ok();

    spawn_auto_redispatch(state, row.id, task_code, note, "定位失效·自动重试", false);
}

/// 延迟后把任务按当前断点重新下发一次。
///
/// 三个细节：
/// 1. **延迟 20s**（`ROBODOG_LOCATE_RETRY_DELAY_SECS` 可压）：给本体一点时间把上一轮的
///    导航能力放开（5002 之后的 idle 有几百毫秒到几秒），也给现场一个「人工叫停」的窗口；
/// 2. **延迟期间状态变了就不下发**：被取消 / 拖回待执行 / 人工重派 / 已完成后不能再把
///    它跑起来（否则人工的处置会被自动逻辑盖掉）；
/// 3. `resume_from_round_start`：航点策略要纠正一次 `resume_index`。同一轮的失败会有
///    两条「异常」上报（5009 pump + 客户端收尾），第二条会把 `resume_index` 按断点重算，
///    把「跳过 P3 → 从 P4 开始」又算回 P3——不纠正就永远停在同一个点上（见
///    `waypoint::FailAction::Skip`）。
fn spawn_auto_redispatch(
    state: &AppState,
    task_id: i64,
    task_code: &str,
    note: String,
    label: &'static str,
    resume_from_round_start: bool,
) {
    let state = state.clone();
    let task_code = task_code.to_string();
    let delay = retry_delay();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let still: Option<String> =
            sqlx::query_scalar("SELECT task_status FROM tasks WHERE id = ?1")
                .bind(task_id)
                .fetch_optional(&state.db)
                .await
                .ok()
                .flatten();
        if still.as_deref() != Some(crate::core::status::ABNORMAL) {
            debug!("任务 {task_code} 在自动重试延迟期间状态已变（{still:?}），不再下发");
            return;
        }
        if resume_from_round_start {
            sqlx::query(
                "UPDATE tasks SET resume_index = waypoint_round_start
                  WHERE id = ?1 AND task_status = '异常'
                    AND waypoint_round_start > 0
                    AND (resume_index IS NULL OR resume_index <> waypoint_round_start)",
            )
            .bind(task_id)
            .execute(&state.db)
            .await
            .ok();
        }
        let Ok(task) = crate::handlers::tasks::fetch_task(&state, task_id).await else {
            return;
        };
        match crate::handlers::tasks::dispatch_task_or_error(
            &state,
            &task,
            Some(&note),
            Some("系统"),
        )
        .await
        {
            Ok(()) => {
                // 「本轮自动重派几次」：卡片上要能直接看出来是平台在重试，
                // 而不是只有点进详情翻事件流才知道
                sqlx::query(
                    "UPDATE tasks SET auto_retry_count = auto_retry_count + 1, auto_retry_at = ?1
                      WHERE id = ?2",
                )
                .bind(now())
                .bind(task_id)
                .execute(&state.db)
                .await
                .ok();
                info!("任务 {task_code} {label}：已自动重新下发（{note}）");
            }
            Err(error) => {
                warn!("任务 {task_code} 自动重试下发失败: {error}");
                record_status_event(
                    &state,
                    task_id,
                    &format!("任务 {task_code} 自动重试未下发"),
                    &format!("{label}下发失败：{error}；请检查设备状态后手动重新下发"),
                )
                .await;
            }
        }
    });
}

/// 写一条 `task_events`（status 类）：设备 / 任务都从 `tasks` 行上取，不额外传。
///
/// 这里的调用方全是平台自己（自动重试 / 熔断 / 看门狗），所以 `actor` 固定写 `系统`，
/// 现场在时间线上能一眼分出「这条是平台干的」还是「这条是某个账号点的」。
async fn record_status_event(state: &AppState, task_id: i64, title: &str, description: &str) {
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, actor,
            created_at)
         VALUES ('status', ?1, ?2, (SELECT device_id FROM tasks WHERE id = ?3), ?3, '系统', ?4)",
    )
    .bind(title)
    .bind(description)
    .bind(task_id)
    .bind(now())
    .execute(&state.db)
    .await
    .ok();
}

/// 同上，但只用任务号（进度上报只带 `task_code`）：设备 / 任务都靠子查询取。
async fn record_status_event_by_code(
    state: &AppState,
    task_code: &str,
    title: &str,
    description: &str,
) {
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, actor,
            created_at)
         VALUES ('status', ?1, ?2, (SELECT device_id FROM tasks WHERE task_code = ?3),
                 (SELECT id FROM tasks WHERE task_code = ?3), '系统', ?4)",
    )
    .bind(title)
    .bind(description)
    .bind(task_code)
    .bind(now())
    .execute(&state.db)
    .await
    .ok();
}

/// 异常自愈的入口：**定位类失败**走计划级「定位重试」预算，其余按航点异常策略。
///
/// 两套预算**互斥**：定位失效在客户端 / 平台都有专门的判据与文案
/// （见 `is_localization_failure`），再叠一层航点重试会把一次故障放大成
/// 「N 次点重试 × M 次定位重试」，现场等一小时也等不到头。
async fn maybe_auto_redispatch(state: &AppState, payload: &TaskProgressPayload) {
    if is_localization_failure(payload) {
        // 连续失败熔断只管**没有进展的自动重试**（定位重试）：同一条计划反复在同一处
        // 挂起时不能无限自动重派（见 `auto_retry_blocked` 的文档）。
        // 航点异常策略（跳过 / 重试）**不走这道门**：那是路线里配好的推进动作，本身有界
        // （跳过每个点最多一次、重试按 max 次用完即停），熔断拦掉它只会让配了「跳过继续」
        // 的路线在连续失败 5 次后停在半路——后面的点明明没问题却再也不跑了
        // （2026-12-15 `TK-1208-34`）。
        if auto_retry_blocked(state, &payload.task_code).await {
            debug!(
                "任务 {} 连续失败已达熔断阈值，自动重派停手",
                payload.task_code
            );
            return;
        }
        maybe_auto_retry_localization(state, &payload.task_code).await;
        return;
    }
    // 低电 / 急停 / 本体掉线这类失败重派只会再烧一遍电量：交给现场
    if crate::domain::waypoint::is_untouchable_failure(payload.message.as_deref()) {
        debug!(
            "任务 {} 的异常不套航点策略（{:?}）",
            payload.task_code, payload.message
        );
        return;
    }
    maybe_auto_retry_waypoint(state, &payload.task_code, payload.stage.as_deref()).await;
}

/// 航点「异常策略」（`routeData.points[].onFail`）的自动处理。
///
/// 现场背景：一个点进不去（终点离障碍太近 `13377`、那个点的作业失败、卡住超时），
/// 整条巡检就停在半路——后面几个点其实完全没问题。策略挂在航点上：
/// - `跳过继续`：从**下一个**航点接着跑；
/// - `重试 N 次`：从**这个**航点重跑，最多 N 次（每次都是一条完整的重派）；
/// - `终止任务` / 没配：什么都不做（现状：任务保持「异常」等人工）。
///
/// 「哪个点算失败」= 断点（`tasks.resume_index`，`handle_task_progress` 已经算好：
/// 到点作业失败 → 就是那个点；前往下一个点时失败 → 下一个点），但**不能早于本轮起点**
/// `waypoint_round_start`——否则「跳过」会被同一轮的第二条异常上报算回原处，原地打转。
///
/// **没有断点不等于返程**：5009 失败帧常常不带 `point`（`detail_index` 为空），
/// 客户端就不上报 `waypointIndex`，而下发时 `last_waypoint_index` 被清成 NULL →
/// `resume_index` 也是 NULL。真的在返程（所有航点都到过 / 阶段是 `patrol.returning*`）
/// 时重跑整条路线只会再烧一遍电，不套策略；但「前往第一个航点的路上就失败」时
/// 失败点就是本轮起点，策略必须照常生效——以前一律当返程直接返回，现场表现是
/// 「P1 配了跳过继续，狗在去 P1 的路上报 navigation aborted，任务停在异常」
/// （2026-11-29 `TK-1129-23`）。
///
/// 每次动作都先写 `task_events` 再重派，现场从时间线就能看出「为什么狗又跑起来了」。
async fn maybe_auto_retry_waypoint(state: &AppState, task_code: &str, stage: Option<&str>) {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        last_waypoint_index: Option<i64>,
        resume_index: Option<i64>,
        waypoint_round_start: i64,
        waypoint_retry_point: Option<i64>,
        waypoint_retry_count: i64,
    }

    let row = sqlx::query_as::<_, Row>(
        "SELECT id, last_waypoint_index, resume_index, waypoint_round_start,
                waypoint_retry_point, waypoint_retry_count
           FROM tasks WHERE task_code = ?1",
    )
    .bind(task_code)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(row) = row else {
        return;
    };
    // 没有路线（建图 / 回充 / 临时路径）就没有航点策略可言；航点清单必须取
    // 任务**实际下发**的那份（跳过点已剔除、与断点下标同口径）。
    let Some(points) = crate::domain::waypoint::task_route_points(&state.db, task_code).await
    else {
        return;
    };
    // 失败点：有断点就用断点（不早于本轮起点）；没有断点只在「这一轮还没走到任何航点」
    // 时认本轮起点，真的在返程（返程阶段 / 已经到过航点）就不接管。
    let target = match row.resume_index.filter(|index| *index >= 0) {
        Some(resume) => resume.max(row.waypoint_round_start),
        None => {
            if row.last_waypoint_index.is_some() || crate::domain::waypoint::is_return_stage(stage)
            {
                debug!("任务 {task_code} 的异常发生在返程（没有断点），不套航点策略");
                return;
            }
            row.waypoint_round_start
        }
    };
    let Ok(index) = usize::try_from(target) else {
        return;
    };
    let Some(action) = crate::domain::waypoint::policy_at(&points, index) else {
        return;
    };
    let total = points.len() as i64;
    if total == 0 {
        return;
    }
    let label = format!("第 {} 个航点", target + 1);
    match action {
        crate::domain::waypoint::FailAction::Abort => {
            debug!("任务 {task_code} {label} 的异常策略是「终止任务」，保持异常");
        }
        crate::domain::waypoint::FailAction::Retry(max) => {
            // 同一个点累加，换了点就重新计数（「跳过」不消耗重试次数）
            let used = if row.waypoint_retry_point == Some(target) {
                row.waypoint_retry_count
            } else {
                0
            };
            if used >= max {
                record_status_event(
                    state,
                    row.id,
                    &format!("任务 {task_code} 航点重试已用完"),
                    &format!(
                        "{label}连续 {used} 次没能完成（最多重试 {max} 次），不再自动重跑；                         任务保持「异常」，可在现场处理后续跑（任务详情「从断点继续」）"
                    ),
                )
                .await;
                return;
            }
            let attempt = used + 1;
            // CAS：同一轮的两条「异常」上报（5009 pump + 客户端收尾）、以及人工操作
            // 同时到达时，只有一条能真正发起重派
            let claimed = sqlx::query(
                "UPDATE tasks SET resume_index = ?1, waypoint_round_start = ?1,
                    waypoint_retry_point = ?1, waypoint_retry_count = ?2, updated_at = ?3
                  WHERE id = ?4 AND task_status = '异常'
                    AND waypoint_retry_count = ?5
                    AND COALESCE(waypoint_retry_point, -1) = ?6",
            )
            .bind(target)
            .bind(attempt)
            .bind(now())
            .bind(row.id)
            .bind(used)
            .bind(row.waypoint_retry_point.unwrap_or(-1))
            .execute(&state.db)
            .await
            .map(|result| result.rows_affected() > 0)
            .unwrap_or(false);
            if !claimed {
                return;
            }
            let note = format!(
                "{label}异常，按异常策略「重试 {max} 次」从 P{} 重跑（第 {attempt}/{max} 次）",
                target + 1
            );
            record_status_event(
                state,
                row.id,
                &format!("任务 {task_code} 航点异常·自动重试"),
                &format!(
                    "{note}：{}s 后重新派单；可用任务详情「取消」中止",
                    retry_delay().as_secs()
                ),
            )
            .await;
            info!("任务 {task_code} {note}");
            spawn_auto_redispatch(state, row.id, task_code, note, "航点异常", true);
        }
        crate::domain::waypoint::FailAction::Skip => {
            let next = target + 1;
            if next >= total {
                record_status_event(
                    state,
                    row.id,
                    &format!("任务 {task_code} 无法跳过最后一个航点"),
                    &format!(
                        "{label}（最后一个航点）没能完成，没有后续航点可继续；                         任务保持「异常」，可在现场处理后续跑（任务详情「从断点继续」）"
                    ),
                )
                .await;
                return;
            }
            // CAS 的锚点是「本轮的起点」：同一轮的第二条异常上报（round_start 未变、
            // 但 retry 计数与 round_start 都已被这次跳过改写）不会重复跳一次
            // `skipped_waypoints` 与断点前移写在同一条 CAS 里：它记的是「这一轮有几个点
            // 的作业没做」，任务「已完成」时不清零（迁移 045），卡片 / 列表靠它显示
            // `跳过 N 个航点`，否则跑完只剩一个绿色的「已完成」，现场看不出少了作业。
            let claimed = sqlx::query(
                "UPDATE tasks SET resume_index = ?1, waypoint_round_start = ?1,
                    waypoint_retry_point = NULL, waypoint_retry_count = 0,
                    skipped_waypoints = skipped_waypoints + 1,
                    -- 跳掉的是**哪个**点：地图 / 详情要能把它标出来（迁移 046）
                    skipped_waypoint_indexes = CASE
                        WHEN skipped_waypoint_indexes IS NULL
                          OR skipped_waypoint_indexes = '' THEN ?5
                        ELSE skipped_waypoint_indexes || ',' || ?5 END,
                    updated_at = ?2
                  WHERE id = ?3 AND task_status = '异常' AND waypoint_round_start = ?4",
            )
            .bind(next)
            .bind(now())
            .bind(row.id)
            .bind(row.waypoint_round_start)
            .bind(target.to_string())
            .execute(&state.db)
            .await
            .map(|result| result.rows_affected() > 0)
            .unwrap_or(false);
            if !claimed {
                return;
            }
            let note = format!(
                "{label}异常，按异常策略「跳过继续」跳过，从 P{} 继续",
                next + 1
            );
            record_status_event(
                state,
                row.id,
                &format!("任务 {task_code} 航点异常·已跳过"),
                &format!(
                    "{note}：{}s 后重新派单（已跳过的航点不再执行）；可用任务详情「取消」中止",
                    retry_delay().as_secs()
                ),
            )
            .await;
            info!("任务 {task_code} {note}");
            spawn_auto_redispatch(state, row.id, task_code, note, "航点跳过", true);
        }
    }
}

/// 自动重试前的等待：让本体放开导航能力，也给现场留一个叫停窗口。
const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(20);

/// 连续失败熔断阈值：同一条计划连着失败到这个次数就不再**自动**重派。
///
/// 现场背景（2026-11-30 `TK-1129-23 广汇工业园test4`）：本体定位/传感器持续
/// 失效时，一条计划 20 分钟里被「异常 → 执行中」拉了十几次——自动重派每次都会把
/// 状态写回「执行中」，叠加人工「拖回待执行再下发」（顺手清掉重试预算），界面看上去
/// 就是平台自己在乱跑，狗在场上白跑到没电。
///
/// 只拦**自动**重派：人工「开始执行 / 从断点继续」永远可跑（现场已经确认过原因）。
/// 任务「已完成」或这一串失败超出 [`AUTO_RETRY_BREAKER_WINDOW_SECS`] 就重新计数。
const AUTO_RETRY_BREAKER: i64 = 5;

/// 熔断窗口（秒）：只有窗口内的连续失败才记账，隔了一夜的老失败不该拦今天。
const AUTO_RETRY_BREAKER_WINDOW_SECS: i64 = 1800;

/// 熔断阈值（`ROBODOG_AUTO_RETRY_BREAKER`，`0` = 关掉熔断）。
fn breaker_limit() -> i64 {
    std::env::var("ROBODOG_AUTO_RETRY_BREAKER")
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(AUTO_RETRY_BREAKER)
        .max(0)
}

/// 熔断窗口秒数（`ROBODOG_AUTO_RETRY_BREAKER_WINDOW_SECS`，最小 60s）。
fn breaker_window_secs() -> i64 {
    std::env::var("ROBODOG_AUTO_RETRY_BREAKER_WINDOW_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(AUTO_RETRY_BREAKER_WINDOW_SECS)
        .max(60)
}

/// 连续失败是否已经熔断——是则**定位重试**停手，只在时间线里留一句话。
///
/// 航点异常策略（`跳过继续` / `重试 N 次`）不受这道门限制：它们有各自的预算且
/// 会推进路线，熔断只拦「同一处反复重试」的定位重派（见 `maybe_auto_redispatch`）。
///
/// 判定看 `tasks.fail_streak` / `fail_streak_started_at`（迁移 044）。同一串失败
/// 只写一条 `auto_retry_blocked` 事件：重派是 20s 一轮的，每轮都写会把时间线刷满，
/// 反倒把「到底哪一步坏了」遮掉。
async fn auto_retry_blocked(state: &AppState, task_code: &str) -> bool {
    let limit = breaker_limit();
    if limit <= 0 {
        return false;
    }
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        fail_streak: i64,
        fail_streak_started_at: Option<String>,
    }
    let row = sqlx::query_as::<_, Row>(
        "SELECT id, fail_streak, fail_streak_started_at FROM tasks WHERE task_code = ?1",
    )
    .bind(task_code)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(row) = row else {
        return false;
    };
    if row.fail_streak < limit {
        return false;
    }
    // 老的一串（已超出窗口）不再拦着：现场可能修了半天才回来跑
    let window = breaker_window_secs();
    let started = row.fail_streak_started_at.clone().unwrap_or_default();
    let fresh = chrono::NaiveDateTime::parse_from_str(&started, "%Y-%m-%d %H:%M:%S")
        .map(|started| (chrono::Local::now().naive_local() - started).num_seconds() < window)
        .unwrap_or(false);
    if !fresh {
        debug!("任务 {task_code} 的连续失败记录已过期（{started}），按新的一串重新计数");
        return false;
    }

    let logged: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM task_events
          WHERE task_id = ?1 AND event_type = 'auto_retry_blocked' AND created_at >= ?2
          ORDER BY id DESC LIMIT 1",
    )
    .bind(row.id)
    .bind(&started)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    if logged.is_none() {
        let minutes = window / 60;
        // 单独的 `event_type`（不是 `status`）：一是这条只写一次（上面的去重查询靠它），
        // 二是前端能把「平台停止自动重试」跟普通状态变更区分开。
        sqlx::query(
            "INSERT INTO task_events (event_type, title, description, device_id, task_id, actor,
                created_at)
             VALUES ('auto_retry_blocked', ?1, ?2,
                     (SELECT device_id FROM tasks WHERE id = ?3), ?3, '系统', ?4)",
        )
        .bind(format!(
            "任务 {task_code} 自动重试已熔断（连续失败 {} 次）",
            row.fail_streak
        ))
        .bind(format!(
            "最近 {minutes} 分钟内连续失败 {limited} 次（阈值 {limit}），平台不再自动重派：\
             先排查本体定位/导航（或设备离线 / 急停），修好后再点「开始执行」或「从断点继续」；\
             人工下发不受熔断限制",
            limited = row.fail_streak,
            limit = limit
        ))
        .bind(row.id)
        .bind(now())
        .execute(&state.db)
        .await
        .ok();
    }
    true
}

/// 实际使用的等待：集成测试用 `ROBODOG_LOCATE_RETRY_DELAY_SECS` 压到 1s，
/// 否则验一条「自动重派」链路要干等 20 秒。
///
/// 航点异常策略（跳过 / 重试）与定位重试共用这一个旋钮：两者都是「等本体放开导航
/// 能力 + 给现场留叫停窗口」，分成两个变量只会让人以为能独立调。
fn retry_delay() -> std::time::Duration {
    std::env::var("ROBODOG_LOCATE_RETRY_DELAY_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(std::time::Duration::from_secs)
        .unwrap_or(RETRY_DELAY)
}

/// 本次「异常」是否属于定位类失败。
///
/// 优先认客户端的新字段 `failureKind = "localization"`（老客户端没有）；
/// 再退回消息关键字：客户端的定位守卫 / 航线引擎都会把原因写成中文（「定位未就绪」
/// 「定位失效」），5009 的本体原文里也可能带 `localiz`。
/// **低电不算**：`origin pose unavailable` 的文案里也提「定位未收敛」，但那是电量问题，
/// 重试只会把电池再耗一遍。
fn is_localization_failure(payload: &TaskProgressPayload) -> bool {
    if payload
        .failure_kind
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("localization"))
    {
        return true;
    }
    let Some(message) = payload.message.as_deref() else {
        return false;
    };
    if message.contains("低电") || message.contains("电量") {
        return false;
    }
    message.contains("定位") || message.to_ascii_lowercase().contains("localiz")
}
/// 下发待执行任务（设备注册 / 绑定园区 / 心跳确认本体就绪时调用）。
///
/// 三条规则：
/// - 设备未就绪（未绑园区 / 本体未连接 / 急停 / 控制权被抢 / 远程接管）时一条都不发：
///   注册时本体往往还没连上，早发只会得到一条「未连接机器人本体」，任务在平台上
///   看起来就是「已下发但不动」；
/// - 设备已有执行中 / 已暂停的任务时不补发：客户端只有一个执行上下文，后发的一条
///   会顶掉前一条，但平台侧两条都显示执行中；
/// - 一次只补发一条（优先级高、创建早的先跑），其余等这条上报终态后再补。
pub(crate) async fn dispatch_pending_tasks(
    config: &crate::core::config::Config,
    db: &SqlitePool,
    tx: &broadcast::Sender<PendingCommand>,
    device_id: &str,
) -> Result<(), AppError> {
    let device: Option<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, park_id FROM devices WHERE device_id = ?1")
            .bind(device_id)
            .fetch_optional(db)
            .await?;
    let Some((device_pk, park_id)) = device else {
        return Ok(());
    };
    // 未绑定园区的设备不接收任务：地图与路线都按园区归属，绑定后才会补发
    let Some(park_id) = park_id else {
        return Ok(());
    };
    if let Some(reason) = crate::device::dispatch::device_block_reason(db, device_pk).await? {
        debug!("device {device_id} 暂不补发任务：{reason}");
        return Ok(());
    }

    let occupied = crate::device::dispatch::device_busy_task(db, device_pk, None).await?;
    if let Some(busy) = occupied {
        debug!("device {device_id} 暂不补发任务：还在执行 {}", busy.label());
        return Ok(());
    }

    // 按优先级取一批，再在内存里过「计划时间窗」：没到点的定时巡检不能补发，
    // 但排在它后面的临时任务照样要能跑，所以不能只取一条就放弃。
    let candidates: Vec<Task> = sqlx::query_as::<_, crate::domain::models::TaskRow>(&format!(
        "{} WHERE d.device_id = ?1 AND t.task_status = '待执行'
            AND (t.park_id IS NULL OR t.park_id = ?2)
         ORDER BY t.level DESC, t.created_at ASC, t.id ASC LIMIT 20",
        crate::handlers::tasks::TASK_SELECT
    ))
    .bind(device_id)
    .bind(park_id)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(Task::from)
    .collect();
    let clock = chrono::Local::now();
    let task = candidates.into_iter().find(|task| {
        matches!(
            crate::device::schedule::due_state(task, clock),
            crate::device::schedule::DueState::Due | crate::device::schedule::DueState::Immediate
        )
    });
    let Some(task) = task else {
        return Ok(());
    };

    let dispatch = match crate::device::dispatch::build_dispatch_payload(db, &task).await {
        Ok(payload) => payload,
        Err(e) => {
            warn!("build dispatch payload for task {}: {e}", task.task_code);
            return Ok(());
        }
    };
    // 地图在位门禁（与 `push_task_dispatch` 同一套判据）：本体上没有这张图时不推，
    // 任务保持待执行。这里是心跳驱动的补发，不能写事件（每 10s 一次会刷爆时间线），
    // 只记日志；人工「开始执行」会拿到带原因的 400。
    match crate::device::dispatch::map_block_reason(db, device_pk, dispatch.map.as_ref()).await {
        Ok(Some(reason)) => {
            debug!(
                "device {device_id} 暂不补发任务 {}：{reason}",
                task.task_code
            );
            return Ok(());
        }
        Ok(None) => {}
        Err(error) => {
            warn!("check body maps for task {}: {error}", task.task_code);
            return Ok(());
        }
    }
    // 背包服务门禁（与 `push_task_dispatch` 同一套判据）：计划含依赖板端 Agent 的
    // 动作、而设备报过背包服务异常时不补发，等它恢复。心跳补发每 10s 一次，
    // 只记日志不写事件（否则刷爆时间线）。
    let backpack_needed =
        crate::device::dispatch::backpack_required_actions(&task, dispatch.route_data.as_ref());
    match crate::device::dispatch::backpack_block_reason(db, device_pk, &backpack_needed).await {
        Ok(Some(reason)) => {
            debug!(
                "device {device_id} 暂不补发任务 {}：{reason}",
                task.task_code
            );
            return Ok(());
        }
        Ok(None) => {}
        Err(error) => {
            warn!("check backpack health for task {}: {error}", task.task_code);
            return Ok(());
        }
    }
    let payload = serde_json::to_value(&dispatch).unwrap_or_default();

    // 先置态再发：与 `push_task_dispatch` 保持一致，客户端拒单的上报不会被覆盖。
    // 重新下发等于换一条本体任务，旧的 robot_task_id / stage 必须清掉。
    let timestamp = now();
    // 与 `push_task_dispatch` 一致：清掉上一轮的「已到达航点」，否则这一轮在起步阶段
    // 卡住时看门狗会拿上一轮的点当断点（跳过中间航段）；`waypoint_round_start` 也
    // 必须跟着这次的起点走，否则断点续跑的那一轮会被当成从起点开始（航点异常策略
    // 的「跳过」会算回原处）。
    let claimed = sqlx::query(
        "UPDATE tasks SET task_status = '执行中', progress = 0, progress_updated_at = ?1,
            robot_task_id = NULL, robot_stage = NULL, robot_updated_at = NULL,
            last_waypoint_index = CASE WHEN resume_index > 0 THEN resume_index - 1 ELSE NULL END,
            waypoint_round_start = COALESCE(resume_index, 0),
            updated_at = ?1
         -- 与 `push_task_dispatch` 同一条守卫：心跳补发与人工下发可能撞在一起，
         -- 只有设备空闲时才能置执行态（否则两条都发下去，客户端只能拒后一条）。
         WHERE id = ?2
           AND NOT EXISTS (
               SELECT 1 FROM tasks busy
                WHERE busy.device_id = ?3 AND busy.id <> ?2
                  AND busy.task_status IN (?4, ?5)
           )",
    )
    .bind(&timestamp)
    .bind(task.id)
    .bind(device_pk)
    .bind(crate::core::status::RUNNING)
    .bind(crate::core::status::PAUSED)
    .execute(db)
    .await?;
    if claimed.rows_affected() == 0 {
        // 设备刚被别的任务占上（人工「开始执行」/ 另一轮心跳补发）：不发、不置态，
        // 下一轮心跳再看。这里不能写事件（每 10s 一次会把时间线刷爆）。
        debug!(
            "device {device_id} 暂不补发任务 {}：设备刚被另一条任务占上",
            task.task_code
        );
        return Ok(());
    }

    // 冻结这次真下发的坐标（与 `push_task_dispatch` 同一口径）：心跳补发也是一轮新执行，
    // 路线在这期间被改过的话，任务地图得用这一轮收到的坐标。
    crate::device::dispatch::freeze_route_snapshot(db, &task, &dispatch).await;
    if tx
        .send(PendingCommand {
            cmd_type: "task_dispatch".to_string(),
            payload,
        })
        .is_err()
    {
        // 连接已经没了：回滚成待执行，别留下一条假的「执行中」
        sqlx::query(
            "UPDATE tasks SET task_status = '待执行', progress = 0, updated_at = ?1
             WHERE id = ?2 AND task_status = '执行中' AND robot_task_id IS NULL",
        )
        .bind(now())
        .bind(task.id)
        .execute(db)
        .await
        .ok();
        warn!(
            "device {device_id} 补发任务 {} 失败：连接已断开",
            task.task_code
        );
        return Ok(());
    }

    // 更新设备状态
    let status_updated = sqlx::query(
        "UPDATE devices SET status = '执行任务', current_task_name = ?1, updated_at = ?2 WHERE device_id = ?3",
    )
    .bind(&task.task_name)
    .bind(now())
    .bind(device_id)
    .execute(db)
    .await
    .map(|result| result.rows_affected() > 0)
    .unwrap_or(false);
    if status_updated {
        crate::device::zentai::try_sync_device_by_code(config, db, device_id).await;
    }

    // 与 `push_task_dispatch` 一致：记下今天这个窗口跑过了，避免跑完回位后被当成
    // 「到点该跑」反复下发。
    sqlx::query("UPDATE tasks SET last_dispatched_on = ?1 WHERE id = ?2")
        .bind(chrono::Local::now().format("%Y-%m-%d").to_string())
        .bind(task.id)
        .execute(db)
        .await
        .ok();

    info!("dispatched task {} to device {}", task.task_code, device_id);
    Ok(())
}

/// 异常终态的进度护栏（兼容老客户端写死的 100）。
///
/// `resume_index` 是下一次续跑的起点（= 已经走过的航点数，0 基）；
/// `total_points` 是整条路线点数。只有「报 100 且确实还有没走完的点」才折算。
fn sanitize_abnormal_progress(
    reported: i64,
    resume_index: Option<i64>,
    total_points: Option<usize>,
) -> i64 {
    if reported < 100 {
        return reported;
    }
    let Some(total) = total_points.filter(|total| *total > 0) else {
        return reported;
    };
    let Some(index) = resume_index.filter(|index| *index >= 0) else {
        return reported;
    };
    if index as usize >= total {
        return reported;
    }
    ((index * 100) / total as i64).clamp(0, 99)
}

#[cfg(test)]
mod abnormal_progress_tests {
    use super::sanitize_abnormal_progress;

    #[test]
    fn old_client_100_on_abnormal_is_folded_back_to_the_reached_points() {
        // 2026-12-15 TK-1208-34：4 个点，P4 没到（断点下标 3），老客户端报 100
        assert_eq!(sanitize_abnormal_progress(100, Some(3), Some(4)), 75);
        // 前往 P1 就失败（断点 0）不能显示成有进度
        assert_eq!(sanitize_abnormal_progress(100, Some(0), Some(4)), 0);
        // 已经正常上报的进度不回头改
        assert_eq!(sanitize_abnormal_progress(75, Some(3), Some(4)), 75);
        // 返程失败（所有点到过，resume_index = NULL）：100 是真实的
        assert_eq!(sanitize_abnormal_progress(100, None, Some(4)), 100);
        // 没绑路线 / 点数未知：不动
        assert_eq!(sanitize_abnormal_progress(100, Some(3), None), 100);
        // 越界断点不采信
        assert_eq!(sanitize_abnormal_progress(100, Some(9), Some(4)), 100);
    }
}
