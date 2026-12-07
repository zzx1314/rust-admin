//! 4021 故障码 / 1317 故障状态 / 5019 充电结果：全部只进事件流（不驱动任何动作）。

use crate::net::wire::DeviceEventPayload;
use crate::task::report::send_deduped_event;
use serde_json::Value;

use super::Pump;
use crate::zhpro::protocol::*;
use tracing::info;

impl Pump {
    pub(super) async fn on_faults(&mut self, env: &Envelope) {
        let Pump {
            client,
            out_tx,
            dedup,
            ..
        } = self;
        if let Some(items) = env.data.get("items").and_then(Value::as_array) {
            for item in items {
                let desc = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("未知故障");
                let severity = item.get("severity").and_then(Value::as_i64).unwrap_or(0);
                // 码值同时记进客户端本地故障日志：航线执行引擎要靠它判断
                // 「卡在最后一个点」是跑得慢还是规划器根本进不去（route.rs）。
                if let Some(code) = item.get("code").and_then(Value::as_i64) {
                    client.note_fault(code).await;
                }
                // 码值必须落到事件文案里：平台 task_events 只存 description，
                // 没有 code/severity 时没法对着本体文档 / 厂家排查。
                let message = match item.get("code").and_then(Value::as_i64) {
                    Some(code) => format!("{desc}（code={code}, 级别={severity}）"),
                    None => desc.to_string(),
                };
                let event = DeviceEventPayload {
                    event_type: if severity >= 1 { "fault" } else { "info" }.to_string(),
                    message,
                    data: Some(item.clone()),
                };
                send_deduped_event(out_tx, dedup, event).await;
            }
        }
    }

    pub(super) async fn on_fault_status(&mut self, env: &Envelope) {
        let Pump { out_tx, dedup, .. } = self;
        // 1317 只上报最严重的一条（level>=2 才算故障）
        let worst = env
            .data
            .get("faults")
            .and_then(Value::as_array)
            .and_then(|faults| {
                faults
                    .iter()
                    .max_by_key(|f| f.get("level").and_then(Value::as_i64).unwrap_or(0))
            });
        if let Some(worst) = worst
            && worst.get("level").and_then(Value::as_i64).unwrap_or(0) >= 2
        {
            let event = DeviceEventPayload {
                event_type: "fault".to_string(),
                message: format!(
                    "{} / {}",
                    worst
                        .get("module")
                        .and_then(Value::as_str)
                        .unwrap_or("body"),
                    worst
                        .get("fault")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                ),
                data: Some(worst.clone()),
            };
            send_deduped_event(out_tx, dedup, event).await;
        }
    }

    pub(super) async fn on_charge_result(&mut self, env: &Envelope) {
        let Pump { out_tx, dedup, .. } = self;
        let status = env.data.get("status").and_then(Value::as_i64).unwrap_or(0);
        let label = match status {
            1 => "回充成功，已进入充电",
            3 => "满电保持",
            _ => "回充失败",
        };
        info!("5019 底层充电结果: {label}");
        let event = DeviceEventPayload {
            event_type: if status == 2 { "error" } else { "info" }.to_string(),
            message: format!("{label}: {}", env.message()),
            data: Some(env.data.clone()),
        };
        send_deduped_event(out_tx, dedup, event).await;
    }
}
