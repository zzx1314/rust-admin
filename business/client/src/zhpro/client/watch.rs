//! 建链后常驻的两个后台任务：网关心跳（`1300`）与会话类通知（`1207` / `1205` / `1523`）。

use super::SessionInfo;
use super::ZhProClient;
use super::control::apply_control_owner;
use super::frames::str_field;
use crate::zhpro::protocol::*;
use serde_json::Value;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error};

impl ZhProClient {
    /// 网关 1300 心跳，保持 control 会话保活
    pub(super) fn spawn_gateway_heartbeat(&self) {
        let tx = self.control_tx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(GATEWAY_HEARTBEAT);
            loop {
                ticker.tick().await;
                // 文档 §2.3「1300 kHeartbeat」的示例只有 type/time/src，**没有 msg_id**；
                // 以前借用了请求的 msg_id 号段，秒级心跳和 5000/4030 撞号后会把
                // `1301` 误投给正在等 `5001` 的调用方，所以按文档发不带 msg_id 的通知。
                let msg = Envelope::notify(T_HEARTBEAT, empty());
                if tx.send(Message::Text(msg.to_text())).await.is_err() {
                    break;
                }
            }
        });
    }

    /// 订阅 1201/1207/1299 等会话类通知（只做日志与状态维护）
    pub(super) fn spawn_status_watch(&self) {
        let mut rx = self.pushes.subscribe();
        let control_owned = self.control_owned.clone();
        let last_control_notice = self.last_control_notice.clone();
        let session = self.session.clone();
        tokio::spawn(async move {
            let mut last_modules: Option<String> = None;
            while let Ok(env) = rx.recv().await {
                match env.head.msg_type {
                    T_MODULE_NOTIFY => {
                        // 固件 1Hz 广播一次，只在可用性**变化**时打，避免刷屏
                        if let Some(modules) = env.data.get("modules").and_then(Value::as_array) {
                            let desc: Vec<String> = modules
                                .iter()
                                .map(|m| {
                                    format!(
                                        "{}={}",
                                        str_field(m, "name"),
                                        m.get("available")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false)
                                    )
                                })
                                .collect();
                            let line = desc.join(", ");
                            if last_modules.as_deref() != Some(line.as_str()) {
                                debug!("模块可用性: {line}");
                                last_modules = Some(line);
                            }
                        }
                    }
                    T_TAKE_CONTROL_NOTIFY => {
                        // 1205 在「成功切换 owner」时是**广播**给所有 control 通道客户端的，
                        // 广播里的 client_id 是新的 owner。不比对 client_id 就会把别人的接管
                        // 当成本端拿到控制权，后续 1304/4030/5000 全都没有 owner 被网关丢弃。
                        apply_control_owner(
                            &env.data,
                            1,
                            &session,
                            &control_owned,
                            &last_control_notice,
                        )
                        .await;
                    }
                    T_ROAMER_CONTROL_NOTIFY => {
                        // 1523 是控制权变更推送（无 status_code），同样只看 client_id
                        apply_control_owner(
                            &env.data,
                            0,
                            &session,
                            &control_owned,
                            &last_control_notice,
                        )
                        .await;
                    }
                    T_GATEWAY_ERROR => {
                        error!("网关传输层错误: {}", str_field(&env.data, "message"));
                    }
                    T_HANDSHAKE_ACK => {
                        let info = SessionInfo::from_envelope(&env);
                        *session.lock().await = info;
                    }
                    _ => {}
                }
            }
        });
    }
}

/// 网关心跳间隔（1300/1301）
///
/// 协议文档写 20s，但现场固件比文档严得多，而且**不同状态下不一样**：
///
/// - 2026-11-12 白天：`192.168.234.234` 约 **10s** 收不到 `1300` 就断开（原因串 `heartbeat timeout`）；
/// - 同一台本体**重启后**：约 **3s** 就踢（18:57:00 建链、18:57:02.88 就被断开）。
///
/// 所以不能按「文档 20s」也不够按「实测 10s」留余量，直接 1s 心跳：一条空 JSON，
/// 开销可忽略，却能让任何一版固件的超时窗口都吃得下。
const GATEWAY_HEARTBEAT: Duration = Duration::from_secs(1);
