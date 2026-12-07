//! 智航 Pro 本体 WebSocket 客户端。
//!
//! 一个逻辑客户端由两条连接组成：
//!
//! ```text
//! Logical Client (client_id = N)
//! ├── control   -> ws://host:10010/control    握手 / 控制请求 / 小数据
//! └── bulkdata  -> ws://host:10010/bulkdata   1401/1403/1405/1407 高频推送
//! ```
//!
//! 建链约束（v1.0.3 §1.1.3）：
//! 1. 先建 control，收到 1201 拿到 `session_id` / `bulkdata_bind_token`；
//! 2. 再建 bulkdata，首帧必须是 1202；
//! 3. 收到 1203 后 bulkdata 才可用；未收到不得发送业务数据。

use crate::zhpro::client::frames::{PendingReply, TypeReplySender};
use crate::zhpro::protocol::*;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, broadcast, mpsc, watch as tokio_watch};
use tokio_tungstenite::tungstenite::Message;

mod connect;
mod control;
mod endpoint;
mod fault;
mod frames;
mod request;
mod watch;

use frames::str_field;

pub use control::ControlNotice;

#[cfg(test)]
mod tests;

/// 算法侧推送（非请求-响应）投递通道
pub type PushReceiver = broadcast::Receiver<Envelope>;

/// 会话信息（1201 应答）
#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // control_path / bind_timeout_ms 供排障与日志使用
pub struct SessionInfo {
    pub client_id: u32,
    pub session_id: String,
    pub bulkdata_bind_token: String,
    pub control_path: String,
    pub bulkdata_path: String,
    pub bind_timeout_ms: u64,
    pub device_type: String,
}

impl SessionInfo {
    fn from_envelope(env: &Envelope) -> Self {
        let data = &env.data;
        Self {
            client_id: data
                .get("client_id")
                .and_then(Value::as_u64)
                .unwrap_or_default() as u32,
            session_id: str_field(data, "session_id"),
            bulkdata_bind_token: str_field(data, "bulkdata_bind_token"),
            control_path: str_field(data, "control_path"),
            bulkdata_path: str_field(data, "bulkdata_path"),
            bind_timeout_ms: data
                .get("bind_timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(30_000),
            device_type: str_field(data, "type"),
        }
    }
}

/// 智航本体客户端：一条 control + 一条 bulkdata
///
/// `bulkdata_tx` / `bulk_bound` 只在 `is_bulk_bound` / `send_bulk` 中使用；
/// 当前协议里外部端不向 bulkdata 写业务数据，保留它们以便后续扩展。
pub struct ZhProClient {
    control_tx: mpsc::Sender<Message>,
    bulkdata_tx: mpsc::Sender<Message>,
    pending: Arc<Mutex<HashMap<u32, PendingReply>>>,
    /// 按「响应类型」等待的请求（控制类 1302 / 1310 用）
    pending_types: Arc<Mutex<HashMap<u32, TypeReplySender>>>,
    msg_seq: AtomicU32,
    pushes: broadcast::Sender<Envelope>,
    session: Arc<Mutex<SessionInfo>>,
    /// bulkdata 是否已完成 1202/1203 绑定
    bulk_bound: Arc<Mutex<bool>>,
    /// RoamerX 控制权是否持有（4000~5999 白名单外的消息需要）
    control_owned: Arc<Mutex<bool>>,
    /// 最近一条 1205 / 1523 的原文（`take_control` 失败时回报给平台）
    last_control_notice: Arc<Mutex<Option<ControlNotice>>>,
    request_timeout: Duration,
    /// 本体链路是否已断（control / bulkdata 任一读循环结束即置 true）
    link_down: tokio_watch::Receiver<bool>,
    /// 同一信号的写端：只给测试用（真实链路由读/写循环置位）
    #[cfg(test)]
    link_down_tx: tokio_watch::Sender<bool>,
    /// 最近收到的本体故障码（`4021`）与到达时刻。
    ///
    /// 只有航线执行引擎用：巡检卡在最后一个航点时，要能区分「跑得慢」和
    /// 「规划器根本进不去」（`13377` / `13446`），见 `route.rs` 的终点卡死判定。
    recent_faults: Arc<Mutex<Vec<(i64, Instant)>>>,
}

impl ZhProClient {
    /// 订阅本体链路状态：任一通道（control / bulkdata）断开后置 `true`
    ///
    /// 链路一断，后续所有 4000~5999 请求都只会回「control 通道已关闭」（本体重启、
    /// 网线抖动、网关踢会话都会这样），所以调用方不能带着死链继续跑。设备客户端
    /// （`main.rs` 的 `BodyLink`）拿到信号后做**进程内重连**：重建 control/bulkdata、
    /// 重置接管态、业务 WebSocket 保持不断；只有在重连窗口内始终连不上时才退出
    /// 进程交给 systemd（`Restart=always`）兜底。
    pub fn body_link(&self) -> tokio_watch::Receiver<bool> {
        self.link_down.clone()
    }

    /// 测试用：把链路标记成「已断」。
    ///
    /// 真实场景由 control / bulkdata 读写循环置位（本体重启、网关踢会话、网线抖动）。
    /// 单元测试里要复现「断链后旧 client 永久死掉」而模拟本体恰好不会断，只能从这里造。
    #[cfg(test)]
    pub(crate) fn force_link_down(&self) {
        let _ = self.link_down_tx.send(true);
    }

    fn next_msg_id(&self) -> u32 {
        self.msg_seq.fetch_add(1, Ordering::Relaxed)
    }

    pub fn subscribe(&self) -> PushReceiver {
        self.pushes.subscribe()
    }

    pub async fn session(&self) -> SessionInfo {
        self.session.lock().await.clone()
    }

    #[allow(dead_code)]
    pub async fn is_bulk_bound(&self) -> bool {
        *self.bulk_bound.lock().await
    }
}
