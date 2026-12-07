//! 请求 / 应答与单向发送。

use super::super::protocol::*;
use super::ZhProClient;
use super::frames::ALWAYS_LOG_FRAME_TYPES;
use super::frames::dump_frame;
use serde_json::Value;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, trace};

impl ZhProClient {
    /// 发送请求并等待同 msg_id 的响应
    pub async fn request(&self, msg_type: u32, data: Value) -> Result<Envelope, String> {
        self.request_with_timeout(msg_type, data, self.request_timeout)
            .await
    }

    /// 同 [`Self::request`]，但可指定等待应答的时长
    pub async fn request_with_timeout(
        &self,
        msg_type: u32,
        data: Value,
        wait: Duration,
    ) -> Result<Envelope, String> {
        let msg_id = self.next_msg_id();
        let env = Envelope::request(msg_type, msg_id, data);
        let text = env.to_text();
        // 逐帧对账用 trace（含 4012 这类大列表）：只在短时排障时开。
        trace!(msg_type, msg_id, packet = %text, "→ 智航请求");
        // 任务类报文默认在 info 级别就把**完整帧（head + data）**打出来：
        // 只打 data 时看不出 msg_id / src / time，和协议文档 §2.5.1.4 的示例对不上账。
        if ALWAYS_LOG_FRAME_TYPES.contains(&msg_type) {
            info!(msg_type, msg_id, packet = %text, "→ 智航完整帧（含 head）");
        }
        dump_frame("send", &text);
        let (tx, rx) = oneshot::channel();
        // 响应类型固定是请求 type + 1（协议 §2.2.2），双击校验用
        self.pending.lock().await.insert(msg_id, (msg_type + 1, tx));

        if self.control_tx.send(Message::Text(text)).await.is_err() {
            self.pending.lock().await.remove(&msg_id);
            return Err("control 通道已关闭".to_string());
        }

        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err("响应通道被丢弃".to_string()),
            Err(_) => {
                self.pending.lock().await.remove(&msg_id);
                Err(format!("等待 {} 响应超时", msg_type + 1))
            }
        }
    }

    /// 发送请求，应答「可有可无」：等不到应答返回 `Ok(None)`，本体明确拒绝才返回 `Err`
    ///
    /// 用于 `4030` 这类**长耗时操作**：现场固件的 `4031` 常常比 `REQUEST_TIMEOUT` 慢，
    /// 或者干脆只靠 `5009 loc_state` 反馈进度。把它当普通请求等 8s 会把「本体正在载图」
    /// 误判成「定位未就绪」，所以这里只取「有没有被明确拒绝」这一个信息。
    pub async fn call_ack_optional(
        &self,
        msg_type: u32,
        data: Value,
        ack_wait: Duration,
    ) -> Result<Option<Value>, String> {
        match self.request_with_timeout(msg_type, data, ack_wait).await {
            Ok(reply) if reply.is_ok() => Ok(Some(reply.data)),
            Ok(reply) => Err(format!(
                "{} 响应失败: code={} {}",
                msg_type + 1,
                reply.code(),
                reply.message()
            )),
            // 超时 = 本体没回执，不代表被拒：交给 5009 状态流判断
            Err(e) if e.contains("响应超时") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 发送请求并要求 `code` / `status_code` 为 0，返回 data 本体
    pub async fn call(&self, msg_type: u32, data: Value) -> Result<Value, String> {
        let reply = self.request(msg_type, data).await?;
        if reply.is_ok() {
            // 任务类请求的 5001/5015/5003/5005/5007 响应里带 task_id/code，
            // DEBUG 打出来，便于和 5009 对账；4012 这类大列表不在这里打。
            if matches!(
                msg_type,
                T_TASK_CREATE | T_TASK_CANCEL | T_TASK_PAUSE | T_TASK_RESUME | T_RETURN_TO_CHARGE
            ) {
                debug!(
                    response = msg_type + 1,
                    data = %reply.data,
                    "← 智航响应"
                );
            }
            Ok(reply.data)
        } else {
            Err(format!(
                "{} 响应失败: code={} {}",
                msg_type + 1,
                reply.code(),
                reply.message()
            ))
        }
    }

    /// 发送单向消息（不等响应）
    ///
    /// 用于文档里没有响应类型的控制帧，典型是 `1304` 摇杆：没有 `1305`，
    /// 用 [`Self::call`] 发只能等满 8s 超时，还会在 `pending` 里留一个永远
    /// 等不到应答的 oneshot。
    pub async fn send(&self, msg_type: u32, data: Value) -> Result<(), String> {
        let env = Envelope::notify(msg_type, data);
        let text = env.to_text();
        // 1304 摇杆是 50Hz，只有 trace 级别才打印；1302/1304 出问题时可临时打开。
        trace!(msg_type, packet = %text, "→ 智航通知");
        dump_frame("send", &text);
        self.control_tx
            .send(Message::Text(text))
            .await
            .map_err(|_| "control 通道已关闭".to_string())
    }

    /// 发送控制类请求（`1302` / `1310`），按「响应类型 = 请求类型 + 1」等回复
    ///
    /// 网关的 `1303` / `1311` 不回 `msg_id`，只能用类型关联；成功与否看
    /// `data.status_code`（见 [`Envelope::code`]）。
    ///
    /// 注：现场固件的 `1302` 实测**不回 `1303`**（连非法 cmd 都不回），遥控与
    /// 本体动作走 [`Self::send`]；这里留着给 `1310`（充电桩，有 `1311` 应答）这类
    /// 真正会回包的控制请求用。
    #[allow(dead_code)]
    pub async fn call_control(&self, msg_type: u32, data: Value) -> Result<Envelope, String> {
        let reply_type = msg_type + 1;
        let (tx, rx) = oneshot::channel();
        self.pending_types.lock().await.insert(reply_type, tx);

        let msg_id = self.next_msg_id();
        let env = Envelope::request(msg_type, msg_id, data);
        let text = env.to_text();
        trace!(msg_type, msg_id, packet = %text, "→ 智航请求");
        if self.control_tx.send(Message::Text(text)).await.is_err() {
            self.pending_types.lock().await.remove(&reply_type);
            return Err("control 通道已关闭".to_string());
        }

        match tokio::time::timeout(self.request_timeout, rx).await {
            Ok(Ok(reply)) => {
                if reply.is_ok() {
                    Ok(reply)
                } else {
                    Err(format!(
                        "{} 响应失败: status_code={} {}",
                        reply_type,
                        reply.code(),
                        reply.message()
                    ))
                }
            }
            Ok(Err(_)) => Err("响应通道被丢弃".to_string()),
            Err(_) => {
                self.pending_types.lock().await.remove(&reply_type);
                Err(format!("等待 {} 响应超时", reply_type))
            }
        }
    }

    /// 向 bulkdata 通道发送（当前协议中外部端不向 bulkdata 写业务数据，保留备用）
    #[allow(dead_code)]
    pub async fn send_bulk(&self, env: &Envelope) -> Result<(), String> {
        if !self.is_bulk_bound().await {
            return Err("bulkdata 尚未绑定".to_string());
        }
        self.bulkdata_tx
            .send(Message::Text(env.to_text()))
            .await
            .map_err(|_| "bulkdata 通道已关闭".to_string())
    }
}
