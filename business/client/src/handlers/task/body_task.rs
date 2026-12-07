//! 回充对桩（`5000 kind=3`）/ 出桩（`kind=5`）：一条 `5003` 建任务，等 5009 跟随。

use crate::task::dispatch::TaskMode;
use crate::task::report::report_progress;
use crate::zhpro::client::ZhProClient;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;

use super::Deps;
use super::TaskMeta;
use crate::zhpro::protocol::*;

pub(super) async fn run(deps: &Deps<'_>, client: &Arc<ZhProClient>, meta: &TaskMeta<'_>) {
    let code = meta.code;
    let kind = if meta.mode == TaskMode::Recharge {
        TaskKind::Recharge
    } else {
        TaskKind::Undock
    };
    let data = json!({
        "kind": kind.code(),
        "name": meta.name,
        "schedule": 0,
        "execute_at": now_ms().to_string(),
        "priority": 0,
        "record": false,
        "params": Value::Null
    });
    match client.call(T_TASK_CREATE, data).await {
        Ok(reply) => {
            let robot_task = reply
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
                Some(format!("{}任务已受理", kind.as_str())),
                None,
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
                Some(format!("任务下发失败: {e}")),
                None,
                None,
                None,
            )
            .await;
        }
    }
}
