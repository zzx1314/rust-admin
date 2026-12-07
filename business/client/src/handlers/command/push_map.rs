//! 「下发地图」：把平台侧编辑过的地图包写回本体并重新载图定位。
//!
//! 真正干活的是 [`crate::maps::push_map_to_body`]（要有 `zhpro`、且不能有任务 /
//! 建图 / 另一路载图在飞）。这里只补一条成功事件：中台审计只知道「已下发」，
//! 真正写本体 + 重新载图的结果要看设备事件流。

use crate::net::wire::WsMessage;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::RouteRunner;
use robodog_device_client::core::config::Config;
use std::sync::Arc;
use tokio::sync::mpsc;

use super::send_info_event;

pub(super) async fn run(
    config: &Config,
    client: &Arc<ZhProClient>,
    msg: &WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    state: &Shared<RobotState>,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
    local_mapping: &Shared<Option<Arc<MappingSession>>>,
) -> Result<String, String> {
    let result =
        crate::maps::push_map_to_body(config, client, state, local_runner, local_mapping, msg)
            .await;
    if let Ok(note) = &result {
        send_info_event(out_tx, note.clone()).await;
    }
    result
}
