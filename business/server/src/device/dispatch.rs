//! 任务下发载荷组装。
//!
//! `tasks.rs`（创建即推送）与 `gateway.rs`（设备上线补发）都需要把一条 `tasks` 记录
//! 组装成 [`TaskDispatchPayload`]。这里集中实现，避免两处字段漂移。
//!
//! 地图绑定规则：
//! 1. 优先使用路线冻结的 `routes.map_version_id`（路线与地图的一致性由发布时保证）；
//! 2. 路线未冻结地图时，回退到任务所属园区的当前基线 `parks.map_version_id`；
//! 3. 都没有则不下发 `map`，客户端会拒绝执行并在事件流中报错。

use crate::core::error::AppError;
use crate::domain::gateway_types::{DispatchMap, TaskDispatchPayload};
use crate::domain::models::Task;
use serde_json::{Value, json};
use sqlx::SqlitePool;

/// 智航本体地图目录名。
///
/// 业务侧地图版本 ID 形如 `ROS-MAP-3@v1.0`，`@` 在本体侧文件系统里不安全，
/// 统一替换为 `_`。与客户端 `zhpro::mapping::to_map_dir_name` 保持一致。
pub fn to_map_dir_name(map_version_id: &str) -> String {
    crate::maps::mapdir::synthetic_dir(map_version_id)
}

/// 行程结束动作。
///
/// `executeMode` 为前端枚举（周期任务 / 临时下发 / 立即执行，以及中台外部调用可能带的
/// 单次 / 循环 / 返航 / 返航充电），映射到智航侧的结束策略。注意「返航充电」包含「返航」，
/// 必须先判充电。
///
/// 这只是**历史兼容**的推断：控制台的执行模式里并没有「返航」这个值，所以网页建的任务
/// 永远落到 `none`，真正让路线跑完必返航的是客户端 `patrol_end_task` 的闭环兜底
/// （`loop_mode == "闭环"` → 返回起点）。要按任务控制请用 [`resolve_task_end`]。
pub fn resolve_end_task(execute_mode: Option<&str>) -> &'static str {
    let mode = execute_mode.unwrap_or_default();
    if mode.contains("返充") || mode.contains("返回充电") || mode.contains("充电") {
        "return_to_charge"
    } else if mode.contains("返航") || mode.contains("返回起点") {
        "return_to_start"
    } else {
        "none"
    }
}

/// 结束动作归一化：同时接受控制台中文枚举与载荷英文枚举。
///
/// 返回 `None` 表示「认不出来」——调用方应当拒绝请求，不要静默当成跟随路线
/// （否则用户选了「原地」却因为拼错单词而继续返航，现场很难查）。
pub fn normalize_end_task(value: &str) -> Option<&'static str> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value == "return_to_charge" || value.contains("充电") || value.contains("返充") {
        Some("return_to_charge")
    } else if value == "return_to_start" || value.contains("返航") || value.contains("返回起点")
    {
        Some("return_to_start")
    } else if matches!(value, "none" | "return_none" | "stay")
        || value.contains("原地")
        || value.contains("待命")
    {
        Some("none")
    } else {
        None
    }
}

/// 任务级结束动作：显式 `tasks.end_task` 优先，否则沿用 `executeMode` 推断。
///
/// 返回 `(endTask, endTaskMode)`：
/// - `endTask` 始终有值（老客户端只认这个字段）；
/// - `endTaskMode` **只在任务显式配置时有值**。必须这样区分，因为老服务端对所有任务
///   都发 `endTask: "none"`，客户端把 `none` 当「没指定」；若直接让 `endTask` 承担
///   「显式原地」语义，老客户端会被误伤成「所有闭环路线都不返航」。
pub fn resolve_task_end(task: &Task) -> (&'static str, Option<&'static str>) {
    if let Some(explicit) = task.end_task.as_deref().and_then(normalize_end_task) {
        return (explicit, Some(explicit));
    }
    (resolve_end_task(task.execute_mode.as_deref()), None)
}

/// `resolve_map` 读取的地图行：(id, park, map_name, version, file_path, source_ref, road_count)
type MapRow = (
    String,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);

/// 解析任务应绑定的地图
async fn resolve_map(db: &SqlitePool, task: &Task) -> Result<Option<DispatchMap>, AppError> {
    // 1) 路线冻结的地图版本
    // 2) 任务所属园区的当前基线
    // 本体目录名：`source_ref`（建图回传写入）优先，缺失才退回业务 ID 合成名。
    // 合成名在本体上可能根本不存在（目录名是建图会话名），客户端会用 4013
    // 列表核对，对不上就不发 5000。
    let row: Option<MapRow> = sqlx::query_as(
        "SELECT mv.id, mv.park_id, mv.map_name, mv.version, mv.file_path, mv.source_ref,
                COALESCE(mv.road_count, 0)
         FROM map_versions mv
         WHERE mv.id = COALESCE(
             (SELECT map_version_id FROM routes WHERE id = ?1),
             (SELECT map_version_id FROM parks WHERE id = ?2)
         )",
    )
    .bind(task.route_id)
    .bind(task.park_id)
    .fetch_optional(db)
    .await?;

    let Some((map_id, park_id, map_name, version, _file_path, source_ref, road_count)) = row else {
        return Ok(None);
    };
    let map_dir = source_ref
        .as_deref()
        .and_then(crate::maps::mapdir::dir_from_source_ref)
        .unwrap_or_else(|| crate::maps::mapdir::synthetic_dir(&map_id));

    Ok(Some(DispatchMap {
        map_path: map_dir.clone(),
        map_dir,
        map_id,
        // 有路网段的地图按 3（Route）下发；客户端还会用 4013 的
        // map_route_exist 再核对一次，缺失时回退 1（2D 栅格）。
        map_type: if road_count > 0 { 3 } else { 1 },
        park_id,
        map_name,
        version,
    }))
}

/// 读取「真正要下发的路线数据」：`routes.route_data` 原样 + 验收任务过滤 +
/// 剔除 `skip=true` 航点 + 重算 `auto` 朝向，并带回路线速度上限。
///
/// `build_dispatch_payload` 与 [`task_backpack_required`] 必须共用这一份：
/// 背包服务门禁要按「客户端真正会收到的动作」判断，验收任务被过滤掉的动作、
/// 被跳过航点上的动作都不该算进来。
async fn load_dispatch_route_data(
    db: &SqlitePool,
    task: &Task,
) -> Result<(Option<Value>, Option<f64>), AppError> {
    // 路线数据与速度上限
    let route_row: Option<(Option<String>, Option<f64>, Option<String>)> = match task.route_id {
        Some(route_id) => {
            sqlx::query_as("SELECT route_data, default_speed, loop_mode FROM routes WHERE id = ?1")
                .bind(route_id)
                .fetch_optional(db)
                .await?
        }
        None => None,
    };
    let (route_data_text, default_speed, _loop_mode) = route_row.unwrap_or((None, None, None));
    let mut route_data: Option<Value> = route_data_text.and_then(|s| serde_json::from_str(&s).ok());
    // 验收任务：只保留触发告警的航点 / 航段的作业，其余航点 / 航段清空动作
    // （导航仍按原路线走，但不再执行 AI / 拍照 / 测温 / 播报 / 录像等任务）。
    if let Some(data) = route_data.as_mut()
        && task.verify_source_task_id.is_some()
    {
        crate::domain::waypoint::retain_alerted_actions(
            data,
            &task.verify_points,
            &task.verify_legs,
        );
    }
    // 标记 `skip=true` 的航点不下发：从 `routeData.points` 里剔掉，连同它出发的那段
    // 航段任务（`legs` 对齐剩余航点）。全部航点都被跳过就没有可跑内容，直接拒绝下发。
    if let Some(data) = route_data.as_mut() {
        let removed = crate::domain::waypoint::strip_skipped_points(data);
        let remaining = data
            .get("points")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if removed > 0 && remaining == 0 {
            return Err(AppError::BadRequest(format!(
                "路线 {} 的全部航点都标记为「跳过」，没有可下发的航点",
                task.route_code.as_deref().unwrap_or("—")
            )));
        }
        // 到点朝向 = `auto` 的航点按几何重算一次（朝向下一个航点 / 闭环回首点 /
        // 开放路线末点保持进站方向）。必须在剔除跳过点之后算：原来的下一个航点可能
        // 正好被跳过了。保存与顺序优化时也会算，这里再兜底一次。
        crate::domain::geo::apply_auto_headings(data);
    }
    Ok((route_data, default_speed))
}

/// 组装一条任务的下发载荷
pub async fn build_dispatch_payload(
    db: &SqlitePool,
    task: &Task,
) -> Result<TaskDispatchPayload, AppError> {
    let (route_data, default_speed) = load_dispatch_route_data(db, task).await?;

    let map = resolve_map(db, task).await?;
    let (end_task, end_task_mode) = resolve_task_end(task);

    // 坐标守卫：航点必须是地图米制且在所选地图范围内（详见 [`check_route_data`]）。
    if let Some(data) = route_data.as_ref() {
        let frame =
            crate::domain::coords::frame_for_map(db, map.as_ref().map(|item| item.map_id.as_str()))
                .await?;
        check_route_data(task.route_code.as_deref().unwrap_or("—"), data, &frame)?;
    }

    // 断点续跑：`tasks.resume_index` 是下次下发的起点（0 基）
    let start_index = resolve_start_index(task, route_data.as_ref())?;

    Ok(TaskDispatchPayload {
        task_id: task.id,
        task_code: task.task_code.clone(),
        task_name: task.task_name.clone(),
        task_type: task.task_type.clone(),
        execute_mode: task.execute_mode.clone(),
        route: route_data.as_ref().map(|_| {
            json!({
                "routeId": task.route_id,
                "routeCode": task.route_code,
                "routeName": task.route_name,
            })
        }),
        route_data,
        plan_start: task.plan_start.clone(),
        plan_end: task.plan_end.clone(),
        dispatch_policy: task.dispatch_policy.clone(),
        description: task.description.clone(),
        map,
        speed_limit: default_speed,
        // 避障等级是**任务级**固定 40（全避障）：路线编辑器里的航段级「避障等级」
        // 从来没被读取过（客户端只认这个 `avoidLevel`），2026-11-26 已移除。
        avoid_level: Some(40),
        end_task: Some(end_task.to_string()),
        // 仅显式配置才带：客户端用它覆盖「闭环路线自动返航」的兜底
        end_task_mode: end_task_mode.map(str::to_string),
        // 计划级「仅夜间自动开灯」：客户端原样转给板端 Agent，判定在板端
        light_night_only: task.light_night_only,
        // 计划级「自动开灯」：配了就以计划为准（全程开、忽略航点动作），总是下发
        light_fill: task.light_fill,
        light_led: task.light_led,
        // 计划里自定义的夜间时段：只有两个都有才带（缺省 = 板端默认）
        light_night_start: task.light_night_start.clone(),
        light_night_end: task.light_night_end.clone(),
        // 断点续跑起点：只有 > 0 才带（`0` 就是「从起点跑」，没必要下发）
        start_index,
        // 计划级定位容错：单次等收敛的上限（客户端用）、自动重派预算（仅日志 / 排查）
        locate_timeout_secs: task.locate_timeout_secs,
        locate_retries: task.locate_retries,
    })
}

/// 把这次**真正下发**的路线冻结进任务（`tasks.route_snapshot`，迁移 048）。
///
/// 必须在 [`build_dispatch_payload`] 之后、发帧之前调：它内部已经按 `auto` 朝向 / 地图
/// 校验重算过一遍，快照要跟客户端收到的**同一份坐标**一致。
///
/// 为什么要冻结：`routes.route_data` 是「现在这份路线」，发布后还能拖点 / 换朝向 /
/// 重排；而任务地图上的规划线、狗的点位、`skipped_waypoint_indexes` 都是按下发时的坐标
/// 算的。2026-12-14 现场（路线 39 在 11:29:45 改过，旧 P1 17.43,-78.40 → 现在
/// 11.582,-76.85），回看 11:15 那轮就是一条停在「半路」的规划线 + 狗不在航点图标上。
///
/// 写失败只记日志：快照只影响回看，绝不能让一次下发失败。
pub async fn freeze_route_snapshot(db: &SqlitePool, task: &Task, dispatch: &TaskDispatchPayload) {
    let Some(route_data) = dispatch.route_data.as_ref() else {
        // 临时路径 / 没绑路线：没有可冻结的坐标（任务地图也没航点可画）
        return;
    };
    let snapshot = json!({
        "routeId": task.route_id,
        "routeCode": task.route_code,
        "routeName": task.route_name,
        "mapVersionId": dispatch.map.as_ref().map(|map| map.map_id.clone()),
        "routeData": route_data,
        "frozenAt": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    });
    let text = match serde_json::to_string(&snapshot) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(
                "task {} 路线快照序列化失败（不影响下发）：{error}",
                task.task_code
            );
            return;
        }
    };
    // 版本号与快照同一条 UPDATE 递增（迁移 050）：前端列表轮询发现版本变了就重取
    // `/tasks/{id}`，弹窗开着期间重新下发也能看到这一轮真正收到的路线。
    if let Err(error) = sqlx::query(
        "UPDATE tasks SET route_snapshot = ?1, route_snapshot_version = route_snapshot_version + 1 WHERE id = ?2",
    )
        .bind(text)
        .bind(task.id)
        .execute(db)
        .await
    {
        tracing::warn!(
            "task {} 路线快照写入失败（不影响下发，回看时会退回当前路线）：{error}",
            task.task_code
        );
    }
}

/// 断点续跑起点：`tasks.resume_index` → 载荷 `startIndex`。
///
/// 校验放在下发前，而不是在设置 `resume_index` 时：航点数会随路线编排变化，
/// 一条「中断在 P4」的计划被改成 3 个点后，续跑就没有意义了——这时要报错让现场
/// 重新选择（从起点重跑），而不是静默地从头跑一遍或下发一个越界下标。
///
/// 返回 `None` = 从起点跑（0 或没配）。`routeData` 缺失（临时路径没有航点）时
/// 也不带：客户端本来就会拒绝执行。
fn resolve_start_index(task: &Task, route_data: Option<&Value>) -> Result<Option<i64>, AppError> {
    let Some(index) = task.resume_index else {
        return Ok(None);
    };
    if index <= 0 {
        return Ok(None);
    }
    let total = route_data
        .and_then(|data| data.get("points"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if total == 0 {
        return Err(AppError::BadRequest(format!(
            "任务 {} 没有可续跑的航点（路线缺失或 routeData.points 为空），只能从起点执行",
            task.task_code
        )));
    }
    if index as usize >= total {
        return Err(AppError::BadRequest(format!(
            "任务 {} 的断点 P{} 已超出航点数（共 {total} 个）：上一轮所有航点都走过了，\
             中断发生在返程；没有可续跑的航点，请从起点重跑",
            task.task_code,
            index + 1
        )));
    }
    Ok(Some(index))
}

/// 下发前的设备就绪快照。
#[derive(sqlx::FromRow)]
struct DeviceGate {
    device_code: String,
    park_id: Option<i64>,
    body_online: i64,
    estop_software: Option<i64>,
    sdk_node_available: Option<i64>,
    ctrl_source: i64,
    run_mode: Option<String>,
    teleop_holder: Option<String>,
    teleop_at: Option<String>,
}

/// 设备当前是否满足下发条件：`None` 可下发，`Some(原因)` 不可下发。
///
/// 网页端「开始执行」、建任务即下发、设备上线补发三条路径必须共用这套门禁：
/// 只在一处检查时，另外两条会把任务推给本体还没起来的设备，客户端只能回一条
/// 「未连接机器人本体」，任务停在「执行中」等看门狗收。
pub async fn device_block_reason(
    db: &SqlitePool,
    device_pk: i64,
) -> Result<Option<String>, AppError> {
    let gate: Option<DeviceGate> = sqlx::query_as(
        "SELECT device_id AS device_code, park_id, COALESCE(body_online, 0) AS body_online,
                estop_software, sdk_node_available, COALESCE(ctrl_source, 0) AS ctrl_source,
                run_mode, teleop_holder, teleop_at
         FROM devices WHERE id = ?1",
    )
    .bind(device_pk)
    .fetch_optional(db)
    .await?;
    let Some(gate) = gate else {
        return Ok(Some(format!("设备 {device_pk} 不存在")));
    };

    if gate.park_id.is_none() {
        return Ok(Some(format!(
            "设备 {} 尚未绑定园区，无法下发任务",
            gate.device_code
        )));
    }

    // 对齐官方 App 的 ready 门禁：本体节点/急停/控制权任一不满足都不下发，
    // 否则 5000 可能被受理但一直不执行，最后拖到任务看门狗判异常。
    // 纯模拟设备没有本体，不做这层校验（前端联调用）。
    if gate.run_mode.as_deref() != Some("sim") {
        if gate.body_online == 0 {
            return Ok(Some(format!(
                "设备 {} 本体未连接（body_online=false，1315 状态超时），无法下发任务",
                gate.device_code
            )));
        }
        if gate.sdk_node_available == Some(0) {
            return Ok(Some(format!(
                "设备 {} 本体 SDK 节点未就绪（sdk_node=false），请等待初始化或重启本体算法节点后再下发",
                gate.device_code
            )));
        }
        if gate.estop_software == Some(1) {
            return Ok(Some(format!(
                "设备 {} 处于软件急停（estop.software=true），请先解除急停再下发任务",
                gate.device_code
            )));
        }
        if gate.ctrl_source == 3 {
            // 先看这个 3 是不是**我们自己的任务**造成的：本体接手导航能力后 1315 就报 3
            // （官方 App 也一样，见 `deploy/robodog-body.md` §7.5），任务结束 / 暂停期间
            // 也常停在这里。这种 3 不是抢权，交给下面「设备上已有一条任务」那道门禁去
            // 解释（`device_busy_block_reason` 会点名占着的那条计划），这里再报
            // 「遥控器 / 第三方 App」会把现场带去关一个本来就关着的遥控器。
            // 现场（2026-12-10 09:30）：TK-1208-34 还在跑，另一条计划到点扫描时撞在这条
            // 路径上，时间线写的是「控制权不在平台（ctrl_source=3）…关闭遥控器电源」，
            // 而真实原因只是设备上还有一条执行中的任务。
            if device_busy_task(db, device_pk, None).await?.is_some() {
                return Ok(None);
            }
            // `3` 是「其他控制源」，不一定是物理遥控器：也可能是本体内残留任务把导航
            // 能力占住了（这种一定伴随 13897 / 13440），文案要给对方向，否则运维会
            // 一直去关一个本来就关着的遥控器。
            let reason = crate::device::gateway::ctrl_preempt_reason(db, &gate.device_code).await;
            let guidance =
                crate::device::gateway::ctrl_preempt_guidance(db, &gate.device_code).await;
            return Ok(Some(format!(
                "设备 {} 的控制权不在平台（1315 ctrl_source=3）：{reason}。{guidance}；\
                 完成后重新下发任务",
                gate.device_code
            )));
        }
    }

    // 远程接管中不下发：本体停在通用（手动）模式，导航能力被判给手动控制，
    // 每个航点的 5000 都会被回 13897 resource conflict (capability busy)。
    if let Some(holder) = gate.teleop_holder.as_deref()
        && !crate::handlers::teleop::teleop_expired(gate.teleop_at.as_deref())
    {
        return Ok(Some(format!(
            "设备 {} 正在被 {holder} 远程接管（本体处于手动模式），\
             请先释放接管再下发任务，否则本体回 13897 capability busy",
            gate.device_code
        )));
    }

    Ok(None)
}

/// 设备上占着导航能力的那条任务（`执行中` / `已暂停`）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BusyTask {
    pub id: i64,
    pub task_code: String,
    pub task_name: String,
    pub task_status: String,
    pub device_code: String,
}

impl BusyTask {
    /// 日志 / 事件流里的一行：「巡检-东区（TK-1126-20，执行中）」
    pub fn label(&self) -> String {
        format!(
            "{}（{}，{}）",
            self.task_name, self.task_code, self.task_status
        )
    }
}

/// 该设备上正在跑或暂停着的**另一条**任务。
///
/// 判定口径与客户端 `handlers/task.rs` 的下发门禁一致：`执行中` / `已暂停` 都占着
/// 本体导航能力（见 [`crate::core::status::BUSY`]）；`待执行` / 已完成 / 异常都不算。
///
/// `exclude_task_id` 是「本条任务」：同一台设备**重新下发同一条**计划（现场「重新下发 /
/// 从断点继续」）是合法操作，不该被自己的占用挡住；只有别的任务在跑才拦。
pub async fn device_busy_task(
    db: &SqlitePool,
    device_pk: i64,
    exclude_task_id: Option<i64>,
) -> Result<Option<BusyTask>, AppError> {
    // 「排除自己」只在真的传了 id 时才拼进 SQL：把 `?4 IS NULL OR t.id <> ?4` 写死对
    // 编号参数复用有依赖（不同驱动 / 不同 sqlite 版本行为不一致），拼一次更稳。
    let exclude = if exclude_task_id.is_some() {
        " AND t.id <> ?4"
    } else {
        ""
    };
    let sql = format!(
        "SELECT t.id, t.task_code, t.task_name, t.task_status, d.device_id AS device_code\n           FROM tasks t JOIN devices d ON d.id = t.device_id\n          WHERE t.device_id = ?1 AND t.task_status IN (?2, ?3){exclude}\n          ORDER BY t.updated_at DESC, t.id DESC LIMIT 1"
    );
    let mut query = sqlx::query_as::<_, BusyTask>(&sql)
        .bind(device_pk)
        .bind(crate::core::status::RUNNING)
        .bind(crate::core::status::PAUSED);
    if let Some(exclude_task_id) = exclude_task_id {
        query = query.bind(exclude_task_id);
    }
    Ok(query.fetch_optional(db).await?)
}

/// 「设备被另一条任务占着」→ 拒发原因（`None` = 可以下发）。
///
/// 同一台设备同一时刻只允许一条任务：客户端只有一个执行上下文、本体也只有一个导航
/// 能力。两条同时下发时客户端会拒掉后一条（`BUSY_MARKER`），然后平台侧两条都显示
/// 「执行中」——现场看到的就是「点了开始执行、狗跑的还是上一条」。
pub async fn device_busy_block_reason(
    db: &SqlitePool,
    device_pk: i64,
    task: &Task,
) -> Result<Option<String>, AppError> {
    let Some(busy) = device_busy_task(db, device_pk, Some(task.id)).await? else {
        return Ok(None);
    };
    Ok(Some(busy_reason(&task.task_code, &busy)))
}

/// 拒发文案里的固定短语：调用方据此把「设备被占用」与其他 400 分开。
///
/// 为什么需要它：`create_task_core` 已经先判过一次占用，但「判完 → 真的发帧」之间仍有
/// 几毫秒（两人同时点「开始执行」），这一段里 `push_task_dispatch` 的硬门禁会拒单。
/// 计划那时已经落库了，不能回一条「建计划失败」——按占用处理（保持待执行）才对。
pub const BUSY_REASON_MARKER: &str = "只允许执行一条任务";

/// 这条拒发原因是不是「设备上还有别的任务」。
#[must_use]
pub fn is_device_busy_reason(reason: &str) -> bool {
    reason.contains(BUSY_REASON_MARKER)
}

/// 拒发文案（纯函数，便于回归）：现场要能一眼看出是**哪条**任务占着、下一步干什么。
pub fn busy_reason(task_code: &str, busy: &BusyTask) -> String {
    format!(
        "设备 {} 上还有一条{}的任务「{}」：同一台设备同一时刻{BUSY_REASON_MARKER}，\
         本次任务 {task_code} 未下发。请等那条任务结束，或在任务列表把那条置为「异常」\
         （会给设备发取消）后重试；两条同时下发的话本体只会回 13897 capability busy，\
         平台侧却会显示两条都在「执行中」",
        busy.device_code,
        busy.task_status,
        busy.label(),
    )
}

/// 本体地图快照的有效期。
///
/// 客户端 60s 刷一次本体 4013 列表；超过这么久没更新（客户端 / 本体长时间不通）就
/// 按「不知道」处理，不拿旧快照拦任务——旧快照最常见的两种误拦是「刚下完地图」和
/// 「遥控器上刚删地图」，两者都该由客户端自己的 4013 核对兜底。
///
/// 老客户端（不带心跳 `maps` 字段）/ 从未上报过的设备两列都是 NULL，同样不拦：
/// 升级平台不能把「还没升级客户端」的现场一起堵死。
pub const BODY_MAP_FRESH_SECS: i64 = 900;

/// 计划绑定的地图是否在狗体上：`None` = 可以下发（或无法判断），`Some(原因)` = 拦下。
///
/// 只在下发前做的一次轻量判断（读设备行上心跳带来的 4013 快照），不发任何帧、不等
/// 设备回执——所以人工下发、到点自动下发、设备上线补发三条路都能用它，不会把设备
/// WebSocket 循环卡住。
pub async fn task_map_block_reason(
    db: &SqlitePool,
    task: &Task,
) -> Result<Option<String>, AppError> {
    let Some(device_pk) = task.device_id else {
        return Ok(None);
    };
    let map = resolve_map(db, task).await?;
    map_block_reason(db, device_pk, map.as_ref()).await
}

/// `map_block_reason` 读的设备行：(device_code, 当前载着的地图, 本体地图快照, 快照时间)
type BodyMapRow = (String, Option<String>, Option<String>, Option<String>);

/// 同 [`task_map_block_reason`]，但地图已由 [`build_dispatch_payload`] 解析好。
///
/// 没有绑定地图（建图这类没有路线的任务）时直接放行：那不是「地图不在本体上」，
/// 也没法判断，保持升级前行为。
pub async fn map_block_reason(
    db: &SqlitePool,
    device_pk: i64,
    map: Option<&DispatchMap>,
) -> Result<Option<String>, AppError> {
    let Some(map) = map else {
        return Ok(None);
    };
    let row: Option<BodyMapRow> = sqlx::query_as(
        "SELECT device_id, active_map_id, body_maps, body_maps_at FROM devices WHERE id = ?1",
    )
    .bind(device_pk)
    .fetch_optional(db)
    .await?;
    let Some((device_code, active_map, Some(raw), reported_at)) = row else {
        return Ok(None);
    };
    // 本体当前正载着这张图 = 它肯定在狗体上（刚建完图 / 刚载过图，4013 快照可能还没刷新）。
    // 这一条比列表优先：它描述的是本体此刻的**事实**。
    if active_map
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some_and(|active| {
            map_candidates(map)
                .iter()
                .any(|candidate| candidate == active)
        })
    {
        return Ok(None);
    }
    if raw.trim().is_empty() || !body_map_snapshot_fresh(reported_at.as_deref()) {
        return Ok(None);
    }
    let dirs: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    if map_matches_body_maps(&dirs, map) {
        return Ok(None);
    }

    let candidates = map_candidates(map);
    let mut available: Vec<&str> = dirs.iter().map(|dir| dir.trim()).collect();
    available.retain(|dir| !dir.is_empty());
    available.sort_unstable();
    let shown = if available.is_empty() {
        "（本体上一张地图都没有）".to_string()
    } else {
        format!("{}（共 {} 张）", available.join(", "), available.len())
    };
    Ok(Some(format!(
        "设备 {device_code} 的本体上没有计划要用的地图（要找的本体目录：{}）；本体现有：{shown}。\
         任务保持待执行，请先把地图同步到本体（设备管理 →「同步地图」，或中台地图页「下发到狗体」）\
         再执行计划，否则本体只会回 13898 map not found / missing map.yaml",
        candidates.join(" / ")
    )))
}

/// 快照是否还新鲜（`*_at` 是平台收到上报的时间，格式 `YYYY-MM-DD HH:MM:SS`）
fn snapshot_fresh(reported_at: Option<&str>, max_age_secs: i64) -> bool {
    let Some(raw) = reported_at.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    let Ok(at) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S") else {
        return false;
    };
    (chrono::Local::now().naive_local() - at).num_seconds() <= max_age_secs
}

/// 快照是否还新鲜（`body_maps_at` 是平台收到上报的时间）
fn body_map_snapshot_fresh(reported_at: Option<&str>) -> bool {
    snapshot_fresh(reported_at, BODY_MAP_FRESH_SECS)
}

/// 背包服务健康快照的有效期。
///
/// 客户端 30s 探一次 `GET /api/temp`、心跳 10s 带一次；超过 5 分钟没刷新说明
/// 客户端停了 / 断线很久，这份快照不再代表「现在的背包」，按「不知道」处理——
/// 与 `BODY_MAP_FRESH_SECS` 同一条原则：宁可退回客户端/巡检侧兜底，不拿旧快照拦任务。
pub const BACKPACK_FRESH_SECS: i64 = 300;

/// 路线动作里哪些依赖板端背包服务（`backpack-agent`）。
///
/// 判据与客户端六个动作解码器（`actions/{ai_patrol,photo,record,speak,thermal,lights}.rs`）
/// 保持同一套口径：动作 `type` 关键字 + `lightFill` / `lightLed` 字段 + 计划级灯光开关。
/// 动作由客户端在航点/航段执行时调板端 Agent；Agent 挂了这些动作会全部失败（巡检本身
/// 还能走完，但作业一个都做不了），所以下发前要按这份清单做门禁。
///
/// 返回的是给现场看的动作名（去重、按发现顺序）：如 `["AI 识别", "拍照"]`。
pub fn backpack_required_actions(task: &Task, route_data: Option<&Value>) -> Vec<&'static str> {
    fn push_unique(out: &mut Vec<&'static str>, label: &'static str) {
        if !out.contains(&label) {
            out.push(label);
        }
    }
    let mut needed: Vec<&'static str> = Vec::new();
    // 计划级「自动开灯」：配了就以计划为准，全程开灯 → 也走板端 Agent
    if task.light_fill || task.light_led {
        push_unique(&mut needed, "灯光");
    }
    let Some(data) = route_data else {
        return needed;
    };
    // 遍历 points[].actions / legs[].actions / returnLeg.actions（与客户端 RouteActions 同序）
    let mut nodes: Vec<&Vec<Value>> = Vec::new();
    if let Some(points) = data.get("points").and_then(Value::as_array) {
        for point in points {
            if let Some(actions) = point.get("actions").and_then(Value::as_array) {
                nodes.push(actions);
            }
        }
    }
    if let Some(legs) = data.get("legs").and_then(Value::as_array) {
        for leg in legs {
            if let Some(actions) = leg.get("actions").and_then(Value::as_array) {
                nodes.push(actions);
            }
        }
    }
    if let Some(actions) = data
        .get("returnLeg")
        .and_then(|leg| leg.get("actions"))
        .and_then(Value::as_array)
    {
        nodes.push(actions);
    }
    for actions in nodes {
        for action in actions {
            let fill = action
                .get("lightFill")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let led = action
                .get("lightLed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if fill || led {
                push_unique(&mut needed, "灯光");
            }
            let kind = action
                .get("type")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            if !kind.is_empty() {
                if kind.to_ascii_uppercase().contains("AI") || kind.contains("识别") {
                    push_unique(&mut needed, "AI 识别");
                }
                if kind.contains("录像") || kind.contains("摄像") {
                    push_unique(&mut needed, "录像");
                }
                if !kind.contains("录像")
                    && (kind.contains("拍照") || kind.contains("抓拍") || kind.contains("相片"))
                {
                    push_unique(&mut needed, "拍照");
                }
                if !kind.contains("静默")
                    && !kind.contains("关闭语音")
                    && (kind.contains("播报") || kind.contains("语音"))
                {
                    push_unique(&mut needed, "语音播报");
                }
                if kind.contains("测温") && !kind.contains("连续") {
                    push_unique(&mut needed, "红外测温");
                }
            }
        }
    }
    needed
}

/// 计划是否要用背包服务 + 设备报过「背包服务异常」→ 拒发原因。
///
/// 只在下发前读设备行上的心跳快照（`devices.backpack_ok` / `backpack_at`），
/// 不发任何帧、不等回执——人工下发、自动下发、上线补发三条路共用。
/// 计划不含依赖背包服务的动作 / 老客户端没报过 / 快照过期 / 模拟模式 → 放行。
pub async fn backpack_block_reason(
    db: &SqlitePool,
    device_pk: i64,
    needed: &[&str],
) -> Result<Option<String>, AppError> {
    if needed.is_empty() {
        return Ok(None);
    }
    type Row = (
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT device_id, run_mode, backpack_ok, backpack_error, backpack_at
           FROM devices WHERE id = ?1",
    )
    .bind(device_pk)
    .fetch_optional(db)
    .await?;
    let Some((device_code, run_mode, ok, error, at)) = row else {
        return Ok(None);
    };
    // 纯模拟设备没有背包/本体，保持升级前行为（前端联调用）
    if run_mode.as_deref() == Some("sim") {
        return Ok(None);
    }
    // 老客户端没报过 / 快照过期 → 不知道，不拦（升级平台不能把老现场全堵死）
    let Some(ok) = ok else {
        return Ok(None);
    };
    if !snapshot_fresh(at.as_deref(), BACKPACK_FRESH_SECS) {
        return Ok(None);
    }
    if ok != 0 {
        return Ok(None);
    }
    let detail = error
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!("板端 backpack-agent 未响应（{value}）"))
        .unwrap_or_else(|| "板端 backpack-agent 未响应".to_string());
    Ok(Some(format!(
        "设备 {device_code} 的背包服务异常：{detail}；本计划包含 {} 等依赖背包服务的动作，         现在下发这些动作无法执行。请先在背包板重启板端 Agent         （systemctl restart backpack-agent，并确认 GET /api/temp 正常）后再执行计划",
        needed.join(" / ")
    )))
}

/// 计划要用哪些背包服务动作（读下发用的路线数据，口径与 [`build_dispatch_payload`] 一致）
pub async fn task_backpack_required(
    db: &SqlitePool,
    task: &Task,
) -> Result<Vec<&'static str>, AppError> {
    let (route_data, _speed) = load_dispatch_route_data(db, task).await?;
    Ok(backpack_required_actions(task, route_data.as_ref()))
}

/// [`backpack_block_reason`] 的任务级入口：建计划 / 补发前预检用。
pub async fn task_backpack_block_reason(
    db: &SqlitePool,
    task: &Task,
) -> Result<Option<String>, AppError> {
    let Some(device_pk) = task.device_id else {
        return Ok(None);
    };
    let needed = task_backpack_required(db, task).await?;
    backpack_block_reason(db, device_pk, &needed).await
}

/// 下发载荷里地图目录名的候选集：与客户端 `MapManager::resolve` 的核对顺序一致
/// （`mapDir` → `mapPath` 最后一段 → 业务 ID → 业务 ID 的合成名）。
///
/// 宁可多认几个候选也不能少：少一个就会在「图其实在狗体上」时误拦，而多一个的
/// 代价只是退回升级前行为（客户端自己核对 4013）。
fn map_candidates(map: &DispatchMap) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for candidate in [
        map.map_dir.as_str(),
        map.map_path.as_str(),
        map.map_id.as_str(),
    ] {
        let name = candidate
            .trim()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim();
        if !name.is_empty() && !out.iter().any(|known| known == name) {
            out.push(name.to_string());
        }
    }
    let synthetic = crate::maps::mapdir::synthetic_dir(&map.map_id);
    if !synthetic.is_empty() && !out.iter().any(|known| known == &synthetic) {
        out.push(synthetic);
    }
    out
}

/// 本体上报的目录里有没有这张地图
fn map_matches_body_maps(dirs: &[String], map: &DispatchMap) -> bool {
    let candidates = map_candidates(map);
    dirs.iter().any(|dir| {
        let dir = dir.trim();
        !dir.is_empty() && candidates.iter().any(|candidate| candidate == dir)
    })
}

/// 航点坐标能否下发：米制标记 + 非示意坐标系 + 全部落在图内。
///
/// 智航 5000 kind=2 的 `goals[].position` 是地图坐标系下的米（协议 §2.5.1.4），
/// 而路线编辑器用的是 800×460 画布像素：没有这道检查，`x=335` 会被当成 335 米
/// 发给本体，整条航线落到图外，现场只能看到一句 `invalid request parameters`。
pub fn check_route_data(
    route_code: &str,
    data: &Value,
    frame: &crate::domain::coords::MapFrame,
) -> Result<(), AppError> {
    if !crate::domain::coords::is_map_frame(data) {
        return Err(AppError::BadRequest(format!(
            "路线 {route_code} 的航点还是画布像素坐标（缺 `coordFrame=map` 标记），不能下发；\
             请在路线编辑器里重新保存一次完成米制换算"
        )));
    }
    if frame.schematic {
        return Err(AppError::BadRequest(format!(
            "路线 {route_code} 绑定的地图没有真实 ROS 地图包（示意坐标系，1 画布像素按 {:.1} m 估算），\
             无法下发；请先在地图基线里发布真实地图再重新编排路线",
            crate::domain::coords::SCHEMATIC_RESOLUTION
        )));
    }
    if let Some((index, x, y)) = crate::domain::coords::points_outside(data, frame).first() {
        let (min_x, min_y, max_x, max_y) = frame.extents();
        return Err(AppError::BadRequest(format!(
            "路线 {route_code} 的第 {index} 个航点 ({x:.2}, {y:.2}) 超出地图范围\
             x[{min_x:.1}, {max_x:.1}] y[{min_y:.1}, {max_y:.1}]，已拒绝下发"
        )));
    }
    Ok(())
}

/// 建任务前的坐标预检：避免「任务插入成功但下发报错」的半截状态。
///
/// 地图解析顺序与 [`resolve_map`] 保持一致：路线冻结版本 → 园区当前基线。
pub async fn ensure_route_dispatchable(
    db: &SqlitePool,
    route_id: Option<i64>,
    park_id: Option<i64>,
) -> Result<(), AppError> {
    let Some(route_id) = route_id else {
        return Ok(());
    };
    let row: Option<(Option<String>, String)> =
        sqlx::query_as("SELECT route_data, route_code FROM routes WHERE id = ?1")
            .bind(route_id)
            .fetch_optional(db)
            .await?;
    let Some((route_data, route_code)) = row else {
        return Ok(());
    };
    let Some(raw) = route_data else {
        return Ok(());
    };
    let Ok(mut data) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let removed = crate::domain::waypoint::strip_skipped_points(&mut data);
    let remaining = data
        .get("points")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if removed > 0 && remaining == 0 {
        return Err(AppError::BadRequest(format!(
            "路线 {route_code} 的全部航点都标记为「跳过」，没有可下发的航点"
        )));
    }
    // 与 resolve_map 相同的 COALESCE：路线冻结版本优先，否则园区基线
    let map_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM map_versions WHERE id = COALESCE(
            (SELECT map_version_id FROM routes WHERE id = ?1),
            (SELECT map_version_id FROM parks WHERE id = ?2))",
    )
    .bind(route_id)
    .bind(park_id)
    .fetch_optional(db)
    .await?;
    let frame = crate::domain::coords::frame_for_map(db, map_id.as_deref()).await?;
    check_route_data(&route_code, &data, &frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_dir_name_replaces_at_sign() {
        assert_eq!(to_map_dir_name("ROS-MAP-3@v1.0"), "ROS-MAP-3_v1.0");
        assert_eq!(to_map_dir_name("MAP-ZJ-01"), "MAP-ZJ-01");
    }

    #[test]
    fn end_task_prefers_charge_over_return() {
        assert_eq!(resolve_end_task(Some("返航充电")), "return_to_charge");
        assert_eq!(resolve_end_task(Some("返航")), "return_to_start");
        assert_eq!(resolve_end_task(Some("单次")), "none");
        assert_eq!(resolve_end_task(None), "none");
    }

    fn test_task() -> Task {
        Task {
            id: 1,
            task_code: "TK-1".to_string(),
            task_name: "巡检".to_string(),
            task_type: None,
            // 历史枚举「返航」本来会推断成返回起点
            execute_mode: Some("返航".to_string()),
            end_task: Some("none".to_string()),
            light_night_only: false,
            light_fill: false,
            light_led: false,
            light_night_start: None,
            light_night_end: None,
            locate_retries: 0,
            locate_timeout_secs: 60,
            locate_retry_count: 0,
            waypoint_round_start: 0,
            waypoint_retry_point: None,
            waypoint_retry_count: 0,
            fail_streak: 0,
            fail_streak_started_at: None,
            auto_retry_count: 0,
            skipped_waypoints: 0,
            skipped_waypoint_indexes: Vec::new(),
            auto_retry_at: None,
            level: None,
            device_id: None,
            device_code: None,
            park_id: None,
            park_name: None,
            zone_id: None,
            zone_name: None,
            route_id: None,
            route_code: None,
            route_name: None,
            plan_start: None,
            plan_end: None,
            schedule_days: None,
            last_dispatched_on: None,
            publish_status: "已发布".to_string(),
            published_at: None,
            task_status: "待执行".to_string(),
            progress: 0,
            last_waypoint_index: None,
            resume_index: None,
            dispatch_policy: None,
            description: None,
            robot_task_id: None,
            robot_stage: None,
            robot_updated_at: None,
            route_snapshot: None,
            route_snapshot_version: 0,
            verify_source_task_id: None,
            verify_points: Vec::new(),
            verify_legs: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            created_by: None,
        }
    }
    #[test]
    fn explicit_end_task_wins_over_execute_mode() {
        let mut task = test_task();
        assert_eq!(resolve_task_end(&task), ("none", Some("none")));

        // 未显式配置：沿用 executeMode 推断，且不带 endTaskMode（老客户端 / 老行为）
        task.end_task = None;
        task.execute_mode = Some("周期任务".to_string());
        assert_eq!(resolve_task_end(&task), ("none", None));

        task.execute_mode = Some("返航充电".to_string());
        assert_eq!(
            resolve_task_end(&task),
            ("return_to_charge", None),
            "外部调用仍可按 executeMode 文案指定"
        );
    }

    #[test]
    fn end_task_normalization() {
        assert_eq!(normalize_end_task("原地待命"), Some("none"));
        assert_eq!(normalize_end_task("none"), Some("none"));
        assert_eq!(normalize_end_task("返回起点"), Some("return_to_start"));
        assert_eq!(
            normalize_end_task("return_to_charge"),
            Some("return_to_charge")
        );
        assert_eq!(normalize_end_task("瞎写"), None);
        assert_eq!(normalize_end_task("  "), None);
    }

    /// 拒发文案必须带上「谁占着」和任务号：现场拿到 400 时不至于只看到「设备忙」。
    #[test]
    fn busy_reason_names_the_occupying_task() {
        let busy = BusyTask {
            id: 7,
            task_code: "TK-1126-20".to_string(),
            task_name: "A区巡检".to_string(),
            task_status: crate::core::status::PAUSED.to_string(),
            device_code: "RD-002".to_string(),
        };
        let text = busy_reason("TK-1126-21", &busy);
        assert!(text.contains("RD-002"), "要写设备号：{text}");
        assert!(text.contains("A区巡检"), "要写占着设备的是哪条计划：{text}");
        assert!(text.contains("TK-1126-20"), "要写占着的那条任务号：{text}");
        assert!(text.contains("已暂停"), "要写那条的状态：{text}");
        assert!(text.contains("TK-1126-21"), "要写被拦的任务号：{text}");
        assert!(text.contains("13897"), "要说明硬发下去的后果：{text}");
        assert!(
            is_device_busy_reason(&text),
            "要能被 `create_task_core` 认出「设备被占用」，否则并发时会回错的错误"
        );
        assert!(!is_device_busy_reason("路线坐标超出地图范围"));
    }

    fn body_map(id: &str, dir: &str, path: &str) -> DispatchMap {
        DispatchMap {
            map_id: id.to_string(),
            map_path: path.to_string(),
            map_dir: dir.to_string(),
            map_type: 1,
            park_id: 1,
            map_name: "图".to_string(),
            version: "v1.0".to_string(),
        }
    }

    /// 本体上报的目录里有没有这张图：与客户端 `MapManager::resolve` 的候选一致，
    /// 多认几个（合成名 / 路径尾段），少认一个就会「图明明在狗体上却被拦」。
    #[test]
    fn body_map_matching_accepts_the_real_directory_name() {
        let map = body_map(
            "ROS-MAP-1794793550232@v1.0",
            "2026_11_27_09_54_17",
            "2026_11_27_09_54_17",
        );
        // 建图会话目录名（source_ref）——最常见的情况
        assert!(map_matches_body_maps(
            &["2026_11_27_09_54_17".to_string()],
            &map
        ));
        // 本体上报的目录名带空格 / 大小写差异不该当成同一张图
        assert!(!map_matches_body_maps(
            &["2026_11_27_09_54_18".to_string()],
            &map
        ));
        // 一张都没有
        assert!(!map_matches_body_maps(&[], &map));
    }

    /// 路径形态的 `mapPath`（历史数据）按最后一段比，不比整条路径
    #[test]
    fn body_map_matching_uses_the_last_path_segment() {
        let map = body_map(
            "MAP-ZJ-01@v2.1",
            "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1",
            "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1",
        );
        assert!(map_matches_body_maps(&["MAP-ZJ-01_v2.1".to_string()], &map));
        assert!(!map_matches_body_maps(
            &["/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1".to_string()],
            &map
        ));
    }

    /// 拿不到本体目录名时退回业务 ID 的合成名；本体若真用这个名字建图，也要认
    #[test]
    fn body_map_matching_falls_back_to_the_synthetic_dir() {
        let map = body_map("MAP-ZJ-01@v2.1", "", "");
        assert!(map_matches_body_maps(&["MAP-ZJ-01_v2.1".to_string()], &map));
        // 客户端 `resolve` 的候选里也有业务 ID 原文（`@` 不替换），不能比它更严
        assert!(map_matches_body_maps(&["MAP-ZJ-01@v2.1".to_string()], &map));
        assert!(!map_matches_body_maps(
            &["MAP-ZJ-01_v2.0".to_string()],
            &map
        ));
    }

    /// 快照新鲜度：过期（或根本没见过）一律当「不知道」，不能拿旧列表拦任务
    #[test]
    fn stale_body_map_snapshot_is_not_trusted() {
        let fresh = crate::core::db::now();
        assert!(body_map_snapshot_fresh(Some(&fresh)));
        assert!(!body_map_snapshot_fresh(None));
        assert!(!body_map_snapshot_fresh(Some("  ")));
        assert!(!body_map_snapshot_fresh(Some("不是时间")));
        let old = (chrono::Local::now() - chrono::Duration::seconds(BODY_MAP_FRESH_SECS + 5))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        assert!(!body_map_snapshot_fresh(Some(&old)));
    }

    /// 背包服务门禁的动作识别必须与客户端六个解码器同一口径：
    /// 认 AI / 拍照 / 录像 / 播报 / 测温 / 灯光，且不把「录像」算拍照、「连续测温」算红外测温。
    #[test]
    fn backpack_required_actions_mirrors_the_client_action_parsers() {
        let mut task = test_task();
        let route = json!({
            "points": [
                {"name": "P1", "actions": [
                    {"type": "AI 识别"},
                    {"type": "可见光拍照"},
                    {"type": "语音播报", "speakText": "请避让"}
                ]},
                {"name": "P2", "actions": [
                    {"type": "红外测温", "thermalThreshold": 65},
                    {"type": "静默通行"}
                ]}
            ],
            "legs": [
                {"actions": [{"type": "录像采集", "recordSeconds": 15, "lightFill": true}]},
                {"actions": [{"type": "连续测温"}, {"type": "关闭语音提示"}]}
            ],
            "returnLeg": {"actions": [{"type": "静默通行", "lightLed": true}]}
        });
        let needed = backpack_required_actions(&task, Some(&route));
        for label in ["AI 识别", "拍照", "语音播报", "红外测温", "录像", "灯光"] {
            assert!(needed.contains(&label), "缺少 {label}：{needed:?}");
        }
        assert_eq!(
            needed.len(),
            6,
            "去重且不把「录像」算拍照 / 「连续测温」算红外测温：{needed:?}"
        );

        // 纯导航路线（没有任何动作）不需要背包服务
        let plain = json!({"points": [{"name": "P1", "actions": []}], "legs": [{"actions": []}]});
        assert!(backpack_required_actions(&task, Some(&plain)).is_empty());
        assert!(backpack_required_actions(&task, None).is_empty());

        // 计划级自动开灯同样走板端 Agent（即使路线里没有动作）
        task.light_led = true;
        assert_eq!(backpack_required_actions(&task, Some(&plain)), vec!["灯光"]);
    }

    /// 背包服务快照新鲜度：过期 / 没报过 → 不知道，不拦
    #[test]
    fn stale_backpack_snapshot_is_not_trusted() {
        let fresh = crate::core::db::now();
        assert!(snapshot_fresh(Some(&fresh), BACKPACK_FRESH_SECS));
        assert!(!snapshot_fresh(None, BACKPACK_FRESH_SECS));
        assert!(!snapshot_fresh(Some("不是时间"), BACKPACK_FRESH_SECS));
        let old = (chrono::Local::now() - chrono::Duration::seconds(BACKPACK_FRESH_SECS + 5))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        assert!(!snapshot_fresh(Some(&old), BACKPACK_FRESH_SECS));
    }
}
