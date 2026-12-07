//! 「回传录像」：把板端攒下的任务录像逐段传回平台。
//!
//! 与「同步媒体」同一类长任务——只动板子自己的磁盘与上行网络，不碰本体，所以
//! 同样放在本体门禁之前。
//!
//! **录像不再自动回传**（任务终态 / 客户端启动都不传），只有这条指令会调：
//! 平台要哪一轮就点哪一轮，录像攒在板端 `RECORD_DIR/<计划>/`。
//!
//! 必须 spawn 出去：一场巡检的录像可能几百 MB，4G 上要跑几十分钟，绝不能把业务
//! WebSocket 的消息循环 await 死（后面的「暂停 / 取消 / 任务下发」会全堵住）。
//! 消息本身也搬进后台任务：回执要按原 `requestId` / `msgId` 对回去。

use crate::actions::record::Recorder;
use crate::net::wire::WsMessage;
use crate::net::wire::command_request_id;
use crate::net::wire::send_command_result_with;
use chrono::Local;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;

use super::log_outcome;

pub(super) async fn run(
    recorder: &Arc<Recorder>,
    msg: WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
) {
    let recorder = recorder.clone();
    let task_out = out_tx.clone();
    let progress_tx = out_tx.clone();
    let progress_request_id = command_request_id(&msg);
    tokio::spawn(async move {
        let progress = move |p: crate::actions::record::SyncProgress| {
            let Some(request_id) = progress_request_id.clone() else {
                return;
            };
            let _ = progress_tx.try_send(WsMessage {
                msg_type: "command_progress".to_string(),
                ts: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                payload: json!({
                    "requestId": request_id,
                    "command": "回传录像",
                    "uploaded": p.uploaded,
                    "failed": p.failed,
                    "total": p.total,
                    "remaining": p.remaining,
                }),
            });
        };
        let summary = recorder.sync_all(Some(&progress)).await;
        let result: Result<String, String> = match &summary {
            Ok(summary) => Ok(summary.to_string()),
            Err(error) => Err(error.clone()),
        };
        let extra = match &summary {
            Ok(summary) => json!({
                "drained": summary.drained(),
                "nothingToDo": summary.nothing_to_do(),
                "scanned": summary.scanned,
                "uploaded": summary.uploaded,
                "existing": summary.existing,
                "failed": summary.failed,
                "deleted": summary.deleted,
                "remaining": summary.remaining,
                "totalBytes": summary.total_bytes,
            }),
            Err(_) => json!({}),
        };
        send_command_result_with(&task_out, &msg, "回传录像", &result, extra).await;
        log_outcome(&task_out, "回传录像", &result).await;
    });
}
