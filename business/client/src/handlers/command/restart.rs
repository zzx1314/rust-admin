//! 「重启算法服务」：强制接管也拿不回控制权时的最后一步。
//!
//! 在运控机 `.1` 上执行 `robot-launch restart dog_task`（不动 `motion_control`，
//! 腿不掉力，会一并清掉卡死的急停）。放在本体门禁之前：本体卡死时 `zhpro` 可能
//! 还连着，但状态不可信。
//!
//! ssh 最长 45 s：**不能**在主循环里等——期间还要能处理急停 / 摇杆 / 心跳。

use crate::net::wire::WsMessage;
use crate::task::state::Shared;
use crate::zhpro::route::RouteRunner;
use robodog_device_client::core::config::Config;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::warn;

use super::finish_command;
use super::send_info_event;

pub(super) async fn run(
    config: &Config,
    msg: &WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
) {
    let force = force_flag(&msg.payload);
    if local_runner.lock().await.is_some() && !force {
        finish_command(
            out_tx,
            msg,
            "重启算法服务",
            Err("本地有巡检任务在跑：重启算法服务会打断它；确认要重启请带 force=true".to_string()),
        )
        .await;
        return;
    }
    warn!(
        "收到「重启算法服务」：在 {}@{} 执行 `{}`（force={force}），后台执行中",
        config.body_ssh_host, config.body_ssh_user, config.body_restart_cmd
    );
    // 厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录凭据：没开关 / 没密码时
    // 不要去试 ssh（那条只会 45s 超时），直接回执说清剩下的手段。
    if !config.body_restart_available() {
        finish_command(
            out_tx,
            msg,
            "重启算法服务",
            Err(
                "未启用「重启算法服务」：厂商不再提供 .1 的登录凭据（[body] restart_enabled / \
                 ssh_password 为空）。残留任务可按 5009 上报的任务号自动清理（下发时门禁自动做），\
                 清不掉只能人工在官方 App 里取消或现场重启本体"
                    .to_string(),
            ),
        )
        .await;
        return;
    }
    let job = crate::body::body_restart::RestartJob::from_config(config);
    let result_msg = msg.clone();
    let result_tx = out_tx.clone();
    tokio::spawn(async move {
        let result = job.restart().await;
        if let Ok(note) = &result {
            // 成功也留一条事件：设备事件流要能查到「什么时候重启过算法服务」
            send_info_event(&result_tx, note.clone()).await;
        }
        finish_command(&result_tx, &result_msg, "重启算法服务", result).await;
    });
}

/// 服务端 `push_command` 会把附加参数再包一层（`params.params`），
/// 直接 `teleop/take` 那种平铺写法也要兼容。
fn force_flag(payload: &Value) -> bool {
    payload["force"]
        .as_bool()
        .or_else(|| payload["params"]["params"]["force"].as_bool())
        .or_else(|| payload["params"]["force"].as_bool())
        .unwrap_or(false)
}
