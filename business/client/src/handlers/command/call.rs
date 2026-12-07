//! 「呼叫」/「停止呼叫」：任务详情页的人工喊话（TTS），不是对讲。
//!
//! 只跟同机的板端 Agent 说话（`127.0.0.1:8000`），**不碰本体**，所以放在本体
//! 门禁之前 —— 本体没连（关机 / 断链）时现场依然要能喊话。
//! 失败只回 `command_result`，绝不抛错打断主循环。

use crate::actions::speak;
use crate::net::wire::WsMessage;
use robodog_device_client::core::config::Config;
use serde_json::Value;
use tokio::sync::mpsc;

use super::finish_command;

pub(super) async fn run(
    config: &Config,
    msg: &WsMessage,
    out_tx: &mpsc::Sender<WsMessage>,
    command: &str,
) {
    let result = if command == "停止呼叫" {
        speak::manual_stop(&config.ai_agent_url, "平台手动停止").await
    } else {
        // 服务端把附加参数包在 `params.params`（同「重新定位」），兼容平铺写法
        let outer = msg.payload.get("params");
        let params = outer.and_then(|p| p.get("params")).or(outer);
        let text = params
            .and_then(|p| p.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let looping = params
            .and_then(|p| p.get("loop"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let seconds = params
            .and_then(|p| p.get("seconds"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        speak::manual_call(&config.ai_agent_url, text, looping, seconds).await
    };
    finish_command(out_tx, msg, command, result).await;
}
