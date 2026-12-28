use crate::app::AppState;
use crate::core::auth::Claims;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use crate::device::gateway;
use crate::domain::gateway_types::TaskControlPayload;
use crate::domain::models::{
    Task, TaskAlert, TaskAlertSummary, TaskQuery, TaskRequest, TaskStatusRequest, TaskVerifyResult,
};
use axum::Extension;
use axum::Json;
use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use tracing::{debug, info, warn};

/// 任务行 + 关联名称的公共列清单（服务端各处 SELECT 与集成测试共用，避免漏列）
pub const TASK_SELECT: &str = "SELECT t.id, t.task_code, t.task_name, t.task_type, t.execute_mode,
    t.end_task, t.light_night_only, t.light_fill, t.light_led,
    t.light_night_start, t.light_night_end,
    t.locate_retries, t.locate_timeout_secs, t.locate_retry_count,
    t.waypoint_round_start, t.waypoint_retry_point, t.waypoint_retry_count,
    t.fail_streak, t.fail_streak_started_at, t.auto_retry_count, t.auto_retry_at,
    t.skipped_waypoints, t.skipped_waypoint_indexes,
    t.level, t.device_id, d.device_id AS device_code, t.park_id, p.park_name, t.zone_id,
    z.zone_name, t.route_id, r.route_code, r.route_name, t.plan_start, t.plan_end,
    t.schedule_days, t.last_dispatched_on, t.publish_status, t.published_at,
    t.task_status, t.progress, t.last_waypoint_index, t.resume_index,
    t.dispatch_policy, t.description, t.robot_task_id,
    t.robot_stage, t.robot_updated_at, t.route_snapshot_version,
    t.verify_source_task_id, t.verify_points, t.verify_legs,
    t.created_at, t.updated_at, t.created_by
    FROM tasks t
    LEFT JOIN devices d ON d.id = t.device_id
    LEFT JOIN parks p ON p.id = t.park_id
    LEFT JOIN zones z ON z.id = t.zone_id
    LEFT JOIN routes r ON r.id = t.route_id";

/// 计划「仅夜间」自定义时段的归一化与校验。
///
/// 返回 `(None, None)` = 用板端默认（`LIGHT_NIGHT_START`/`LIGHT_NIGHT_END`）。
/// 只给一个 / 格式不对 / 起止相同都直接 400：静默退默认会让现场改完时段发现没生效，
/// 而板上日志里只有一句「当前不在夜间时段」。
fn normalize_light_night_window(
    start: Option<String>,
    end: Option<String>,
) -> Result<(Option<String>, Option<String>), AppError> {
    let normalize = |value: Option<String>| {
        crate::device::schedule::normalize_clock(value).filter(|text| !text.trim().is_empty())
    };
    match (normalize(start), normalize(end)) {
        (None, None) => Ok((None, None)),
        (Some(start), Some(end)) => {
            let invalid = || {
                AppError::BadRequest(
                    "夜间时段格式不合法：应为 HH:MM（例如 19:00 / 06:00）".to_string(),
                )
            };
            if crate::device::schedule::parse_hhmm(&start).is_none()
                || crate::device::schedule::parse_hhmm(&end).is_none()
            {
                return Err(invalid());
            }
            if start == end {
                return Err(AppError::BadRequest(
                    "夜间时段的开始与结束时间不能相同；不勾「仅夜间」即按板端默认时段".to_string(),
                ));
            }
            Ok((Some(start), Some(end)))
        }
        _ => Err(AppError::BadRequest(
            "夜间时段要同时给开始和结束（HH:MM）；都用板端默认就别传这两个字段".to_string(),
        )),
    }
}

/// 计划级定位容错：重试次数（0~10）与单次定位超时（10~600 秒）。
///
/// 超范围直接 400，不静默夹到边界：现场把「重试 20 次」填进来却只跑 10 次，
/// 排查时会怀疑重试根本没生效。
fn normalize_locate_retries(value: Option<i64>) -> Result<Option<i64>, AppError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if !(0..=10).contains(&value) {
        return Err(AppError::BadRequest(format!(
            "定位重试次数 {value} 超出范围：只能是 0~10 次（0 = 不自动重试）"
        )));
    }
    Ok(Some(value))
}

fn normalize_locate_timeout(value: Option<i64>) -> Result<Option<i64>, AppError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if !(10..=600).contains(&value) {
        return Err(AppError::BadRequest(format!(
            "定位超时 {value}s 超出范围：只能是 10~600 秒（走廊 / 长直道建议 90~180 秒）"
        )));
    }
    Ok(Some(value))
}

/// 发布状态入库前的归一化与校验。
///
/// 认不出来的值直接 400：静默当成「已发布」会让一条本该先存着的计划立刻开跑，
/// 静默当成「草稿」会让用户以为计划已经生效、实际永远不跑——两种都比报错难查。
fn normalize_publish_status(value: Option<String>) -> Result<String, AppError> {
    let Some(raw) = value else {
        return Ok(crate::device::schedule::PUBLISHED.to_string());
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(crate::device::schedule::PUBLISHED.to_string());
    }
    if !crate::device::schedule::is_valid_publish_status(raw) {
        return Err(AppError::BadRequest(format!(
            "无效的发布状态「{raw}」；可选：{} / {}",
            crate::device::schedule::DRAFT,
            crate::device::schedule::PUBLISHED
        )));
    }
    Ok(raw.to_string())
}

/// 任务只能下发给已绑定园区的设备，且任务园区必须与设备园区一致。
async fn validate_device_park(
    db: &SqlitePool,
    device_id: Option<i64>,
    park_id: Option<i64>,
) -> Result<(), AppError> {
    let Some(device_id) = device_id else {
        return Ok(());
    };
    let device_park: Option<Option<i64>> =
        sqlx::query_scalar("SELECT park_id FROM devices WHERE id = ?1")
            .bind(device_id)
            .fetch_optional(db)
            .await?;
    match device_park {
        None => Err(AppError::NotFound(format!("设备 {device_id} 不存在"))),
        Some(None) => Err(AppError::BadRequest(
            "设备尚未绑定园区，无法下发任务".to_string(),
        )),
        Some(Some(bound_park)) => match park_id {
            Some(park_id) if park_id != bound_park => Err(AppError::BadRequest(
                "任务园区与设备绑定的园区不一致".to_string(),
            )),
            _ => Ok(()),
        },
    }
}

/// 结束动作入库前的归一化与校验。
///
/// 认不出来就直接 400：静默当成「跟随路线」会让用户以为选了「原地」，
/// 实际跑完还是返航，现场排查成本很高。
fn normalize_task_end_task(value: Option<String>) -> Result<Option<String>, AppError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    crate::device::dispatch::normalize_end_task(&raw)
        .map(|normalized| Some(normalized.to_string()))
        .ok_or_else(|| {
            AppError::BadRequest(format!(
                "无效的结束动作「{raw}」；可选：不传 = 跟随路线 / none = 原地待命 / \
                 return_to_start = 返回起点 / return_to_charge = 返回充电点"
            ))
        })
}

pub async fn list_tasks(
    State(state): State<AppState>,
    Query(query): Query<TaskQuery>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<Task>>>, AppError> {
    let mut builder = QueryBuilder::<sqlx::Sqlite>::new(TASK_SELECT);
    builder.push(" WHERE 1 = 1");
    if let Some(status) = query
        .task_status
        .filter(|value| !value.is_empty() && value != "全部")
    {
        builder.push(" AND t.task_status = ").push_bind(status);
    }
    if let Some(device_id) = query.device_id {
        builder.push(" AND t.device_id = ").push_bind(device_id);
    }
    if let Some(park_id) = query.park_id {
        builder.push(" AND t.park_id = ").push_bind(park_id);
    }
    if let Some(route_id) = query.route_id {
        builder.push(" AND t.route_id = ").push_bind(route_id);
    }
    if !claims.is_admin {
        builder.push(" AND t.created_by = ").push_bind(claims.sub);
    }
    // 计划管理按「修改时间」倒序：刚改过 / 刚跑过（进度上报也会刷新 updated_at）的排在最前。
    builder.push(" ORDER BY t.updated_at DESC, t.id DESC");
    let tasks: Vec<Task> = builder
        .build_query_as::<crate::domain::models::TaskRow>()
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .map(Task::from)
        .collect();
    Ok(ApiResponse::ok(tasks))
}

/// 计划页的告警汇总：每条计划关联多少条告警、其中多少未处理 / 关联工单待验收。
///
/// 告警通过 `alerts.task_id` 挂到计划上（迁移 054）。可见范围与 `list_tasks` 一致：
/// 非管理员只看自己创建的计划。
pub async fn task_alert_summary(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<TaskAlertSummary>>>, AppError> {
    let mut sql = String::from(
        "SELECT a.task_id AS task_id,
                COUNT(*) AS alert_count,
                SUM(CASE WHEN a.status <> '已处理' THEN 1 ELSE 0 END) AS pending_alert_count,
                COUNT(DISTINCT CASE WHEN COALESCE(
                        (SELECT w.status FROM work_orders w
                          WHERE w.id = a.work_order_id
                             OR (a.work_order_id IS NULL AND w.alert_id = a.id)
                          ORDER BY w.id DESC
                          LIMIT 1), '') = '待验收'
                    THEN COALESCE(
                        a.work_order_id,
                        (SELECT w2.id FROM work_orders w2 WHERE w2.alert_id = a.id
                          ORDER BY w2.id DESC LIMIT 1),
                        a.id)
                    END) AS pending_verify_count
           FROM alerts a
           JOIN tasks t ON t.id = a.task_id
          WHERE a.task_id IS NOT NULL",
    );
    if !claims.is_admin {
        sql.push_str(" AND t.created_by = ?1");
    }
    sql.push_str(" GROUP BY a.task_id");
    let mut query = sqlx::query_as::<_, TaskAlertSummary>(&sql);
    if !claims.is_admin {
        query = query.bind(claims.sub);
    }
    let rows = query.fetch_all(&state.db).await?;
    Ok(ApiResponse::ok(rows))
}

/// 计划详情里的关联告警列表（带来源工单编号 / 状态，前端可点进工单详情）。
pub async fn list_task_alerts(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<TaskAlert>>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    let alerts = sqlx::query_as::<_, TaskAlert>(
        "SELECT a.id, a.alert_code, a.level, a.content, a.status, a.occurred_at,
                a.handled_at,
                w.id AS work_order_id, w.order_code AS work_order_code,
                w.status AS work_order_status,
                COALESCE(w.assignee, a.assignee) AS assignee
           FROM alerts a
           LEFT JOIN work_orders w ON w.id = COALESCE(
               a.work_order_id,
               (SELECT w2.id FROM work_orders w2 WHERE w2.alert_id = a.id
                 ORDER BY w2.id DESC LIMIT 1)
           )
          WHERE a.task_id = ?1
          ORDER BY a.occurred_at DESC, a.id DESC",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(ApiResponse::ok(alerts))
}

/// 从告警结构化去重键解析它触发的航点 / 航段下标。
///
/// 返回 `(point_index, leg_index)`：
/// - AI 航点告警 `ai:<device>:<task>:<point>:<label>` → 选中该航点；
/// - AI 航段告警 `ai:<device>:<task>:<point>:leg:...` → 选中该航段（起点下标；
///   最后一个点下标表示返航段）；
/// - 红外测温 `thermal:<device>:<task>:<point>` → 选中该航点；
/// - 故障 / 掉线 / 低电 / 抢占等设备级告警没有航点语义 → `None`。
fn parse_alert_scope(dedup_key: &str) -> Option<(Option<i64>, Option<i64>)> {
    let key = dedup_key.trim();
    if let Some(rest) = key.strip_prefix("ai:") {
        let mut parts = rest.splitn(4, ':');
        let _device = parts.next()?;
        let _task = parts.next()?;
        let point: i64 = parts.next()?.trim().parse().ok()?;
        let what = parts.next().unwrap_or_default();
        if point < 0 {
            return None;
        }
        return if what.starts_with("leg:") {
            Some((None, Some(point)))
        } else {
            Some((Some(point), None))
        };
    }
    if let Some(rest) = key.strip_prefix("thermal:") {
        let mut parts = rest.splitn(3, ':');
        let _device = parts.next()?;
        let _task = parts.next()?;
        let point: i64 = parts.next()?.trim().parse().ok()?;
        if point < 0 {
            return None;
        }
        return Some((Some(point), None));
    }
    None
}

/// 该计划当前待验收（关联工单未完成）告警对应要复检的航点 / 航段。
///
/// 返回 `(points, legs, pending_count)`：`pending_count` 是尚未完成工单的告警数
/// （包含设备级告警），`points` / `legs` 是能定位到具体航点 / 航段的下标集合。
async fn pending_alert_scopes(
    state: &AppState,
    task: &Task,
) -> Result<(Vec<i64>, Vec<i64>, usize), AppError> {
    let rows: Vec<(Option<String>, String, Option<String>)> = sqlx::query_as(
        "SELECT a.dedup_key, a.status, w.status
           FROM alerts a
           LEFT JOIN work_orders w ON w.id = COALESCE(
               a.work_order_id,
               (SELECT w2.id FROM work_orders w2 WHERE w2.alert_id = a.id
                 ORDER BY w2.id DESC LIMIT 1)
           )
          WHERE a.task_id = ?1",
    )
    .bind(task.id)
    .fetch_all(&state.db)
    .await?;

    let route = crate::domain::waypoint::task_route_data(&state.db, &task.task_code).await;
    let point_count = route
        .as_ref()
        .and_then(|data| data.get("points"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as i64;
    let has_return_leg = route
        .as_ref()
        .and_then(|data| data.get("returnLeg"))
        .is_some_and(|value| !value.is_null());

    let mut points = std::collections::BTreeSet::new();
    let mut legs = std::collections::BTreeSet::new();
    let mut pending_count = 0_usize;
    for (dedup_key, alert_status, order_status) in rows {
        let resolved = match order_status.as_deref() {
            Some("已完成") => true,
            Some(_) => false,
            // 没关联工单的手动/历史告警：本身已处理就算结束
            None => alert_status == "已处理",
        };
        if resolved {
            continue;
        }
        pending_count += 1;
        let Some(key) = dedup_key.as_deref() else {
            continue;
        };
        let Some((point, leg)) = parse_alert_scope(key) else {
            continue;
        };
        if let Some(point) = point
            && point < point_count
        {
            points.insert(point);
        }
        if let Some(leg) = leg
            && leg >= 0
            && leg < point_count
            && (leg < point_count - 1 || (leg == point_count - 1 && has_return_leg))
        {
            legs.insert(leg);
        }
    }
    Ok((
        points.into_iter().collect(),
        legs.into_iter().collect(),
        pending_count,
    ))
}

/// 生成验收任务：克隆原计划的基本配置，记录只执行的航点 / 航段（迁移 055）。
async fn create_acceptance_task(
    state: &AppState,
    source: &Task,
    points: &[i64],
    legs: &[i64],
    created_by: Option<i64>,
    actor: Option<&str>,
) -> Result<Task, AppError> {
    let Some(route_id) = source.route_id else {
        return Err(AppError::BadRequest(format!(
            "计划 {} 没有绑定路线，无法生成验收任务",
            source.task_code
        )));
    };

    let next_id = crate::core::ids::next_id(&state.db, "tasks", "tasks").await?;
    let task_code = format!("TK-{}-{next_id:02}", chrono::Local::now().format("%m%d"));
    let task_name = format!("验收：{}", source.task_name);
    let mut scope_parts = Vec::new();
    if !points.is_empty() {
        let labels: Vec<String> = points
            .iter()
            .map(|index| format!("P{}", index + 1))
            .collect();
        scope_parts.push(format!("航点 {}", labels.join("、")));
    }
    if !legs.is_empty() {
        let labels: Vec<String> = legs
            .iter()
            .map(|index| format!("P{} 出发", index + 1))
            .collect();
        scope_parts.push(format!("航段 {}", labels.join("、")));
    }
    let description = format!(
        "由计划 {}（{}）生成的验收任务，仅执行触发告警的航点/航段：{}",
        source.task_code,
        source.task_name,
        scope_parts.join("；")
    );
    let points_text = (!points.is_empty()).then(|| {
        points
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    });
    let legs_text = (!legs.is_empty()).then(|| {
        legs.iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    });
    let timestamp = now();
    let result = sqlx::query(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, end_task,
            light_night_only, light_fill, light_led, light_night_start, light_night_end,
            locate_retries, locate_timeout_secs, level, device_id, park_id, zone_id,
            route_id, plan_start, plan_end, schedule_days, publish_status, published_at,
            task_status, progress, dispatch_policy, description, verify_source_task_id,
            verify_points, verify_legs, created_at, updated_at, created_by)
         VALUES (?1, ?2, ?3, '立即执行', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
            ?14, ?15, ?16, ?17, ?18, NULL, '已发布', ?19, '待执行', 0, ?20, ?21,
            ?22, ?23, ?24, ?19, ?19, ?25)",
    )
    .bind(&task_code)
    .bind(&task_name)
    .bind(source.task_type.clone())
    .bind(source.end_task.clone())
    .bind(source.light_night_only)
    .bind(source.light_fill)
    .bind(source.light_led)
    .bind(source.light_night_start.clone())
    .bind(source.light_night_end.clone())
    .bind(source.locate_retries)
    .bind(source.locate_timeout_secs)
    .bind(source.level.clone())
    .bind(source.device_id)
    .bind(source.park_id)
    .bind(source.zone_id)
    .bind(Some(route_id))
    .bind(source.plan_start.clone())
    .bind(source.plan_end.clone())
    .bind(&timestamp)
    .bind(source.dispatch_policy.clone())
    .bind(&description)
    .bind(source.id)
    .bind(points_text.as_deref())
    .bind(legs_text.as_deref())
    .bind(created_by)
    .execute(&state.db)
    .await?;
    let id = result.last_insert_rowid();
    record_event(
        state,
        "created",
        format!("创建验收任务：{task_code}"),
        description,
        source.device_id,
        Some(id),
        actor,
    )
    .await?;
    fetch_task(state, id).await
}

/// `POST /tasks/{id}/verify` —— 计划页「验收」。
///
/// 1. 检查该计划关联的告警工单：关联告警都已处理的自动标「已完成」；
/// 2. 对仍有待验收告警的计划，**生成一条新的验收任务并立即下发**：只执行触发
///    告警的航点 / 航段（下发给客户端的路线会清掉其他航点 / 航段的动作）。
pub async fn verify_task_alerts(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<TaskVerifyResult>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    let (verify_points, verify_legs, pending_count) = pending_alert_scopes(&state, &task).await?;
    if pending_count > 0 && verify_points.is_empty() && verify_legs.is_empty() {
        return Err(AppError::BadRequest(
            "关联告警未定位到具体航点或航段（仅设备级告警），无法生成验收任务".to_string(),
        ));
    }

    let mut result = super::workorders::verify_task_orders(&state.db, id, &claims.username).await?;
    result.verify_points = verify_points.clone();
    result.verify_legs = verify_legs.clone();

    if pending_count > 0 {
        let acceptance = create_acceptance_task(
            &state,
            &task,
            &verify_points,
            &verify_legs,
            Some(claims.sub),
            Some(&claims.username),
        )
        .await?;
        result.verify_task_id = Some(acceptance.id);
        result.verify_task_code = Some(acceptance.task_code.clone());
        match dispatch_task_or_error(
            &state,
            &acceptance,
            Some("告警验收"),
            Some(&claims.username),
        )
        .await
        {
            Ok(()) => result.verify_dispatched = true,
            Err(error) => {
                let reason = error.to_string();
                result.verify_dispatch_error = Some(reason.clone());
                let _ = record_event(
                    &state,
                    "dispatch",
                    format!("验收任务 {} 暂未下发", acceptance.task_code),
                    reason,
                    acceptance.device_id,
                    Some(acceptance.id),
                    Some(&claims.username),
                )
                .await;
            }
        }
    }

    let mut summary = format!(
        "关联告警 {} 条（已处理 {} / 待处理 {}）；本次自动完成工单 {} 张，仍有 {} 张未完成",
        result.total_alerts,
        result.handled_alerts,
        result.pending_alerts,
        result.verified_orders,
        result.pending_orders
    );
    if let Some(code) = result.verify_task_code.as_deref() {
        summary.push_str(&format!(
            "；已生成验收任务 {code}（航点 {:?} / 航段 {:?}）{}",
            result.verify_points,
            result.verify_legs,
            if result.verify_dispatched {
                "并已下发"
            } else {
                "但暂未下发"
            }
        ));
    } else {
        summary.push_str("；没有待验收告警，未生成验收任务");
    }
    record_event(
        &state,
        "verify",
        format!(
            "验收告警工单（{} 条告警 / {} 张工单）",
            result.total_alerts, result.total_orders
        ),
        summary,
        task.device_id,
        Some(id),
        Some(&claims.username),
    )
    .await?;
    Ok(ApiResponse::ok(result))
}

pub async fn task_stats(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    // 不过滤 / 按创建人过滤共用一个查询，用绑定参数而不是把 id 拼进 SQL
    let mut builder = QueryBuilder::<Sqlite>::new("SELECT task_status, COUNT(*) FROM tasks");
    if !claims.is_admin {
        builder.push(" WHERE created_by = ").push_bind(claims.sub);
    }
    builder.push(" GROUP BY task_status");
    let rows: Vec<(String, i64)> = builder.build_query_as().fetch_all(&state.db).await?;
    let total: i64 = rows.iter().map(|(_, count)| count).sum();
    let mut counts = serde_json::Map::new();
    for (status, count) in rows {
        counts.insert(status, json!(count));
    }
    let done = counts
        .get(crate::core::status::DONE)
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let rate = if total == 0 {
        0
    } else {
        (done * 100 / total) as i64
    };
    Ok(ApiResponse::ok(json!({
        "total": total,
        "counts": counts,
        "doneRate": rate,
    })))
}

pub async fn get_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    Ok(ApiResponse::ok(task))
}

pub async fn create_task(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<TaskRequest>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let task =
        create_task_core_as(&state, payload, Some(claims.sub), Some(&claims.username)).await?;
    Ok(ApiResponse::ok(task))
}

/// 建任务并尝试立即下发（设备已绑定且在线时）。
///
/// 网页端与中台内部接口共用，避免「网页建任务」与「中台下发任务」两套语义。
/// 不关心「谁建的」的调用方（脚本 / 测试）走这个薄封装，事件里 `actor` 为空。
pub async fn create_task_core(
    state: &AppState,
    payload: TaskRequest,
    created_by: Option<i64>,
) -> Result<Task, AppError> {
    create_task_core_as(state, payload, created_by, None).await
}

/// 同上，额外把**操作人**写进时间线（登录账号 / `中台`）。
pub async fn create_task_core_as(
    state: &AppState,
    payload: TaskRequest,
    created_by: Option<i64>,
    actor: Option<&str>,
) -> Result<Task, AppError> {
    if payload.task_name.trim().is_empty() {
        return Err(AppError::BadRequest("任务名称不能为空".to_string()));
    }
    // 定时巡检的时间窗是调度依据，不是展示字段：周期任务必须带合法起止时间
    crate::device::schedule::validate_window(
        payload.execute_mode.as_deref(),
        payload.plan_start.as_deref(),
        payload.plan_end.as_deref(),
        payload.schedule_days.as_deref(),
    )?;
    let schedule_days = crate::device::schedule::normalize_days(payload.schedule_days.as_deref());
    // 中台用 datetime 选择器填时间，业务侧时间窗只认 `HH:MM`，入库前统一
    let plan_start = crate::device::schedule::normalize_clock(payload.plan_start.clone());
    let plan_end = crate::device::schedule::normalize_clock(payload.plan_end.clone());
    validate_device_park(&state.db, payload.device_id, payload.park_id).await?;
    // 坐标预检放在插入之前：路线航点不能下发时直接 400，避免留下一条「建好了但发不出去」的任务
    crate::device::dispatch::ensure_route_dispatchable(
        &state.db,
        payload.route_id.flatten(),
        payload.park_id,
    )
    .await?;
    // 编号走原子分配器（见 `ids` 模块）：`MAX(id)+1` 并发下会拿重号
    let next_id = crate::core::ids::next_id(&state.db, "tasks", "tasks").await?;
    let task_code = payload
        .task_code
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("TK-{}-{next_id:02}", chrono::Local::now().format("%m%d")));
    let end_task = normalize_task_end_task(payload.end_task.flatten())?;
    // 计划级「仅夜间自动开灯」：只有航点动作里配了 lightFill / lightLed 才起作用
    let light_night_only = payload.light_night_only.unwrap_or(false);
    // 计划级「自动开灯」：配了就**以计划为准**（航点动作的到点开/离开关全部忽略）
    let light_fill = payload.light_fill.unwrap_or(false);
    let light_led = payload.light_led.unwrap_or(false);
    // 计划级「仅夜间」的自定义时段：空 = 用板端默认
    let (light_night_start, light_night_end) =
        normalize_light_night_window(payload.light_night_start, payload.light_night_end)?;
    // 计划级定位容错：缺省 = 自动重试 1 次 / 单次等 60s（与迁移 040 的列默认值一致）
    let locate_retries = normalize_locate_retries(payload.locate_retries)?.unwrap_or(1);
    let locate_timeout_secs = normalize_locate_timeout(payload.locate_timeout_secs)?.unwrap_or(60);
    // 计划发布状态：只有「已发布」的计划才会被自动执行（`schedule::is_published`）
    let publish_status = normalize_publish_status(payload.publish_status.clone())?;
    // 执行状态：以前直接把请求里的字符串写库，写坏一个值之后所有
    // `matches!(task_status, …)` 都会静默走「非终态」分支，这里挡在建单之前
    let task_status = payload
        .task_status
        .unwrap_or_else(|| crate::core::status::PENDING.to_string());
    if !crate::core::status::is_valid(&task_status) {
        return Err(AppError::BadRequest(format!(
            "无效的任务状态：{task_status}"
        )));
    }
    let timestamp = now();
    let published_at =
        (publish_status == crate::device::schedule::PUBLISHED).then(|| timestamp.clone());
    let result = sqlx::query(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, end_task, level, device_id,
            park_id, zone_id, route_id, plan_start, plan_end, schedule_days, task_status, progress,
            dispatch_policy, description, created_at, updated_at, created_by,
            progress_updated_at, publish_status, published_at, light_night_only,
            light_fill, light_led, light_night_start, light_night_end,
            locate_retries, locate_timeout_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20, ?18, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
    )
    .bind(&task_code)
    .bind(payload.task_name.trim())
    .bind(payload.task_type)
    .bind(payload.execute_mode)
    .bind(&end_task)
    .bind(payload.level.unwrap_or_else(|| "常规".to_string()))
    .bind(payload.device_id)
    .bind(payload.park_id)
    .bind(payload.zone_id)
    .bind(payload.route_id.flatten())
    .bind(plan_start)
    .bind(plan_end)
    .bind(schedule_days)
    .bind(task_status)
    .bind(payload.progress.unwrap_or(0))
    .bind(payload.dispatch_policy)
    .bind(payload.description)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(created_by)
    .bind(&publish_status)
    .bind(&published_at)
    .bind(light_night_only)
    .bind(light_fill)
    .bind(light_led)
    .bind(&light_night_start)
    .bind(&light_night_end)
    .bind(locate_retries)
    .bind(locate_timeout_secs)
    .execute(&state.db)
    .await?;
    let id = result.last_insert_rowid();
    record_event(
        state,
        "created",
        format!("创建任务：{}", payload.task_name.trim()),
        format!("任务已加入待执行队列（发布状态：{publish_status}）"),
        payload.device_id,
        Some(id),
        actor,
    )
    .await?;

    // 如果任务已分配到设备，尝试通过 WebSocket 推送。
    //
    // 定时巡检先看时间窗：没到点就只排期，交给 `schedule::sweep` 到点下发。
    // 以前这里无条件现推，「计划时间 09:30」的任务刚建好（03:00）就跑去执行了。
    //
    // 先过 ready 门禁：设备刚注册、本体还没连上时就把任务推出去，客户端只能回
    // 「未连接机器人本体」，任务在平台上看起来就是「已下发但不动」。此时保持
    // 待执行，等心跳确认本体就绪后由补发逻辑自动下发。
    let task = fetch_task(state, id).await?;
    let now = chrono::Local::now();
    // 草稿只保存、不自动下发（建计划顺手下发是最容易漏掉的一条自动路径）：
    // 发布接口（`POST /tasks/{id}/publish`）把状态翻成已发布后，扫描器 30s 内接管。
    if !crate::device::schedule::is_published(&task) {
        record_event(
            state,
            "schedule",
            format!("计划 {} 已存为草稿", task.task_code),
            crate::device::schedule::schedule_hint(&task, now),
            task.device_id,
            Some(id),
            actor,
        )
        .await?;
        return Ok(task);
    }
    if payload.device_id.is_some() {
        if matches!(
            crate::device::schedule::due_state(&task, now),
            crate::device::schedule::DueState::Waiting
                | crate::device::schedule::DueState::Missed
                | crate::device::schedule::DueState::Draft
        ) {
            record_event(
                state,
                "schedule",
                format!("任务 {} 已排期", task.task_code),
                crate::device::schedule::schedule_hint(&task, now),
                task.device_id,
                Some(id),
                actor,
            )
            .await?;
            return fetch_task(state, id).await;
        }
        let mut blocked: Option<String> = None;
        if let Some(device_pk) = task.device_id {
            blocked = crate::device::dispatch::device_block_reason(&state.db, device_pk).await?;
            // 设备上已经有一条在跑 / 暂停着的任务：不推，保持待执行。
            // 以前建计划即下发不过这道门，两条会同时推下去，客户端只能拒后一条，
            // 平台却把两条都记成「执行中」（看门狗再各自判一次异常）。
            if blocked.is_none() {
                blocked =
                    crate::device::dispatch::device_busy_block_reason(&state.db, device_pk, &task)
                        .await?;
                if let Some(reason) = blocked.as_ref() {
                    record_event(
                        state,
                        "dispatch",
                        format!("任务 {} 暂不下发：设备正在执行另一条任务", task.task_code),
                        reason.clone(),
                        task.device_id,
                        Some(id),
                        actor,
                    )
                    .await?;
                }
            }
            // 设备就绪后再看地图：本体上没有这张图时也不推（保持待执行，
            // 地图同步上来后由扫描 / 补发自动接上），但**不让建计划本身失败**——
            // 现场常常是先把计划建好，再去下地图。要留一条时间线：否则「立即执行」
            // 的任务会静默躺在待执行里，只有点「开始执行」才能看到原因。
            if blocked.is_none()
                && let Some(reason) =
                    crate::device::dispatch::task_map_block_reason(&state.db, &task).await?
            {
                record_event(
                    state,
                    "dispatch",
                    format!("任务 {} 暂不下发：地图不在本体上", task.task_code),
                    reason.clone(),
                    task.device_id,
                    Some(id),
                    actor,
                )
                .await?;
                blocked = Some(reason);
            }
            // 背包服务异常（且计划含依赖板端 Agent 的动作）：同样不推、保持待执行，
            // 只在时间线留一行，等背包服务恢复后由扫描 / 补发自动接上。
            if blocked.is_none()
                && let Some(reason) =
                    crate::device::dispatch::task_backpack_block_reason(&state.db, &task).await?
            {
                record_event(
                    state,
                    "dispatch",
                    format!("任务 {} 暂不下发：背包服务异常", task.task_code),
                    reason.clone(),
                    task.device_id,
                    Some(id),
                    actor,
                )
                .await?;
                blocked = Some(reason);
            }
        }
        if let Some(reason) = blocked {
            warn!(
                "task {} 暂不下发（保持待执行，设备就绪 / 地图同步 / 上一条任务结束后补发）：{reason}",
                task.task_code
            );
        } else {
            match push_task_dispatch(state, &task).await {
                Ok(Some(device_code)) => info!(
                    "task {} pushed via WebSocket to device {}",
                    task.task_code, device_code
                ),
                Ok(None) => warn!(
                    "task {} 未下发：设备未连接 WebSocket，等设备上线补发",
                    task.task_code
                ),
                // 并发：上一个门禁判完之后，设备在这几毫秒里刚被另一条任务占上。
                // 计划已经落库了，不能回「建计划失败」——保持待执行 + 时间线留痕，
                // 那条任务结束后由心跳补发自动接上。
                Err(error)
                    if crate::device::dispatch::is_device_busy_reason(&error.to_string()) =>
                {
                    warn!(
                        "task {} 暂不下发（保持待执行，设备刚被占用）：{error}",
                        task.task_code
                    );
                    record_event(
                        state,
                        "dispatch",
                        format!("任务 {} 暂不下发：设备正在执行另一条任务", task.task_code),
                        error.to_string(),
                        task.device_id,
                        Some(id),
                        actor,
                    )
                    .await?;
                }
                // 其它错误（路线坐标 / 断点下标等）照旧报给调用方，不要吞成「静默待执行」
                Err(error) => return Err(error),
            }
        }
    }

    fetch_task(state, id).await
}

/// 任务是否已经在本体侧跑起来（只有这类任务能靠 pause / resume 控制）。
///
/// `robot_task_id` 由客户端从智航 5009 快照回传；为空说明本体从未受理过这条任务，
/// 此时发 `task_control resume` 毫无意义（客户端没有执行上下文，只会回一条
/// 「执行中 / 0%」然后彻底静默）。
fn resumable(task: &Task) -> bool {
    task.robot_task_id.is_some()
        && matches!(
            task.task_status.as_str(),
            crate::core::status::RUNNING | crate::core::status::PAUSED
        )
}

/// 组装载荷并真正下发给设备，成功后把任务 / 设备切到执行态。
///
/// 返回设备编号：`Some(code)` 已下发，`None` 设备未连接（由调用方决定是否报错）。
/// 这是唯一会给客户端发 `task_dispatch`（含航点 / 地图的完整载荷）的 REST 入口。
pub(crate) async fn push_task_dispatch(
    state: &AppState,
    task: &Task,
) -> Result<Option<String>, AppError> {
    let Some(device_pk) = task.device_id else {
        return Ok(None);
    };
    let device_code: Option<String> =
        sqlx::query_scalar("SELECT device_id FROM devices WHERE id = ?1")
            .bind(device_pk)
            .fetch_optional(&state.db)
            .await?
            .flatten();
    let Some(device_code) = device_code else {
        return Ok(None);
    };

    // ⛔ 最后一道门（兜底）：所有 REST 下发都从这里出去，哪条上层路径漏判都拦住。
    // 上层（建计划即下发 / 到点扫描 / 人工开始执行）各自会先判一次，好把原因写进
    // 事件流或 400 文案；这里是「真的发 `task_dispatch` 之前」的硬门禁。
    // 排除本条任务：同一台设备重新下发**同一条**计划是合法操作（重新下发 / 从断点继续）。
    if let Some(reason) =
        crate::device::dispatch::device_busy_block_reason(&state.db, device_pk, task).await?
    {
        warn!("任务 {} 拒绝下发：{reason}", task.task_code);
        return Err(AppError::BadRequest(reason));
    }

    let dispatch = crate::device::dispatch::build_dispatch_payload(&state.db, task).await?;
    // 排障：把发往设备的整份 `task_dispatch` 载荷留痕（含 routeData / map / speedLimit）。
    // 服务端默认过滤器是 `robodog_ops_server=debug`，不用额外配就能看到。
    // 想核对「本体实际收到的 5000 长什么样」时，再去客户端看 `→ 智航完整帧`。
    debug!(
        payload = %serde_json::to_string(&dispatch).unwrap_or_default(),
        "task_dispatch 下发载荷"
    );
    if let Some(map) = dispatch.map.as_ref() {
        // 现场排障关键信息：业务地图 ID 与本体目录名是两回事
        info!(
            "任务 {} 绑定地图 {} → 本体目录 {}",
            task.task_code, map.map_id, map.map_dir
        );
    }
    // 地图在位门禁：计划要用的地图必须已经在狗体上（读客户端心跳带来的 4013 快照）。
    // 不在就在这里拒下来——以前会把任务推到设备，客户端回一句「地图不在本体上」，
    // 平台侧只看到「已下发 → 异常」，看不出是地图没同步。
    if let Some(reason) =
        crate::device::dispatch::map_block_reason(&state.db, device_pk, dispatch.map.as_ref())
            .await?
    {
        warn!("任务 {} 拒绝下发：{reason}", task.task_code);
        return Err(AppError::BadRequest(reason));
    }
    // 背包服务门禁：计划里含依赖板端 Agent 的动作（AI / 拍照 / 录像 / 播报 / 测温 /
    // 灯光）时，设备必须报过「背包服务正常」。Agent 挂了照样下发的话巡检能走完，
    // 但这些动作一个都执行不了，现场只会看到「任务跑了、什么都没拍到」。
    // 判据用**这次真下发的 `route_data`**（验收过滤 / 跳过点剔除之后）。
    let backpack_needed =
        crate::device::dispatch::backpack_required_actions(task, dispatch.route_data.as_ref());
    if let Some(reason) =
        crate::device::dispatch::backpack_block_reason(&state.db, device_pk, &backpack_needed)
            .await?
    {
        warn!("任务 {} 拒绝下发：{reason}", task.task_code);
        return Err(AppError::BadRequest(reason));
    }
    // 「原地待命」的停车位就是最后一个航点：净空不足时先在时间线留一行，
    // 别等客户端卡在最后一个点 150 s 才让现场知道终点可能停不进去。
    //
    // ⛔ 必须**抛到后台**：`field_for_map` 第一次要读整张 PGM（3947×5973 那种图 20MB+）
    // 并算一次欧氏距离变换，几百 ms~1s+；它只写一行 `task_events`，不影响下发结果，
    // 卡在 `5000` 前面就是白花现场「点了开始执行、狗过一秒才开始收报文」的时间。
    {
        let state = state.clone();
        let task = task.clone();
        tokio::spawn(async move { warn_parking_clearance(&state, &task).await });
    }

    // **先置执行态再下发**：客户端拒单（未连接本体 / 地图不在本体 / 定位未就绪）
    // 往往在几毫秒内就回报。以前是发完再 UPDATE，异常会被这条 UPDATE 盖回
    // 「执行中」，而 updated_at 又刚刷新，看门狗要再等满超时才会判异常。
    // 重新下发等于换一条本体任务：旧的 robot_task_id / stage 必须清掉，
    // 否则下一次「执行中」会被误判成可 resume 的老任务。
    let previous_status = task.task_status.clone();
    let previous_progress = task.progress;
    let timestamp = now();
    // `last_waypoint_index` 必须清掉（续跑时从 resume_index-1 起算）：留着上一轮的值，
    // 新一轮在第一个点之前就卡住时看门狗会把「上一轮到过的点」当成断点，直接跳过中间段。
    let claimed = sqlx::query(
        "UPDATE tasks SET task_status = '执行中', progress = 0, progress_updated_at = ?1,
            robot_task_id = NULL, robot_stage = NULL, robot_updated_at = NULL,
            last_waypoint_index = CASE WHEN resume_index > 0 THEN resume_index - 1 ELSE NULL END,
            -- 本轮起点：航点异常策略（`routeData.points[].onFail`）据此判「跳过要往前走」，
            -- 并保证换了一轮就重新计数（见 `gateway::tasks::maybe_auto_retry_waypoint`）
            waypoint_round_start = COALESCE(resume_index, 0),
            -- 从起点（startIndex = 0）重下发 = 新一轮：上一轮跳过的点这次会重新跑，
            -- 计数清零。自动重派（跳过 / 定位重试，带 resume_index）保留它，
            -- 否则「跳过之后紧接着重派」这一步就把刚记下的徽章抹掉了。
            skipped_waypoints = CASE WHEN COALESCE(resume_index, 0) = 0 THEN 0
                                     ELSE skipped_waypoints END,
            skipped_waypoint_indexes = CASE WHEN COALESCE(resume_index, 0) = 0 THEN NULL
                                           ELSE skipped_waypoint_indexes END,
            updated_at = ?1
         -- 置执行态与「这台设备上没别的任务」写成一条语句：两个人在同一瞬间点
         -- 「开始执行」时，前面的 SELECT 门禁都会通过，只有这里能保证只有一条真的
         -- 被置成执行中（否则客户端拒单、平台侧两条都显示执行中）。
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
    .execute(&state.db)
    .await?;
    if claimed.rows_affected() == 0 {
        // 这一行一定存在，所以 0 行只可能是上面的 `NOT EXISTS` 没过：另一个请求在这
        // 期间把别的任务置成了执行中 / 已暂停。按「设备被占用」回 400（不发帧）。
        let reason = crate::device::dispatch::device_busy_block_reason(&state.db, device_pk, task)
            .await?
            .unwrap_or_else(|| {
                format!(
                    "设备上已经有另一条任务在执行，本次任务 {} 未下发",
                    task.task_code
                )
            });
        warn!("任务 {} 拒绝下发（并发抢占）：{reason}", task.task_code);
        return Err(AppError::BadRequest(reason));
    }

    // 冻结「这次真正下发的坐标」：任务地图 / 事件文案回看时用它（迁移 048）。
    // 要在置执行态之后写：同一个事务语义下「没真正下发」的快照没意义（下次会覆盖）。
    crate::device::dispatch::freeze_route_snapshot(&state.db, task, &dispatch).await;
    if !gateway::dispatch_task_to_device(&state.device_connections, &device_code, &dispatch).await {
        // 没发出去：回滚成下发前的状态。带上「仍是执行中且进度为 0」的条件，
        // 客户端如果已经回报了异常/已完成，就不要覆盖真实结果。
        sqlx::query(
            "UPDATE tasks SET task_status = ?1, progress = ?2, updated_at = ?3
             WHERE id = ?4 AND task_status = '执行中' AND progress = 0",
        )
        .bind(&previous_status)
        .bind(previous_progress)
        .bind(now())
        .bind(task.id)
        .execute(&state.db)
        .await?;
        return Ok(None);
    }

    sqlx::query(
        "UPDATE devices SET status = '执行任务', current_task_name = ?1, updated_at = ?2
         WHERE id = ?3",
    )
    .bind(&task.task_name)
    .bind(&timestamp)
    .bind(device_pk)
    .execute(&state.db)
    .await?;
    crate::device::zentai::try_sync_device_by_code(&state.config, &state.db, &device_code).await;

    // 记下「今天这个窗口已经跑过」：周期任务否则会在窗口内反复下发（跑完回到待执行
    // 又被扫描器当成到点）。手动开始也走这里，所以手动跑一次同样不会被自动重跑。
    sqlx::query("UPDATE tasks SET last_dispatched_on = ?1 WHERE id = ?2")
        .bind(chrono::Local::now().format("%Y-%m-%d").to_string())
        .bind(task.id)
        .execute(&state.db)
        .await?;

    // updated_at 已刷新，任务看门狗从这里开始计时
    Ok(Some(device_code))
}

/// 「原地待命」终点净空提醒（不改任务状态，只写一行 `task_events`）。
///
/// 语义：`endTaskMode = none`（含跟随路线 + 往返/单向）时本体 `end_task = 0`，也就是
/// **停在最后一个航点**。终点离障碍 <0.5 m 时规划器会把目标判成被占据
/// （`13377`/`13446`，判据见 `deploy/robodog-body.md` §10.8），任务会卡在
/// 「前往 P{n}」。这里不拦——现场可能就是想先跑一遍——但要让时间线先说话。
///
/// 阈值、距离场实现见 `handlers/maps/clearance.rs`；客户端侧的兜底见
/// `business/client/src/zhpro/route.rs::final_point_stall_reason`。
async fn warn_parking_clearance(state: &AppState, task: &Task) {
    let Some(route_id) = task.route_id else {
        return;
    };
    let (end_task, explicit) = crate::device::dispatch::resolve_task_end(task);
    if end_task != "none" {
        return;
    }
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT route_data, loop_mode FROM routes WHERE id = ?1")
            .bind(route_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten();
    let Some((route_data, loop_mode)) = row else {
        return;
    };
    // 跟随路线 + 闭环：客户端仍会返航回起点（`patrol_end_task` 的闭环兜底），
    // 最后一点不是停车位，不用提醒。
    if explicit.is_none() && loop_mode.as_deref() == Some("闭环") {
        return;
    }
    let Some(mut data) = route_data.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) else {
        return;
    };
    // 终点是**实际下发**路线的最后一个点（标记「跳过」的点不会下发，不能当停车位）
    crate::domain::waypoint::strip_skipped_points(&mut data);
    let map_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM map_versions WHERE id = COALESCE(
            (SELECT map_version_id FROM routes WHERE id = ?1),
            (SELECT map_version_id FROM parks WHERE id = ?2))",
    )
    .bind(route_id)
    .bind(task.park_id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(field) =
        super::maps::field_for_map(&state.db, &state.config.backend_db_path, map_id.as_deref())
            .await
    else {
        return;
    };
    let clearances = super::maps::point_clearances(&field, &data);
    let Some(last) = clearances
        .last()
        .filter(|point| point.clearance_m < super::maps::MIN_STOP_CLEARANCE_M)
    else {
        return;
    };
    let message = format!(
        "终点 P{} ({:.2}, {:.2}) 离最近障碍仅 {:.2} m（建议 ≥{:.1} m）：\
         本次结束动作是「原地待命」，停车位就是这个点，本体可能停不进去\
         （现场表现为反复报「无有效绕障轨迹」、任务停在前往最后一个点）",
        last.index,
        last.x,
        last.y,
        last.clearance_m,
        super::maps::MIN_STOP_CLEARANCE_M
    );
    warn!("任务 {} 终点净空不足: {message}", task.task_code);
    let timestamp = now();
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, actor,
            created_at)
         VALUES ('dispatch', ?1, ?2, ?3, ?4, '系统', ?5)",
    )
    .bind(format!(
        "{} 终点净空不足，原地待命可能停不进去",
        task.task_code
    ))
    .bind(message)
    .bind(task.device_id)
    .bind(task.id)
    .bind(&timestamp)
    .execute(&state.db)
    .await
    .ok();
}

/// 执行前自动验收该计划关联的告警工单（失败不影响下发，只记日志）。
async fn auto_verify_before_run(state: &AppState, task: &Task) {
    // 验收任务关联原计划：点「执行」时检查的是原计划的待验收告警工单
    let verify_task_id = task.verify_source_task_id.unwrap_or(task.id);
    if let Ok(result) =
        super::workorders::verify_task_orders(&state.db, verify_task_id, "系统").await
        && (result.verified_orders > 0 || result.pending_orders > 0)
    {
        let _ = record_event(
            state,
            "verify",
            format!(
                "执行前验收告警工单：自动完成 {} 张，仍有 {} 张未完成",
                result.verified_orders, result.pending_orders
            ),
            format!(
                "关联告警 {} 条（已处理 {}/{}）",
                result.total_alerts, result.handled_alerts, result.total_alerts
            ),
            task.device_id,
            Some(task.id),
            Some("系统"),
        )
        .await;
    }
}

/// 下发任务；设备不在线时返回可读错误，绝不把状态单独改成「执行中」。
///
/// `note` 只影响事件流文案（例如「从 P4 继续」），不参与下发；`actor` 写进事件
/// （登录账号 / `系统`），现场据此分辨「这条是人工还是平台自动重派」。
pub(crate) async fn dispatch_task_or_error(
    state: &AppState,
    task: &Task,
    note: Option<&str>,
    actor: Option<&str>,
) -> Result<(), AppError> {
    if task.task_status == crate::core::status::DONE {
        return Err(AppError::BadRequest(format!(
            "任务 {} 已完成，如需重跑请新建任务",
            task.task_code
        )));
    }
    // 点「执行」时先检查待验收的告警工单：关联告警都已处理完的自动标记为「已完成」，
    // 没处理完的不拦下发，只在事件流里留一条验收结论。
    auto_verify_before_run(state, task).await;
    let Some(device_pk) = task.device_id else {
        return Err(AppError::BadRequest(format!(
            "任务 {} 尚未分配设备，无法下发",
            task.task_code
        )));
    };
    // 任务园区必须与设备绑定的园区一致，否则会载错地图
    validate_device_park(&state.db, task.device_id, task.park_id).await?;
    let device_code: Option<String> =
        sqlx::query_scalar("SELECT device_id FROM devices WHERE id = ?1")
            .bind(device_pk)
            .fetch_optional(&state.db)
            .await?
            .flatten();
    let Some(device_code) = device_code else {
        return Err(AppError::NotFound(format!("设备 {device_pk} 不存在")));
    };
    // 本体节点 / 急停 / 控制权 / 远程接管：与补发路径共用同一套门禁
    // （`dispatch::device_block_reason`），避免两处判据漂移。
    if let Some(reason) = crate::device::dispatch::device_block_reason(&state.db, device_pk).await?
    {
        return Err(AppError::BadRequest(reason));
    }
    // 同一台设备同一时刻只允许一条任务：另一条正在跑 / 暂停着时直接 400。
    // 以前人工「开始执行」不过这道门，第二条会被推下去，客户端拒单（`BUSY_MARKER`），
    // 平台侧两条都显示「执行中」——现场看到的只是「点了没反应」。
    if let Some(reason) =
        crate::device::dispatch::device_busy_block_reason(&state.db, device_pk, task).await?
    {
        return Err(AppError::BadRequest(reason));
    }

    match push_task_dispatch(state, task).await? {
        Some(code) => {
            record_event(
                state,
                "dispatch",
                format!("任务 {} 已下发", task.task_code),
                match note {
                    Some(note) => format!("已下发到设备 {code}（{note}）"),
                    None => format!("已下发到设备 {code}"),
                },
                task.device_id,
                Some(task.id),
                actor,
            )
            .await?;
            Ok(())
        }
        None => Err(AppError::BadRequest(format!(
            "设备 {device_code} 未连接（离线或未与业务平台建立 WebSocket），任务未下发"
        ))),
    }
}

/// `POST /tasks/{id}/dispatch` 的请求体（可以整段不传）。
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchRequest {
    /// 断点续跑：`true` = 用记录的中断点（`tasks.resume_index`）继续。
    ///
    /// 缺省 / `false` = **从起点重跑**（老行为，也是「重新下发」的语义）。
    #[serde(default)]
    pub resume: bool,
    /// 显式指定起始航点（0 基）：给了就以它为准（忽略 `resume`），用于人工挑一个点。
    #[serde(default)]
    pub start_index: Option<i64>,
}

/// `POST /tasks/{id}/dispatch` — 真正把任务推给设备（前端「开始执行 / 重新下发」）。
///
/// 与 `PUT /tasks/{id}/status` 的区别：这里会发 `task_dispatch`（带航点 / 地图），
/// 设备离线时直接报错，不会留下一个假的「执行中」。
///
/// **断点续跑**：请求体带 `{ "resume": true }` 时用 `tasks.resume_index`（中断时记下的
/// 航点），载荷里带 `startIndex`，客户端只把「断点之后」的航点写进本体路径——已经走过
/// 的航点不再执行，带的还是这个计划（任务行、任务号都不变）。
pub async fn dispatch_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    body: Option<Json<DispatchRequest>>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    let request = body.map(|Json(value)| value).unwrap_or_default();

    let start = resolve_resume_start(&state, &task, &request).await?;
    // 先落库再取一份新的：`build_dispatch_payload` 读的就是这一列
    let previous = task.resume_index;
    // 定位自动重试的预算从**这一轮人工下发**重新算（否则前一天失败两次的计划
    // 今天一上来就没有重试机会了）；`auto_retry_count` 是「本轮自动重派几次」，
    // 也在这里清零——**连续失败次数 `fail_streak` 故意不清**：那是计划健康度，
    // 人工反复重跑不该把熔断计数抹掉（见迁移 044）。
    sqlx::query(
        "UPDATE tasks SET resume_index = ?1, locate_retry_count = 0,
            waypoint_retry_point = NULL, waypoint_retry_count = 0,
            auto_retry_count = 0, auto_retry_at = NULL,
            skipped_waypoints = 0, skipped_waypoint_indexes = NULL, updated_at = ?2
         WHERE id = ?3",
    )
    .bind(start)
    .bind(now())
    .bind(id)
    .execute(&state.db)
    .await?;
    let task = fetch_task(&state, id).await?;
    let note = start
        .filter(|index| *index > 0)
        .map(|index| format!("从 P{} 继续，之前的航点不再执行", index + 1));
    if let Err(error) =
        dispatch_task_or_error(&state, &task, note.as_deref(), Some(&claims.username)).await
    {
        // 没发出去（设备离线 / 急停 / 被接管）时把断点原样还回去：
        // 否则现场修好设备后「从 Pn 继续」这个入口就消失了，只能整条重跑。
        sqlx::query("UPDATE tasks SET resume_index = ?1 WHERE id = ?2")
            .bind(previous)
            .bind(id)
            .execute(&state.db)
            .await
            .ok();
        return Err(error);
    }
    Ok(ApiResponse::ok(fetch_task(&state, id).await?))
}

/// 解析「这次从哪个航点开始」。
///
/// - `startIndex` 显式给了 → 以它为准（`0` = 从起点）；
/// - `resume: true` → 用中断时记下的 `resume_index`（**不**退回 `last_waypoint_index`：
///   `resume_index` 已经按航点数校验过，退回原始下标会把「中断在返程」当成「从中断点续跑」）；
/// - 都不给 → `None`（从起点重跑，并把上一次的断点清掉）。
///
/// 越界一律 400：静默钳到最后一个点会让「以为从 P5 继续」变成「又跑了一遍 P5」，
/// 而静默从头跑会把已经巡检过的点再跑一遍——两种都比报错难查。
async fn resolve_resume_start(
    state: &AppState,
    task: &Task,
    request: &DispatchRequest,
) -> Result<Option<i64>, AppError> {
    let explicit = request.start_index;
    if explicit.is_none() && !request.resume {
        return Ok(None);
    }
    let index = match explicit {
        Some(index) => index,
        None => task.resume_index.ok_or_else(|| {
            AppError::BadRequest(format!(
                "任务 {} 没有可续跑的断点：上一轮所有航点都走过了（中断在返程），\
                 或者还没有上报过任何到达航点；只能从起点执行",
                task.task_code
            ))
        })?,
    };
    if index < 0 {
        return Err(AppError::BadRequest(
            "起始航点下标不能为负数（0 基，0 = 第一个航点）".to_string(),
        ));
    }
    if index == 0 {
        // 从第一个航点开始就是「从起点跑」，不需要再校验路线里有没有航点
        return Ok(Some(0));
    }
    // 航点数从路线数据里数（不依赖 SQLite 的 JSON1：正式机上的 sqlite3 版本很老）
    let route_data: Option<Option<String>> = sqlx::query_scalar(
        "SELECT r.route_data FROM tasks t LEFT JOIN routes r ON r.id = t.route_id
          WHERE t.id = ?1",
    )
    .bind(task.id)
    .fetch_optional(&state.db)
    .await?;
    let total = route_data
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| value.get("points").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0);
    let total = i64::try_from(total).unwrap_or(i64::MAX);
    if total == 0 {
        return Err(AppError::BadRequest(format!(
            "任务 {} 没有关联路线（临时路径没有可续跑的航点），无法指定起始航点",
            task.task_code
        )));
    }
    if index >= total {
        return Err(AppError::BadRequest(format!(
            "起始航点 P{} 超出路线航点数（共 {total} 个）：上一轮所有航点都走过了，\
             中断发生在返程，只能从起点重跑",
            index + 1
        )));
    }
    Ok(Some(index))
}

/// `POST /tasks/{id}/publish` —— 发布计划：此后才会到点自动执行。
///
/// 发布前把「跑不起来」的原因当场报出来（周期任务没有合法时间窗、路线坐标不能下发），
/// 而不是让一条已发布的计划在扫描器里永远 `Waiting`。
pub async fn publish_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    if crate::device::schedule::is_published(&task) {
        return Err(AppError::BadRequest(format!(
            "计划 {} 已经是「已发布」状态",
            task.task_code
        )));
    }
    crate::device::schedule::validate_window(
        task.execute_mode.as_deref(),
        task.plan_start.as_deref(),
        task.plan_end.as_deref(),
        task.schedule_days.as_deref(),
    )?;
    // 发布即意味着会被自动下发：路线坐标不合法时宁可现在拦住，也别等设备上线才失败
    crate::device::dispatch::ensure_route_dispatchable(&state.db, task.route_id, task.park_id)
        .await?;

    sqlx::query(
        "UPDATE tasks SET publish_status = ?1, published_at = ?2, updated_at = ?2 WHERE id = ?3",
    )
    .bind(crate::device::schedule::PUBLISHED)
    .bind(now())
    .bind(id)
    .execute(&state.db)
    .await?;

    let updated = fetch_task(&state, id).await?;
    let hint = crate::device::schedule::schedule_hint(&updated, chrono::Local::now());
    record_event(
        &state,
        "published",
        format!("计划 {} 已发布", updated.task_code),
        format!("{hint}（人工「开始执行」不受发布状态限制）"),
        updated.device_id,
        Some(id),
        Some(&claims.username),
    )
    .await?;
    info!("task {} 已发布，进入自动调度", updated.task_code);
    Ok(ApiResponse::ok(updated))
}

/// `POST /tasks/{id}/unpublish` —— 撤回成草稿：停止自动执行。
///
/// 只拦「执行中 / 已暂停」：那两条说明本体已经受理了这轮任务，先停再撤，
/// 否则运维会以为任务已经停了，实际狗还在跑。已完成 / 异常 / 待执行都可以直接撤回。
pub async fn unpublish_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    if !crate::device::schedule::is_published(&task) {
        return Err(AppError::BadRequest(format!(
            "计划 {} 已经是「草稿」状态",
            task.task_code
        )));
    }
    if matches!(
        task.task_status.as_str(),
        crate::core::status::RUNNING | crate::core::status::PAUSED
    ) {
        return Err(AppError::BadRequest(format!(
            "计划 {} 正在执行（{}），请先暂停并取消后再撤回",
            task.task_code, task.task_status
        )));
    }

    sqlx::query("UPDATE tasks SET publish_status = ?1, updated_at = ?2 WHERE id = ?3")
        .bind(crate::device::schedule::DRAFT)
        .bind(now())
        .bind(id)
        .execute(&state.db)
        .await?;
    record_event(
        &state,
        "draft",
        format!("计划 {} 已撤回为草稿", task.task_code),
        "不再按计划时间自动下发；已经下发的那一次不受影响，需要人跟着收尾".to_string(),
        task.device_id,
        Some(id),
        Some(&claims.username),
    )
    .await?;
    info!("task {} 已撤回为草稿，停止自动调度", task.task_code);
    Ok(ApiResponse::ok(fetch_task(&state, id).await?))
}

/// 「呼叫」的内容上限（字符数）：板端 `SPEAK_MAX_CHARS=30` / `SPEAK_MAX_LEN=40`，
/// 这里先按 40 拦一道，别让粘进来的长文本在板端被截成只剩尾巴。
const CALL_MAX_CHARS: usize = 40;

/// 呼叫做完之后的公共收尾：取任务绑定的设备（不绑设备 / 设备不在线都给可读原因）。
async fn call_device(
    state: &AppState,
    task: &Task,
) -> Result<crate::domain::models::Device, AppError> {
    let Some(code) = task.device_code.as_deref().filter(|code| !code.is_empty()) else {
        return Err(AppError::BadRequest(format!(
            "任务 {} 未绑定执行设备，无法呼叫",
            task.task_code
        )));
    };
    super::devices::fetch_device_by_code(state, code).await
}

/// `POST /tasks/{id}/call` —— 任务详情页的「呼叫」（人工喊话）。
///
/// 链路：平台 → 设备指令 `呼叫` → 设备客户端 → 板端 `/api/speak/call` → 聆思 FIFO
/// （`call 0|1 <内容>`，见 `backpack_dashboard/backend/speak.py`）。
///
/// 与航点播报的区别只有两点：**不去重**（同一句话可以再喊一遍）、内容由人现填。
/// 呼叫不属于运动指令，本体没连也应该能喊，所以服务端不过本体健康门禁，
/// 客户端也把它放在本体门禁之前。
pub async fn call_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<crate::domain::models::CallRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    let text = payload.text.trim().to_string();
    if text.is_empty() {
        return Err(AppError::BadRequest("呼叫内容不能为空".to_string()));
    }
    if text.chars().count() > CALL_MAX_CHARS {
        return Err(AppError::BadRequest(format!(
            "呼叫内容过长（{} 字）：板端最多 {CALL_MAX_CHARS} 字（中文 ≤30）",
            text.chars().count()
        )));
    }
    // 循环播报时长：默认 30s，夹在 5~600s（板端 SPEAK_MAX_SECS 会再兜一次）
    let seconds = payload.seconds.unwrap_or(30).clamp(5, 600);
    let device = call_device(&state, &task).await?;
    let result = super::devices::push_command(
        &state,
        &device,
        "呼叫",
        Some(json!({
            "text": text,
            "loop": payload.r#loop,
            "seconds": seconds,
        })),
        Some(&claims.username),
    )
    .await?;
    super::devices::ensure_ws_delivered(&result, &device.device_id, "呼叫")?;
    // 详情页的事件流是操作员回溯“这轮谁喊了什么”的唯一痕迹；写失败不影响呼叫本身
    let _ = record_event(
        &state,
        "call",
        format!("已向 {} 下发呼叫", device.device_id),
        format!(
            "呼叫内容：{text}（{}）",
            if payload.r#loop {
                format!("循环 {seconds}s")
            } else {
                "单次".to_string()
            }
        ),
        task.device_id,
        Some(id),
        Some(&claims.username),
    )
    .await;
    info!("task {} 呼叫已下发：{text}", task.task_code);
    Ok(ApiResponse::ok(result))
}

/// `POST /tasks/{id}/call/stop` —— 停止呼叫（循环播报收尾 / 人工掐断）。
///
/// 板端 `/api/speak/stop` 是全局单通道，所以这也会停掉该设备上正在循环的航点播报——
/// 操作员按下「停止」时期望的正是“别喊了”。
pub async fn stop_call_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    let device = call_device(&state, &task).await?;
    let result =
        super::devices::push_command(&state, &device, "停止呼叫", None, Some(&claims.username))
            .await?;
    super::devices::ensure_ws_delivered(&result, &device.device_id, "停止呼叫")?;
    Ok(ApiResponse::ok(result))
}

pub async fn update_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<TaskRequest>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let existing = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&existing, &claims)?;
    // 只有尚未下发的任务允许编辑，避免执行中的任务被改到一半
    if existing.task_status != crate::core::status::PENDING {
        return Err(AppError::BadRequest(format!(
            "任务 {} 当前状态为「{}」，仅「待执行」的任务可以修改",
            existing.task_code, existing.task_status
        )));
    }
    // 状态同样要校验：请求体里来别的字符串会写进库，破坏后续所有终态判断
    let status = payload.task_status.unwrap_or(existing.task_status);
    if !crate::core::status::is_valid(&status) {
        return Err(AppError::BadRequest(format!("无效的任务状态：{status}")));
    }
    let progress = payload.progress.unwrap_or(existing.progress);
    let device_id = payload.device_id.or(existing.device_id);
    let park_id = payload.park_id.or(existing.park_id);
    let route_id = payload.route_id.unwrap_or(existing.route_id);
    let task_name = if payload.task_name.trim().is_empty() {
        existing.task_name.clone()
    } else {
        payload.task_name.trim().to_string()
    };
    let plan_start = crate::device::schedule::normalize_clock(payload.plan_start.clone())
        .or(existing.plan_start.clone());
    let plan_end = crate::device::schedule::normalize_clock(payload.plan_end.clone())
        .or(existing.plan_end.clone());
    let execute_mode = payload
        .execute_mode
        .clone()
        .or(existing.execute_mode.clone());
    // 结束动作：缺省保持原值；显式 null = 改回「跟随路线」
    let end_task = match &payload.end_task {
        Some(value) => normalize_task_end_task(value.clone())?,
        None => existing.end_task.clone(),
    };
    // 仅夜间自动开灯：缺省保持原值（编辑弹窗没传就不动它）
    let light_night_only = payload
        .light_night_only
        .unwrap_or(existing.light_night_only);
    // 计划级自动开灯（补光灯 / LED）：同样缺省保持原值；配了就忽略航点动作
    let light_fill = payload.light_fill.unwrap_or(existing.light_fill);
    let light_led = payload.light_led.unwrap_or(existing.light_led);
    // 仅夜间时段：两个字段都不传 = 保持原值；都传（含空串）= 以请求为准（空串 = 回默认）
    let (light_night_start, light_night_end) =
        if payload.light_night_start.is_none() && payload.light_night_end.is_none() {
            (
                existing.light_night_start.clone(),
                existing.light_night_end.clone(),
            )
        } else {
            normalize_light_night_window(payload.light_night_start, payload.light_night_end)?
        };
    // 计划级定位容错：缺省保持原值（编辑弹窗没传就不动它）
    let locate_retries = match normalize_locate_retries(payload.locate_retries)? {
        Some(value) => value,
        None => existing.locate_retries,
    };
    let locate_timeout_secs = match normalize_locate_timeout(payload.locate_timeout_secs)? {
        Some(value) => value,
        None => existing.locate_timeout_secs,
    };
    let schedule_days = match payload.schedule_days.as_deref() {
        // 显式传了就以请求为准（空字符串 = 取消周期日 = 每天）
        Some(raw) => crate::device::schedule::normalize_days(Some(raw)),
        None => existing.schedule_days.clone(),
    };
    crate::device::schedule::validate_window(
        execute_mode.as_deref(),
        plan_start.as_deref(),
        plan_end.as_deref(),
        schedule_days.as_deref(),
    )?;
    // 发布状态：缺省保持原值（编辑弹窗没传就不动它，避免"改个名字"把已发布改成草稿）
    let publish_status = match payload.publish_status.as_deref().map(str::trim) {
        Some("") => existing.publish_status.clone(),
        Some(raw) => normalize_publish_status(Some(raw.to_string()))?,
        None => existing.publish_status.clone(),
    };
    // 从草稿改成已发布时补上发布时间；已发布的仍保留首次发布时间
    let published_at = if publish_status == crate::device::schedule::PUBLISHED {
        existing.published_at.clone().or_else(|| Some(now()))
    } else {
        existing.published_at.clone()
    };
    validate_device_park(&state.db, device_id, park_id).await?;
    sqlx::query(
        "UPDATE tasks SET task_name = ?1, task_type = ?2, execute_mode = ?3, end_task = ?4,
            level = ?5, device_id = ?6, park_id = ?7, zone_id = ?8, route_id = ?9,
            plan_start = ?10, plan_end = ?11, schedule_days = ?12, task_status = ?13,
            progress = ?14, dispatch_policy = ?15, description = ?16, updated_at = ?17,
            publish_status = ?19, published_at = ?20, light_night_only = ?21,
            light_fill = ?22, light_led = ?23,
            light_night_start = ?24, light_night_end = ?25,
            locate_retries = ?26, locate_timeout_secs = ?27
         WHERE id = ?18",
    )
    .bind(&task_name)
    .bind(payload.task_type.or(existing.task_type))
    .bind(&execute_mode)
    .bind(&end_task)
    .bind(payload.level.or(existing.level))
    .bind(device_id)
    .bind(park_id)
    .bind(payload.zone_id.or(existing.zone_id))
    .bind(route_id)
    .bind(plan_start)
    .bind(plan_end)
    .bind(schedule_days)
    .bind(status)
    .bind(progress)
    .bind(payload.dispatch_policy.or(existing.dispatch_policy))
    .bind(payload.description.or(existing.description))
    .bind(now())
    .bind(id)
    .bind(&publish_status)
    .bind(&published_at)
    .bind(light_night_only)
    .bind(light_fill)
    .bind(light_led)
    .bind(&light_night_start)
    .bind(&light_night_end)
    .bind(locate_retries)
    .bind(locate_timeout_secs)
    .execute(&state.db)
    .await?;
    record_event(
        &state,
        "updated",
        format!("更新任务：{task_name}"),
        format!(
            "计划 {} - {}",
            payload
                .plan_start
                .as_deref()
                .or(existing.plan_start.as_deref())
                .unwrap_or("—"),
            payload
                .plan_end
                .as_deref()
                .or(existing.plan_end.as_deref())
                .unwrap_or("—")
        ),
        device_id,
        Some(id),
        Some(&claims.username),
    )
    .await?;
    Ok(ApiResponse::ok(fetch_task(&state, id).await?))
}

pub async fn update_task_status(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<TaskStatusRequest>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let existing = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&existing, &claims)?;
    if !crate::core::status::is_valid(&payload.task_status) {
        return Err(AppError::BadRequest("无效的任务状态".to_string()));
    }

    // 「执行中」= 现在就跑：本体从未受理过这条任务时必须走真正的 task_dispatch。
    // 只改状态 + 发 resume 会让客户端在没有执行上下文时假报「执行中」，任务永久卡住。
    // 已受理过的恢复执行不经过 dispatch，这里也做一次执行前自动验收。
    if payload.task_status == crate::core::status::RUNNING && resumable(&existing) {
        auto_verify_before_run(&state, &existing).await;
    }
    if payload.task_status == crate::core::status::RUNNING && !resumable(&existing) {
        // 这条路径是「开始 / 恢复执行」，不是「从断点继续」：断点清掉，从起点重跑。
        // 要续跑走 `POST /tasks/{id}/dispatch` 带 `{ "resume": true }`。
        sqlx::query(
            "UPDATE tasks SET resume_index = NULL, locate_retry_count = 0,
                waypoint_retry_point = NULL, waypoint_retry_count = 0,
                auto_retry_count = 0, auto_retry_at = NULL,
                skipped_waypoints = 0, skipped_waypoint_indexes = NULL
             WHERE id = ?1",
        )
        .bind(id)
        .execute(&state.db)
        .await?;
        let existing = fetch_task(&state, id).await?;
        dispatch_task_or_error(&state, &existing, None, Some(&claims.username)).await?;
        return Ok(ApiResponse::ok(fetch_task(&state, id).await?));
    }

    let progress = payload
        .progress
        .unwrap_or(match payload.task_status.as_str() {
            crate::core::status::DONE => 100,
            crate::core::status::PENDING => 0,
            _ => existing.progress,
        });
    // 拖回「待执行」= 重跑整轮：断点必须清掉，否则自动调度会在无人值守时
    // 从中间接着跑（现场点回待执行的意思是「从头再来一次」）。
    if payload.task_status == crate::core::status::PENDING {
        sqlx::query(
            "UPDATE tasks SET task_status = ?1, progress = ?2, resume_index = NULL,
                locate_retry_count = 0, waypoint_retry_point = NULL, waypoint_retry_count = 0,
                auto_retry_count = 0, auto_retry_at = NULL, skipped_waypoints = 0,
                skipped_waypoint_indexes = NULL, updated_at = ?3
             WHERE id = ?4",
        )
        .bind(&payload.task_status)
        .bind(progress)
        .bind(now())
        .bind(id)
        .execute(&state.db)
        .await?;
    } else {
        sqlx::query(
            "UPDATE tasks SET task_status = ?1, progress = ?2, updated_at = ?3 WHERE id = ?4",
        )
        .bind(&payload.task_status)
        .bind(progress)
        .bind(now())
        .bind(id)
        .execute(&state.db)
        .await?;
    }

    // 暂停 / 恢复 / 取消需要真正通知客户端去驱动本体
    if let Some(action) = control_action(&payload.task_status) {
        push_task_control(&state, &existing, action, payload.reason.as_deref()).await;
    }

    record_event(
        &state,
        "status",
        format!(
            "任务 {} 状态变更为 {}",
            existing.task_code, payload.task_status
        ),
        format!("当前进度 {}%", progress),
        existing.device_id,
        Some(id),
        Some(&claims.username),
    )
    .await?;
    Ok(ApiResponse::ok(fetch_task(&state, id).await?))
}

/// 任务状态 → 客户端控制指令
fn control_action(task_status: &str) -> Option<&'static str> {
    match task_status {
        "已暂停" => Some("pause"),
        crate::core::status::RUNNING => Some("resume"),
        "已完成" | "异常" => Some("cancel"),
        _ => None,
    }
}

/// 通过 WebSocket 把控制指令推给设备；失败只记日志，不阻塞状态变更
async fn push_task_control(state: &AppState, task: &Task, action: &str, reason: Option<&str>) {
    let Some(device_pk) = task.device_id else {
        return;
    };
    let Ok(Some(device_code)) =
        sqlx::query_scalar::<_, String>("SELECT device_id FROM devices WHERE id = ?1")
            .bind(device_pk)
            .fetch_optional(&state.db)
            .await
    else {
        return;
    };

    let control = TaskControlPayload {
        task_id: task.id,
        task_code: task.task_code.clone(),
        action: action.to_string(),
        reason: reason.map(str::to_string),
        // 取消时客户端拿它兜底（本地没有 runner 时唯一的收尾手段），见结构体注释
        robot_task_id: task.robot_task_id.clone(),
    };
    let sent =
        gateway::send_task_control_to_device(&state.device_connections, &device_code, &control)
            .await;
    if sent {
        info!(
            "task control '{}' pushed to device {} for task {}",
            action, device_code, task.task_code
        );
    } else {
        warn!(
            "device {} offline, task control '{}' for {} not delivered",
            device_code, action, task.task_code
        );
    }
}

/// 任务事件流（进度 / 定位异常 / 指令留痕）。
///
/// 定位守卫拒发任务时，可读原因就落在这里；前端任务详情据此告诉运维下一步做什么。
pub async fn list_task_events(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<crate::domain::models::TaskEvent>>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    let events = sqlx::query_as::<_, crate::domain::models::TaskEvent>(
        "SELECT e.id, e.event_type, e.title, e.description, e.actor,
            d.device_id AS device_code, t.task_code, e.created_at
         FROM task_events e
         LEFT JOIN devices d ON d.id = e.device_id
         LEFT JOIN tasks t ON t.id = e.task_id
         WHERE e.task_id = ?1
         ORDER BY e.created_at DESC, e.id DESC LIMIT 40",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(ApiResponse::ok(events))
}

pub async fn delete_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<bool>>, AppError> {
    let task = fetch_task(&state, id).await?;
    super::parks::ensure_owner(&task, &claims)?;
    // 删计划之前先把本体上那条导航任务收掉。
    //
    // 只删库不发取消的话，本体上的任务会一直挂着占住导航能力（`task_state` 非 idle），
    // 之后**每一条**新下发都会被客户端门禁拒成「本体正在执行上一轮任务」——
    // 2026-12-03 现场：`TK-1202-26` 停在 `navigation.paused` 时被删，`TK-1203-30`
    // 连点五次全被拒，还把熔断计数刷满（平台看起来像「计划一直报错」）。
    //
    // 取消只是「尽力送达」：设备离线 / 客户端已经没有本地上下文时它不会生效，
    // 那半边由客户端「孤儿任务定时补发 5002」（`business/client/src/body/orphan.rs`）兜底。
    if task.task_status == crate::core::status::RUNNING || task.task_status == "已暂停" {
        push_task_control(&state, &task, "cancel", Some("计划被删除")).await;
    }
    sqlx::query("DELETE FROM task_events WHERE task_id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    // 排班也引用了这条计划：旧的单值列先断开（`shift_tasks` 关系行由外键级联删）
    sqlx::query("UPDATE shifts SET task_id = NULL WHERE task_id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    let result = sqlx::query("DELETE FROM tasks WHERE id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(ApiResponse::ok(result.rows_affected() > 0))
}

impl super::parks::OwnerCheck for Task {
    fn creator_id(&self) -> Option<i64> {
        self.created_by
    }
}

pub(crate) async fn fetch_task(state: &AppState, id: i64) -> Result<Task, AppError> {
    let sql = format!("{TASK_SELECT} WHERE t.id = ?1");
    let mut task = sqlx::query_as::<_, crate::domain::models::TaskRow>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .map(Task::from)
        .ok_or_else(|| AppError::NotFound("任务不存在".to_string()))?;
    // 路线快照只在这里（单条任务）查：任务列表不分页，把几十 KB 的 `routeData`
    // 塞进每一行会把列表接口撑成几 MB（前端监控 / 详情弹窗打开时会单独取一次详情）。
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT route_snapshot FROM tasks WHERE id = ?1")
            .bind(id)
            .fetch_optional(&state.db)
            .await?;
    task.route_snapshot = raw
        .flatten()
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    Ok(task)
}

async fn record_event(
    state: &AppState,
    event_type: &str,
    title: String,
    description: String,
    device_id: Option<i64>,
    task_id: Option<i64>,
    // 谁做的：登录账号 / `系统` / `中台`；设备上报的事件传 `None`。
    actor: Option<&str>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, actor,
            created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(event_type)
    .bind(title)
    .bind(description)
    .bind(device_id)
    .bind(task_id)
    .bind(actor)
    .bind(now())
    .execute(&state.db)
    .await?;
    Ok(())
}
