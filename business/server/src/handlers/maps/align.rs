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
/// 三条分支，按优先级：
/// 1. 业务库已有 `source_id` 相同的行 → 什么都不做（重复通知）；
/// 2. 能认回「同一张本体图」的业务行 → 原地更新中台链接 / 版本 / 包元数据 / 状态；
/// 3. 认不回来 → 新建一行（命名沿用中台图名，园区按 `parkCode` 反查）。
pub async fn apply_align_map(
    state: &AppState,
    payload: &AlignMapRequest,
) -> Result<Value, AppError> {
    if payload.map_id <= 0 {
        return Err(AppError::BadRequest("缺少 mapId".to_string()));
    }

    // 中台才是地图主库：元数据一律以中台这一行为准，不接受调用方传值。
    let backend = backend_pool(state).await?;
    let source = fetch_backend_map(&backend, payload.map_id).await?;
    backend.close().await;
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
    let timestamp = now();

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

    // 2) 认回同一张本体图的业务行：原地换链接，路线 / 基线 / 任务引用不变
    if let Some(map_id) = find_same_body_row(
        state,
        source.device_code.as_deref(),
        &source.map_name,
        source.file_name.as_deref(),
    )
    .await?
    {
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

    // 3) 业务库里完全没有这张图：按导入新建一行
    let map_id = format!("ROS-MAP-{source_id}@{version}");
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
    // 本体目录名：包名能对上已登记的本体目录就沿用，避免导入出一张本体上没有的图
    let source_ref =
        crate::mapdir::source_ref_for_file_name(&state.db, source.file_name.as_deref()).await?;
    let already: Option<String> = sqlx::query_scalar("SELECT id FROM map_versions WHERE id = ?1")
        .bind(&map_id)
        .fetch_optional(&state.db)
        .await?;
    if already.is_some() {
        // 极端情况：id 被别的记录占了（同名同版本的另一张中台图）——只补中台链接
        sqlx::query(
            "UPDATE map_versions SET source_id = ?1, status = '已发布', note = ?2 WHERE id = ?3",
        )
        .bind(&source_id)
        .bind(&note)
        .bind(&map_id)
        .execute(&state.db)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO map_versions (id, park_id, device_code, map_name, version, frame_id, crs,
                origin, resolution, floors, road_count, no_go_count, status, map_hash, map_width,
                map_height, note, published_at, created_at, source, source_id, file_name,
                file_path, file_size, source_ref)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, '已发布', ?13, ?14,
                ?15, ?16, ?17, ?18, 'backend', ?19, ?20, ?21, ?22, ?23)",
        )
        .bind(&map_id)
        .bind(park_id)
        .bind(
            source
                .device_code
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        )
        .bind(&source.map_name)
        .bind(&version)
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
        .bind(&map_hash)
        .bind(source.map_width)
        .bind(source.map_height)
        .bind(&note)
        .bind(
            source
                .publish_time
                .clone()
                .unwrap_or_else(|| timestamp.clone()),
        )
        .bind(&timestamp)
        .bind(&source_id)
        .bind(&source.file_name)
        .bind(&file_path)
        .bind(source.file_size)
        .bind(&source_ref)
        .execute(&state.db)
        .await?;
    }

    // 园区还没有基线时顺手绑上：否则这张图发布了、园区页照样是「还没有绑定任何地图」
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
        "中台地图 #{}（{version}）已作为新地图 {map_id} 导入业务库（绑定园区基线：{bound}）",
        source.id
    );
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

/// 自愈：中台已发布、业务库却没有对应行的情况。
///
/// 覆盖三类遗漏：发布通知没送到（信道重连 / 业务平台重启）、本功能上线前就已经
/// 派生发布过的存量数据、业务平台库里被手工改过 `source_id` 的行。
/// 由 `sync_map_statuses`（启动 + 每 30s + 拉地图列表时）顺手跑，**只做认得回的那一半**：
/// 业务库完全没有这张图时不在这里新建——那种要向人确认园区，是 `import-backend`
/// 与 [`apply_align_map`] 分支 3 的语义。
///
/// ⚠️ **同一张本体图可能有多条「已发布」的中台记录**（中台按「名字 + 设备」认图，
/// 改名上传就成了另一条：现场 `2026_11_27_09_54_17` 与 `2026_11_27_09_54_17_1`
/// 都停在已发布）。所以两条约束不能松：
/// 1. 候选按**发布时间倒序**处理，最新那一版先占住业务行；
/// 2. 只允许**向前**走：业务行当前的链接仍指一条已发布记录、而且比这一版**更新**时就不动它。
///    不能放宽成「指向任何仍已发布的记录就跳过」——那样已经在旧版上的行永远追不上新发布
///    的那一版（2026-11-29 现场：行停在 v1.0，v1.1 发布了却进不来）；
///    也不能收紧成「不管新旧都改」——那就是每 30s 在两版之间翻来翻去（同一现场实测）。
///
/// 返回修掉的行数；任何失败只记日志，不影响地图列表本身。
pub(crate) async fn heal_published_versions(state: &AppState, backend: &SqlitePool) -> usize {
    let candidates: Vec<(i64, Option<String>)> = match sqlx::query_as(
        "SELECT id, publish_time FROM dog_map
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
    // 已发布的 id → 发布时间：判断「业务行现在指的这版是不是比候选更新」
    let published: std::collections::HashMap<String, String> = candidates
        .iter()
        .map(|(id, publish_time)| (id.to_string(), publish_time.clone().unwrap_or_default()))
        .collect();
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
    for (id, publish_time) in candidates {
        if known.contains(&id.to_string()) {
            continue;
        }
        let publish_time = publish_time.unwrap_or_default();
        match heal_one(state, backend, id, &publish_time, &published).await {
            Ok(true) => healed += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!("补对齐中台地图 #{id} 失败: {error}"),
        }
    }
    healed
}

/// 单张地图的补对齐：中台这一版 → 认回同一张本体图的业务行（没有就放弃）。
///
/// `publish_time`：中台这一版的发布时间；`published`：已发布 id → 发布时间。
/// 业务行当前的链接还是**更新**的一版已发布记录时直接放弃（只向前走，见
/// `heal_published_versions` 的两条规则）。
async fn heal_one(
    state: &AppState,
    backend: &SqlitePool,
    id: i64,
    publish_time: &str,
    published: &std::collections::HashMap<String, String>,
) -> Result<bool, AppError> {
    let Some(source) = fetch_backend_map(backend, id).await? else {
        return Ok(false);
    };
    let Some(map_id) = find_same_body_row(
        state,
        source.device_code.as_deref(),
        &source.map_name,
        source.file_name.as_deref(),
    )
    .await?
    else {
        return Ok(false);
    };
    let current: Option<Option<String>> =
        sqlx::query_scalar("SELECT source_id FROM map_versions WHERE id = ?1")
            .bind(&map_id)
            .fetch_optional(&state.db)
            .await?;
    let current = current.flatten().unwrap_or_default();
    if let Some(current_time) = published.get(current.trim())
        && current_time.as_str() >= publish_time
    {
        // 这一行指向的已发布版本不比候选旧：不动它（只向前走，避免两版已发布时来回翻）
        return Ok(false);
    }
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
    PublishedVersion {
        source: &source,
        source_id: &source_id,
        version: &version,
        file_path: file_path.as_deref(),
        map_hash: map_hash.as_deref(),
        park_id,
        note: &note,
    }
    .write_onto(state, &map_id)
    .await?;
    tracing::info!("中台地图 #{id}（{version}）已补对齐到业务地图 {map_id}");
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
    let dir = file_name.and_then(crate::mapdir::dir_from_file_name);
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
