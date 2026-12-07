//! 4001 建图收尾：报进度 → 回传中台 → 清建图会话。

use crate::maps::mapupload::UploadOutcome;
use crate::maps::send_map_saved_event;
use crate::maps::upload_mapping_to_zentai;
use crate::task::report::report_progress;
use crate::task::state::clear_active_task_if;

use super::Pump;
use crate::zhpro::protocol::*;
use tracing::info;

impl Pump {
    pub(super) async fn on_map_saved(&mut self, env: &Envelope) {
        let Pump {
            client,
            out_tx,
            state,
            active,
            local_mapping,
            config,
            ..
        } = self;
        let ok = env.is_ok();
        info!(
            "收到 4001 地图保存结果: {} {}",
            if ok { "成功" } else { "失败" },
            env.message()
        );

        // 交给建图会话解析（会话只认第一次，避免重复收尾）
        let session = local_mapping.lock().await.clone();
        let Some(session) = session else {
            // 不在建图流程中（例如运维手动建图），只记录事件
            send_map_saved_event(out_tx, ok, env.message(), None).await;
            return;
        };
        let Some(saved) = session.on_map_saved(&env.data).await else {
            return;
        };

        // 建图任务收尾：给业务侧一个明确的终态，而不是只发一条 event
        let task_code = {
            let guard = active.lock().await;
            guard
                .as_ref()
                .map(|a| a.task_code.clone())
                .unwrap_or_default()
        };
        let map_hint = saved.dir_name().or_else(|| saved.map_path.clone());

        if saved.success {
            // 成功：先把「已保存到本体」报上去，再尝试回传中台
            report_progress(
                out_tx,
                &task_code,
                "执行中",
                90,
                Some(match &map_hint {
                    Some(name) => format!("地图已保存到本体: {name}"),
                    None => "地图已保存到本体".to_string(),
                }),
                Some("mapping.saved".to_string()),
                Some("mapping".to_string()),
                None,
            )
            .await;

            // 地图回传中台（A 方案）
            let outcome = upload_mapping_to_zentai(config, &saved).await;
            let (status, progress, message) = match outcome {
                UploadOutcome::Skipped(reason) => {
                    ("已完成", 100, format!("建图完成（未回传中台：{reason}）"))
                }
                UploadOutcome::Uploaded { map_id } => {
                    ("已完成", 100, format!("建图完成，地图已入库中台: {map_id}"))
                }
                UploadOutcome::Failed { reason } => {
                    ("异常", 90, format!("建图完成，但回传中台失败: {reason}"))
                }
            };
            report_progress(
                out_tx,
                &task_code,
                status,
                progress,
                Some(message.clone()),
                Some("mapping.done".to_string()),
                Some("mapping".to_string()),
                None,
            )
            .await;
            send_map_saved_event(out_tx, true, &saved.message, map_hint.clone()).await;
            info!("建图任务 {task_code} 收尾: {message}");
            *local_mapping.lock().await = None;
            // 新地图刚落到本体：立刻刷新地图目录快照（心跳 `maps`），否则平台
            // 还会拿旧列表把「刚建好的图」判成「本体上没有」而拦下发。
            {
                let state = state.clone();
                let client = client.clone();
                tokio::spawn(async move {
                    crate::maps::refresh_body_maps(&state, &client).await;
                });
            }
            // 建图收尾可能晚于「新任务下发」：只清自己那条（见
            // `clear_active_task_if`），否则会把新任务的上下文清掉
            clear_active_task_if(active, state, &task_code).await;
        } else {
            let message = format!("建图保存失败: {}", saved.message);
            report_progress(
                out_tx,
                &task_code,
                "异常",
                0,
                Some(message.clone()),
                Some("mapping.failed".to_string()),
                Some("mapping".to_string()),
                None,
            )
            .await;
            send_map_saved_event(out_tx, false, &saved.message, None).await;
            *local_mapping.lock().await = None;
            clear_active_task_if(active, state, &task_code).await;
        }
    }
}
