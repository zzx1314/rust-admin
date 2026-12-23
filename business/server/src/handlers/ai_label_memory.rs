//! AI 识别自定义标签 + 说明的**平台共享**记忆（`ai_label_memory`）。
//!
//! 云端 / 混合引擎的自定义标签和「说明」（写进云端提示词作判定依据）以前只记在
//! 操作员浏览器的 localStorage 里：换电脑 / 清缓存就丢，A 写的说明 B 也看不到。
//! 现在落业务库，全平台登录用户共享同一份字典（和路线 / 计划一样是平台级资产）：
//!
//! - `POST /api/ai-label-memory/labels` `{ label }`：记一个自定义标签（置顶最近使用，
//!   已存在则保留原写法和已有说明）；
//! - `POST /api/ai-label-memory/notes` `{ notes: { 标签: 说明 } }`：保存一组说明
//!   （动作保存 / 实时视频开始或热更新成功时调用，空说明不入库）；
//! - `DELETE /api/ai-label-memory/labels?label=...`：删除标签（连带它的说明）；
//! - `GET /api/ai-label-memory`：全量列表（按最近使用倒序），前端启动 / 打开页面时拉取，
//!   写操作也回全量列表，客户端以服务端为准。
//!
//! 说明默认值语义：每个标签只留**最近一次保存**的说明；用户在某个航点改了说明只改那个
//! 航点自己的动作，不会回写别的航点（行动作里的 `aiLabelNotes` 照旧各自存储）。
use crate::app::AppState;
use crate::core::auth::Claims;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use axum::extract::{Query, State};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 表里最多留这么多条（自定义标签候选列表只展示最近 50 条，说明默认值跟着标签走）。
const MAX_ROWS: i64 = 200;
const LABEL_MAX_CHARS: usize = 64;
const NOTE_MAX_CHARS: usize = 120;

#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AiLabelMemory {
    pub label: String,
    pub note: String,
    pub last_used_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelRequest {
    pub label: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesRequest {
    #[serde(default)]
    pub notes: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteQuery {
    pub label: String,
}

fn normalize_label(raw: &str) -> String {
    raw.trim().chars().take(LABEL_MAX_CHARS).collect()
}

fn normalize_note(raw: &str) -> String {
    raw.trim().chars().take(NOTE_MAX_CHARS).collect()
}

async fn fetch_all(state: &AppState) -> Result<Vec<AiLabelMemory>, AppError> {
    let rows = sqlx::query_as::<_, AiLabelMemory>(
        "SELECT label, note, last_used_at, updated_at FROM ai_label_memory
         ORDER BY last_used_seq DESC, id DESC",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(rows)
}

/// 超出上限时清掉最久未使用（`last_used_at` 最早）的行，避免表无限增长。
async fn prune(state: &AppState) -> Result<(), AppError> {
    sqlx::query(
        "DELETE FROM ai_label_memory WHERE id NOT IN (
            SELECT id FROM ai_label_memory ORDER BY last_used_seq DESC, id DESC LIMIT ?1
         )",
    )
    .bind(MAX_ROWS)
    .execute(&state.db)
    .await?;
    Ok(())
}

/// `GET /api/ai-label-memory`
pub async fn list_label_memory(
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<Vec<AiLabelMemory>>>, AppError> {
    Ok(ApiResponse::ok(fetch_all(&state).await?))
}

/// `POST /api/ai-label-memory/labels`：记一个自定义标签（置顶；保留已有说明）。
pub async fn touch_label(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<LabelRequest>,
) -> Result<Json<ApiResponse<Vec<AiLabelMemory>>>, AppError> {
    let label = normalize_label(&payload.label);
    if label.is_empty() {
        return Err(AppError::BadRequest("标签名不能为空".to_string()));
    }
    let timestamp = now();
    sqlx::query(
        "INSERT INTO ai_label_memory
            (label, note, last_used_seq, last_used_at, created_by, updated_by, created_at, updated_at)
         VALUES (
            ?1, '',
            (SELECT COALESCE(MAX(last_used_seq), 0) + 1 FROM ai_label_memory),
            ?2, ?3, ?3, ?2, ?2
         )
         ON CONFLICT(label) DO UPDATE SET
            last_used_seq = (SELECT COALESCE(MAX(last_used_seq), 0) + 1 FROM ai_label_memory),
            last_used_at = excluded.last_used_at,
            updated_by = excluded.updated_by,
            updated_at = excluded.updated_at",
    )
    .bind(&label)
    .bind(&timestamp)
    .bind(claims.sub)
    .execute(&state.db)
    .await?;
    prune(&state).await?;
    Ok(ApiResponse::ok(fetch_all(&state).await?))
}

/// `POST /api/ai-label-memory/notes`：保存一组说明（空说明跳过；未出现过的标签补建行）。
///
/// 覆盖式更新该标签的说明（最近一次保存的生效），并记 `updated_by`；不动 `last_used_at`
/// （改说明不应改变自定义标签的最近使用顺序）。
pub async fn save_notes(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    Json(payload): Json<NotesRequest>,
) -> Result<Json<ApiResponse<Vec<AiLabelMemory>>>, AppError> {
    let timestamp = now();
    let mut transaction = state.db.begin().await?;
    for (raw_label, raw_note) in &payload.notes {
        let label = normalize_label(raw_label);
        let note = normalize_note(raw_note);
        if label.is_empty() || note.is_empty() {
            continue;
        }
        sqlx::query(
            "INSERT INTO ai_label_memory
                (label, note, last_used_seq, last_used_at, note_updated_at,
                 created_by, updated_by, created_at, updated_at)
             VALUES (
                ?1, ?2,
                (SELECT COALESCE(MAX(last_used_seq), 0) + 1 FROM ai_label_memory),
                ?3, ?3, ?4, ?4, ?3, ?3
             )
             ON CONFLICT(label) DO UPDATE SET
                note = excluded.note,
                note_updated_at = excluded.note_updated_at,
                updated_by = excluded.updated_by,
                updated_at = excluded.updated_at",
        )
        .bind(&label)
        .bind(&note)
        .bind(&timestamp)
        .bind(claims.sub)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    prune(&state).await?;
    Ok(ApiResponse::ok(fetch_all(&state).await?))
}

/// `DELETE /api/ai-label-memory/labels?label=...`：删除标签（连带它的说明默认值）。
///
/// 只删共享字典里的这一条；已经写进各航点 / 各动作的 `labels` + `aiLabelNotes` 不受影响。
pub async fn delete_label(
    State(state): State<AppState>,
    Query(query): Query<DeleteQuery>,
) -> Result<Json<ApiResponse<Vec<AiLabelMemory>>>, AppError> {
    let label = normalize_label(&query.label);
    if label.is_empty() {
        return Err(AppError::BadRequest("标签名不能为空".to_string()));
    }
    sqlx::query("DELETE FROM ai_label_memory WHERE label = ?1")
        .bind(&label)
        .execute(&state.db)
        .await?;
    Ok(ApiResponse::ok(fetch_all(&state).await?))
}
