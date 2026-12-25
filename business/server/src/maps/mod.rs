//! 地图领域：本体目录名解析与建图回传。
//!
//! HTTP 层在 [`crate::handlers::maps`]，这里是可复用的领域逻辑。

use sqlx::SqlitePool;

pub mod ingest;
pub mod mapdir;

/// 园区基线地图候选（默认图在前，其余按绑定顺序）。
///
/// 读 `park_map_bindings`；老园区（迁移 042 之前 / 没写过绑定行）退回 `parks.map_version_id`
/// 这一条，别让它们变成「没有任何地图」。
pub async fn park_baseline_maps(db: &SqlitePool, park_id: i64) -> Result<Vec<String>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT map_version_id FROM park_map_bindings WHERE park_id = ?1
         ORDER BY is_default DESC, sort_order ASC, created_at ASC",
    )
    .bind(park_id)
    .fetch_all(db)
    .await?;
    if !rows.is_empty() {
        return Ok(rows.into_iter().map(|(id,)| id).collect());
    }
    let baseline: Option<String> =
        sqlx::query_scalar("SELECT map_version_id FROM parks WHERE id = ?1")
            .bind(park_id)
            .fetch_optional(db)
            .await?
            .flatten();
    Ok(baseline.into_iter().collect())
}

/// 这张地图是不是当前园区「可用」的：园区绑定集合 ∪ 园区基线 ∪ 主归属。
///
/// 用于判断设备上报的 `active_map_id` 还算不算当前园区的图：换园区以后它会一直停在
/// 上一个园区的旧图上（它只在客户端确认载图成功后才被覆写）。
pub async fn park_has_map(
    db: &SqlitePool,
    park_id: i64,
    map_id: &str,
) -> Result<bool, sqlx::Error> {
    let hit: Option<i64> = sqlx::query_scalar(
        "SELECT 1 WHERE EXISTS (
             SELECT 1 FROM park_map_bindings WHERE park_id = ?1 AND map_version_id = ?2
         ) OR EXISTS (
             SELECT 1 FROM parks WHERE id = ?1 AND map_version_id = ?2
         ) OR EXISTS (
             SELECT 1 FROM map_versions WHERE park_id = ?1 AND id = ?2
         )
         LIMIT 1",
    )
    .bind(park_id)
    .bind(map_id)
    .fetch_optional(db)
    .await?;
    Ok(hit.is_some())
}

/// 业务地图台账里有没有这条记录（能认出来就是已登记的业务 ID，而不是未登记的老目录）。
pub async fn is_known_map(db: &SqlitePool, map_id: &str) -> Result<bool, sqlx::Error> {
    let hit: Option<i64> = sqlx::query_scalar("SELECT 1 FROM map_versions WHERE id = ?1 LIMIT 1")
        .bind(map_id)
        .fetch_optional(db)
        .await?;
    Ok(hit.is_some())
}

#[cfg(test)]
mod tests {
    use super::park_baseline_maps;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        sqlx::query("CREATE TABLE parks (id INTEGER PRIMARY KEY, map_version_id TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE park_map_bindings (
                park_id INTEGER NOT NULL,
                map_version_id TEXT NOT NULL,
                is_default INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                PRIMARY KEY (park_id, map_version_id))",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    /// 默认图排最前；只有绑定了多张图的园区才能看到「默认图不是 `parks.map_version_id`」。
    #[tokio::test]
    async fn bindings_put_default_map_first() {
        let pool = pool().await;
        sqlx::query("INSERT INTO parks (id, map_version_id) VALUES (16, 'OLD@v1.0')")
            .execute(&pool)
            .await
            .unwrap();
        for (id, is_default, order) in [("A@v1.1", 0, 0), ("B@v1.0", 1, 2)] {
            sqlx::query(
                "INSERT INTO park_map_bindings (park_id, map_version_id, is_default, sort_order, created_at)
                 VALUES (16, ?1, ?2, ?3, '2026-12-20 00:00:00')",
            )
            .bind(id)
            .bind(is_default)
            .bind(order)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            park_baseline_maps(&pool, 16).await.unwrap(),
            vec!["B@v1.0", "A@v1.1"]
        );
    }

    /// 迁移 042 之前的老园区没有绑定行：退回 `parks.map_version_id`，不能变成空。
    #[tokio::test]
    async fn legacy_park_falls_back_to_parks_baseline() {
        let pool = pool().await;
        sqlx::query("INSERT INTO parks (id, map_version_id) VALUES (4, 'LEGACY@v1.0')")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            park_baseline_maps(&pool, 4).await.unwrap(),
            vec!["LEGACY@v1.0"]
        );
        assert!(park_baseline_maps(&pool, 99).await.unwrap().is_empty());
    }
}
