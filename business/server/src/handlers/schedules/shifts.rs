//! 排班（计划层）：增删改查、统计、单条复制。

// 同一模块拆出来的几块共用一个词汇表（`STAFF_SELECT` / `ensure_owner` / `AppState` …），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

// ------------------------------------------------------------------ 排班

pub async fn list_shifts(
    State(state): State<AppState>,
    Query(query): Query<ShiftQuery>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<Shift>>>, AppError> {
    let mut builder = QueryBuilder::<sqlx::Sqlite>::new(SHIFT_SELECT);
    builder.push(" WHERE 1 = 1");
    if let Some(from) = query.from.filter(|value| !value.trim().is_empty()) {
        builder.push(" AND s.shift_date >= ").push_bind(from);
    }
    if let Some(to) = query.to.filter(|value| !value.trim().is_empty()) {
        builder.push(" AND s.shift_date <= ").push_bind(to);
    }
    if let Some(status) = query
        .status
        .filter(|value| !value.is_empty() && value != "全部")
    {
        builder.push(" AND s.status = ").push_bind(status);
    }
    if let Some(staff_id) = query.staff_id {
        builder.push(" AND s.staff_id = ").push_bind(staff_id);
    }
    if let Some(park_id) = query.park_id {
        builder.push(" AND s.park_id = ").push_bind(park_id);
    }
    if !claims.is_admin {
        builder.push(" AND s.created_by = ").push_bind(claims.sub);
    }
    builder.push(" ORDER BY s.shift_date ASC, s.id ASC");
    let mut shifts = builder
        .build_query_as::<Shift>()
        .fetch_all(&state.db)
        .await?;
    attach_shift_tasks(&state.db, &mut shifts).await?;
    Ok(ApiResponse::ok(shifts))
}

pub async fn shift_stats(
    State(state): State<AppState>,
    Query(query): Query<ShiftQuery>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    // 借用而不是移动：同一组过滤条件要跑两条 SQL（分组计数 + 去重人数）
    let from = query
        .from
        .as_deref()
        .filter(|value| !value.trim().is_empty());
    let to = query.to.as_deref().filter(|value| !value.trim().is_empty());

    let mut builder =
        QueryBuilder::<sqlx::Sqlite>::new("SELECT status, COUNT(*) FROM shifts WHERE 1 = 1");
    if let Some(from) = from {
        builder.push(" AND shift_date >= ").push_bind(from);
    }
    if let Some(to) = to {
        builder.push(" AND shift_date <= ").push_bind(to);
    }
    if !claims.is_admin {
        builder.push(" AND created_by = ").push_bind(claims.sub);
    }
    builder.push(" GROUP BY status");
    let rows: Vec<(String, i64)> = builder.build_query_as().fetch_all(&state.db).await?;
    let total: i64 = rows.iter().map(|(_, count)| count).sum();

    // 在岗责任人单独统计：按状态分组算出来的是「每组的去重人数」，取最大值会漏人
    let mut owners_builder = QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT COUNT(DISTINCT owner_name) FROM shifts WHERE 1 = 1",
    );
    if let Some(from) = from {
        owners_builder.push(" AND shift_date >= ").push_bind(from);
    }
    if let Some(to) = to {
        owners_builder.push(" AND shift_date <= ").push_bind(to);
    }
    if !claims.is_admin {
        owners_builder
            .push(" AND created_by = ")
            .push_bind(claims.sub);
    }
    let owners: i64 = owners_builder
        .build_query_scalar()
        .fetch_one(&state.db)
        .await?;

    let mut counts = serde_json::Map::new();
    for (status, count) in &rows {
        counts.insert(status.clone(), json!(count));
    }
    let published = counts.get("已发布").and_then(Value::as_i64).unwrap_or(0);
    let pending = counts.get("待确认").and_then(Value::as_i64).unwrap_or(0)
        + counts.get("草案").and_then(Value::as_i64).unwrap_or(0);
    Ok(ApiResponse::ok(json!({
        "total": total,
        "counts": counts,
        "published": published,
        "pending": pending,
        "owners": owners,
    })))
}

pub async fn get_shift(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Shift>>, AppError> {
    let shift = fetch_shift(&state, id).await?;
    ensure_owner(shift.created_by, &claims)?;
    Ok(ApiResponse::ok(shift))
}

pub async fn create_shift(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<ShiftRequest>,
) -> Result<Json<ApiResponse<Shift>>, AppError> {
    // 日期 / 班次 / 责任人都在计划层，缺一个就不该落库（周视图会落在空格里）
    let shift_date = payload
        .shift_date
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::BadRequest("请选择排班日期".to_string()))?
        .to_string();
    let slot = match payload
        .slot
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(slot) => slot.to_string(),
        None => default_slot_name(&state).await?,
    };
    let time_range = slot_time_range(&state, &slot).await?;
    let (staff_id, owner_name) =
        resolve_staff(&state, payload.staff_id, payload.owner_name).await?;
    // 关联计划改为可多选：优先新字段 `taskIds`，没传时兼容旧字段 `taskId`
    let requested_task_ids: Vec<i64> = match payload.task_ids {
        Some(ids) => ids,
        None => payload.task_id.flatten().into_iter().collect(),
    };
    let tasks = resolve_shift_tasks(&state.db, &requested_task_ids).await?;
    let task_id = tasks.first().map(|task| task.task_id);
    let task_name = match tasks.first() {
        Some(task) => task.task_name.clone(),
        None => payload.task_name.clone(),
    };

    ensure_slot_free(&state, &shift_date, &slot, &owner_name, None).await?;

    let mut tx = state.db.begin().await?;
    let next_id = crate::core::ids::next_id_on(&mut tx, "shifts", "shifts").await?;
    let shift_code = format!("SH-{next_id:03}");
    let timestamp = now();
    let result = sqlx::query(
        "INSERT INTO shifts (shift_code, shift_date, slot, time_range, staff_id, owner_name,
            park_id, zone_id, task_id, task_name, status, note, created_at, updated_at, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14)",
    )
    .bind(&shift_code)
    .bind(&shift_date)
    .bind(&slot)
    .bind(&time_range)
    .bind(staff_id)
    .bind(&owner_name)
    .bind(payload.park_id)
    .bind(payload.zone_id)
    .bind(task_id)
    .bind(&task_name)
    .bind(payload.status.unwrap_or_else(|| "草案".to_string()))
    .bind(payload.note)
    .bind(&timestamp)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;
    let shift_id = result.last_insert_rowid();
    replace_shift_tasks(&mut tx, shift_id, &tasks).await?;
    tx.commit().await?;
    Ok(ApiResponse::ok(fetch_shift(&state, shift_id).await?))
}

pub async fn update_shift(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<ShiftRequest>,
) -> Result<Json<ApiResponse<Shift>>, AppError> {
    let existing = fetch_shift(&state, id).await?;
    ensure_owner(existing.created_by, &claims)?;

    let shift_date = payload
        .shift_date
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(existing.shift_date.clone());
    let slot = payload.slot.unwrap_or(existing.slot.clone());
    let time_range = slot_time_range(&state, &slot).await?;
    let (staff_id, owner_name) = if payload.staff_id.is_some() || payload.owner_name.is_some() {
        resolve_staff(&state, payload.staff_id, payload.owner_name).await?
    } else {
        (existing.staff_id, existing.owner_name.clone())
    };
    // 关联计划更新：优先新字段 `taskIds`；否则兼容旧字段 `taskId`；两者都没传 = 保持原样
    let tasks_explicit = payload.task_ids.is_some() || payload.task_id.is_some();
    let requested_task_ids: Vec<i64> = if let Some(ids) = payload.task_ids.clone() {
        ids
    } else if let Some(legacy_task_id) = payload.task_id {
        legacy_task_id.into_iter().collect()
    } else {
        existing.tasks.iter().map(|task| task.task_id).collect()
    };
    let tasks = resolve_shift_tasks(&state.db, &requested_task_ids).await?;
    let task_id = tasks.first().map(|task| task.task_id);
    let task_name = if !tasks.is_empty() {
        tasks[0].task_name.clone()
    } else if tasks_explicit {
        payload.task_name.clone()
    } else {
        existing.task_name.clone()
    };

    ensure_slot_free(&state, &shift_date, &slot, &owner_name, Some(id)).await?;

    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE shifts SET shift_date = ?1, slot = ?2, time_range = ?3, staff_id = ?4,
            owner_name = ?5, park_id = ?6, zone_id = ?7, task_id = ?8, task_name = ?9,
            status = ?10, note = ?11, updated_at = ?12 WHERE id = ?13",
    )
    .bind(&shift_date)
    .bind(&slot)
    .bind(&time_range)
    .bind(staff_id)
    .bind(&owner_name)
    .bind(payload.park_id.or(existing.park_id))
    .bind(payload.zone_id.or(existing.zone_id))
    .bind(task_id)
    .bind(&task_name)
    .bind(payload.status.unwrap_or(existing.status))
    .bind(payload.note.or(existing.note))
    .bind(now())
    .bind(id)
    .execute(&mut *tx)
    .await?;
    replace_shift_tasks(&mut tx, id, &tasks).await?;
    tx.commit().await?;
    Ok(ApiResponse::ok(fetch_shift(&state, id).await?))
}

pub async fn delete_shift(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<bool>>, AppError> {
    let shift = fetch_shift(&state, id).await?;
    ensure_owner(shift.created_by, &claims)?;
    let result = sqlx::query("DELETE FROM shifts WHERE id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(ApiResponse::ok(result.rows_affected() > 0))
}

/// 复制单条排班到另一天 / 另一班次（周视图把卡片拖到目标格子）。
///
/// 与「整段复制」的分工：这条只复制**一条**，用于「周三早班拖到周四」这种手工补排，
/// 不用再打开表单重填一遍。冲突规则与新建完全一致（同人 + 同天 + 同班次只能一条），
/// 撞上直接回带原因的 400，前端原样提示。
pub async fn duplicate_shift(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<ShiftDuplicateRequest>,
) -> Result<Json<ApiResponse<Shift>>, AppError> {
    let source = fetch_shift(&state, id).await?;
    ensure_owner(source.created_by, &claims)?;

    let shift_date = payload.shift_date.trim().to_string();
    let parsed = parse_day(&shift_date, "目标日期")?;
    let shift_date = parsed.format("%Y-%m-%d").to_string();
    let slot = payload
        .slot
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| source.slot.clone());
    let time_range = slot_time_range(&state, &slot).await?;
    if shift_date == source.shift_date && slot == source.slot {
        return Err(AppError::BadRequest(
            "目标就是原排班所在的日期与班次".to_string(),
        ));
    }
    // 同一个人同一天同一班次只能一条：拖重了就直接说清是谁冲突
    ensure_slot_free(&state, &shift_date, &slot, &source.owner_name, None).await?;

    let mut tx = state.db.begin().await?;
    let next_id = crate::core::ids::next_id_on(&mut tx, "shifts", "shifts").await?;
    let timestamp = now();
    let result = sqlx::query(
        "INSERT INTO shifts (shift_code, shift_date, slot, time_range, staff_id, owner_name,
            park_id, zone_id, task_id, task_name, status, note, created_at, updated_at, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14)",
    )
    .bind(format!("SH-{next_id:03}"))
    .bind(&shift_date)
    .bind(&slot)
    .bind(&time_range)
    .bind(source.staff_id)
    .bind(&source.owner_name)
    .bind(source.park_id)
    .bind(source.zone_id)
    .bind(source.task_id)
    .bind(&source.task_name)
    .bind(&source.status)
    .bind(&source.note)
    .bind(&timestamp)
    .bind(claims.sub)
    .execute(&mut *tx)
    .await?;
    let new_id = result.last_insert_rowid();
    replace_shift_tasks(&mut tx, new_id, &source.tasks).await?;
    tx.commit().await?;
    Ok(ApiResponse::ok(fetch_shift(&state, new_id).await?))
}
pub(crate) fn ensure_owner(created_by: Option<i64>, claims: &Claims) -> Result<(), AppError> {
    if claims.is_admin || created_by == Some(claims.sub) {
        return Ok(());
    }
    Err(AppError::NotFound("排班记录不存在".to_string()))
}

/// 校验并解析要关联的巡检计划（去重、保留传入顺序）。
///
/// 计划不存在直接 400，不落非法外键；返回值同时用于 `shift_tasks` 关系表
/// 与 `shifts.task_id / task_name` 的第一条冗余快照。
pub(crate) async fn resolve_shift_tasks(
    db: &SqlitePool,
    task_ids: &[i64],
) -> Result<Vec<ShiftTask>, AppError> {
    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    for task_id in task_ids {
        if !seen.insert(*task_id) {
            continue;
        }
        let name: Option<(String,)> =
            sqlx::query_as("SELECT task_name FROM tasks WHERE id = ?1")
                .bind(task_id)
                .fetch_optional(db)
                .await?;
        let Some((name,)) = name else {
            return Err(AppError::BadRequest(format!(
                "关联的巡检计划 {task_id} 不存在"
            )));
        };
        tasks.push(ShiftTask {
            task_id: *task_id,
            task_name: Some(name),
        });
    }
    Ok(tasks)
}

/// 覆盖写入一条排班关联的计划（先删后插，事务内调用）。
pub(crate) async fn replace_shift_tasks(
    tx: &mut Transaction<'_, Sqlite>,
    shift_id: i64,
    tasks: &[ShiftTask],
) -> Result<(), AppError> {
    sqlx::query("DELETE FROM shift_tasks WHERE shift_id = ?1")
        .bind(shift_id)
        .execute(&mut **tx)
        .await?;
    for task in tasks {
        sqlx::query(
            "INSERT OR IGNORE INTO shift_tasks (shift_id, task_id, task_name)
             VALUES (?1, ?2, ?3)",
        )
        .bind(shift_id)
        .bind(task.task_id)
        .bind(&task.task_name)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// 给列表 / 详情里的排班补上 `tasks`（`shift_tasks` 联表一次查完）。
pub(crate) async fn attach_shift_tasks(
    db: &SqlitePool,
    shifts: &mut [Shift],
) -> Result<(), AppError> {
    if shifts.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = shifts.iter().map(|shift| shift.id).collect();
    let mut builder = QueryBuilder::<Sqlite>::new(
        "SELECT shift_id, task_id, task_name FROM shift_tasks WHERE shift_id IN (",
    );
    {
        let mut separated = builder.separated(", ");
        for id in &ids {
            separated.push_bind(*id);
        }
    }
    builder.push(") ORDER BY shift_id ASC, rowid ASC");
    let rows: Vec<(i64, i64, Option<String>)> =
        builder.build_query_as().fetch_all(db).await?;
    let mut grouped: std::collections::HashMap<i64, Vec<ShiftTask>> =
        std::collections::HashMap::new();
    for (shift_id, task_id, task_name) in rows {
        grouped.entry(shift_id).or_default().push(ShiftTask {
            task_id,
            task_name,
        });
    }
    for shift in shifts.iter_mut() {
        shift.tasks = grouped.remove(&shift.id).unwrap_or_default();
    }
    Ok(())
}

/// 责任人解析：优先 `staffId`（姓名取责任人库），否则按姓名反查 id。
pub(crate) async fn resolve_staff(
    state: &AppState,
    staff_id: Option<i64>,
    owner_name: Option<String>,
) -> Result<(Option<i64>, String), AppError> {
    if let Some(staff_id) = staff_id {
        let row: Option<(Option<String>,)> = sqlx::query_as("SELECT name FROM staff WHERE id = ?1")
            .bind(staff_id)
            .fetch_optional(&state.db)
            .await?;
        let Some((name,)) = row else {
            return Err(AppError::NotFound(format!("责任人 {staff_id} 不存在")));
        };
        let name = match name {
            Some(name) if !name.trim().is_empty() => name,
            _ => owner_name
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| AppError::BadRequest("责任人姓名不能为空".to_string()))?,
        };
        return Ok((Some(staff_id), name));
    }
    let name = owner_name
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::BadRequest("请选择责任人".to_string()))?;
    let matched: Option<i64> = sqlx::query_scalar("SELECT id FROM staff WHERE name = ?1")
        .bind(&name)
        .fetch_optional(&state.db)
        .await?;
    Ok((matched, name))
}

/// 冲突校验：同一责任人、同一天、同一班次只能排一条。
pub(crate) async fn ensure_slot_free(
    state: &AppState,
    shift_date: &str,
    slot: &str,
    owner_name: &str,
    exclude_id: Option<i64>,
) -> Result<(), AppError> {
    let conflict: Option<(String,)> = sqlx::query_as(
        "SELECT shift_code FROM shifts
         WHERE shift_date = ?1 AND slot = ?2 AND owner_name = ?3
           AND (?4 IS NULL OR id <> ?4)",
    )
    .bind(shift_date)
    .bind(slot)
    .bind(owner_name)
    .bind(exclude_id)
    .fetch_optional(&state.db)
    .await?;
    if let Some((code,)) = conflict {
        return Err(AppError::BadRequest(format!(
            "冲突：{owner_name} 在 {shift_date} {slot} 已有排班（{code}）"
        )));
    }
    Ok(())
}
pub(crate) async fn fetch_shift(state: &AppState, id: i64) -> Result<Shift, AppError> {
    let sql = format!("{SHIFT_SELECT} WHERE s.id = ?1");
    let mut shift = sqlx::query_as::<_, Shift>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("排班记录不存在".to_string()))?;
    attach_shift_tasks(&state.db, std::slice::from_mut(&mut shift)).await?;
    Ok(shift)
}
