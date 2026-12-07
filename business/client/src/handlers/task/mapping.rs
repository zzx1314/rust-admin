//! 建图任务（`5000 kind=1`）：起一个 [`MappingSession`] 放进槽位，后续由 5009 跟随。

use crate::task::report::report_progress;
use crate::task::state::clear_active_task;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use std::sync::Arc;
use tracing::error;

use super::Deps;
use super::TaskMeta;

pub(super) async fn run(deps: &Deps<'_>, client: &Arc<ZhProClient>, meta: &TaskMeta<'_>) {
    let code = meta.code;
    let session = Arc::new(MappingSession::new(client.clone()));
    *deps.local_mapping.lock().await = Some(session.clone());
    let kind = match deps.config.map_kind.as_str() {
        "indoor" => crate::zhpro::protocol::MappingType::Indoor,
        _ => crate::zhpro::protocol::MappingType::Outdoor,
    };
    match session.start(meta.name, kind).await {
        Ok(task_id) => {
            report_progress(
                deps.out_tx,
                code,
                "执行中",
                0,
                Some("建图任务已下发".to_string()),
                Some("mapping.preparing".to_string()),
                Some(task_id),
                None,
            )
            .await;
        }
        Err(e) => {
            error!("建图任务下发失败: {e}");
            report_progress(
                deps.out_tx,
                code,
                "异常",
                0,
                Some(format!("建图任务下发失败: {e}")),
                None,
                None,
                None,
            )
            .await;
            // 建图没起来：别留着「正在建图」的占位，否则进度定时器会拿它刷假状态
            *deps.local_mapping.lock().await = None;
            clear_active_task(deps.active, deps.state).await;
        }
    }
}
