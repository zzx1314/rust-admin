//! 「同步地图」：长任务（4012 拉列表 → 逐张从本体文件服务吞包 → 回传中台）。
//!
//! 中台下发接口只回「已下发」，扫了几张、传上去没有只有设备知道，所以这里（与
//! 「同步媒体」/「回传录像」同一套机制）自己发 `command_progress` / `command_result`，
//! 经业务平台回写中台审计；不回的话设备页只能显示「已下发」，看不出同步到底成没成。

use crate::maps::mapupload::MapSyncProgress;
use crate::maps::sync_maps_from_robot;
use crate::net::wire::WsMessage;
use crate::net::wire::command_request_id;
use crate::net::wire::send_command_result_with;
use crate::zhpro::client::ZhProClient;
use chrono::Local;
use robodog_device_client::core::config::Config;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;

use super::log_outcome;

pub(super) async fn run(
    config: &Config,
    msg: &WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    client: &Arc<ZhProClient>,
) {
    // 服务端在指令里带上了台账当前园区归属（`params.params.parkId`），
    // 显式 null 表示设备确实没绑园区，不能拿本地缓存的旧值充数
    let outer = msg.payload.get("params");
    let params = outer.and_then(|p| p.get("params")).or(outer);
    let park_hint = params.and_then(|p| p.get("parkId")).map(Value::as_i64);
    // 刷新语义由服务端 `mode` / `refresh` / `onlyMissing` 共同决定：
    // 中台按钮（manual）要求全量刷新，auto / onlyMissing 只补缺。
    let mode = params
        .and_then(|p| p.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("manual");
    let refresh = params
        .and_then(|p| p.get("refresh"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            let only_missing = params
                .and_then(|p| p.get("onlyMissing"))
                .and_then(Value::as_bool);
            only_missing.map(|only| !only).unwrap_or(mode != "auto")
        });
    // 进度：4G 上一张图十几秒，中台设备页要看到「已处理 2/5」
    let progress_tx = out_tx.clone();
    let progress_request_id = command_request_id(msg);
    let progress = move |p: MapSyncProgress| {
        let Some(request_id) = progress_request_id.clone() else {
            return;
        };
        let _ = progress_tx.try_send(WsMessage {
            msg_type: "command_progress".to_string(),
            ts: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            payload: json!({
                "requestId": request_id,
                "command": "同步地图",
                "uploaded": p.uploaded,
                "failed": p.failed,
                "total": p.total,
                "done": p.done,
            }),
        });
    };
    let outcome = sync_maps_from_robot(
        config,
        client,
        out_tx,
        park_hint,
        refresh,
        true,
        Some(&progress),
    )
    .await;
    let result: Result<String, String> = match &outcome {
        Ok(done) if done.report.failed == 0 => Ok(done.summary.clone()),
        // 有失败项就是失败：平台要能一眼看出「没同步上」而不是「已完成」
        Ok(done) => Err(done.summary.clone()),
        Err(error) => Err(error.clone()),
    };
    let extra = match &outcome {
        Ok(done) => json!({
            "total": done.report.total,
            "uploaded": done.report.uploaded,
            "skipped": done.report.skipped,
            "unchanged": done.report.unchanged,
            "failed": done.report.failed,
            "mode": if refresh { "refresh" } else { "incremental" },
            // 失败原因可能很长（每张图一条），只带前几条，完整文案在 message 里
            "errors": done.report.errors.iter().take(5).cloned().collect::<Vec<_>>(),
            // 跳过但值得说明的（已归档 / 派生版本 / 无中台链接）
            "notes": done.report.notes.clone(),
        }),
        Err(_) => json!({}),
    };
    send_command_result_with(out_tx, msg, "同步地图", &result, extra).await;
    log_outcome(out_tx, "同步地图", &result).await;
}
