//! 「同步媒体」：把板端攒下的训练图回传中台。
//!
//! 只动板子自己的磁盘与上行网络，**不碰本体**：本体没连（关机 / 断链）也应该能把
//! 已经采好的巡检图传回中台，所以放在本体门禁之前。
//!
//! 一轮同步在 4G 上可能跑几分钟，中台设备页要能看到「已上传 8/24」而不是干等
//! final 的 `command_result`，所以自己发 `command_progress`。

use crate::media::media_sync;
use crate::net::wire::WsMessage;
use crate::net::wire::command_request_id;
use crate::net::wire::send_command_result_with;
use chrono::Local;
use robodog_device_client::core::config::Config;
use serde_json::json;
use tokio::sync::mpsc;

use super::log_outcome;

pub(super) async fn run(
    config: &Config,
    msg: &WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    command: &str,
) {
    let progress_tx = out_tx.clone();
    let progress_request_id = command_request_id(msg);
    let progress = move |p: media_sync::SyncProgress| {
        let Some(request_id) = progress_request_id.clone() else {
            return;
        };
        let _ = progress_tx.try_send(WsMessage {
            msg_type: "command_progress".to_string(),
            ts: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            payload: json!({
                "requestId": request_id,
                "command": "同步媒体",
                "uploaded": p.uploaded,
                "failed": p.failed,
                "total": p.total,
                "batchesDone": p.batches_done,
                "batchesTotal": p.batches_total,
            }),
        });
    };
    let summary = media_sync::sync(msg.payload.get("params"), config, Some(&progress)).await;
    // 结构化结果比纯文案好判：中台要区分「目录已清空」与「还剩几张」，
    // 前端才能把「完成」和「部分完成 / 再点一次」分开显示。
    let result: Result<String, String> = match &summary {
        Ok(summary) => Ok(summary.to_string()),
        Err(error) => Err(error.clone()),
    };
    let extra = match &summary {
        Ok(summary) => json!({
            "drained": summary.drained(),
            "scanned": summary.scanned,
            "uploaded": summary.uploaded,
            "existing": summary.existing,
            "failed": summary.failed,
            "deleted": summary.deleted,
            "remaining": summary.remaining,
        }),
        Err(_) => json!({}),
    };
    send_command_result_with(out_tx, msg, command, &result, extra).await;
    log_outcome(out_tx, command, &result).await;
}
