//! 建链：control 握手（`1201`）→ bulkdata 绑定（`1202` / `1203`）。

use super::SessionInfo;
use super::ZhProClient;
use super::endpoint::endpoint_urls;
use super::endpoint::host_base;
use super::frames::handle_incoming;
use super::frames::normalize_path;
use super::frames::str_field;
use super::frames::{PendingReply, TypeReplySender};
use crate::zhpro::protocol::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::time::Duration;
use tokio::sync::{Mutex, broadcast, mpsc, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

impl ZhProClient {
    /// 建立完整会话：control 握手 → bulkdata 绑定。
    ///
    /// `host` 形如 `192.168.168.100`，也可以传完整 `ws://…/control` 前缀地址。
    pub async fn connect(host: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (control_url, bulkdata_url) = endpoint_urls(host);
        info!("连接智航 control 通道: {control_url}");
        let (control_ws, _) = connect_async(&control_url).await?;
        let (mut control_write, mut control_read) = control_ws.split();

        // 1) 等待网关主动下发的 1201
        let session = Arc::new(Mutex::new(SessionInfo::default()));
        let hello = tokio::time::timeout(Duration::from_secs(10), control_read.next())
            .await
            .map_err(|_| "等待 1201 握手应答超时")?
            .ok_or("control 连接在建链期间被关闭")??;
        let hello_text = hello.to_text().map_err(|_| "1201 不是文本帧")?;
        let hello_env: Envelope = serde_json::from_str(hello_text)?;
        if hello_env.head.msg_type != T_HANDSHAKE_ACK {
            return Err(format!("首帧不是 1201，而是 {}", hello_env.head.msg_type).into());
        }
        let info = SessionInfo::from_envelope(&hello_env);
        info!(
            "握手成功: client_id={}, session_id={}, device_type={}",
            info.client_id,
            info.session_id,
            if info.device_type.is_empty() {
                "unknown"
            } else {
                &info.device_type
            }
        );
        *session.lock().await = info.clone();

        let pending: Arc<Mutex<HashMap<u32, PendingReply>>> = Arc::new(Mutex::new(HashMap::new()));
        let pending_types: Arc<Mutex<HashMap<u32, TypeReplySender>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pushes = broadcast::channel::<Envelope>(256).0;
        let (control_tx, mut control_rx) = mpsc::channel::<Message>(64);

        // control 写循环
        tokio::spawn(async move {
            while let Some(msg) = control_rx.recv().await {
                if control_write.send(msg).await.is_err() {
                    break;
                }
            }
        });

        // control 读循环：响应派发 + 推送广播
        let (link_tx, link_rx) = watch::channel(false);
        {
            let pending = pending.clone();
            let pending_types = pending_types.clone();
            let pushes = pushes.clone();
            let session = session.clone();
            let link_tx = link_tx.clone();
            tokio::spawn(async move {
                while let Some(frame) = control_read.next().await {
                    let Ok(frame) = frame else { break };
                    let Some(text) = frame.to_text().ok() else {
                        continue;
                    };
                    let Ok(env) = serde_json::from_str::<Envelope>(text) else {
                        warn!("control 收到无法解析的消息: {text}");
                        continue;
                    };
                    handle_incoming(&env, &pending, &pending_types, &pushes, &session).await;
                }
                warn!("control 通道已断开");
                let _ = link_tx.send(true);
            });
        }

        // 2) 建 bulkdata 并绑定
        let bulkdata_url_final = if info.bulkdata_path.is_empty() {
            bulkdata_url
        } else {
            format!("{}{}", host_base(host), normalize_path(&info.bulkdata_path))
        };
        info!("连接智航 bulkdata 通道: {bulkdata_url_final}");
        let (bulk_ws, _) = connect_async(&bulkdata_url_final).await?;
        let (mut bulk_write, mut bulk_read) = bulk_ws.split();
        let (bulkdata_tx, mut bulk_rx) = mpsc::channel::<Message>(64);
        let bulk_bound = Arc::new(Mutex::new(false));

        // 首帧 1202
        let bind = Envelope::request(
            T_BIND_BULKDATA,
            0,
            json!({ "session_id": info.session_id, "token": info.bulkdata_bind_token }),
        );
        bulk_write.send(Message::Text(bind.to_text())).await?;

        {
            tokio::spawn(async move {
                while let Some(msg) = bulk_rx.recv().await {
                    if bulk_write.send(msg).await.is_err() {
                        break;
                    }
                }
            });
        }

        // 等 1203
        let ack = tokio::time::timeout(BIND_TIMEOUT, bulk_read.next())
            .await
            .map_err(|_| "等待 1203 bulkdata 绑定应答超时")?
            .ok_or("bulkdata 连接在绑定期间被关闭")??;
        let ack_text = ack.to_text().map_err(|_| "1203 不是文本帧")?;
        let ack_env: Envelope = serde_json::from_str(ack_text)?;
        if ack_env.head.msg_type != T_BIND_BULKDATA_ACK {
            return Err(
                format!("bulkdata 首帧应答不是 1203，而是 {}", ack_env.head.msg_type).into(),
            );
        }
        info!(
            "bulkdata 绑定成功: channel={}",
            str_field(&ack_env.data, "channel")
        );
        *bulk_bound.lock().await = true;

        // bulkdata 读循环：1401/1403/1405/1407 全部作为推送广播
        {
            let pushes = pushes.clone();
            let pending = pending.clone();
            let pending_types = pending_types.clone();
            let session = session.clone();
            let link_tx = link_tx.clone();
            tokio::spawn(async move {
                while let Some(frame) = bulk_read.next().await {
                    let Ok(frame) = frame else { break };
                    let Some(text) = frame.to_text().ok() else {
                        continue;
                    };
                    let Ok(env) = serde_json::from_str::<Envelope>(text) else {
                        continue;
                    };
                    handle_incoming(&env, &pending, &pending_types, &pushes, &session).await;
                }
                warn!("bulkdata 通道已断开");
                let _ = link_tx.send(true);
            });
        }

        let client = Self {
            control_tx,
            bulkdata_tx,
            pending,
            pending_types,
            msg_seq: AtomicU32::new(1),
            pushes,
            session,
            bulk_bound,
            control_owned: Arc::new(Mutex::new(false)),
            last_control_notice: Arc::new(Mutex::new(None)),
            request_timeout: REQUEST_TIMEOUT,
            link_down: link_rx,
            #[cfg(test)]
            link_down_tx: link_tx.clone(),
            recent_faults: Arc::new(Mutex::new(Vec::new())),
        };

        client.spawn_gateway_heartbeat();
        client.spawn_status_watch();
        Ok(client)
    }
}

/// 请求等待响应的默认超时
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// bulkdata 绑定应答超时（网关默认 bind_timeout_ms = 30000，这里取一半复核）
const BIND_TIMEOUT: Duration = Duration::from_secs(10);
