//! 告警证据图的**平台侧留档**与读取。
//!
//! # 为什么要有这一层
//!
//! 板端 AI 命中 / 数量核对不一致会画框存一张 JPG，路径写在告警正文里
//! （`（证据：/opt/.../detect_jobs/TK-.../pt0/...jpg）`）。但那张图在板端磁盘上，
//! 平台读不到；而且推送成功后 `ai_cleanup` 会让客户端把板端存证删掉。于是工单详情
//! 「关联告警」里只剩一串点不开的路径。
//!
//! 实际上图片字节**已经到过服务端**：客户端代调模式下，`ai_detect` / `ai_alert` /
//! `ai_evidence` 都会带 `evidenceImage`（base64），以前只拿去发企业微信
//! `msgtype=image`。这里在告警落库 / 补图时顺手把同一份字节写进
//! `<alert_evidence_dir>/<alert_id>/<sha256>.<ext>`，并记一行 `alert_evidence`。
//! 板端那份照旧可以删，平台这份留给告警中心 / 工单详情回看。
//!
//! 约定与航点照片一致：只存相对路径、接口绝不回服务器绝对目录、前端按 Blob 取图
//! （`GET /api/alerts/evidence/{id}/file` 要 Bearer，`<img src>` 带不上头）。

use crate::alert::notify::NoticeImage;
use crate::app::AppState;
use crate::core::db::now;
use crate::core::error::AppError;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use std::path::{Component, Path as FsPath, PathBuf};
use tracing::{debug, warn};

#[derive(Debug, FromRow)]
struct EvidenceFile {
    file_path: String,
    mime: String,
}

/// 把一条告警的证据图落盘 + 记库。
///
/// 失败只打日志**不打断告警链路**：图存不下来不能把卡片发不出去 / 告警不落库。
/// `image` 为 `None`（服务端直连板端、老客户端没带字节）时是空操作。
pub async fn store(
    state: &AppState,
    alert_code: &str,
    label: Option<&str>,
    source_path: &str,
    image: Option<&NoticeImage>,
) {
    let Some(image) = image else {
        return;
    };
    if let Err(error) = store_inner(state, alert_code, label, source_path, image).await {
        warn!(alert = %alert_code, "证据图平台留档失败（告警本身不受影响）: {error}");
    }
}

async fn store_inner(
    state: &AppState,
    alert_code: &str,
    label: Option<&str>,
    source_path: &str,
    image: &NoticeImage,
) -> Result<(), String> {
    let alert_id: Option<i64> = sqlx::query_scalar("SELECT id FROM alerts WHERE alert_code = ?1")
        .bind(alert_code)
        .fetch_optional(&state.db)
        .await
        .map_err(|error| format!("回查告警 id 失败: {error}"))?;
    let Some(alert_id) = alert_id else {
        return Err(format!("告警 {alert_code} 不存在"));
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image.base64.as_bytes())
        .map_err(|error| format!("解码证据图 base64 失败: {error}"))?;
    let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else {
        "image/jpeg"
    };
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    // 同一告警重复上报同一张图（弱网重传 / 卡片与补图拿到同一帧）不新增行，也不重写文件
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM alert_evidence WHERE alert_id = ?1 AND sha256 = ?2 LIMIT 1",
    )
    .bind(alert_id)
    .bind(&digest)
    .fetch_optional(&state.db)
    .await
    .map_err(|error| format!("查证据图去重失败: {error}"))?;
    if exists.is_some() {
        return Ok(());
    }

    let relative = format!("{alert_id}/{digest}.{ext}");
    let root = &state.config.alert_evidence_dir;
    let absolute = root.join(&relative);
    if let Some(parent) = absolute.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("创建证据图目录失败（{}）: {error}", parent.display()))?;
    }
    tokio::fs::write(&absolute, &bytes)
        .await
        .map_err(|error| format!("写证据图失败（{}）: {error}", absolute.display()))?;

    let source = source_path.trim();
    let file_name = source
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("evidence-{alert_id}.{ext}"));
    let label = label.map(str::trim).filter(|text| !text.is_empty());
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO alert_evidence
            (alert_id, label, source_path, file_name, file_path, mime, file_size, sha256, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(alert_id)
    .bind(label)
    .bind((!source.is_empty()).then_some(source))
    .bind(&file_name)
    .bind(&relative)
    .bind(mime)
    .bind(bytes.len() as i64)
    .bind(&digest)
    .bind(now())
    .execute(&state.db)
    .await;
    if let Err(error) = inserted {
        let _ = tokio::fs::remove_file(&absolute).await;
        return Err(format!("写证据图记录失败: {error}"));
    }
    debug!(alert_id, bytes = bytes.len(), %relative, "告警证据图已留档");
    Ok(())
}

/// `GET /api/alerts/evidence/{id}/file` — 原图字节（前端取 Blob 后挂 `<img>` / 下载）。
pub async fn download_evidence(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<i64>,
) -> Result<Response, AppError> {
    let row = sqlx::query_as::<_, EvidenceFile>(
        "SELECT file_path, mime FROM alert_evidence WHERE id = ?1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("证据图不存在".to_string()))?;
    let absolute = resolve_path(&state.config.alert_evidence_dir, &row.file_path)?;
    let bytes = tokio::fs::read(&absolute).await.map_err(|error| {
        AppError::NotFound(format!(
            "证据图文件不存在或已被清理（{}）: {error}",
            absolute.display()
        ))
    })?;
    let mime = if row.mime == "image/png" {
        "image/png"
    } else {
        "image/jpeg"
    };
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let mut response = Body::from(bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("inline; filename=\"evidence-{id}.{ext}\""))
            .unwrap_or(HeaderValue::from_static("inline")),
    );
    // 同一份证据图内容不变，浏览器可以缓存一段时间（文件名不带版本，按 id 取）
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    *response.status_mut() = StatusCode::OK;
    Ok(response)
}

/// 告警删除时顺带删掉它的证据图文件（数据库行由外键 ON DELETE CASCADE 收掉）。
///
/// 先由调用方查出 `file_path`，事务提交后再调用（删文件失败只记日志，不阻止删告警）。
pub async fn remove_files(root: &FsPath, relative_paths: &[String]) {
    for relative in relative_paths {
        match resolve_path(root, relative) {
            Ok(absolute) => {
                if let Err(error) = tokio::fs::remove_file(&absolute).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    warn!("删除证据图文件失败（{}）: {error}", absolute.display());
                }
                if let Some(parent) = absolute.parent() {
                    let _ = tokio::fs::remove_dir(parent).await; // 非空时失败，忽略
                }
            }
            Err(error) => warn!("证据图路径不合法（{relative}），跳过删除: {error}"),
        }
    }
}

/// 超期证据图清理（保留 `config.alert_evidence_keep_days` 天；`0` = 不清理）。
pub async fn sweep_expired(state: &AppState) -> Result<usize, AppError> {
    let keep_days = state.config.alert_evidence_keep_days;
    if keep_days <= 0 {
        return Ok(0);
    }
    let cutoff = (chrono::Local::now() - chrono::Duration::days(keep_days))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, file_path FROM alert_evidence WHERE created_at < ?1")
            .bind(&cutoff)
            .fetch_all(&state.db)
            .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let mut removed = 0usize;
    for (id, relative) in &rows {
        if let Ok(absolute) = resolve_path(&state.config.alert_evidence_dir, relative) {
            let _ = tokio::fs::remove_file(&absolute).await;
            if let Some(parent) = absolute.parent() {
                let _ = tokio::fs::remove_dir(parent).await;
            }
        }
        sqlx::query("DELETE FROM alert_evidence WHERE id = ?1")
            .bind(id)
            .execute(&state.db)
            .await?;
        removed += 1;
    }
    tracing::info!(removed, keep_days, "告警证据图超期清理完成");
    Ok(removed)
}

/// 相对路径 → 绝对路径；只认 `alert_evidence_dir` 下面、且不含 `..` 的路径。
fn resolve_path(root: &FsPath, relative: &str) -> Result<PathBuf, AppError> {
    let relative = PathBuf::from(relative.trim());
    if relative.is_absolute()
        || relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(AppError::BadRequest("证据图路径不合法".to_string()));
    }
    let absolute = root.join(&relative);
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let parent = absolute.parent().map(|parent| {
        parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf())
    });
    match parent {
        Some(parent) if parent.starts_with(&root) => Ok(absolute),
        _ => Err(AppError::BadRequest("证据图路径越界".to_string())),
    }
}
