//! 本体自身状态的推送：1315（运动状态 / 机器模式 / 控制源）与 1207（sdk_node 是否就绪）。

use crate::net::wire::DeviceEventPayload;
use crate::net::wire::send;
use crate::zhpro::teleop;
use serde_json::Value;
use serde_json::json;

use super::Pump;
use crate::zhpro::protocol::*;
use tracing::info;
use tracing::warn;

impl Pump {
    pub(super) async fn on_robot_status(&mut self, env: &Envelope) {
        let Pump {
            client,
            out_tx,
            state,
            teleop,
            ..
        } = self;
        // 1315 里的运动状态 / 机器模式 / 控制源变化要留痕：
        // 现场争议最多的两个问题是「它什么时候自己趴下的」和
        // 「谁把控制权拿走了」，以前只能靠 journalctl 猜。
        let mut notices: Vec<(String, Value)> = Vec::new();
        let mut invalidate_control = false;
        {
            let mut guard = state.lock().await;
            let before_motion = guard.motion_status.clone();
            let before_mode = guard.robot_mode.clone();
            let before_ctrl = guard.ctrl_source;
            guard.apply_robot_status(&env.data);
            if before_motion != guard.motion_status {
                let from = before_motion.unwrap_or_else(|| "未知".to_string());
                let to = guard.motion_status.clone().unwrap_or_default();
                notices.push((
                    format!("本体运动状态变更: {from} → {to}"),
                    json!({ "from": from, "to": to }),
                ));
            }
            if before_mode != guard.robot_mode {
                let from = before_mode.unwrap_or_else(|| "未知".to_string());
                let to = guard.robot_mode.clone().unwrap_or_default();
                notices.push((
                    format!("本体机器模式变更: {from} → {to}"),
                    json!({ "from": from, "to": to }),
                ));
            }
            if before_ctrl != guard.ctrl_source
                && let Some(source) = guard.ctrl_source
            {
                // 控制权被外部遥控器/未知来源拿走时，本地的 1204
                // 标记必须失效；否则下一次“远程接管”会误以为还持有
                // RoamerX，跳过 1204，摇杆帧被网关静默丢弃。
                invalidate_control = matches!(source, 0 | 3);
                notices.push((
                    format!(
                        "本体控制源变更: ctrl_source={source}\
                         （0 未知 / 1 APP / 2 SDK / 3 遥控器）"
                    ),
                    json!({ "ctrlSource": source }),
                ));
            }
        }
        if invalidate_control {
            client.invalidate_control().await;
            // 1204 的本地标记失效时，`teleop` 的接管态与摇杆缓存必须一起清：
            // 只清一半会让摇杆首帧跳过 1204，1304 在没有 owner 的情况下被网关
            // 丢掉，现场表现就是「平台显示已接管、狗子不动且没有任何报错」。
            teleop::reset_after_control_lost(client, teleop).await;
        }
        for (message, data) in notices {
            let event = DeviceEventPayload {
                event_type: "info".to_string(),
                message,
                data: Some(data),
            };
            send(
                out_tx,
                "event",
                serde_json::to_value(event).unwrap_or_default(),
            )
            .await;
        }
    }

    pub(super) async fn on_module_notify(&mut self, env: &Envelope) {
        let Pump { state, .. } = self;
        // 1207 modules[]：官方 App 用 sdk_node 是否可用决定是否让
        // 用户进入控制/任务；我们以前只打 DEBUG，导致 sdk_node=false
        // 时仍然照发 1302/1304/5000。
        if let Some(modules) = env.data.get("modules").and_then(Value::as_array) {
            let mut available = None;
            for module in modules {
                if module.get("name").and_then(Value::as_str) == Some("sdk_node") {
                    available = module.get("available").and_then(Value::as_bool);
                }
            }
            if let Some(available) = available {
                let mut guard = state.lock().await;
                if guard.sdk_node_available != Some(available) {
                    if available {
                        info!("本体 SDK 节点已就绪（sdk_node=true）");
                    } else {
                        warn!("本体 SDK 节点未就绪（sdk_node=false）：运动/导航指令会被拒");
                    }
                    guard.sdk_node_available = Some(available);
                }
            }
        }
    }
}
