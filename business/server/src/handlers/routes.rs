use crate::app::AppState;
use crate::core::auth::Claims;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use crate::domain::geo::{nearest_neighbor_order, route_metrics};
use crate::domain::models::{Route, RouteQuery, RouteRequest};
use axum::Extension;
use axum::Json;
use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use sqlx::QueryBuilder;

const ROUTE_SELECT: &str = "SELECT r.id, r.route_code, r.route_name, r.park_id, p.park_name,
    r.zone_id, z.zone_name, r.status, r.version, r.loop_mode, r.default_speed,
    r.route_description, r.route_data, r.point_count, r.distance_m, r.duration_s, r.battery_pct,
    r.published_at, r.map_version_id, mv.status AS map_status, r.created_at, r.updated_at,
    r.created_by,
    (SELECT COUNT(*) FROM tasks t WHERE t.route_id = r.id) AS used_task_count
    FROM routes r
    LEFT JOIN parks p ON p.id = r.park_id
    LEFT JOIN zones z ON z.id = r.zone_id
    LEFT JOIN map_versions mv ON mv.id = r.map_version_id";

pub async fn list_routes(
    State(state): State<AppState>,
    Query(query): Query<RouteQuery>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<Route>>>, AppError> {
    let mut builder = QueryBuilder::<sqlx::Sqlite>::new(ROUTE_SELECT);
    builder.push(" WHERE 1 = 1");
    if let Some(q) = query.q.filter(|value| !value.trim().is_empty()) {
        let keyword = format!("%{}%", q.trim());
        builder
            .push(" AND (r.route_name LIKE ")
            .push_bind(keyword.clone())
            .push(" OR r.route_code LIKE ")
            .push_bind(keyword.clone())
            .push(" OR p.park_name LIKE ")
            .push_bind(keyword)
            .push(")");
    }
    if let Some(park_id) = query.park_id {
        builder.push(" AND r.park_id = ").push_bind(park_id);
    }
    if let Some(status) = query
        .status
        .filter(|value| !value.is_empty() && value != "全部")
    {
        builder.push(" AND r.status = ").push_bind(status);
    }
    if !claims.is_admin {
        builder.push(" AND r.created_by = ").push_bind(claims.sub);
    }
    // 路线模板按最近更新倒序：任务规划的下拉框默认选中第一条，也应该是刚编排过的路线。
    builder.push(" ORDER BY r.updated_at DESC, r.id DESC");
    let routes = builder
        .build_query_as::<Route>()
        .fetch_all(&state.db)
        .await?;
    Ok(ApiResponse::ok(routes))
}

pub async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Route>>, AppError> {
    let route = fetch_route(&state, id).await?;
    super::parks::ensure_owner(&route, &claims)?;
    Ok(ApiResponse::ok(route))
}

pub async fn create_route(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<RouteRequest>,
) -> Result<Json<ApiResponse<Route>>, AppError> {
    if payload.route_name.trim().is_empty() {
        return Err(AppError::BadRequest("路线名称不能为空".to_string()));
    }
    let next_id = crate::core::ids::next_id(&state.db, "routes", "routes").await?;
    let route_code = payload
        .route_code
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("RT-{next_id:03}"));
    let loop_mode = payload.loop_mode.unwrap_or_else(|| "闭环".to_string());
    let speed = payload.default_speed.unwrap_or(1.2);
    let mut route_data = payload
        .route_data
        .unwrap_or_else(|| empty_route_data(&loop_mode));
    // 自动朝向（`headingMode = auto`）落库前先按几何算好，库里存的 `heading`
    // 就是实际下发值；缺省 / 手动点位原样保留。
    crate::domain::geo::apply_auto_headings(&mut route_data);
    // 航点异常策略归一成三个规范值（老数据里有「中止路线」「重试3次」这类写法）
    crate::domain::waypoint::normalize_on_fail(&mut route_data);
    // 停留时长 < 航点录像时长时实际会停满录像时长（客户端 `hold_at_point` 取大），
    // 保存前就拦下并点明哪个点，免得现场以为狗卡住。
    crate::domain::route_hold::ensure_holds_valid(&route_data)
        .map_err(AppError::BadRequest)?;
    let metrics = route_metrics(&route_data, speed);
    let timestamp = now();
    let map = resolve_route_map(&state, payload.park_id, payload.map_version_id.as_deref()).await?;

    let result = sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, zone_id, status, version,
            loop_mode, default_speed, route_description, route_data, point_count, distance_m,
            duration_s, battery_pct, published_at, map_version_id, created_at, updated_at, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, NULL, ?15, ?16, ?17, ?18)",
    )
    .bind(&route_code)
    .bind(payload.route_name.trim())
    .bind(payload.park_id.or_else(|| map.as_ref().map(|item| item.1)))
    .bind(payload.zone_id)
    .bind(payload.status.unwrap_or_else(|| "草稿".to_string()))
    .bind(payload.version.unwrap_or_else(|| "v0.1".to_string()))
    .bind(&loop_mode)
    .bind(speed)
    .bind(payload.route_description)
    .bind(route_data.to_string())
    .bind(metrics.point_count)
    .bind(metrics.distance_m)
    .bind(metrics.duration_s)
    .bind(metrics.battery_pct)
    .bind(map.map(|item| item.0))
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(claims.sub)
    .execute(&state.db)
    .await?;
    Ok(ApiResponse::ok(
        fetch_route(&state, result.last_insert_rowid()).await?,
    ))
}

pub async fn update_route(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<RouteRequest>,
) -> Result<Json<ApiResponse<Route>>, AppError> {
    let existing = fetch_route(&state, id).await?;
    super::parks::ensure_owner(&existing, &claims)?;
    // 乐观锁：带了 `expectedUpdatedAt` 就必须和当前行一致（旧页面 / 旧标签页的
    // 自动保存直接拦下，提示刷新后重新编辑，避免把别人刚发布/改好的路线覆盖掉）。
    let expected_updated_at = payload
        .expected_updated_at
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(expected) = expected_updated_at.as_deref()
        && expected != existing.updated_at
    {
        return Err(AppError::Conflict(format!(
            "路线「{}」已被其他人修改过（你打开的是 {}，当前已是 {}）；\
             请刷新页面后重新编辑，避免旧页面自动保存覆盖别人的改动",
            existing.route_name, expected, existing.updated_at
        )));
    }
    let loop_mode = payload
        .loop_mode
        .clone()
        .unwrap_or_else(|| existing.loop_mode.clone());
    let speed = payload.default_speed.unwrap_or(existing.default_speed);
    let mut route_data = payload
        .route_data
        .clone()
        .or_else(|| existing.route_data.as_deref().map(parse_route_data))
        .unwrap_or_else(|| empty_route_data(&loop_mode));
    // 同上：拖点 / 改下一个航点之后，自动朝向要跟着重算
    crate::domain::geo::apply_auto_headings(&mut route_data);
    // 航点异常策略归一成三个规范值（老数据里有「中止路线」「重试3次」这类写法）
    crate::domain::waypoint::normalize_on_fail(&mut route_data);
    // 同 `create_route`：停留 / 录像时长矛盾不落库（自动保存也会弹这条，用户当场就能改）。
    crate::domain::route_hold::ensure_holds_valid(&route_data)
        .map_err(AppError::BadRequest)?;
    let metrics = route_metrics(&route_data, speed);
    let park_id = payload.park_id.or(existing.park_id);
    // 换地图基线 = 换坐标系（`resolution` / `origin` / 尺寸全来自地图版本），同一个
    // 米制数值在新图上是另一个位置。所以两条口径：
    // ① **只有草稿能换**（发布即冻结引用，历史任务 / 录像 / 照片都指着那张图）；
    // ② 换时**必须先把航点与动作清空**——前端确认后清空再提交，这里再兜一次，
    //    免得脚本 / 老前端带着旧航点换了图，坐标静默错位。
    // `None` = 请求里没带这个字段（只改别的字段的老前端 / 脚本），`Some("")` = 显式解绑。
    let requested_map = payload.map_version_id.as_deref().map(str::trim);
    let map_changed = match requested_map {
        None => false,
        Some("") => existing.map_version_id.is_some(),
        Some(requested) => Some(requested) != existing.map_version_id.as_deref(),
    };
    if map_changed {
        if existing.status != "草稿" {
            return Err(AppError::BadRequest(format!(
                "路线「{}」当前是「{}」，地图基线引用冻结、不能修改；要换基线请先把状态改回\
                 「草稿」（换图会按新地图重新编排航点），或者新建一条路线",
                existing.route_name, existing.status
            )));
        }
        if has_map_bound_work(&route_data) {
            return Err(AppError::BadRequest(
                "修改地图基线会换掉坐标系，旧航点与动作不能沿用；\
                 请先清空航点（以及各航段 / 返航段任务）再换基线"
                    .to_string(),
            ));
        }
    }
    let map_version_id = match requested_map {
        None => existing.map_version_id.clone(),
        // 显式传空串 = 解绑（老接口行为，保留）
        Some("") => None,
        Some(requested) if Some(requested) == existing.map_version_id.as_deref() => {
            existing.map_version_id.clone()
        }
        Some(requested) => resolve_route_map(&state, park_id, Some(requested))
            .await?
            .map(|item| item.0),
    };

    let result = sqlx::query(
        "UPDATE routes SET route_name = ?1, park_id = ?2, zone_id = ?3,
            status = ?4, version = ?5, loop_mode = ?6, default_speed = ?7,
            route_description = ?8, route_data = ?9, point_count = ?10, distance_m = ?11,
            duration_s = ?12, battery_pct = ?13, map_version_id = ?14, updated_at = ?15
         WHERE id = ?16 AND (?17 IS NULL OR updated_at = ?17)",
    )
    .bind(if payload.route_name.trim().is_empty() {
        existing.route_name
    } else {
        payload.route_name.trim().to_string()
    })
    .bind(park_id)
    .bind(payload.zone_id.or(existing.zone_id))
    .bind(payload.status.unwrap_or(existing.status))
    .bind(payload.version.unwrap_or(existing.version))
    .bind(loop_mode)
    .bind(speed)
    .bind(payload.route_description.or(existing.route_description))
    .bind(route_data.to_string())
    .bind(metrics.point_count)
    .bind(metrics.distance_m)
    .bind(metrics.duration_s)
    .bind(metrics.battery_pct)
    .bind(&map_version_id)
    .bind(now())
    .bind(id)
    .bind(&expected_updated_at)
    .execute(&state.db)
    .await?;
    if expected_updated_at.is_some() && result.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "路线已被其他人修改过，本次保存未生效；请刷新页面后重新编辑".to_string(),
        ));
    }
    // 换基线是「推倒重排」级别的事，时间线上留一条：谁在什么时候把哪张图换成了哪张。
    if map_changed {
        sqlx::query(
            "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
             VALUES ('route', ?1, ?2, NULL, NULL, ?3)",
        )
        .bind(format!("{} 更换地图基线", existing.route_code))
        .bind(format!(
            "地图基线 {} → {}（草稿期换图，航点与动作已清空，需要按新地图重新编排）",
            existing.map_version_id.as_deref().unwrap_or("未绑定"),
            map_version_id.as_deref().unwrap_or("未绑定")
        ))
        .bind(now())
        .execute(&state.db)
        .await?;
    }
    Ok(ApiResponse::ok(fetch_route(&state, id).await?))
}

pub async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<bool>>, AppError> {
    let route = fetch_route(&state, id).await?;
    super::parks::ensure_owner(&route, &claims)?;
    // 只删「没有人引用」的模板。以前这里会把引用它的计划 `route_id` 置空，相当于
    // 静默把巡检计划改成「临时路径」——计划还叫原来那个名字、编辑器里打开却没有航点，
    // 下发时才会发现。要删就先在计划里换绑（或删掉那些计划）。
    let used: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE route_id = ?1")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    if used > 0 {
        return Err(AppError::BadRequest(format!(
            "路线模板「{}」被 {used} 个巡检计划引用，请先在这些计划里换绑路线或删除计划",
            route.route_name
        )));
    }
    let result = sqlx::query("DELETE FROM routes WHERE id = ?1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(ApiResponse::ok(result.rows_affected() > 0))
}

pub async fn validate_route(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let route = fetch_route(&state, id).await?;
    super::parks::ensure_owner(&route, &claims)?;
    let mut data = route
        .route_data
        .as_deref()
        .map(parse_route_data)
        .unwrap_or_else(|| empty_route_data(&route.loop_mode));
    // 校验按**实际下发**路线来：标记「跳过」的航点不下发，不该因为它们落在障碍 /
    // 图外把整条路线判成不可发布。
    let skipped = crate::domain::waypoint::strip_skipped_points(&mut data);
    let metrics = route_metrics(&data, route.default_speed);
    let points = data
        .get("points")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let legs = data
        .get("legs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let empty_action_points = points
        .iter()
        .filter(|point| {
            point
                .get("actions")
                .and_then(Value::as_array)
                .is_none_or(|actions| actions.is_empty())
        })
        .count();
    let silent_legs = legs
        .iter()
        .filter(|leg| {
            leg.get("actions")
                .and_then(Value::as_array)
                .is_none_or(|actions| actions.is_empty())
        })
        .count();
    let has_return = data
        .get("returnLeg")
        .map(|value| !value.is_null())
        .unwrap_or(false);

    // 坐标语义与地图范围：智航 5000 的 goals 是地图米制，画布像素 / 示意坐标不能下发
    let frame = crate::domain::coords::frame_for_map(&state.db, route.map_version_id.as_deref()).await?;
    let map_frame_ok = crate::domain::coords::is_map_frame(&data) && !frame.schematic;
    let outside = crate::domain::coords::points_outside(&data, &frame);
    let bounds_ok = map_frame_ok && outside.is_empty();
    let bounds_description = if !crate::domain::coords::is_map_frame(&data) {
        "航点仍是画布像素坐标（缺 coordFrame=map），请在编辑器里重新保存一次".to_string()
    } else if frame.schematic {
        format!(
            "绑定的地图没有真实 ROS 地图包，按 {:.1} m/px 的示意坐标系估算，不能下发",
            crate::domain::coords::SCHEMATIC_RESOLUTION
        )
    } else if outside.is_empty() {
        let (min_x, min_y, max_x, max_y) = frame.extents();
        format!("全部航点在地图范围内 x[{min_x:.1}, {max_x:.1}] y[{min_y:.1}, {max_y:.1}]")
    } else {
        let preview: Vec<String> = outside
            .iter()
            .take(3)
            .map(|(index, x, y)| format!("P{index}({x:.1}, {y:.1})"))
            .collect();
        format!(
            "{} 个航点超出地图范围：{}（米制坐标才能下发）",
            outside.len(),
            preview.join("、")
        )
    };

    // 航点净空（离最近障碍）：只有能解出地图栅格的路线才有结果，解不出就跳过这一项。
    // 「原地待命」的停车位就是最后一个航点，所以终点单独一项——2026-11-14 现场：
    // 终点离墙 0.3 m，本体反复报 `13377 无有效绕障轨迹`，任务永远到不了终态。
    // 同一张栅格也拿来查「航段是否穿障碍 / 穿未知」：平台下发的是**相邻航点直连**，
    // 两个点各自干净不代表中间能走（2026-11-24 广汇二期 RT-011 最后一段 55 m
    // 有 39.8 m 横穿平台标的未知区）。
    let field = super::maps::field_for_map(
        &state.db,
        &state.config.backend_db_path,
        route.map_version_id.as_deref(),
    )
    .await;
    let clearances = field
        .as_deref()
        .map(|field| super::maps::point_clearances(field, &data))
        .unwrap_or_default();
    let crossings = field
        .as_deref()
        .map(|field| super::maps::leg_crossings(field, &data))
        .unwrap_or_default();

    let mut items = vec![
        validation_item(
            points.len() >= 2,
            format!("航点数量 {} 个", points.len()),
            if points.len() >= 2 {
                if skipped > 0 {
                    format!("满足最小巡检路径要求（另有 {skipped} 个航点标记跳过，不下发）")
                } else {
                    "满足最小巡检路径要求".to_string()
                }
            } else if skipped > 0 {
                format!("可下发航点不足 2 个（另有 {skipped} 个标记跳过）")
            } else {
                "至少需要 2 个航点".to_string()
            },
        ),
        validation_item(
            empty_action_points == 0,
            "航点动作覆盖".to_string(),
            if empty_action_points == 0 {
                "全部航点均已配置采集动作".to_string()
            } else {
                format!("{empty_action_points} 个航点未配置任何动作")
            },
        ),
        validation_item(
            true,
            format!("行进航段 {} 段", legs.len()),
            if silent_legs == 0 {
                "所有航段均配置了持续任务".to_string()
            } else {
                format!("{silent_legs} 段为静默通行（已确认）")
            },
        ),
        validation_item(
            metrics.battery_pct < 60,
            "续航可行性".to_string(),
            format!(
                "预估耗电 {}%，{}",
                metrics.battery_pct,
                if metrics.battery_pct < 60 {
                    "在当前机型续航范围内"
                } else {
                    "建议拆分路线或插入回充点"
                }
            ),
        ),
        validation_item(
            route.loop_mode != "闭环" || has_return,
            "闭环返航配置".to_string(),
            if route.loop_mode == "闭环" {
                if has_return {
                    "已配置返航段任务".to_string()
                } else {
                    "缺少返航段配置".to_string()
                }
            } else {
                "往返路线，无需返航段".to_string()
            },
        ),
        validation_item(
            bounds_ok,
            "地图范围与坐标系".to_string(),
            bounds_description,
        ),
        validation_item(
            route.map_version_id.is_some(),
            "地图基线引用".to_string(),
            match route.map_version_id.as_deref() {
                Some(map_id) if frame.schematic => {
                    format!("{map_id}（演示基线，无真实地图包）")
                }
                Some(map_id) => format!("{map_id}（坐标随该版本冻结）"),
                None => "未绑定地图基线，无法下发".to_string(),
            },
        ),
    ];
    items.extend(clearance_items(&clearances));
    // 解不出栅格（没有地图包）时不出航段项，避免“没图也体检通过”的假象
    if field.is_some() {
        items.extend(leg_items(&crossings));
    }
    let passed = items.iter().filter(|item| item["ok"] == true).count();

    Ok(ApiResponse::ok(json!({
        "routeId": route.id,
        "routeCode": route.route_code,
        "routeName": route.route_name,
        "passed": passed,
        "total": items.len(),
        "metrics": metrics,
        "items": items,
    })))
}

pub async fn publish_route(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Route>>, AppError> {
    let route = fetch_route(&state, id).await?;
    super::parks::ensure_owner(&route, &claims)?;
    // 发布即意味着可被任务引用；坐标不能下发时宁可让运维当场知道，
    // 也不要发布一条「永远跑不起来」的路线。
    let mut data = route
        .route_data
        .as_deref()
        .map(parse_route_data)
        .unwrap_or_else(|| empty_route_data(&route.loop_mode));
    // 按实际下发路线校验 / 发布：跳过点不下发
    let skipped = crate::domain::waypoint::strip_skipped_points(&mut data);
    let active_points = data
        .get("points")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if active_points == 0 && skipped > 0 {
        return Err(AppError::BadRequest(
            "所有航点都标记为「跳过」，没有可下发的航点，无法发布".to_string(),
        ));
    }
    if active_points < 2 {
        return Err(AppError::BadRequest(if skipped > 0 {
            format!("可下发航点不足 2 个（另有 {skipped} 个标记跳过），无法发布")
        } else {
            "航点不足，无法发布".to_string()
        }));
    }
    let frame = crate::domain::coords::frame_for_map(&state.db, route.map_version_id.as_deref()).await?;
    if !crate::domain::coords::is_map_frame(&data) {
        return Err(AppError::BadRequest(
            "航点还是画布像素坐标（缺 coordFrame=map），不能发布；请在编辑器里重新保存一次完成米制换算"
                .to_string(),
        ));
    }
    if frame.schematic {
        return Err(AppError::BadRequest(
            "绑定的地图没有真实 ROS 地图包（示意坐标系），不能发布；请先发布真实地图再编排路线"
                .to_string(),
        ));
    }
    if let Some((index, x, y)) = crate::domain::coords::points_outside(&data, &frame).first() {
        return Err(AppError::BadRequest(format!(
            "第 {index} 个航点 ({x:.2}, {y:.2}) 超出地图范围，不能发布"
        )));
    }
    // 净空 / 航段守卫：先把「点落在障碍上」「航段横穿障碍 / 未知区」这种谁都跑不了
    // 的情况拦在发布前（实测净空 <0.15 m 就是「目标被障碍物占据」，任何结束动作都
    // 规划不过去；航段直连穿墙 / 穿未知是 2026-11-24 广汇二期 `TK-1124-17` 的现场
    // 事故：55 m 直线里有 39.8 m 落在平台标的「未知」区，本体直接开了进去）。
    // 终点净空不足但还没到不可规划的程度时**只留痕不拦**——同一条路线也可能配
    // 「返回起点」，真正的硬拦点在下发前（客户端对「只剩最后一个点 + 反复规划失败」
    // 会提前报异常，见 `business/client/src/zhpro/route.rs`）。
    let mut notes: Vec<String> = Vec::new();
    if let Some(field) = super::maps::field_for_map(
        &state.db,
        &state.config.backend_db_path,
        route.map_version_id.as_deref(),
    )
    .await
    {
        let clearances = super::maps::point_clearances(&field, &data);
        if let Some(point) = clearances
            .iter()
            .find(|point| point.clearance_m < super::maps::MIN_FREE_CLEARANCE_M)
        {
            return Err(AppError::BadRequest(format!(
                "第 {} 个航点 ({:.2}, {:.2}) 落在障碍物上（离最近障碍 {:.2} m），\
                 本体规划不到该点，不能发布；请先在编辑器里把它挪到空地上",
                point.index, point.x, point.y, point.clearance_m
            )));
        }
        if let Some(last) = clearances
            .last()
            .filter(|point| point.clearance_m < super::maps::MIN_STOP_CLEARANCE_M)
        {
            notes.push(format!(
                "终点 P{} 距最近障碍仅 {:.2} m（建议 ≥{:.1} m），\
                 「原地待命」的停车位就是这个点，本体可能停不进去",
                last.index,
                last.clearance_m,
                super::maps::MIN_STOP_CLEARANCE_M
            ));
            tracing::warn!(
                "路线 {} 发布：{}",
                route.route_code,
                notes.last().map(String::as_str).unwrap_or_default()
            );
        }
        // 航段栅格守卫：直连航点中间穿障碍 / 穿未知区，两个端点各自干净也会被放过。
        let crossings = super::maps::leg_crossings(&field, &data);
        if let Some(hit) = crossings
            .iter()
            .find(|hit| hit.outside_m >= super::maps::MAX_LEG_OUTSIDE_M)
        {
            return Err(AppError::BadRequest(format!(
                "第 {}→{} 段有 {:.1} m 走出地图范围，不能发布；请把航点收回地图内",
                hit.from_index, hit.to_index, hit.outside_m
            )));
        }
        if let Some(hit) = crossings
            .iter()
            .find(|hit| hit.longest_occupied_run_m >= super::maps::MAX_LEG_OCCUPIED_RUN_M)
        {
            return Err(AppError::BadRequest(format!(
                "第 {}→{} 段（{:.1} m）直连穿过障碍物（连续 {:.2} m）；本体规划不过去\
                 （`13377` / `13446`），请在编辑器里加中间航点绕开",
                hit.from_index, hit.to_index, hit.length_m, hit.longest_occupied_run_m
            )));
        }
        if let Some(hit) = crossings
            .iter()
            .find(|hit| hit.longest_unknown_run_m >= super::maps::MAX_LEG_UNKNOWN_RUN_M)
        {
            let legacy = if hit.legacy_205_m > 0.0 {
                format!(
                    "（其中 {:.1} m 是「擦成未知 (205)」画的：本体按 map.yaml 的 free_thresh=0.2\
                     会把这个值当成可通行）",
                    hit.legacy_205_m
                )
            } else {
                String::new()
            };
            return Err(AppError::BadRequest(format!(
                "第 {}→{} 段（{:.1} m）有 {:.1} m 连续落在未知/不可通行区域{legacy}；\
                 本体不会自己避开，请沿可通行区域加中间航点",
                hit.from_index, hit.to_index, hit.length_m, hit.longest_unknown_run_m
            )));
        }
        for hit in crossings
            .iter()
            .filter(|hit| hit.occupied_m > 0.0 || hit.unknown_m > 0.0)
        {
            notes.push(format!(
                "第 {}→{} 段穿障碍 {:.2} m / 穿未知 {:.1} m（未超过拦截阈值，仅留痕）",
                hit.from_index, hit.to_index, hit.occupied_m, hit.unknown_m
            ));
        }
    }
    let version = bump_version(&route.version);
    let timestamp = now();
    sqlx::query(
        "UPDATE routes SET status = '已发布', version = ?1, published_at = ?2, updated_at = ?3
         WHERE id = ?4",
    )
    .bind(&version)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(id)
    .execute(&state.db)
    .await?;
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('route', ?1, ?2, NULL, NULL, ?3)",
    )
    .bind(format!("{} 已发布为 {}", route.route_code, version))
    .bind(if notes.is_empty() {
        format!("路线：{}", route.route_name)
    } else {
        format!("路线：{}（{}）", route.route_name, notes.join("；"))
    })
    .bind(&timestamp)
    .execute(&state.db)
    .await?;
    Ok(ApiResponse::ok(fetch_route(&state, id).await?))
}

pub async fn optimize_route(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Route>>, AppError> {
    let route = fetch_route(&state, id).await?;
    super::parks::ensure_owner(&route, &claims)?;
    let data = route
        .route_data
        .as_deref()
        .map(parse_route_data)
        .unwrap_or_else(|| empty_route_data(&route.loop_mode));
    let mut optimized = nearest_neighbor_order(&data)
        .ok_or_else(|| AppError::BadRequest("航点不足 3 个，无需优化".to_string()))?;
    // 重排会改变「下一个航点」，自动朝向必须跟着重算（否则狗到点还按旧方向转头）
    crate::domain::geo::apply_auto_headings(&mut optimized);
    crate::domain::waypoint::normalize_on_fail(&mut optimized);
    let metrics = route_metrics(&optimized, route.default_speed);
    sqlx::query(
        "UPDATE routes SET route_data = ?1, point_count = ?2, distance_m = ?3,
            duration_s = ?4, battery_pct = ?5, updated_at = ?6 WHERE id = ?7",
    )
    .bind(optimized.to_string())
    .bind(metrics.point_count)
    .bind(metrics.distance_m)
    .bind(metrics.duration_s)
    .bind(metrics.battery_pct)
    .bind(now())
    .bind(id)
    .execute(&state.db)
    .await?;
    Ok(ApiResponse::ok(fetch_route(&state, id).await?))
}

fn parse_route_data(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| empty_route_data("闭环"))
}

/// 路线里是否还留着「属于旧地图的东西」：航点，或航段 / 返航段上的任务。
///
/// 换地图基线必须先是空的：航点坐标是地图米制（`x/y` + 该版本的 resolution / origin），
/// 航段任务绑在「从一个航点走向下一个航点」上，两者换了图都会指到别的地方。
fn has_map_bound_work(data: &Value) -> bool {
    let has_items = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
    if data.get("points").is_some_and(has_items) {
        return true;
    }
    let leg_has_actions = |leg: &Value| leg.get("actions").is_some_and(has_items);
    data.get("legs")
        .and_then(Value::as_array)
        .is_some_and(|legs| legs.iter().any(leg_has_actions))
        || data.get("returnLeg").is_some_and(leg_has_actions)
}

fn empty_route_data(loop_mode: &str) -> Value {
    json!({
        "schemaVersion": 2,
        "loop": loop_mode,
        "points": [],
        "legs": [],
        "returnLeg": if loop_mode == "闭环" {
            json!({"speed": 1.5, "actions": []})
        } else {
            Value::Null
        }
    })
}

fn validation_item(ok: bool, title: String, description: String) -> Value {
    json!({"ok": ok, "title": title, "description": description})
}

/// 净空相关的校验项（只有能解出地图栅格时才有）。
///
/// 两个口径分开报，因为处置方式不同：
/// - **终点停靠净空**：`endTaskMode = none`（原地待命）时最后一个航点就是停车位，本体
///   `end_task = 0` 要求它自己能站住；
/// - **航点净空**：中途点贴障碍同样规划不过去（`13377` 不只发生在终点）。
fn clearance_items(clearances: &[super::maps::PointClearance]) -> Vec<Value> {
    let Some(last) = clearances.last() else {
        return Vec::new();
    };
    let min = super::maps::MIN_STOP_CLEARANCE_M;
    let stop_ok = last.clearance_m >= min;
    let stop_description = if stop_ok {
        format!(
            "终点 P{} ({:.2}, {:.2}) 离最近障碍 {:.2} m，可原地停靠",
            last.index, last.x, last.y, last.clearance_m
        )
    } else {
        format!(
            "终点 P{} ({:.2}, {:.2}) 离最近障碍只有 {:.2} m（建议 ≥{min:.1} m）：\
             「原地待命」的停车位就是这个点，本体规划器会把它判成被占据，现场表现为反复\
             `13377 无有效绕障轨迹`、任务永远到不了终态。请把终点往空旷处挪 ≥{min:.1} m，\
             或把结束动作改成「返回起点」",
            last.index, last.x, last.y, last.clearance_m
        )
    };
    let tightest = clearances
        .iter()
        .min_by(|a, b| a.clearance_m.total_cmp(&b.clearance_m))
        .unwrap_or(last);
    let points_ok = tightest.clearance_m >= min;
    let points_description = if points_ok {
        format!(
            "最紧的航点 P{} 离最近障碍 {:.2} m",
            tightest.index, tightest.clearance_m
        )
    } else {
        format!(
            "航点 P{} ({:.2}, {:.2}) 离最近障碍 {:.2} m（建议 ≥{min:.1} m），\
             本体可能规划不出绕障轨迹",
            tightest.index, tightest.x, tightest.y, tightest.clearance_m
        )
    };
    vec![
        validation_item(stop_ok, "终点停靠净空".to_string(), stop_description),
        validation_item(points_ok, "航点净空".to_string(), points_description),
    ]
}

/// 航段穿越栅格的校验项（只有能解出地图栅格时才有）。
///
/// 平台下发的是相邻航点**直连**（5000 kind=4 每段由一个 navigation 子任务规划），
/// 所以「两个航点各自净空达标」不等于「中间能走」。2026-11-24 广汇二期
/// `TK-1124-17`：RT-011 的 P6→P7 是 55 m 直线，其中 39.8 m 落在平台标的
/// 「未知/不可通行」区（205），本体把这个值当可通行，狗直接开了进去，最后
/// `13377 无有效绕障轨迹`。发布时的硬阈值在 `publish_route`：连续占据
/// ≥ [`MAX_LEG_OCCUPIED_RUN_M`]、连续未知 ≥ [`MAX_LEG_UNKNOWN_RUN_M`] 直接拒。
fn leg_items(crossings: &[super::maps::LegCrossing]) -> Vec<Value> {
    let occupied = crossings
        .iter()
        .filter(|hit| hit.occupied_m > 0.0)
        .max_by(|a, b| {
            a.longest_occupied_run_m
                .total_cmp(&b.longest_occupied_run_m)
        });
    let outside = crossings.iter().find(|hit| hit.outside_m > 0.0);
    let occupied_ok = occupied.is_none() && outside.is_none();
    let mut occupied_description = match occupied {
        Some(hit) => format!(
            "第 {}→{} 段（{:.1} m）有 {:.2} m 落在障碍物上（最长连续 {:.2} m），\
             本体规划器过不去（13377 / 13446）；请加中间航点绕开",
            hit.from_index, hit.to_index, hit.length_m, hit.occupied_m, hit.longest_occupied_run_m
        ),
        None => "所有航段都避开了障碍物".to_string(),
    };
    if let Some(hit) = outside {
        occupied_description.push_str(&format!(
            "；第 {}→{} 段有 {:.1} m 走出地图范围",
            hit.from_index, hit.to_index, hit.outside_m
        ));
    }

    let unknown = crossings
        .iter()
        .filter(|hit| hit.unknown_m > 0.0)
        .max_by(|a, b| a.longest_unknown_run_m.total_cmp(&b.longest_unknown_run_m));
    let unknown_ok = unknown.is_none();
    let unknown_description = match unknown {
        Some(hit) => {
            let legacy = if hit.legacy_205_m > 0.0 {
                format!(
                    "；其中 {:.1} m 是「擦成未知 (205)」画的：本体按 map.yaml 的\
                     free_thresh=0.2 会把这个值当成可通行，只能靠路线绕开（或改用 128 / 禁区）",
                    hit.legacy_205_m
                )
            } else {
                String::new()
            };
            format!(
                "第 {}→{} 段（{:.1} m）有 {:.1} m 在未知/不可通行区（最长连续 {:.1} m）{legacy}；\
                 请沿可通行区域加中间航点",
                hit.from_index,
                hit.to_index,
                hit.length_m,
                hit.unknown_m,
                hit.longest_unknown_run_m
            )
        }
        None => "所有航段都在可通行区域内".to_string(),
    };

    vec![
        validation_item(
            occupied_ok,
            "航段穿越障碍".to_string(),
            occupied_description,
        ),
        validation_item(
            unknown_ok,
            "航段穿越未知区域".to_string(),
            unknown_description,
        ),
    ]
}

fn bump_version(version: &str) -> String {
    let digits: Vec<i64> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<i64>().ok())
        .collect();
    let mut major = digits.first().copied().unwrap_or(0);
    let mut minor = digits.get(1).copied().unwrap_or(0) + 1;
    if minor > 9 {
        major += 1;
        minor = 0;
    }
    format!("v{major}.{minor}")
}

impl super::parks::OwnerCheck for Route {
    fn creator_id(&self) -> Option<i64> {
        self.created_by
    }
}

async fn fetch_route(state: &AppState, id: i64) -> Result<Route, AppError> {
    let sql = format!("{ROUTE_SELECT} WHERE r.id = ?1");
    sqlx::query_as::<_, Route>(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("路线不存在".to_string()))
}

/// 解析路线创建时冻结的地图基线。未显式指定时自动取园区当前生效基线。
async fn resolve_route_map(
    state: &AppState,
    park_id: Option<i64>,
    requested: Option<&str>,
) -> Result<Option<(String, i64)>, AppError> {
    if let Some(requested) = requested.map(str::trim).filter(|value| !value.is_empty()) {
        let row = sqlx::query_as::<_, (String, Option<i64>, String)>(
            "SELECT id, park_id, status FROM map_versions WHERE id = ?1",
        )
        .bind(requested)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::BadRequest(format!("地图基线 {requested} 不存在")))?;
        if row.2 == "已归档" {
            return Err(AppError::BadRequest(
                "已归档的地图基线不能用于新建路线".to_string(),
            ));
        }
        match (park_id, row.1) {
            // 设备地图还没归属园区：路线指定它就是把这张图认领给本园区
            (Some(park_id), None) => {
                sqlx::query("UPDATE map_versions SET park_id = ?1 WHERE id = ?2")
                    .bind(park_id)
                    .bind(&row.0)
                    .execute(&state.db)
                    .await?;
                tracing::info!("设备地图 {} 已归属园区 {park_id}（路线引用）", row.0);
            }
            (None, None) => {
                return Err(AppError::BadRequest(
                    "该地图尚未归属园区，请先创建园区并绑定地图".to_string(),
                ));
            }
            // 其余情况（包括「已归属其他园区」）都允许：不同园区可以共用同一张地图基线，
            // 归属（`map_versions.park_id`）表示采集 / 主归属园区，不阻止其他园区引用。
            _ => {}
        }
        // 路线需要一个确定的园区：园区未知时用地图自己的归属反推
        let park_id = match park_id.or(row.1) {
            Some(park_id) => park_id,
            None => {
                return Err(AppError::BadRequest(
                    "该地图尚未归属园区，请先创建园区并绑定地图".to_string(),
                ));
            }
        };
        return Ok(Some((row.0, park_id)));
    }

    let Some(park_id) = park_id else {
        return Ok(None);
    };
    // 优先用园区当前基线（可能和其他园区共用同一张图），再用归属本园区的最新可用图。
    let bound: Option<Option<String>> =
        sqlx::query_scalar("SELECT map_version_id FROM parks WHERE id = ?1")
            .bind(park_id)
            .fetch_optional(&state.db)
            .await?;
    if let Some(Some(map_id)) = bound {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM map_versions WHERE id = ?1")
                .bind(&map_id)
                .fetch_optional(&state.db)
                .await?;
        if matches!(status.as_deref(), Some(status) if status != "已归档") {
            return Ok(Some((map_id, park_id)));
        }
    }
    let active = sqlx::query_scalar::<_, String>(
        "SELECT id FROM map_versions
         WHERE park_id = ?1 AND status IN ('已发布', '部分标定')
         ORDER BY published_at DESC, created_at DESC LIMIT 1",
    )
    .bind(park_id)
    .fetch_optional(&state.db)
    .await?;
    Ok(active.map(|map_id| (map_id, park_id)))
}

#[cfg(test)]
mod tests {
    use super::bump_version;
    use super::clearance_items;
    use crate::handlers::maps::PointClearance;

    fn point(index: usize, clearance_m: f64) -> PointClearance {
        PointClearance {
            index,
            x: 1.0,
            y: 2.0,
            clearance_m,
        }
    }

    /// 终点就是「原地待命」的停车位：净空不足时必须体检不通过，且文案要说清楚原因
    #[test]
    fn tight_parking_spot_fails_the_end_point_item() {
        let items = clearance_items(&[point(1, 2.0), point(2, 0.32)]);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["title"], "终点停靠净空");
        assert_eq!(items[0]["ok"], false);
        assert!(
            items[0]["description"]
                .as_str()
                .unwrap_or_default()
                .contains("13377"),
            "文案要给出本体侧的现场现象"
        );
        // 0.32 m 也是最紧的那个航点，所以第二项一并不过
        assert_eq!(items[1]["ok"], false);
    }

    #[test]
    fn roomy_route_passes_both_items() {
        let items = clearance_items(&[point(1, 1.6), point(2, 0.9)]);
        assert_eq!(items[0]["ok"], true);
        assert_eq!(items[1]["ok"], true);
    }

    /// 中间点贴障碍也要报：`13377` 不只发生在终点
    #[test]
    fn tight_middle_point_is_reported_too() {
        let items = clearance_items(&[point(1, 0.2), point(2, 1.5)]);
        assert_eq!(items[0]["title"], "终点停靠净空");
        assert_eq!(items[0]["ok"], true, "终点本身够宽裕");
        assert_eq!(items[1]["title"], "航点净空");
        assert_eq!(items[1]["ok"], false);
    }

    #[test]
    fn empty_points_produce_no_items() {
        assert!(clearance_items(&[]).is_empty());
    }

    #[test]
    fn bumps_minor_version() {
        assert_eq!(bump_version("v2.3"), "v2.4");
        assert_eq!(bump_version("v1.8"), "v1.9");
    }

    #[test]
    fn bumps_major_when_minor_overflows() {
        assert_eq!(bump_version("v2.9"), "v3.0");
    }

    #[test]
    fn handles_unexpected_versions() {
        assert_eq!(bump_version("draft"), "v0.1");
    }
}
