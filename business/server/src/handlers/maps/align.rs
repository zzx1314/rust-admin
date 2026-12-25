//! 中台「发布」→ 业务库自动对齐（派生版本不再需要手工 `import-backend`）。
//!
//! ## 为什么需要它
//!
//! 中台「派生新版本」（`dog/newVersion`）只在 `dog_map` 里加一行：新 id、同名、
//! 版本号 +1、状态草稿。而业务库的地图行**只能由设备回传创建**（`ingest_map`），
//! `sync_map_statuses` 又只 `UPDATE ... WHERE source_id = ?`。于是「中台派生出 v1.1
//! 并发布」在业务平台的真实表现是：
//!
//! - 父版本被中台 `publish` 归档 → 业务库那一行被状态同步改成「已归档」；
//! - 新版本没有对应业务行 → 地图列表里根本不存在。
//!
//! 现场看到的就是「中台已发布、业务平台没有」（2026-11-27 `2026_11_27_09_54_17_1`）。
//! 手工补救要跑一次 `/api/map-versions/import-backend`，再把园区基线、路线重新指过去。
//! 本模块把这条链路自动化：中台一发布就通知业务平台「把这一版对齐进业务库」。
//!
//! ## 对齐口径：**沿用同一张本体图的那一行**，不新增
//!
//! 业务 `map_versions.id` 被路线（`routes.map_version_id`）、任务和园区基线引用。
//! 新增一行就得把这些引用全改一遍，页面上还会同时出现两个同名的图。所以只要能认回
//! 「同一张本体图」的业务行（同 `device_code` + 同地图名，优先园区基线 / 路线正在用的
//! 那行），就**原地更新它的中台链接与包元数据**：地图 id 不变，路线、基线、任务无缝。
//!
//! 认不回来（中台手工上传、从没回传过的图）时才新建一行，并在园区还没有基线时顺手
//! 设成基线——效果与 `import-backend` 一致。

// 同一模块拆出来的几块共用一个词汇表（`MAP_SELECT` / helper / `AppState`），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 中台「发布」后通知业务平台对齐这一版（中台 → 业务平台内部接口）。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlignMapRequest {
    /// 中台 `dog_map.id`（刚发布的**那一版**，派生版本是新 id）
    pub map_id: i64,
    /// 幂等键（中台审计用，业务侧只回显）
    #[serde(default)]
    pub request_id: Option<String>,
}

/// 把中台「已发布」的一版地图对齐进业务库（幂等）。
///
/// 按优先级：
/// 1. 业务库已有 `source_id` 相同的行 → 什么都不做（重复通知）；
/// 2. 认回「同一张本体图」的业务行，而它现在指的版本**还活着（仍已发布）** →
///    **绝不改写它**：引用它的路线 / 园区基线 / 任务保持原样，这一版**另起一行**；
/// 3. 认回的那一行已经指向**死链接**（中台删了 / 归档了）→ 原地升级，id 不变；
/// 4. 完全认不回来 → 新建一行（园区按 `parkCode` 反查）。
///
/// 第 2 条是现场口径（2026-11-29）：中台同一张本体图有两条都已发布的记录
/// （`2026_11_27_09_54_17` v1.0 与改名后的 `..._1` v1.1），业务平台要**各占一行**，
/// 而且「之前引用 v1.0 的路线不能被自动改到 v1.1」。以前的「跟着最新版原地覆盖」
/// 会悄悄把引用改掉，这里不再这么做。
pub async fn apply_align_map(
    state: &AppState,
    payload: &AlignMapRequest,
) -> Result<Value, AppError> {
    if payload.map_id <= 0 {
        return Err(AppError::BadRequest("缺少 mapId".to_string()));
    }

    // 中台才是地图主库：元数据一律以中台这一行为准，不接受调用方传值。
    let backend = backend_pool(state).await?;
    let result = align_with_zentai(state, &backend, payload).await;
    backend.close().await;
    result
}

/// [`apply_align_map`] 的实现：需要中台连接，用来判断「业务行现在指的那条中台记录还活着吗」。
async fn align_with_zentai(
    state: &AppState,
    backend: &SqlitePool,
    payload: &AlignMapRequest,
) -> Result<Value, AppError> {
    let source = fetch_backend_map(backend, payload.map_id).await?;
    let Some(source) = source else {
        return Err(AppError::NotFound(format!(
            "中台地图 #{} 不存在（可能已被删除）",
            payload.map_id
        )));
    };
    if source.map_status.as_deref() != Some("已发布") {
        return Err(AppError::BadRequest(format!(
            "中台地图 #{} 当前状态为 {}：只有「已发布」的版本才对齐到业务平台",
            payload.map_id,
            source.map_status.as_deref().unwrap_or("草稿")
        )));
    }

    let source_id = payload.map_id.to_string();
    let version = source
        .map_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(ingest::ROBOT_MAP_VERSION)
        .to_string();

    // 包落一份到业务侧（预览 / `下发地图` 都用它）；中台包读不到时沿用相对路径。
    let (file_path, map_hash) = localize_package(state, &source).await;

    // 1) 这一版已经在业务库里：重复通知直接返回
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM map_versions WHERE source_id = ?1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&source_id)
    .fetch_optional(&state.db)
    .await?;
    if let Some(map_id) = existing {
        return Ok(json!({
            "mapId": map_id,
            "sourceId": source_id,
            "version": version,
            "created": false,
            "updated": false,
            "reason": "业务库已有这一版",
        }));
    }

    let park_id = resolve_park_id(state, source.park_code.as_deref()).await?;
    let park_label = park_label(state, park_id).await?;
    let note = format!(
        "中台地图 #{}（{}）发布后自动对齐 · 园区：{park_label}",
        source.id, version
    );

    let published = PublishedVersion {
        source: &source,
        source_id: &source_id,
        version: &version,
        file_path: file_path.as_deref(),
        map_hash: map_hash.as_deref(),
        park_id,
        note: &note,
    };

    // 2) 认回同一张本体图的业务行
    //
    // 关键分叉：那一行现在指的版本还活着吗？
    // - 还活着（仍「已发布」）→ **不动它**：引用它的路线 / 园区基线 / 任务保持原样，
    //   这一版另起一行（中台两条已发布记录 → 业务平台两行）；
    // - 已经死掉（中台删了 / 归档了）→ 原地升级，免得路线引用一张中台已经不存在的图。
    if let Some(map_id) = find_same_body_row(
        state,
        source.device_code.as_deref(),
        &source.map_name,
        source.file_name.as_deref(),
    )
    .await?
    {
        if links_to_another_published_version(state, backend, &map_id, &source_id).await? {
            let (new_map_id, _) = insert_aligned_row(state, &published, Some(&map_id)).await?;
            tracing::info!(
                "中台地图 #{}（{version}）与业务地图 {map_id} 是同一张本体图的不同已发布版本：\
                 新增业务地图 {new_map_id}（原行与引用不动）",
                source.id
            );
            return Ok(json!({
                "mapId": new_map_id,
                "siblingOf": map_id,
                "sourceId": source_id,
                "version": version,
                "created": true,
                "updated": false,
                "reason": "同一张本体图另有一版仍已发布，新增一行",
            }));
        }
        published.write_onto(state, &map_id).await?;
        tracing::info!(
            "中台地图 #{}（{version}）已对齐到业务地图 {map_id}（原地更新，引用不变）",
            source.id
        );
        return Ok(json!({
            "mapId": map_id,
            "sourceId": source_id,
            "version": version,
            "created": false,
            "updated": true,
        }));
    }

    // 3) 业务库里完全没有这张图：新增一行
    let (map_id, bound) = insert_aligned_row(state, &published, None).await?;
    Ok(json!({
        "mapId": map_id,
        "sourceId": source_id,
        "version": version,
        "created": true,
        "updated": false,
        "bound": bound,
    }))
}

/// 中台某一版的元数据：一律以中台 `dog_map` 为准，业务库只补链接与包位置。
struct PublishedVersion<'a> {
    source: &'a BackendMap,
    source_id: &'a str,
    version: &'a str,
    file_path: Option<&'a str>,
    map_hash: Option<&'a str>,
    park_id: Option<i64>,
    note: &'a str,
}

impl PublishedVersion<'_> {
    /// 把这版写进业务行：**原地更新**，地图 id 不变。
    ///
    /// 引用这张图的路线（`routes.map_version_id`）、园区基线和任务全部不用动——
    /// 这就是不走「新增一行 + 重指引用」的原因。
    ///
    /// `map_name` 也跟着中台走：中台才是地图名的权威源（现场「派生/改名后业务平台
    /// 按名字找不到图」就是名字没跟着变的后果），业务库只在这张图的本体身份上打链接。
    async fn write_onto(&self, state: &AppState, map_id: &str) -> Result<(), AppError> {
        let source = self.source;
        sqlx::query(
            "UPDATE map_versions SET
                map_name = ?1, source_id = ?2, version = ?3, status = '已发布',
                file_path = COALESCE(?4, file_path), file_name = COALESCE(?5, file_name),
                file_size = COALESCE(?6, file_size), map_hash = COALESCE(?7, map_hash),
                map_width = COALESCE(?8, map_width), map_height = COALESCE(?9, map_height),
                origin = COALESCE(?10, origin), resolution = COALESCE(?11, resolution),
                frame_id = COALESCE(?12, frame_id), crs = COALESCE(?13, crs),
                floors = COALESCE(?14, floors), road_count = COALESCE(?15, road_count),
                no_go_count = COALESCE(?16, no_go_count),
                published_at = COALESCE(?17, published_at),
                park_id = COALESCE(park_id, ?18),
                note = ?19
             WHERE id = ?20",
        )
        .bind(&source.map_name)
        .bind(self.source_id)
        .bind(self.version)
        .bind(self.file_path)
        .bind(&source.file_name)
        .bind(source.file_size)
        .bind(self.map_hash)
        .bind(source.map_width)
        .bind(source.map_height)
        .bind(&source.map_origin)
        .bind(&source.resolution)
        .bind(&source.frame_id)
        .bind(&source.crs)
        .bind(&source.floors)
        .bind(source.road_count)
        .bind(source.nogo_count)
        .bind(&source.publish_time)
        .bind(self.park_id)
        .bind(self.note)
        .bind(map_id)
        .execute(&state.db)
        .await?;
        Ok(())
    }
}

/// 同一张本体图上已有的业务行，给新增行继承用的几列。
#[derive(Debug, sqlx::FromRow)]
struct SiblingRow {
    park_id: Option<i64>,
    device_code: Option<String>,
    source_ref: Option<String>,
    owner_user_id: Option<i64>,
}

/// 给这一版**新增一行**业务地图（不动任何已有行）。
///
/// 返回（业务地图 id，是否顺手绑成了园区基线）。
///
/// `sibling`：同一张本体图上已有的业务行，用来继承园区 / 上报设备 / 归属人 /
/// 本体目录名（`source_ref` 是「下发地图写回本体哪个目录」的唯一依据，不能丢）。
async fn insert_aligned_row(
    state: &AppState,
    published: &PublishedVersion<'_>,
    sibling: Option<&str>,
) -> Result<(String, bool), AppError> {
    let source = published.source;
    let source_id = published.source_id;
    let version = published.version;
    let map_id = format!("ROS-MAP-{source_id}@{version}");
    let timestamp = now();

    let already: Option<String> = sqlx::query_scalar("SELECT id FROM map_versions WHERE id = ?1")
        .bind(&map_id)
        .fetch_optional(&state.db)
        .await?;
    if already.is_some() {
        // 极端情况：id 已被占（同一中台 id 的重复记录）——只补链接与状态，不重复插入
        sqlx::query(
            "UPDATE map_versions SET source_id = ?1, status = '已发布', note = ?2 WHERE id = ?3",
        )
        .bind(source_id)
        .bind(published.note)
        .bind(&map_id)
        .execute(&state.db)
        .await?;
        return Ok((map_id, false));
    }

    let sibling_row: Option<SiblingRow> = match sibling {
        Some(id) => {
            sqlx::query_as(
                "SELECT park_id, device_code, source_ref, owner_user_id FROM map_versions
                 WHERE id = ?1",
            )
            .bind(id)
            .fetch_optional(&state.db)
            .await?
        }
        None => None,
    };
    let sibling_row = sibling_row.unwrap_or(SiblingRow {
        park_id: None,
        device_code: None,
        source_ref: None,
        owner_user_id: None,
    });
    let park_id = published.park_id.or(sibling_row.park_id);
    let device_code = source
        .device_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or(sibling_row.device_code);
    // 本体目录名：先继承同一张本体图那行，再按包名去业务库里认一次
    let source_ref = match sibling_row.source_ref.map(|value| value.trim().to_string()) {
        Some(value) if !value.is_empty() => Some(value),
        _ => {
            crate::maps::mapdir::source_ref_for_file_name(&state.db, source.file_name.as_deref())
                .await?
        }
    };
    let frame_id = source
        .frame_id
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("ros_map_{source_id} / 局部米制"));
    let crs = source
        .crs
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "ROS map_server / 局部 ENU".to_string());

    sqlx::query(
        "INSERT INTO map_versions (id, park_id, device_code, map_name, version, frame_id, crs,
            origin, resolution, floors, road_count, no_go_count, status, map_hash, map_width,
            map_height, note, published_at, created_at, source, source_id, file_name,
            file_path, file_size, owner_user_id, source_ref)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, '已发布', ?13, ?14,
            ?15, ?16, ?17, ?18, 'backend', ?19, ?20, ?21, ?22, ?23, ?24)",
    )
    .bind(&map_id)
    .bind(park_id)
    .bind(device_code)
    .bind(&source.map_name)
    .bind(version)
    .bind(&frame_id)
    .bind(&crs)
    .bind(
        source
            .map_origin
            .clone()
            .unwrap_or_else(|| "0.0, 0.0, 0.0".to_string()),
    )
    .bind(
        source
            .resolution
            .clone()
            .unwrap_or_else(|| "0.05 m/px".to_string()),
    )
    .bind(source.floors.clone().unwrap_or_else(|| "1F".to_string()))
    .bind(source.road_count.unwrap_or(0))
    .bind(source.nogo_count.unwrap_or(0))
    .bind(published.map_hash)
    .bind(source.map_width)
    .bind(source.map_height)
    .bind(published.note)
    .bind(
        source
            .publish_time
            .clone()
            .unwrap_or_else(|| timestamp.clone()),
    )
    .bind(&timestamp)
    .bind(source_id)
    .bind(&source.file_name)
    .bind(published.file_path)
    .bind(source.file_size)
    .bind(sibling_row.owner_user_id)
    .bind(&source_ref)
    .execute(&state.db)
    .await?;

    // 园区还没有基线时顺手绑上：新园区不会因为「图发布了但没人绑」而一直空着。
    // 已经有基线的园区**绝不替换**（园区基线是运维选的，不是这里能改的）。
    let bound = match park_id {
        Some(park_id) => {
            let updated = sqlx::query(
                "UPDATE parks SET map_version_id = ?1, map_status = '已标定', updated_at = ?2
                 WHERE id = ?3 AND map_version_id IS NULL",
            )
            .bind(&map_id)
            .bind(&timestamp)
            .bind(park_id)
            .execute(&state.db)
            .await?
            .rows_affected();
            updated > 0
        }
        None => false,
    };
    tracing::info!(
        "中台地图 #{source_id}（{version}）已作为新地图 {map_id} 进入业务库（园区基线：{bound}）"
    );
    Ok((map_id, bound))
}

/// 业务行现在指的版本是否**仍然是中台的「已发布」记录**（且不是这一版）。
///
/// 是 → 这一版另起一行，别去改动一条还在被引用、而且仍然有效的版本；
/// 否（空 / 中台删了 / 中台归档了）→ 允许原地升级。
async fn links_to_another_published_version(
    state: &AppState,
    backend: &SqlitePool,
    map_id: &str,
    candidate_id: &str,
) -> Result<bool, AppError> {
    let current: Option<Option<String>> =
        sqlx::query_scalar("SELECT source_id FROM map_versions WHERE id = ?1")
            .bind(map_id)
            .fetch_optional(&state.db)
            .await?;
    let Some(Some(current)) = current else {
        return Ok(false);
    };
    let current = current.trim();
    if current.is_empty() || current == candidate_id {
        return Ok(false);
    }
    let Ok(current_id) = current.parse::<i64>() else {
        return Ok(false);
    };
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT map_status, is_deleted FROM dog_map WHERE id = ?1")
            .bind(current_id)
            .fetch_optional(backend)
            .await?;
    Ok(matches!(row, Some((status, 0)) if status.trim() == "已发布"))
}

/// 自愈：中台已发布、业务库却没有对应行的情况。
///
/// 覆盖三类遗漏：发布通知没送到（信道重连 / 业务平台重启）、本功能上线前就已经
/// 派生发布过的存量数据、业务平台库里被手工改过 `source_id` 的行。
/// 由 `sync_map_statuses`（启动 + 每 30s + 拉地图列表时）顺手跑。
///
/// 口径与 [`apply_align_map`] 完全一致：
/// - 业务行指的是**另一条仍已发布**的中台记录 → 这一版**新增一行**，不动那条（引用它的
///   路线不能被悄悄改版本）；
/// - 业务行指的是**死链接**（中台删了 / 归档了）→ 原地升级，id 不变；
/// - 认不回来（业务库里根本没有这张本体图）→ **不新建**：那种要向人确认园区，
///   是 `import-backend` 的语义。
///
/// 候选按发布时间倒序处理，只影响「多个候选同时抢一条死链接行」时谁先接管（最新的先）。
///
/// 返回修掉的行数；任何失败只记日志，不影响地图列表本身。
pub(crate) async fn heal_published_versions(state: &AppState, backend: &SqlitePool) -> usize {
    let candidates: Vec<(i64,)> = match sqlx::query_as(
        "SELECT id FROM dog_map
         WHERE is_deleted = 0 AND map_status = '已发布'
           AND device_code IS NOT NULL AND TRIM(device_code) <> ''
         ORDER BY COALESCE(publish_time, '') DESC, id DESC",
    )
    .fetch_all(backend)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!("读取中台已发布地图失败，跳过版本对齐: {error}");
            return 0;
        }
    };
    if candidates.is_empty() {
        return 0;
    }
    let known: Vec<(String,)> = match sqlx::query_as(
        "SELECT source_id FROM map_versions
         WHERE source_id IS NOT NULL AND TRIM(source_id) <> ''",
    )
    .fetch_all(&state.db)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!("读取业务库地图链接失败，跳过版本对齐: {error}");
            return 0;
        }
    };
    let known: std::collections::HashSet<String> = known.into_iter().map(|(id,)| id).collect();

    let mut healed = 0_usize;
    for (id,) in candidates {
        if known.contains(&id.to_string()) {
            continue;
        }
        match heal_one(state, backend, id).await {
            Ok(true) => healed += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!("补对齐中台地图 #{id} 失败: {error}"),
        }
    }
    healed
}

/// 单张地图的补对齐：中台这一版 → 认回同一张本体图的业务行（没有就放弃）。
async fn heal_one(state: &AppState, backend: &SqlitePool, id: i64) -> Result<bool, AppError> {
    let Some(source) = fetch_backend_map(backend, id).await? else {
        return Ok(false);
    };
    let Some(sibling) = find_same_body_row(
        state,
        source.device_code.as_deref(),
        &source.map_name,
        source.file_name.as_deref(),
    )
    .await?
    else {
        return Ok(false);
    };
    let version = source
        .map_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(ingest::ROBOT_MAP_VERSION)
        .to_string();
    let source_id = id.to_string();
    let (file_path, map_hash) = localize_package(state, &source).await;
    let park_id = resolve_park_id(state, source.park_code.as_deref()).await?;
    let park_label = park_label(state, park_id).await?;
    let note = format!("中台地图 #{id}（{version}）已发布版本补对齐 · 园区：{park_label}");
    let published = PublishedVersion {
        source: &source,
        source_id: &source_id,
        version: &version,
        file_path: file_path.as_deref(),
        map_hash: map_hash.as_deref(),
        park_id,
        note: &note,
    };

    if links_to_another_published_version(state, backend, &sibling, &source_id).await? {
        // 那条行还指着一版有效的已发布记录：这一版另起一行，原行（及其路线）不动
        let (new_map_id, _) = insert_aligned_row(state, &published, Some(&sibling)).await?;
        tracing::info!(
            "中台地图 #{id}（{version}）补对齐为新业务地图 {new_map_id}（同一本体图另有一版已发布，{sibling} 不动）"
        );
        return Ok(true);
    }
    published.write_onto(state, &sibling).await?;
    tracing::info!("中台地图 #{id}（{version}）已补对齐到业务地图 {sibling}");
    Ok(true)
}

/// 园区展示名（日志 / 备注用）。
async fn park_label(state: &AppState, park_id: Option<i64>) -> Result<String, AppError> {
    let Some(park_id) = park_id else {
        return Ok("未归属园区".to_string());
    };
    Ok(
        sqlx::query_scalar::<_, String>("SELECT park_name FROM parks WHERE id = ?1")
            .bind(park_id)
            .fetch_optional(&state.db)
            .await?
            .unwrap_or_else(|| format!("园区 {park_id}")),
    )
}

/// 业务库里「同一张本体图」的那一行：同设备 + 同地图名。
///
/// 排序口径 = 谁的 id 更该保住：
/// 1. 正被园区当基线的行；
/// 2. 正被路线引用的行；
/// 3. 本体回传入库（`source = robot-mapping`）的行；
/// 4. 最新的行。
///
/// 派生版本沿用父图的 `map_name` 与 `device_code`（中台 `new_version` 就是这么复制的），
/// 所以这两列足以认回它；本体目录名（`source_ref`）再兜一层——`import-backend` 导入的行
/// 叫 `ROS-MAP-<id>`、`device_code` 也是空的，但它的 `source_ref` 指向同一个本体目录，
/// 那就是同一张图。都没有才走新建（运营在中台改过名 + 也没导过）。
async fn find_same_body_row(
    state: &AppState,
    device_code: Option<&str>,
    map_name: &str,
    file_name: Option<&str>,
) -> Result<Option<String>, AppError> {
    let device_code = device_code
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    // 包名 → 本体目录名（`<目录名>.zip`；`model.zip` 这类 ROS 通用名会返回 None）
    let dir = file_name.and_then(crate::maps::mapdir::dir_from_file_name);
    if device_code.is_none() && dir.is_none() {
        return Ok(None);
    }
    let found: Option<String> = sqlx::query_scalar(
        "SELECT id FROM map_versions
         WHERE (device_code = ?1 AND map_name = ?2)
            OR (?3 IS NOT NULL AND (source_ref = ?3 OR source_ref LIKE '%/' || ?3))
         ORDER BY
           CASE WHEN id IN (SELECT map_version_id FROM parks WHERE map_version_id IS NOT NULL)
                THEN 0 ELSE 1 END,
           CASE WHEN id IN (SELECT map_version_id FROM routes WHERE map_version_id IS NOT NULL)
                THEN 0 ELSE 1 END,
           CASE WHEN source = 'robot-mapping' THEN 0 ELSE 1 END,
           created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(device_code)
    .bind(map_name)
    .bind(dir)
    .fetch_optional(&state.db)
    .await?;
    Ok(found)
}

/// 中台 `park_code` → 业务园区 id（未登记的中台园区编码只记日志）。
async fn resolve_park_id(
    state: &AppState,
    park_code: Option<&str>,
) -> Result<Option<i64>, AppError> {
    let Some(code) = park_code.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let park: Option<i64> = sqlx::query_scalar("SELECT id FROM parks WHERE park_code = ?1")
        .bind(code)
        .fetch_optional(&state.db)
        .await?;
    if park.is_none() {
        tracing::warn!("中台园区编码 {code} 未在业务库登记，对齐的地图暂不归属园区");
    }
    Ok(park)
}

/// 把中台地图包落一份到业务侧暂存目录，返回（可用的 `file_path`，内容哈希）。
///
/// `resolve_package_path` 能读到中台包（同一台机器 / 共享目录）时存本地绝对路径：
/// 预览、`GET /package`、`下发地图` 都只认业务侧可读的路径。读不到时退回中台相对
/// 路径并留日志——地图行仍然对得上，只是预览 / 下发要等中台包可读。
async fn localize_package(
    state: &AppState,
    source: &BackendMap,
) -> (Option<String>, Option<String>) {
    let Some(relative) = source
        .file_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return (None, source.map_hash.clone());
    };
    let Some(path) = resolve_package_path(&state.config.backend_db_path, relative) else {
        tracing::warn!(
            "中台地图 #{} 的地图包不可读（{relative}）：对齐后预览 / 下发需要中台包可读",
            source.id
        );
        return (Some(relative.to_string()), source.map_hash.clone());
    };
    let package = match tokio::fs::read(&path).await {
        Ok(package) => package,
        Err(error) => {
            tracing::warn!("读取中台地图包失败（{}）: {error}", path.display());
            return (Some(relative.to_string()), source.map_hash.clone());
        }
    };
    let file_name = source
        .file_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("{}.zip", source.map_name.trim()));
    let stash_name = format!("align-{}-{file_name}", source.id);
    match ingest::stash_package(&state.config.ingest_dir, &stash_name, &package).await {
        Ok(path) => (
            Some(path.display().to_string()),
            Some(ingest::sha256_hex(&package)),
        ),
        Err(error) => {
            tracing::warn!("暂存中台地图包失败（{stash_name}）: {error}");
            (Some(relative.to_string()), source.map_hash.clone())
        }
    }
}
