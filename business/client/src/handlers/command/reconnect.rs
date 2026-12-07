//! 「本体重连」：进程内重建到本体的 control / bulkdata，不退出进程、业务 WebSocket 不断。
//!
//! 放在所有门禁之前：本体已经断链时（`zhpro` 为空）正是它最该能用的时候。
//! 真正重建交给主循环（[`body_reconnect`] 队列），与「链路意外断开」走同一条路径
//! （退避、接管态清理、任务置异常、窗口内失败后交 systemd 兜底）。

use crate::net::wire::WsMessage;
use crate::task::state::ActiveTask;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::teleop::SharedTeleop;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::warn;

use super::send_event;

/// 带任务 / 建图 / 接管时重建会丢运行态，所以先挡下来
async fn refusal(
    active: &Shared<Option<ActiveTask>>,
    teleop: &SharedTeleop,
    local_mapping: &Shared<Option<Arc<MappingSession>>>,
) -> Option<&'static str> {
    if crate::zhpro::teleop::is_engaged(teleop).await {
        return Some("当前处于远程接管中，请先「释放接管」");
    }
    if active.lock().await.is_some() {
        return Some("有任务在执行，请先暂停/取消任务");
    }
    if local_mapping.lock().await.is_some() {
        return Some("建图会话进行中，请先结束建图");
    }
    None
}

pub(super) async fn run(
    out_tx: &mpsc::Sender<WsMessage>,
    active: &Shared<Option<ActiveTask>>,
    zhpro: &Option<Arc<ZhProClient>>,
    local_mapping: &Shared<Option<Arc<MappingSession>>>,
    teleop: &SharedTeleop,
    body_reconnect: &mpsc::Sender<()>,
) {
    if let Some(reason) = refusal(active, teleop, local_mapping).await {
        warn!("「本体重连」被拒绝: {reason}");
        send_event(out_tx, "error", format!("重连本体被拒绝: {reason}")).await;
        return;
    }

    // 先补一帧停车并清接管态/摇杆缓存，避免带着非零摇杆重建
    // （旧链已断时 `prepare_body_reconnect` 里还会再做一次，都是幂等的）
    if let Some(client) = zhpro.as_ref() {
        crate::zhpro::teleop::reset_after_control_lost(client, teleop).await;
    }
    send_event(
        out_tx,
        "warn",
        "收到「本体重连」：正在原地重建到本体的连接（约 5~15 秒）。\
         客户端不退出、平台连接保持，期间设备会短暂显示「设备初始化中」"
            .to_string(),
    )
    .await;
    // 交给主循环：与「链路意外断开」走同一条重建路径（退避、接管态清理、
    // 任务置异常、窗口内失败后交 systemd 兜底）
    if body_reconnect.try_send(()).is_err() {
        warn!("本体重连请求未入队（已有一次重连在进行中）");
    }
}
