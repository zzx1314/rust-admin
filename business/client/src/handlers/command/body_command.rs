//! 本体指令：遥控类先交给 [`crate::zhpro::teleop`] 分流，剩下的才是任务与地图指令。
//!
//! 进到这里说明已经过了 ready 门禁、`zhpro` 也在（本体连着）。

use crate::net::wire::WsMessage;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::T_RETURN_TO_CHARGE;
use crate::zhpro::route::Control;
use crate::zhpro::route::RouteRunner;
use crate::zhpro::teleop::SharedTeleop;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use tracing::warn;

use super::gate;
use super::locate;

/// 遥控类指令（接管 / 释放 / 急停 / 本体动作）由 teleop 模块处理，
/// 其余是业务任务指令，仍走原来的路径
pub(super) async fn run(
    client: &Arc<ZhProClient>,
    msg: &WsMessage,
    command: &str,
    state: &Shared<RobotState>,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
    teleop: &SharedTeleop,
) -> Result<String, String> {
    let teleop_result =
        crate::zhpro::teleop::handle_command(client, teleop, command, Some(&msg.payload)).await;
    if let Some(result) = teleop_result {
        return result;
    }
    match command {
        // 暂停 / 继续必须用**真实的**本体任务 ID：固件不认 `task_id: "current"`，
        // 会回 13896 task not found（之前这两个按钮实际上什么都没做）。
        "暂停任务" | "继续任务" => pause_or_resume(command, local_runner).await,
        "召回充电" => return_to_charge(client, state).await,
        "重新定位" => locate::run_from_command(client, state, msg).await,
        other => Err(format!("未知指令 {other}")),
    }
}

/// 「远程接管」的附加回执：带上 1204 的原文，平台要能区分「拿到控制权（owner=17）」
/// 与「本体拒绝了（status_code + 当前 owner）」，而不是只看到一句超时。
pub(super) async fn result_extra(
    command: &str,
    msg: &WsMessage,
    client: &Arc<ZhProClient>,
) -> Value {
    if command != "远程接管" {
        return json!({});
    }
    let forced = gate::force_flag(msg);
    let notice = client.control_notice().await;
    // 放在 `data` 里：服务端等待表只看 `data`（`CommandResultPayload.data`），
    // 平铺在顶层的字段会掉进 `extra`，调用方拿不到。
    json!({
        "data": {
            "forced": forced,
            "bodyControl": notice.map(|notice| json!({
                "ok": notice.owned,
                "status": notice.status_code,
                "message": notice.message,
                "owner": notice.owner,
            })),
        },
    })
}

async fn pause_or_resume(
    command: &str,
    local_runner: &Shared<Option<Arc<RouteRunner>>>,
) -> Result<String, String> {
    let control = if command == "暂停任务" {
        Control::Pause
    } else {
        Control::Resume
    };
    let runner = local_runner.lock().await.clone();
    match runner {
        None => Err("本地没有正在执行的航线任务（可能未下发或客户端已重启）；\
                   请在控制台重新下发任务"
            .to_string()),
        Some(runner) => match runner.control(control).await {
            Ok(()) => Ok(if command == "暂停任务" {
                "已请求暂停".to_string()
            } else {
                "已请求继续".to_string()
            }),
            Err(e) => Err(e),
        },
    }
}

async fn return_to_charge(
    client: &Arc<ZhProClient>,
    state: &Shared<RobotState>,
) -> Result<String, String> {
    let map_id = state.lock().await.active_map.clone().unwrap_or_default();
    // 5014 同样在非白名单区间，没控制权会被网关丢弃
    if let Err(e) = client.ensure_control().await {
        warn!("取 RoamerX 控制权失败（5014 可能被网关丢弃）: {e}");
    }
    client
        .call(T_RETURN_TO_CHARGE, json!({ "map_id": map_id }))
        .await
        .map(|_| "已请求返回充电点".to_string())
}
