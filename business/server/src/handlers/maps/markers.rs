//! 中台地图「标注点位」的只读投影（垃圾桶 / 消防栓 / 灭火器 / 其他）。
//!
//! ## 为什么业务平台要专门读它
//!
//! 标注是**中台独有**的数据：存在中台 `dog_map_marker`，不写进地图包、也不随
//! 「下发到狗体」带到机器人上（见中台迁移 `37_add_map_markers.sql` 的注释：本体
//! 既不认识也不需要）。业务平台以前完全没有这个概念，于是现场在中台图上标了三个
//! 点（2 个垃圾桶 + 1 个消防栓），业务平台的路线上**什么都看不到**（2026-11-29）。
//!
//! ## 为什么是「只读透传」而不是同步一份
//!
//! 标注随时可改、体积很小、且只在页面渲染时用一次——复制到业务库只会换来
//! 「中台改了、业务平台还是旧的」这种对不上，还得再加一套同步。所以这里按
//! `map_versions.source_id` 直接去中台库读，**不落业务库**。
//!
//! 坐标系与中台一致：`x` / `y` 是**栅格像素坐标**（左上角原点、y 向下），
//! 前端按 `resolution` / `origin` 换成米，或直接按栅格宽高比例画在底图上。

// 同一模块拆出来的几块共用一个词汇表（`MAP_SELECT` / helper / `AppState`），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 一个标注点位（字段与中台 `GET /api/dogMap/{id}/markers` 一致）。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapMarkerVO {
    pub id: i64,
    /// `trash`（垃圾桶）/ `hydrant`（消防栓）/ `extinguisher`（灭火器）/ `other`（其他）
    pub marker_type: String,
    pub marker_name: Option<String>,
    /// 栅格像素坐标（左上角原点、y 向下）
    pub x: f64,
    pub y: f64,
    pub remarks: Option<String>,
}

/// 中台 `dog_map_marker` 的一行（列名与中台表一致，`FromRow` 直接映射）。
#[derive(Debug, sqlx::FromRow)]
struct MarkerRow {
    id: i64,
    marker_type: String,
    marker_name: Option<String>,
    x: f64,
    y: f64,
    remarks: Option<String>,
}

/// `GET /api/map-versions/{id}/markers` — 这张地图在中台上标的点位。
///
/// 没有中台链接的图（本地派生 / 演示图）、中台库不可达、老中台还没有这张表时
/// 一律返回空数组：标注是**锦上添花**，不能因为它把路线编辑页搞挂。
pub async fn list_map_markers(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<Vec<MapMarkerVO>>>, AppError> {
    Ok(ApiResponse::ok(map_markers_of(&state, &id).await?))
}

/// 业务地图 id → 中台标注点位（只读，失败即空）。
pub(crate) async fn map_markers_of(
    state: &AppState,
    map_id: &str,
) -> Result<Vec<MapMarkerVO>, AppError> {
    // 业务 id → 中台 id：`source_id` 是数字才算有中台链接
    let source_id: Option<Option<String>> =
        sqlx::query_scalar("SELECT source_id FROM map_versions WHERE id = ?1")
            .bind(map_id)
            .fetch_optional(&state.db)
            .await?;
    let Some(Some(source_id)) = source_id else {
        return Ok(Vec::new());
    };
    let Ok(zentai_id) = source_id.trim().parse::<i64>() else {
        return Ok(Vec::new());
    };
    let Ok(pool) = backend_pool(state).await else {
        return Ok(Vec::new());
    };
    let rows: Vec<MarkerRow> = sqlx::query_as(
        "SELECT id, marker_type, marker_name, x, y, remarks FROM dog_map_marker
         WHERE map_id = ?1 AND is_deleted = 0 ORDER BY id ASC",
    )
    .bind(zentai_id)
    .fetch_all(&pool)
    .await
    // 老中台（迁移 37 之前）没有这张表：当作没有标注，不报错
    .unwrap_or_default();
    pool.close().await;
    Ok(rows
        .into_iter()
        .map(|row| MapMarkerVO {
            id: row.id,
            marker_type: row.marker_type,
            marker_name: row.marker_name,
            x: row.x,
            y: row.y,
            remarks: row.remarks,
        })
        .collect())
}
