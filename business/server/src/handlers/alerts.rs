use crate::app::AppState;
use crate::core::auth::Claims;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use crate::domain::models::{Alert, AlertQuery, AlertRequest, Paged};
use axum::Extension;
use axum::Json;
use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use sqlx::QueryBuilder;

/// 告警列表缺省每页条数（前端告警中心默认也是这个值）
pub const DEFAULT_PAGE_SIZE: i64 = 20;

/// 每页条数上限：允许现场一次导出更多，但不允许「一把梭」把整张表拉进浏览器
pub const MAX_PAGE_SIZE: i64 = 200;

const ALERT_SELECT: &str = "SELECT a.id, a.alert_code, a.level, a.content, a.device_id,
    d.device_id AS device_code, a.park_id, p.park_name, a.status, a.occurred_at, a.handled_at,
    a.created_at, a.staff_id, a.assignee, a.work_order_id, w.order_code AS work_order_code,
    a.assignee_note
    FROM alerts a
    LEFT JOIN devices d ON d.id = a.device_id
    LEFT JOIN parks p ON p.id = a.park_id
    LEFT JOIN work_orders w ON w.id = a.work_order_id";

/// 列表 / 计数两条 SQL 共用同一份过滤条件（条件只引用 `alerts a` 的列，
/// 所以计数用 `FROM alerts a` 不带 JOIN 也能对得上）。
fn push_filters<'a>(builder: &mut QueryBuilder<'a, sqlx::Sqlite>, query: &AlertQuery) {
    builder.push(" WHERE 1 = 1");
    if let Some(status) = query
        .status
        .as_deref()
        .filter(|value| !value.is_empty() && *value != "全部")
    {
        builder
            .push(" AND a.status = ")
            .push_bind(status.to_string());
    }
    if let Some(level) = query
        .level
        .as_deref()
        .filter(|value| !value.is_empty() && *value != "全部")
    {
        builder.push(" AND a.level = ").push_bind(level.to_string());
    }
    if let Some(park_id) = query.park_id {
        builder.push(" AND a.park_id = ").push_bind(park_id);
    }
}

pub async fn list_alerts(
    State(state): State<AppState>,
    Query(query): Query<AlertQuery>,
) -> Result<Json<ApiResponse<Paged<Alert>>>, AppError> {
    // 分页只在这一个地方收口：告警表随时间只增不减（AI 每轮巡检都可能新增），
    // 一次全量查询会把几千条塞给告警中心，页面渲染和接口耗时都会跟着线性涨。
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);

    let mut count = QueryBuilder::<sqlx::Sqlite>::new("SELECT COUNT(*) FROM alerts a");
    push_filters(&mut count, &query);
    let total: i64 = count.build_query_scalar().fetch_one(&state.db).await?;

    let mut builder = QueryBuilder::<sqlx::Sqlite>::new(ALERT_SELECT);
    push_filters(&mut builder, &query);
    builder
        .push(" ORDER BY a.occurred_at DESC, a.id DESC LIMIT ")
        .push_bind(page_size)
        .push(" OFFSET ")
        .push_bind((page - 1) * page_size);
    let alerts = builder
        .build_query_as::<Alert>()
        .fetch_all(&state.db)
        .await?;

    Ok(ApiResponse::ok(Paged {
        items: alerts,
        total,
        page,
        page_size,
    }))
}

pub async fn alert_stats(
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, COUNT(*) FROM alerts GROUP BY status")
            .fetch_all(&state.db)
            .await?;
    let total: i64 = rows.iter().map(|(_, count)| count).sum();
    let mut counts = serde_json::Map::new();
    for (status, count) in rows {
        counts.insert(status, json!(count));
    }
    Ok(ApiResponse::ok(json!({
        "total": total,
        "counts": counts,
        "pending": counts.get("未处理").and_then(Value::as_i64).unwrap_or_default(),
    })))
}

pub async fn get_alert(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<Alert>>, AppError> {
    Ok(ApiResponse::ok(fetch_alert(&state, id).await?))
}

pub async fn create_alert(
    State(state): State<AppState>,
    Json(payload): Json<AlertRequest>,
) -> Result<Json<ApiResponse<Alert>>, AppError> {
    if payload.content.trim().is_empty() {
        return Err(AppError::BadRequest("告警内容不能为空".to_string()));
    }
    let next_id = crate::core::ids::next_id(&state.db, "alerts", "alerts").await?;
    let alert_code = payload
        .alert_code
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("AL-{next_id:03}"));
    let occurred_at = payload.occurred_at.unwrap_or_else(now);
    let status = payload.status.unwrap_or_else(|| "未处理".to_string());
    let result = sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status,
            occurred_at, handled_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&alert_code)
    .bind(payload.level)
    .bind(payload.content.trim())
    .bind(payload.device_id)
    .bind(payload.park_id)
    .bind(&status)
    .bind(&occurred_at)
    .bind(if status == "已处理" {
        Some(now())
    } else {
        None
    })
    .bind(now())
    .execute(&state.db)
    .await?;
    // 手动新建的告警**默认只落库**：现行口径（`alert_only_in_task`）只有「执行计划期间」
    // 的告警才会自动建单 + 推企业微信（判据见 `alert_flow::in_task_execution`）。
    // 想当着群里报一句的场合，请先把对应任务置为执行中，或在设置页关掉那个开关。
    crate::alert::notify::alert_created(&state.notify(), &alert_code).await;
    Ok(ApiResponse::ok(
        fetch_alert(&state, result.last_insert_rowid()).await?,
    ))
}

pub async fn update_alert(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(payload): Json<AlertRequest>,
) -> Result<Json<ApiResponse<Alert>>, AppError> {
    let existing = fetch_alert(&state, id).await?;
    let status = payload.status.unwrap_or(existing.status);
    sqlx::query(
        "UPDATE alerts SET level = ?1, content = ?2, device_id = ?3, park_id = ?4,
            status = ?5, occurred_at = ?6, handled_at = ?7 WHERE id = ?8",
    )
    .bind(payload.level)
    .bind(if payload.content.trim().is_empty() {
        existing.content
    } else {
        payload.content.trim().to_string()
    })
    .bind(payload.device_id.or(existing.device_id))
    .bind(payload.park_id.or(existing.park_id))
    .bind(&status)
    .bind(payload.occurred_at.unwrap_or(existing.occurred_at))
    .bind(if status == "已处理" {
        existing.handled_at.or_else(|| Some(now()))
    } else {
        None
    })
    .bind(id)
    .execute(&state.db)
    .await?;
    Ok(ApiResponse::ok(fetch_alert(&state, id).await?))
}

pub async fn handle_alert(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Alert>>, AppError> {
    let alert = fetch_alert(&state, id).await?;
    let timestamp = now();
    sqlx::query("UPDATE alerts SET status = '已处理', handled_at = ?1 WHERE id = ?2")
        .bind(&timestamp)
        .bind(id)
        .execute(&state.db)
        .await?;
    // 业务人员点「已处理」后不是直接关工单：关联工单推进到「待验收」，
    // 由计划页「验收」/ 计划执行前检查确认所有告警都已处理才标「已完成」。
    crate::handlers::workorders::promote_order_after_alert_handled(&state.db, id, &claims.username)
        .await?;
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('alert', ?1, ?2, ?3, NULL, ?4)",
    )
    .bind(format!("{} 已标记为处理完成", alert.alert_code))
    .bind(&alert.content)
    .bind(alert.device_id)
    .bind(&timestamp)
    .execute(&state.db)
    .await?;
    Ok(ApiResponse::ok(fetch_alert(&state, id).await?))
}

pub async fn handle_all_alerts(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<i64>>, AppError> {
    let timestamp = now();
    let result = sqlx::query(
        "UPDATE alerts SET status = '已处理', handled_at = ?1 WHERE status <> '已处理'",
    )
    .bind(&timestamp)
    .execute(&state.db)
    .await?;
    // 批量标记后同步把「关联告警都处理完」的在办工单推进「待验收」
    crate::handlers::workorders::promote_ready_orders(&state.db, &claims.username).await?;
    Ok(ApiResponse::ok(result.rows_affected() as i64))
}

pub async fn delete_alert(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<bool>>, AppError> {
    // 告警与工单是双向引用（`work_orders.alert_id` ← 转单/自动派单，
    // `alerts.work_order_id` → 自动派单）。直接删会撞 FOREIGN KEY，
    // 所以先把指着本告警的工单解除引用 —— 工单本身保留，`source_ref` 里还有 AL 编号。
    // 证据图文件要先记下来：告警行删掉后 `alert_evidence` 由外键一并 cascade
    let evidence_files: Vec<String> =
        sqlx::query_scalar("SELECT file_path FROM alert_evidence WHERE alert_id = ?1")
            .bind(id)
            .fetch_all(&state.db)
            .await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE work_orders SET alert_id = NULL WHERE alert_id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let result = sqlx::query("DELETE FROM alerts WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if result.rows_affected() > 0 {
        crate::alert::evidence::remove_files(&state.config.alert_evidence_dir, &evidence_files)
            .await;
    }
    Ok(ApiResponse::ok(result.rows_affected() > 0))
}

async fn fetch_alert(state: &AppState, id: i64) -> Result<Alert, AppError> {
    let sql = format!("{ALERT_SELECT} WHERE a.id = ?1");
    sqlx::query_as::<_, Alert>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("告警不存在".to_string()))
}
