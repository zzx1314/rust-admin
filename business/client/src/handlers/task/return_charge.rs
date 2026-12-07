//! 返航充电（`TaskMode::ReturnToCharge`，走 `5014`）：先把业务 `mapId` 解析成本体目录名。

use crate::task::dispatch::parse_map_binding;
use crate::task::report::report_progress;
use crate::task::state::clear_active_task;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MapManager;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use tracing::warn;

use super::Deps;
use super::TaskMeta;
use crate::zhpro::protocol::T_RETURN_TO_CHARGE;

pub(super) async fn run(
    deps: &Deps<'_>,
    client: &Arc<ZhProClient>,
    payload: &Value,
    meta: &TaskMeta<'_>,
) {
    let code = meta.code;
    let binding = parse_map_binding(payload);
    // 5014 的 `map_id` 是本体目录名（4013 `path` 最后一段），不是业务 ID
    let manager = MapManager::new(client.clone());
    let robot_map = match manager
        .resolve(&[&binding.map_dir, &binding.map_path, &binding.map_id])
        .await
    {
        Ok(map) => map,
        Err(e) => {
            warn!("任务 {code} 的地图不在本体上，拒绝返充: {e}");
            report_progress(deps.out_tx, code, "异常", 0, Some(e), None, None, None).await;
            clear_active_task(deps.active, deps.state).await;
            return;
        }
    };
    match client
        .call(T_RETURN_TO_CHARGE, json!({ "map_id": robot_map.map_id }))
        .await
    {
        Ok(data) => {
            let robot_task = data
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(a) = deps.active.lock().await.as_mut() {
                a.nav_task_id = robot_task.clone();
            }
            report_progress(
                deps.out_tx,
                code,
                "执行中",
                0,
                Some("返回充电点任务已受理".to_string()),
                Some("return_to_charge.preparing".to_string()),
                robot_task,
                None,
            )
            .await;
        }
        Err(e) => {
            report_progress(
                deps.out_tx,
                code,
                "异常",
                0,
                Some(format!("返回充电点失败: {e}")),
                None,
                None,
                None,
            )
            .await;
        }
    }
}
