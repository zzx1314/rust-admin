//! 平台 AI 模型库（场景目录）+ 设备模型目录快照。
//!
//! 路线模板是园区 / 平台级资产，不属于某只狗；模型目录（`rknn/models/<scene>/`）才是
//! 每只狗自己板端的事实。这里把两者拆开：
//!
//! - 设备上报的板端目录（客户端心跳 `aiCatalog`，或 `ai_point.tasks`）落
//!   `device_ai_catalogs`，并合并进 `ai_scenes`（平台模型库）；
//! - 路线编辑器只读 `GET /api/ai/scenes`，**不连任何狗**，离线也能编辑；
//! - 某台狗装没装某个场景只是「可用性」：执行期仍按实际下发那只狗的目录解析，
//!   缺了走 `missing_scene`（跳过动作 + 写任务时间线），不会换别的模型跑。
use crate::app::AppState;
use crate::core::db::now;
use crate::core::error::{ApiResponse, AppError};
use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tracing::debug;

/// 记住一台设备的板端模型目录快照，并把场景合并进平台模型库。
///
/// `catalog` 是板端 `GET /api/detect/tasks` 的原样 JSON（必须有 `tasks` 数组；
/// 没有就忽略——不能拿一份坏数据把旧快照清掉）。失败只记 debug 日志：
/// 目录上报是锦上添花，绝不影响心跳 / 任务链路。
pub(crate) async fn remember_catalog(pool: &SqlitePool, device_code: &str, catalog: &Value) {
    let device_code = device_code.trim();
    if device_code.is_empty() {
        return;
    }
    let Some(list) = catalog.get("tasks").and_then(Value::as_array) else {
        return;
    };
    let timestamp = now();
    let encoded = serde_json::to_string(catalog).unwrap_or_else(|_| "{}".to_string());
    if let Err(error) = sqlx::query(
        "INSERT INTO device_ai_catalogs (device_code, tasks, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(device_code) DO UPDATE SET tasks = excluded.tasks, updated_at = excluded.updated_at",
    )
    .bind(device_code)
    .bind(encoded)
    .bind(&timestamp)
    .execute(pool)
    .await
    {
        debug!("保存设备 {device_code} 模型目录快照失败: {error}");
        return;
    }
    for item in list {
        let Some(scene) = item
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let payload = serde_json::to_string(item).unwrap_or_else(|_| "{}".to_string());
        if let Err(error) = sqlx::query(
            "INSERT INTO ai_scenes (scene, payload, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(scene) DO UPDATE SET payload = excluded.payload, updated_at = excluded.updated_at",
        )
        .bind(scene)
        .bind(payload)
        .bind(&timestamp)
        .execute(pool)
        .await
        {
            debug!("合并平台 AI 模型库场景 {scene} 失败: {error}");
        }
    }
}

/// `GET /api/ai/scenes` —— 平台 AI 模型库（路线 / 任务动作「AI 识别」的编辑期数据源）。
///
/// 返回：
/// - `scenes`: 板端场景 JSON（`task` / `name` / `labels` / `conf` …）并集，按 `scene` 排序；
/// - `devices`: 每台上报过目录的设备及其当前可用场景（只做可用性展示 / 排查，不参与编辑拦截）。
pub async fn list_scenes(
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT scene, payload, updated_at FROM ai_scenes ORDER BY scene")
            .fetch_all(&state.db)
            .await
            .map_err(|error| AppError::Internal(format!("读取平台 AI 模型库失败: {error}")))?;

    let scenes: Vec<Value> = rows
        .into_iter()
        .filter_map(|(scene, payload, updated_at)| {
            let mut item: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            if !item.is_object() {
                item = json!({ "task": scene });
            }
            if let Some(object) = item.as_object_mut() {
                object.insert("task".to_string(), json!(scene));
                object.insert("updatedAt".to_string(), json!(updated_at));
            }
            Some(item)
        })
        .collect();

    let device_rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT device_code, tasks, updated_at FROM device_ai_catalogs ORDER BY device_code",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|error| AppError::Internal(format!("读取设备模型目录失败: {error}")))?;

    // 云端推理配置（`cloud`：当前默认模型 / 可选模型清单 / 是否配了 key）也从设备
    // 上传的板端目录快照里汇总：取最新一份带 `cloud` 的（不含 key，只有模型名和
    // available/error）。路线动作下拉「云端模型」用它；某台狗换了模型清单，
    // 重新上报后这里就跟着更新（`useAiCatalog` 直接收到）。
    let mut cloud: Option<(String, Value)> = None;
    let mut devices: Vec<Value> = Vec::new();
    for (device_code, tasks, updated_at) in device_rows {
        let parsed = serde_json::from_str::<Value>(&tasks).ok();
        if let Some(snapshot) = parsed.as_ref().and_then(|value| value.get("cloud")) {
            if snapshot.is_object()
                && cloud
                    .as_ref()
                    .is_none_or(|(latest, _)| updated_at >= *latest)
            {
                cloud = Some((updated_at.clone(), snapshot.clone()));
            }
        }
        let list = parsed
            .and_then(|value| value.get("tasks").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        let ids: Vec<&str> = list
            .iter()
            .filter_map(|item| item.get("task").and_then(Value::as_str))
            .map(str::trim)
            .filter(|scene| !scene.is_empty())
            .collect();
        devices.push(json!({
            "deviceCode": device_code,
            "scenes": ids,
            "updatedAt": updated_at,
        }));
    }

    Ok(ApiResponse::ok(json!({
        "scenes": scenes,
        "devices": devices,
        "cloud": cloud.map(|(_, value)| value),
    })))
}
