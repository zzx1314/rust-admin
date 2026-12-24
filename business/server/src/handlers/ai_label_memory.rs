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
use serde_json::Value;
use sqlx::SqlitePool;
use std::collections::{BTreeMap, HashMap};

/// 表里最多留这么多条（自定义标签候选列表只展示最近 50 条，说明默认值跟着标签走）。
const MAX_ROWS: i64 = 200;
const LABEL_MAX_CHARS: usize = 64;
const NOTE_MAX_CHARS: usize = 500;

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

/// 超出上限时清掉最久未使用（`last_used_seq` 最小）的行，避免表无限增长。
async fn prune(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM ai_label_memory WHERE id NOT IN (
            SELECT id FROM ai_label_memory ORDER BY last_used_seq DESC, id DESC LIMIT ?1
         )",
    )
    .bind(MAX_ROWS)
    .execute(pool)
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
    prune(&state.db).await?;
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
    prune(&state.db).await?;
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

/// 把一组动作里的「AI 识别」动作收进 `out`（判定口径与前端 `isAiActionKind` 一致）。
fn push_ai_actions<'a>(actions: Option<&'a Value>, out: &mut Vec<&'a Value>) {
    let Some(list) = actions.and_then(Value::as_array) else {
        return;
    };
    for action in list {
        let kind = action.get("type").and_then(Value::as_str).unwrap_or("");
        if kind.to_uppercase().contains("AI") || kind.contains("识别") {
            out.push(action);
        }
    }
}

/// 收集一段 `route_data` JSON 里所有「AI 识别」动作（航点 / 航段 / 返航段）。
fn ai_actions_of(data: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    if let Some(points) = data.get("points").and_then(Value::as_array) {
        for point in points {
            push_ai_actions(point.get("actions"), &mut out);
        }
    }
    if let Some(legs) = data.get("legs").and_then(Value::as_array) {
        for leg in legs {
            push_ai_actions(leg.get("actions"), &mut out);
        }
    }
    if let Some(return_leg) = data.get("returnLeg") {
        if return_leg.is_object() {
            push_ai_actions(return_leg.get("actions"), &mut out);
        } else if let Some(legs) = return_leg.as_array() {
            for leg in legs {
                push_ai_actions(leg.get("actions"), &mut out);
            }
        }
    }
    out
}

/// 从历史路线动作里补齐共享字典（升级前保存的 AI 动作里的自定义标签 + 说明）。
///
/// 为什么需要：共享表 `ai_label_memory` 是这次才加的，以前写好的说明只存在各路线
/// 动作的 `aiLabelNotes` 里；不补的话老路线（例如「广汇园区二期-功能测试」）在别的
/// 航点新加 AI 识别时勾不到标签、也带不出说明。
///
/// 只回填**带说明**的自定义标签（`aiLabelNotes` 键）：动作 `labels` 里的普通类别名
/// 大多是模型自带的场景类别（老的模型包目录可能已经不在 `ai_scenes` 里，区分不出来），
/// 全塞进「自定义标签」候选只会污染下拉列表。新界面保存过的自定义标签（即使没写说明）
/// 会通过 `POST /api/ai-label-memory/labels` 正常入表，不走这里。
///
/// 只补不覆盖：
/// - 已经有非空说明的标签保持原样（新界面保存过的更新）；
/// - 只填空说明 / 补缺失的标签行；
/// - 标签顺序按路线 `updated_at` 从旧到新分配 `last_used_seq`（最近更新的路线在前）；
/// - 可重复执行（幂等）。
pub async fn backfill_from_routes(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let routes: Vec<String> =
        sqlx::query_scalar("SELECT route_data FROM routes ORDER BY updated_at ASC, id ASC")
            .fetch_all(pool)
            .await?;
    if routes.is_empty() {
        return Ok(0);
    }
    // 1) 同一标签在多条路线里说明不同：取**最近更新**路线里的那份。
    //    倒序（最新路线优先）扫一遍，先见到的留下。
    let mut latest_notes: HashMap<String, (String, String)> = HashMap::new();
    for route_data in routes.iter().rev() {
        let Ok(data) = serde_json::from_str::<Value>(route_data) else {
            continue;
        };
        for action in ai_actions_of(&data) {
            let Some(notes) = action.get("aiLabelNotes").and_then(Value::as_object) else {
                continue;
            };
            for (raw_label, raw_note) in notes {
                let label = normalize_label(raw_label);
                let note = normalize_note(raw_note.as_str().unwrap_or_default());
                if label.is_empty() || note.is_empty() {
                    continue;
                }
                latest_notes
                    .entry(label.to_lowercase())
                    .or_insert_with(|| (label.clone(), note));
            }
        }
    }
    if latest_notes.is_empty() {
        return Ok(0);
    }
    let mut seq: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(last_used_seq), 0) FROM ai_label_memory")
            .fetch_one(pool)
            .await?;
    let timestamp = now();
    let mut touched = 0u64;
    // 2) 按路线从旧到新补进共享字典：已存在的非空说明保持不动（可能已被新界面更新过），
    //    只补缺失的标签行 / 空说明；最新更新路线里的标签排在前面。
    for route_data in &routes {
        let Ok(data) = serde_json::from_str::<Value>(route_data) else {
            continue;
        };
        for action in ai_actions_of(&data) {
            let Some(notes) = action.get("aiLabelNotes").and_then(Value::as_object) else {
                continue;
            };
            for raw_label in notes.keys() {
                let label = normalize_label(raw_label);
                if label.is_empty() {
                    continue;
                }
                let Some((canonical, note)) = latest_notes.get(&label.to_lowercase()) else {
                    continue;
                };
                let existing: Option<(String,)> =
                    sqlx::query_as("SELECT note FROM ai_label_memory WHERE label = ?1")
                        .bind(canonical)
                        .fetch_optional(pool)
                        .await?;
                match existing {
                    Some((old,)) if !old.trim().is_empty() => {}
                    Some(_) => {
                        sqlx::query(
                            "UPDATE ai_label_memory
                             SET note = ?1, note_updated_at = ?2, updated_at = ?2
                             WHERE label = ?3",
                        )
                        .bind(note)
                        .bind(&timestamp)
                        .bind(canonical)
                        .execute(pool)
                        .await?;
                        touched += 1;
                    }
                    None => {
                        seq += 1;
                        sqlx::query(
                            "INSERT INTO ai_label_memory
                                (label, note, last_used_seq, last_used_at, note_updated_at,
                                 created_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?4, ?4, ?4)",
                        )
                        .bind(canonical)
                        .bind(note)
                        .bind(seq)
                        .bind(&timestamp)
                        .execute(pool)
                        .await?;
                        touched += 1;
                    }
                }
            }
        }
    }
    prune(pool).await?;
    Ok(touched)
}
