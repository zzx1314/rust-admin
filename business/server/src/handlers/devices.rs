use crate::app::AppState;
use crate::core::auth::{self, Claims};
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use crate::device::gateway;
use crate::device::zentai;
use crate::domain::models::{
    BindParkRequest, CommandRequest, Device, DeviceQuery, DeviceRequest, LocateRequest,
};
use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, SqlitePool};
use std::time::Duration;
use tracing::info;

pub(crate) const DEVICE_SELECT: &str = "SELECT d.id, d.device_id, d.model, d.park_id, p.park_name,
    d.zone_id, z.zone_name, d.status, d.battery, d.signal, d.signal_source, d.temperature,
    d.runtime_seconds / 60 AS runtime_minutes,
    d.odometer, d.position, d.heading, d.current_task_name, d.last_heartbeat, d.firmware, d.device_ip,
    d.teleop_holder, d.teleop_at, COALESCE(d.teleop_force, 0) AS teleop_force,
    COALESCE(d.body_online, 0) AS body_online, d.run_mode,
    COALESCE(d.charging, 0) AS charging, d.robot_mode,
    COALESCE(d.loc_status, 255) AS loc_status, d.active_map_id, d.map_version_id,
    COALESCE(d.ctrl_source, 0) AS ctrl_source, d.ctrl_owner,
    COALESCE(d.ctrl_preempt, 0) AS ctrl_preempt, d.motion_status,
    d.estop_software, d.sdk_node_available,
    d.created_at, d.updated_at
    FROM devices d
    LEFT JOIN parks p ON p.id = d.park_id
    LEFT JOIN zones z ON z.id = d.zone_id";

/// 未绑定园区的设备状态：新注册 / 解绑后的默认状态，不参与任务下发。
pub const DEVICE_STATUS_UNBOUND: &str = "待绑定";

/// 新建设备时的默认状态：有园区视为在线待命，无园区则为待绑定。
fn default_status(park_id: Option<i64>) -> String {
    if park_id.is_some() {
        "在线待命".to_string()
    } else {
        DEVICE_STATUS_UNBOUND.to_string()
    }
}

/// 校验园区存在，且（可选）区域属于该园区。
async fn validate_park_zone(
    db: &SqlitePool,
    park_id: Option<i64>,
    zone_id: Option<i64>,
) -> Result<(), AppError> {
    let Some(park_id) = park_id else {
        if zone_id.is_some() {
            return Err(AppError::BadRequest("绑定区域前请先选择园区".to_string()));
        }
        return Ok(());
    };
    let park_name: Option<String> = sqlx::query_scalar("SELECT park_name FROM parks WHERE id = ?1")
        .bind(park_id)
        .fetch_optional(db)
        .await?;
    if park_name.is_none() {
        return Err(AppError::NotFound(format!("园区 {park_id} 不存在")));
    }
    if let Some(zone_id) = zone_id {
        let belongs: Option<i64> =
            sqlx::query_scalar("SELECT id FROM zones WHERE id = ?1 AND park_id = ?2")
                .bind(zone_id)
                .bind(park_id)
                .fetch_optional(db)
                .await?;
        if belongs.is_none() {
            return Err(AppError::BadRequest(format!(
                "区域 {zone_id} 不属于园区 {park_id}"
            )));
        }
    }
    Ok(())
}

/// 校验设备选用地图：必须是该园区可用的地图（园区绑定集合 ∪ 园区基线 ∪ 主归属）。
///
/// `None` = 跟随园区默认基线；选择地图前必须先选园区。
async fn validate_device_map(
    db: &SqlitePool,
    park_id: Option<i64>,
    raw: Option<&str>,
) -> Result<Option<String>, AppError> {
    let Some(map_id) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let Some(park_id) = park_id else {
        return Err(AppError::BadRequest(
            "选择设备地图前请先选择园区".to_string(),
        ));
    };
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM map_versions WHERE id = ?1 LIMIT 1")
            .bind(map_id)
            .fetch_optional(db)
            .await?;
    let Some(status) = status else {
        return Err(AppError::BadRequest(format!("地图 {map_id} 不存在")));
    };
    if status == "已归档" {
        return Err(AppError::BadRequest(format!(
            "地图 {map_id} 已归档，不能作为设备地图"
        )));
    }
    if !crate::maps::park_has_map(db, park_id, map_id).await? {
        return Err(AppError::BadRequest(format!(
            "地图 {map_id} 不属于园区 {park_id}，请先在园区里绑定这张地图"
        )));
    }
    Ok(Some(map_id.to_string()))
}

pub async fn list_devices(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Query(query): Query<DeviceQuery>,
) -> Result<Json<ApiResponse<Vec<Device>>>, AppError> {
    let allowed = auth::allowed_device_codes(&state, &claims).await?;
    if matches!(&allowed, Some(codes) if codes.is_empty()) {
        return Ok(ApiResponse::ok(Vec::new()));
    }
    let mut builder = QueryBuilder::<sqlx::Sqlite>::new(DEVICE_SELECT);
    builder.push(" WHERE 1 = 1");
    if let Some(q) = query.q.filter(|value| !value.trim().is_empty()) {
        let keyword = format!("%{}%", q.trim());
        builder
            .push(" AND (d.device_id LIKE ")
            .push_bind(keyword.clone())
            .push(" OR d.model LIKE ")
            .push_bind(keyword.clone())
            .push(" OR p.park_name LIKE ")
            .push_bind(keyword.clone())
            .push(" OR z.zone_name LIKE ")
            .push_bind(keyword.clone())
            .push(" OR d.current_task_name LIKE ")
            .push_bind(keyword)
            .push(")");
    }
    if let Some(park_id) = query.park_id {
        builder.push(" AND d.park_id = ").push_bind(park_id);
    }
    if let Some(status) = query
        .status
        .filter(|value| !value.is_empty() && value != "全部")
    {
        if status == "在线" {
            builder.push(" AND d.status IN ('执行任务', '在线待命')");
        } else {
            builder.push(" AND d.status = ").push_bind(status);
        }
    }
    if let Some(codes) = &allowed {
        builder.push(" AND d.device_id IN (");
        for (index, code) in codes.iter().enumerate() {
            if index > 0 {
                builder.push(", ");
            }
            builder.push_bind(code.clone());
        }
        builder.push(")");
    }
    builder.push(" ORDER BY d.id ASC");
    let devices = builder
        .build_query_as::<Device>()
        .fetch_all(&state.db)
        .await?;
    Ok(ApiResponse::ok(devices))
}

pub async fn device_stats(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let allowed = auth::allowed_device_codes(&state, &claims).await?;
    if matches!(&allowed, Some(codes) if codes.is_empty()) {
        return Ok(ApiResponse::ok(json!({
            "total": 0,
            "online": 0,
            "unbound": 0,
            "counts": {},
        })));
    }

    let mut builder =
        QueryBuilder::<sqlx::Sqlite>::new("SELECT status, COUNT(*) FROM devices WHERE 1 = 1");
    if let Some(codes) = &allowed {
        builder.push(" AND device_id IN (");
        for (index, code) in codes.iter().enumerate() {
            if index > 0 {
                builder.push(", ");
            }
            builder.push_bind(code.clone());
        }
        builder.push(")");
    }
    builder.push(" GROUP BY status");
    let rows: Vec<(String, i64)> = builder
        .build_query_as::<(String, i64)>()
        .fetch_all(&state.db)
        .await?;
    let total: i64 = rows.iter().map(|(_, count)| count).sum();
    let mut unbound_builder =
        QueryBuilder::<sqlx::Sqlite>::new("SELECT COUNT(*) FROM devices WHERE park_id IS NULL");
    if let Some(codes) = &allowed {
        unbound_builder.push(" AND device_id IN (");
        for (index, code) in codes.iter().enumerate() {
            if index > 0 {
                unbound_builder.push(", ");
            }
            unbound_builder.push_bind(code.clone());
        }
        unbound_builder.push(")");
    }
    let unbound: i64 = unbound_builder
        .build_query_scalar()
        .fetch_one(&state.db)
        .await?;
    let mut counts = serde_json::Map::new();
    let mut online = 0;
    for (status, count) in rows {
        if status == "执行任务" || status == "在线待命" {
            online += count;
        }
        counts.insert(status, json!(count));
    }
    Ok(ApiResponse::ok(json!({
        "total": total,
        "online": online,
        "unbound": unbound,
        "counts": counts,
    })))
}

pub async fn get_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<Device>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    Ok(ApiResponse::ok(device))
}

/// 本体规划路径查询参数
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyPathQuery {
    /// 当前任务号：对不上就返回空（防止把上一轮巡检的路径画在新任务的地图上）
    task_code: Option<String>,
}

/// 本体**自己**规划的路径（`1405` 局部 / `1407` 全局）+ 执行期位姿。
///
/// 任务监控地图上那条「本体打算怎么走」的线：我们下发的航点只是计划，
/// 真正绕开墙 / 走廊里的障碍之后的路径只有本体的规划器知道。数据来自设备客户端
/// 1Hz 推上来的 `path` / `body_pose` 消息（见 `device::body_path`），
/// **进程内缓存、不落库**，任务终态 / 设备离线即清。
///
/// 永远返回一个对象：拿不到路径时 `global` / `local` 是空数组，前端不用判 null。
pub async fn device_body_path(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
    Query(query): Query<BodyPathQuery>,
) -> Result<Json<ApiResponse<crate::device::body_path::BodyPathView>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    Ok(ApiResponse::ok(
        state
            .caches
            .body_path
            .snapshot(&device.device_id, query.task_code.as_deref()),
    ))
}

pub async fn create_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<DeviceRequest>,
) -> Result<Json<ApiResponse<Device>>, AppError> {
    if payload.device_id.trim().is_empty() {
        return Err(AppError::BadRequest("设备编号不能为空".to_string()));
    }
    let exists: Option<(i64,)> = sqlx::query_as("SELECT id FROM devices WHERE device_id = ?1")
        .bind(payload.device_id.trim())
        .fetch_optional(&state.db)
        .await?;
    if exists.is_some() {
        return Err(AppError::BadRequest("设备编号已存在".to_string()));
    }
    let timestamp = now();
    let park_id = payload.park_id;
    let zone_id = payload.zone_id;
    validate_park_zone(&state.db, park_id, zone_id).await?;
    let requested_map = payload.map_version_id.and_then(|value| value);
    let map_version_id = validate_device_map(&state.db, park_id, requested_map.as_deref()).await?;
    let status = payload.status.unwrap_or_else(|| default_status(park_id));
    let result = sqlx::query(
        "INSERT INTO devices (device_id, model, park_id, zone_id, status, battery,
            temperature, runtime_minutes, odometer, position, current_task_name, last_heartbeat,
            firmware, device_ip, created_at, updated_at, map_version_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
    )
    .bind(payload.device_id.trim())
    .bind(payload.model)
    .bind(park_id)
    .bind(zone_id)
    .bind(status)
    .bind(payload.battery.unwrap_or(100))
    .bind(payload.temperature.unwrap_or(32.0))
    .bind(payload.runtime_minutes.unwrap_or(0))
    .bind(payload.odometer.unwrap_or(0.0))
    .bind(payload.position)
    .bind(payload.current_task_name.unwrap_or_else(|| "—".to_string()))
    .bind(payload.last_heartbeat.unwrap_or_else(now))
    .bind(payload.firmware.unwrap_or_else(|| "v2.6.1".to_string()))
    .bind(payload.device_ip)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(&map_version_id)
    .execute(&state.db)
    .await?;
    let new_id = result.last_insert_rowid();
    // 运行时长以 `runtime_seconds` + `runtime_day` 为准（旧 `runtime_minutes` 列只为兼容保留）
    let minutes = payload.runtime_minutes.unwrap_or(0);
    let _ = sqlx::query("UPDATE devices SET runtime_seconds = ?1, runtime_day = ?2 WHERE id = ?3")
        .bind(minutes * 60)
        .bind(crate::core::db::today())
        .bind(new_id)
        .execute(&state.db)
        .await;
    let device = fetch_device(&state, new_id).await?;
    sync_device_to_zentai(&state, &device, &claims).await;
    Ok(ApiResponse::ok(device))
}

pub async fn update_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
    Json(payload): Json<DeviceRequest>,
) -> Result<Json<ApiResponse<Device>>, AppError> {
    let existing = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &existing.device_id).await?;
    // 园区 / 区域：换了园区且未显式指定区域时自动清空区域，避免跨园区脏数据
    let park_changed = payload.park_id.is_some() && payload.park_id != existing.park_id;
    let park_id = payload.park_id.or(existing.park_id);
    let zone_id = match payload.zone_id {
        Some(zone_id) => Some(zone_id),
        None if park_changed => None,
        None => existing.zone_id,
    };
    validate_park_zone(&state.db, park_id, zone_id).await?;
    // 设备选用地图：显式传了（含 null）就校验 / 更新；没带且换了园区就清回跟随新园区默认
    let map_version_id = match payload.map_version_id {
        Some(value) => validate_device_map(&state.db, park_id, value.as_deref()).await?,
        None if park_changed => None,
        None => existing.map_version_id.clone(),
    };
    // 已绑定园区但仍是待绑定的设备，保存后恢复正常在线待命
    let status = payload.status.unwrap_or_else(|| {
        if park_id.is_some() && existing.status == DEVICE_STATUS_UNBOUND {
            "在线待命".to_string()
        } else {
            existing.status.clone()
        }
    });
    sqlx::query(
        "UPDATE devices SET device_id = ?1, model = ?2, park_id = ?3, zone_id = ?4,
            status = ?5, battery = ?6, temperature = ?7, runtime_minutes = ?8,
            odometer = ?9, position = ?10, current_task_name = ?11, last_heartbeat = ?12,
            firmware = ?13, device_ip = ?14, updated_at = ?15, active_map_id = ?16,
            map_version_id = ?17
         WHERE id = ?18",
    )
    .bind(if payload.device_id.trim().is_empty() {
        existing.device_id
    } else {
        payload.device_id.trim().to_string()
    })
    .bind(payload.model.or(existing.model))
    .bind(park_id)
    .bind(zone_id)
    .bind(status)
    .bind(payload.battery.unwrap_or(existing.battery))
    .bind(payload.temperature.unwrap_or(existing.temperature))
    .bind(payload.runtime_minutes.unwrap_or(existing.runtime_minutes))
    .bind(payload.odometer.unwrap_or(existing.odometer))
    .bind(payload.position.or(existing.position))
    .bind(payload.current_task_name.or(existing.current_task_name))
    .bind(payload.last_heartbeat.or(existing.last_heartbeat))
    .bind(payload.firmware.or(existing.firmware))
    .bind(payload.device_ip.or(existing.device_ip))
    .bind(now())
    // 换园区时清掉旧园区的地图台账：它只在客户端确认载图成功后才被覆写，留着就会
    // 被 `register_ack` / 「重新定位」当成设备该载的图（2026-12-20 现场自锁循环）
    .bind(if park_changed {
        None
    } else {
        existing.active_map_id
    })
    .bind(&map_version_id)
    .bind(id)
    .execute(&state.db)
    .await?;
    // 手工设置运行时长 / 里程时同步权威列（时间按今天起算、里程由用户直接给公里数，
    // 清掉旧的本体米读数基准，避免下一次心跳的增量被当成从旧基准跳变）
    if let Some(minutes) = payload.runtime_minutes {
        let _ =
            sqlx::query("UPDATE devices SET runtime_seconds = ?1, runtime_day = ?2 WHERE id = ?3")
                .bind(minutes * 60)
                .bind(crate::core::db::today())
                .bind(id)
                .execute(&state.db)
                .await;
    }
    if payload.odometer.is_some() {
        let _ = sqlx::query("UPDATE devices SET odometer_raw = NULL WHERE id = ?1")
            .bind(id)
            .execute(&state.db)
            .await;
    }
    let device = fetch_device(&state, id).await?;
    // 地图（或园区，覆盖人工选图 / 清空回默认）变了：重新触发载图 + 重定位。
    // 选中的图会先落库：设备离线也不丢目标，下次注册 / 看门狗会按它载图。
    let map_changed = park_changed || existing.map_version_id != map_version_id;
    if map_changed {
        let mut target = map_version_id.clone();
        if target.is_none()
            && let Some(pid) = park_id
        {
            target = crate::maps::park_baseline_maps(&state.db, pid)
                .await
                .ok()
                .and_then(|maps| maps.into_iter().next());
        }
        if target.is_none() {
            target = device.active_map_id.clone();
        }
        if let Some(target) = target {
            match push_relocalize(&state, &device, &target, None, Some(&claims.username)).await {
                Ok(result) => {
                    if result.get("wsDelivered").and_then(Value::as_bool) == Some(false) {
                        tracing::warn!(
                            "设备 {} 地图已改为 {target}，但设备未在线，载图与重定位未送达",
                            device.device_id
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        "设备 {} 地图已改为 {target}，触发载图与重定位失败: {error:?}",
                        device.device_id
                    );
                }
            }
        }
    }
    sync_device_to_zentai(&state, &device, &claims).await;
    Ok(ApiResponse::ok(device))
}

/// `POST /api/devices/{id}/bind` — 手动把设备绑定到园区（可同时指定区域）。
pub async fn bind_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
    Json(payload): Json<BindParkRequest>,
) -> Result<Json<ApiResponse<Device>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    validate_park_zone(&state.db, Some(payload.park_id), payload.zone_id).await?;
    let (park_code, park_name): (String, String) =
        sqlx::query_as("SELECT park_code, park_name FROM parks WHERE id = ?1")
            .bind(payload.park_id)
            .fetch_one(&state.db)
            .await?;
    let timestamp = now();
    // 只把「待绑定」推进为在线待命，已在线 / 充电 / 执行中的状态保持不变
    let status = if device.status == DEVICE_STATUS_UNBOUND {
        "在线待命".to_string()
    } else {
        device.status.clone()
    };
    let same_park = device.park_id == Some(payload.park_id);
    sqlx::query(
        "UPDATE devices SET park_id = ?1, zone_id = ?2, status = ?3, updated_at = ?4,
            map_version_id = ?6, active_map_id = ?7 WHERE id = ?5",
    )
    .bind(payload.park_id)
    .bind(payload.zone_id)
    .bind(&status)
    .bind(&timestamp)
    .bind(id)
    .bind(if same_park {
        device.map_version_id.clone()
    } else {
        None
    })
    .bind(if same_park {
        device.active_map_id.clone()
    } else {
        None
    })
    .execute(&state.db)
    .await?;
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('binding', ?1, ?2, ?3, NULL, ?4)",
    )
    .bind(format!(
        "设备 {} 已绑定园区：{}",
        device.device_id, park_name
    ))
    .bind(format!("绑定前状态：{}；绑定后：{}", device.status, status))
    .bind(id)
    .bind(&timestamp)
    .execute(&state.db)
    .await?;
    let device = fetch_device(&state, id).await?;
    // 换了园区（含首次绑定）：旧园区的图不再适用，按新园区默认基线重新载图 + 重定位。
    // 与「编辑设备改园区」同口径：离线只记日志，不清空已保存的绑定。
    if !same_park
        && let Some(target) = crate::maps::park_baseline_maps(&state.db, payload.park_id)
            .await
            .ok()
            .and_then(|maps| maps.into_iter().next())
    {
        match push_relocalize(&state, &device, &target, None, Some(&claims.username)).await {
            Ok(result) => {
                if result.get("wsDelivered").and_then(Value::as_bool) == Some(false) {
                    tracing::warn!(
                        "设备 {} 已切换到园区 {}，但设备未在线，载图与重定位未送达（目标图 {target}）",
                        device.device_id,
                        payload.park_id
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    "设备 {} 已切换到园区 {}，触发载图与重定位失败（目标图 {target}）: {error:?}",
                    device.device_id,
                    payload.park_id
                );
            }
        }
    }
    // 绑定后通知在线设备（建图回传归属），并补发该园区的待执行任务
    gateway::notify_park_binding(
        &state.device_connections,
        &device.device_id,
        Some(payload.park_id),
        Some(&park_code),
        Some(&park_name),
    )
    .await;
    gateway::dispatch_pending_for_device(
        &state.config,
        &state.db,
        &state.device_connections,
        &device.device_id,
    )
    .await;
    sync_device_to_zentai(&state, &device, &claims).await;
    Ok(ApiResponse::ok(device))
}

/// `DELETE /api/devices/{id}/bind` — 解除园区绑定，设备回到「待绑定」。
pub async fn unbind_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<Device>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    if device.park_id.is_none() {
        return Ok(ApiResponse::ok(device));
    }
    let timestamp = now();
    let status = if device.status == "离线" {
        "离线".to_string()
    } else {
        DEVICE_STATUS_UNBOUND.to_string()
    };
    sqlx::query(
        "UPDATE devices SET park_id = NULL, zone_id = NULL, status = ?1, updated_at = ?2,
            map_version_id = NULL, active_map_id = NULL
         WHERE id = ?3",
    )
    .bind(&status)
    .bind(&timestamp)
    .bind(id)
    .execute(&state.db)
    .await?;
    // 未开始执行的任务不能再留在未绑定设备上
    sqlx::query(
        "UPDATE tasks SET device_id = NULL WHERE device_id = ?1 AND task_status = '待执行'",
    )
    .bind(id)
    .execute(&state.db)
    .await?;
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('binding', ?1, ?2, ?3, NULL, ?4)",
    )
    .bind(format!("设备 {} 已解除园区绑定", device.device_id))
    .bind(format!(
        "原园区：{}",
        device.park_name.unwrap_or_else(|| "—".to_string())
    ))
    .bind(id)
    .bind(&timestamp)
    .execute(&state.db)
    .await?;
    // 通知在线设备：已解绑，建图不再自动回传
    gateway::notify_park_binding(
        &state.device_connections,
        &device.device_id,
        None,
        None,
        None,
    )
    .await;
    let device = fetch_device(&state, id).await?;
    sync_device_to_zentai(&state, &device, &claims).await;
    Ok(ApiResponse::ok(device))
}

pub async fn delete_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<bool>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    sqlx::query("UPDATE tasks SET device_id = NULL WHERE device_id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    let result = sqlx::query("DELETE FROM devices WHERE id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    if state.config.zentai_ready()
        && let Err(error) = zentai::delete_device(&state.config, &device.device_id).await
    {
        tracing::warn!("删除中台设备 {} 失败: {error}", device.device_id);
    }
    Ok(ApiResponse::ok(result.rows_affected() > 0))
}

/// 设备「刷新状态」：探活，而不是伪造心跳。
///
/// 以前这个接口把所有非离线设备的 `last_heartbeat` 直接刷成当前时间，
/// 页面一看全是「刚刚上报」，和设备是否真的在连毫无关系。
/// 现在改成查连接池：有活跃 WebSocket 的保持不动并计数，没有的直接置离线。
pub async fn refresh_devices(
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<i64>>, AppError> {
    let timestamp = now();
    let connected: Vec<String> = state
        .device_connections
        .read()
        .await
        .keys()
        .cloned()
        .collect();
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, device_id FROM devices WHERE status <> '离线'")
            .fetch_all(&state.db)
            .await?;

    let mut alive = 0_i64;
    for (id, code) in rows {
        if connected.iter().any(|item| item == &code) {
            alive += 1;
            continue;
        }
        let changed = sqlx::query(
            "UPDATE devices SET status = '离线', body_online = 0,
                teleop_holder = NULL, teleop_at = NULL, teleop_force = 0,
                updated_at = ?1 WHERE id = ?2",
        )
        .bind(&timestamp)
        .bind(id)
        .execute(&state.db)
        .await
        .map(|result| result.rows_affected() > 0)
        .unwrap_or(false);
        if changed {
            zentai::try_sync_device_by_code(&state.config, &state.db, &code).await;
        }
    }

    Ok(ApiResponse::ok(alive))
}

pub async fn send_command(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
    Json(payload): Json<CommandRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    // 「重启算法服务」要等设备的真实回执（ssh 退出码 / 输出），不像其它指令只回
    // 「已下发」。它也不该过本体健康门禁——本体正是不健康才点它。
    if payload.command == "重启算法服务" {
        return restart_body_service(&state, &device, payload.params, &claims.username).await;
    }
    let result = push_command(
        &state,
        &device,
        &payload.command,
        None,
        Some(&claims.username),
    )
    .await?;
    Ok(ApiResponse::ok(result))
}

/// 等设备回报「重启算法服务」结果的上限。
///
/// 客户端 ssh 自己最多等 45s（`body_restart::RESTART_TIMEOUT`），这里多留 15s
/// 给 4G / WS 抖动；浏览器侧用 90s 超时（`ops.ts::restartBodyService`）。
const RESTART_BODY_RESULT_TIMEOUT: Duration = Duration::from_secs(60);

/// 「重启算法服务」的请求号（与「接管」同一套 `command_results` 等待表）
static RESTART_BODY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn restart_body_request_id(device_code: &str) -> String {
    format!(
        "body-restart-{device_code}-{}-{}",
        chrono::Local::now().timestamp_millis(),
        RESTART_BODY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// 平台「重启算法服务」：在运控机 `.1` 上 `robot-launch restart dog_task`。
///
/// 这是「强制接管也拿不回控制权」时的最后一步（`ctrl_source=3` + `13897 capability
/// busy` = 本体里残留任务 / `dog_task` 卡死）。与普通指令的区别：
///
/// - **不过本体健康门禁**：本体正是不健康才点它（但设备客户端本身必须在线）；
/// - **有任务在跑时默认拒绝**，必须 `{"force": true}`（控制台二次确认后才会带）；
/// - **等真实回执**：客户端用密码 ssh 到 `.1` 执行固定命令，把 ssh 退出码 / 输出
///   带回来（`bodyRestart`），而不是只回一句「已下发」。
async fn restart_body_service(
    state: &AppState,
    device: &Device,
    params: Option<Value>,
    operator: &str,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    if device.run_mode.as_deref() == Some("sim") {
        return Err(AppError::BadRequest(
            "设备客户端处于模拟模式（未接本体），没有可重启的算法服务".to_string(),
        ));
    }
    if !gateway::is_device_connected(&state.device_connections, &device.device_id).await {
        return Err(AppError::BadRequest(format!(
            "设备客户端 {} 未连接，无法下发「重启算法服务」",
            device.device_id
        )));
    }
    let force = params
        .as_ref()
        .and_then(|params| params.get("force"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if device.status == "执行任务" && !force {
        return Err(AppError::BadRequest(format!(
            "设备 {} 正在执行任务：重启算法服务会打断它。确认要重启请二次确认（force=true）",
            device.device_id
        )));
    }

    let request_id = restart_body_request_id(&device.device_id);
    let result_rx = gateway::expect_command_result(&state.command_results, &request_id).await;
    let dispatched = match push_command(
        state,
        device,
        "重启算法服务",
        Some(json!({ "force": force, "requestId": request_id })),
        Some(operator),
    )
    .await
    {
        Ok(dispatched) => dispatched,
        Err(error) => {
            // 没下发成功就别留等待表（否则 60s 后会多打一条「未回报」日志）
            gateway::cancel_command_result(&state.command_results, &request_id).await;
            return Err(error);
        }
    };
    if dispatched.get("wsDelivered").and_then(Value::as_bool) != Some(true) {
        gateway::cancel_command_result(&state.command_results, &request_id).await;
        return Err(AppError::BadRequest(format!(
            "「重启算法服务」指令未送达设备 {}，请确认设备客户端在线",
            device.device_id
        )));
    }

    let (body_restart, body_restart_error) = match gateway::wait_command_result(
        &state.command_results,
        &request_id,
        result_rx,
        RESTART_BODY_RESULT_TIMEOUT,
    )
    .await
    {
        Ok(result) => {
            if !result.ok {
                tracing::warn!(
                    "device {} 重启算法服务失败: {}",
                    device.device_id,
                    result.message
                );
            }
            (
                Some(json!({ "ok": result.ok, "message": result.message })),
                None,
            )
        }
        Err(error) => {
            tracing::warn!(
                "device {} 重启算法服务未回报结果: {error}",
                device.device_id
            );
            (None, Some(error))
        }
    };

    Ok(ApiResponse::ok(json!({
        "deviceId": device.device_id,
        "command": "重启算法服务",
        "dispatchedAt": now(),
        "wsDelivered": true,
        "requestId": request_id,
        "bodyRestart": body_restart,
        "bodyRestartError": body_restart_error,
    })))
}

/// 向设备下发「重新定位」（= 载图 + 重定位，客户端走 `4030`）。
async fn push_relocalize(
    state: &AppState,
    device: &Device,
    map_id: &str,
    pose: Option<Value>,
    operator: Option<&str>,
) -> Result<Value, AppError> {
    let map_dir = crate::maps::mapdir::map_dir(&state.db, map_id).await?;
    push_command(
        state,
        device,
        "重新定位",
        Some(json!({ "mapId": map_id, "mapDir": map_dir, "pose": pose })),
        operator,
    )
    .await
}

/// 重新定位：载图并重定位（`4030 op=1`），用于「机器狗不在图上」的恢复。
///
/// 地图解析顺序：请求 `mapId` → 设备选定 / 上报的当前地图 → 园区地图基线。
/// 位姿缺省时下零四元数，由 SLAM 读上一份位姿文件做完整重定位。
pub async fn locate_device(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
    Json(payload): Json<LocateRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    let pose = payload.pose().map_err(AppError::BadRequest)?;

    let requested = payload
        .map_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let map_id = match requested {
        Some(map_id) => Some(map_id),
        // 显式 mapId 优先；否则走与 `register_ack` 同一套解析（设备上报的图仍属于当前
        // 园区绑定集合才认，否则回退园区基线）
        None => crate::device::gateway::locate_target_map(&state.db, &device)
            .await
            .map(|(map_id, _)| map_id),
    };
    let Some(map_id) = map_id else {
        return Err(AppError::BadRequest(
            "设备尚未上报当前地图，且所属园区没有地图基线；请显式指定 mapId".to_string(),
        ));
    };

    let result = push_relocalize(&state, &device, &map_id, pose, Some(&claims.username)).await?;
    // 设备离线时显式报错：重定位必须在机器人本身上执行，不能记成「已下发」
    if result.get("wsDelivered").and_then(Value::as_bool) == Some(false) {
        return Err(AppError::BadRequest(format!(
            "设备 {} 未在线，重新定位指令未送达",
            device.device_id
        )));
    }
    Ok(ApiResponse::ok(result))
}

/// `wsDelivered=false` 必须冒泡成错误：指令没送达设备，不能记成「已下发」。
pub(crate) fn ensure_ws_delivered(
    result: &Value,
    device_code: &str,
    action: &str,
) -> Result<(), AppError> {
    if result.get("wsDelivered").and_then(Value::as_bool) == Some(false) {
        return Err(AppError::BadRequest(format!(
            "设备 {device_code} 未在线（设备客户端未连接），{action}未送达"
        )));
    }
    Ok(())
}

/// 设备事件流（最近 N 条）。
///
/// 客户端把「指令被本地门禁拒绝」这类事写成 `event_type=error` 的事件，而
/// `POST /devices/{id}/action` 仍然返回 200 + `wsDelivered=true`（命令确实送进了
/// 设备连接）。没有这个接口，控制台只能看到「点了没反应」，只能翻日志才知道原因。
pub async fn list_device_events(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<Vec<crate::domain::models::TaskEvent>>>, AppError> {
    let device = fetch_device(&state, id).await?;
    auth::ensure_device_access(&state, &claims, &device.device_id).await?;
    let events = sqlx::query_as::<_, crate::domain::models::TaskEvent>(
        "SELECT e.id, e.event_type, e.title, e.description, e.actor,
            d.device_id AS device_code, t.task_code, e.created_at
         FROM task_events e
         LEFT JOIN devices d ON d.id = e.device_id
         LEFT JOIN tasks t ON t.id = e.task_id
         WHERE e.device_id = ?1
         ORDER BY e.created_at DESC, e.id DESC LIMIT 30",
    )
    .bind(device.id)
    .fetch_all(&state.db)
    .await?;
    Ok(ApiResponse::ok(events))
}

/// 指令下发的唯一实现。
/// 网页端（`send_command`）与中台内部接口（`handlers::service`）都走这里，
/// 保证白名单、园区校验、状态流转、事件留痕、WS 下发只有一套语义。
///
/// `operator` 是中台账号名，仅用于事件描述，便于与中台 `dog_command_audit` 对账。
pub(crate) async fn push_command(
    state: &AppState,
    device: &Device,
    command: &str,
    extra_params: Option<Value>,
    operator: Option<&str>,
) -> Result<Value, AppError> {
    // 指令白名单：避免前端拼错或恶意字符串直接透传到客户端
    let command = super::teleop::normalize_command(command)?;
    // 未绑定园区的设备没有地图与路线归属，不允许启动巡检
    if device.park_id.is_none() && matches!(command, "开始巡检" | "继续任务") {
        return Err(AppError::BadRequest(
            "设备尚未绑定园区，无法执行任务指令".to_string(),
        ));
    }
    // 任务/运动类指令先过本体健康门禁；远程接管/释放/同步地图不涉及运动，放行。
    // 设备根本没有 WS 连接时保留原「未送达」语义，避免把“没连上”误报成“本体不健康”。
    let connected =
        gateway::is_device_connected(&state.device_connections, &device.device_id).await;
    if connected
        && matches!(
            command,
            "开始巡检" | "暂停任务" | "继续任务" | "召回充电" | "重新定位"
        )
    {
        super::teleop::ensure_ready(device)?;
    }
    // 接管中不启动/继续任务：本体在手动模式，5000 会回 13897 capability busy。
    if matches!(command, "开始巡检" | "继续任务")
        && device.teleop_holder.is_some()
        && !super::teleop::teleop_expired(device.teleop_at.as_deref())
    {
        return Err(AppError::BadRequest(format!(
            "设备 {} 正在远程接管中，请先释放接管再下发任务",
            device.device_id
        )));
    }
    // 「本体重连」是运维手段（本体链路/会话半死时重建），会重启设备客户端进程：
    // 带任务 / 接管 / 建图 / 模拟模式时一律拒，避免丢运行态。
    if command == "本体重连" {
        if !connected {
            return Err(AppError::BadRequest(
                "设备客户端未连接（不在线），无法下发重连指令".to_string(),
            ));
        }
        if device.run_mode.as_deref() == Some("sim") {
            return Err(AppError::BadRequest(
                "设备客户端处于模拟模式（未接本体），无需重连".to_string(),
            ));
        }
        if device.status == "执行任务" {
            return Err(AppError::BadRequest(format!(
                "设备 {} 正在执行任务，请先暂停/取消任务再重连",
                device.device_id
            )));
        }
        if device.teleop_holder.is_some()
            && !super::teleop::teleop_expired(device.teleop_at.as_deref())
        {
            return Err(AppError::BadRequest(format!(
                "设备 {} 正在远程接管中，请先释放接管再重连（重连会丢掉接管态）",
                device.device_id
            )));
        }
    }
    let id = device.id;
    let next_status = match command {
        "开始巡检" => Some("执行任务"),
        "暂停任务" | "释放接管" => Some("在线待命"),
        "继续任务" => Some("执行任务"),
        "召回充电" => Some("充电中"),
        _ => None,
    };
    let timestamp = now();
    if let Some(status) = next_status {
        sqlx::query("UPDATE devices SET status = ?1, updated_at = ?2 WHERE id = ?3")
            .bind(status)
            .bind(&timestamp)
            .bind(id)
            .execute(&state.db)
            .await?;
        zentai::try_sync_device_by_code(&state.config, &state.db, &device.device_id).await;
    }
    let description = match operator {
        Some(operator) => format!("当前设备状态：{}；操作人：{operator}", device.status),
        None => format!("当前设备状态：{}", device.status),
    };
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('command', ?1, ?2, ?3, NULL, ?4)",
    )
    .bind(format!("已向 {} 下发指令：{}", device.device_id, command))
    .bind(description)
    .bind(id)
    .bind(&timestamp)
    .execute(&state.db)
    .await?;

    // 如果设备在线，通过 WebSocket 下发指令；`force` 只在「遥控器仍报 ctrl_source=3」
    // 且本次是接管时才有意义：客户端需要它才能跳过自己的 ctrl_source 门禁发 1304。
    let force = command == "远程接管"
        && device.ctrl_source == 3
        && extra_params
            .as_ref()
            .and_then(|extra| extra.get("force"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let mut payload = extra_params.map_or_else(
        || json!({"dispatchedAt": timestamp, "operator": operator}),
        |extra| json!({"dispatchedAt": timestamp, "operator": operator, "params": extra}),
    );
    payload["force"] = json!(force);
    let cmd_sent = gateway::send_command_to_device(
        &state.device_connections,
        &device.device_id,
        command,
        Some(payload),
    )
    .await;

    if cmd_sent {
        info!(
            "command '{}' pushed via WebSocket to device {}",
            command, device.device_id
        );
    }

    // 接管/释放同时维护接管态，避免前端还要多调一次接口
    // holder 必须与 `/teleop/take` 使用同一标识，否则遥控会被判成「他人接管」
    let teleop_holder = match command {
        "远程接管" => {
            let holder = super::teleop::operator_id(device);
            sqlx::query(
                "UPDATE devices SET teleop_holder = ?1, teleop_at = ?2, teleop_force = ?3 \
                 WHERE id = ?4",
            )
            .bind(&holder)
            .bind(&timestamp)
            .bind(if force { 1 } else { 0 })
            .bind(id)
            .execute(&state.db)
            .await?;
            Some(holder)
        }
        "释放接管" => {
            sqlx::query(
                "UPDATE devices SET teleop_holder = NULL, teleop_at = NULL, teleop_force = 0 \
                 WHERE id = ?1",
            )
            .bind(id)
            .execute(&state.db)
            .await?;
            None
        }
        _ => device.teleop_holder.clone(),
    };

    Ok(json!({
        "deviceId": device.device_id,
        "command": command,
        "dispatchedAt": timestamp,
        "wsDelivered": cmd_sent,
        "teleopHolder": teleop_holder,
        "forced": force,
    }))
}

/// 把业务库设备同步到中台台账；失败只记日志，不阻断业务操作。
async fn sync_device_to_zentai(state: &AppState, device: &Device, claims: &Claims) {
    if !state.config.zentai_ready() {
        return;
    }
    let park = match device.park_id {
        Some(park_id) => sqlx::query_as::<_, (String, String)>(
            "SELECT park_code, park_name FROM parks WHERE id = ?1",
        )
        .bind(park_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten(),
        None => None,
    };
    let user_ids = claims
        .zentai_user_id
        .filter(|_| !claims.is_admin)
        .into_iter()
        .collect();
    let payload = zentai::DeviceUpsert {
        device_id: device.device_id.clone(),
        device_name: None,
        model: device.model.clone(),
        status: Some(device.status.clone()),
        firmware: device.firmware.clone(),
        device_ip: device.device_ip.clone(),
        park_code: park.as_ref().map(|(code, _)| code.clone()),
        park_name: park.as_ref().map(|(_, name)| name.clone()),
        remarks: None,
        user_ids,
    };
    zentai::try_upsert_device(&state.config, &payload).await;
}

pub(crate) async fn fetch_device(state: &AppState, id: i64) -> Result<Device, AppError> {
    let sql = format!("{DEVICE_SELECT} WHERE d.id = ?1");
    sqlx::query_as::<_, Device>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("设备不存在".to_string()))
}

/// 按设备编号（本体 SN）取设备，供中台内部接口使用。
pub(crate) async fn fetch_device_by_code(
    state: &AppState,
    device_code: &str,
) -> Result<Device, AppError> {
    let sql = format!("{DEVICE_SELECT} WHERE d.device_id = ?1");
    sqlx::query_as::<_, Device>(&sql)
        .bind(device_code.trim())
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| {
            AppError::NotFound(format!("设备 {} 不在业务平台台账中", device_code.trim()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_devices_default_to_pending_status() {
        assert_eq!(default_status(None), DEVICE_STATUS_UNBOUND);
        assert_eq!(default_status(Some(3)), "在线待命");
    }
}
