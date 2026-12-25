//! 运动 / 任务类指令的 ready 门禁：`sdk_node`、急停、控制权、姿态。
//!
//! 对齐官方 App：恢复类动作（急停 / 解除急停 / 避障）永远放行；其余运动与任务
//! 指令必须先过门禁，否则就是「平台显示已下发、本体直接拒收」。
//!
//! 「远程接管」的 `force` 标记在这里落到 [`RobotState::teleop_force`]，**且必须早于
//! 门禁判断本身**：同一条「远程接管」指令就要能放宽 `ctrl_source` 那一条门禁。

use crate::net::wire::WsMessage;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use tracing::warn;

/// 强制接管标记：遥控器关了但本体仍报 `ctrl_source = 3` 时，平台会带
/// `force=true` 下发「远程接管」。客户端据此只放行 ctrl_source 这一条门禁
/// （见 [`RobotState::motion_block_reason_with`]），其余门禁不变。
pub(super) fn force_flag(msg: &WsMessage) -> bool {
    msg.payload["force"]
        .as_bool()
        .or_else(|| msg.payload["params"]["force"].as_bool())
        .unwrap_or(false)
}

fn recovery_command(command: &str, action: &str) -> bool {
    matches!(command, "急停" | "解除急停" | "避障开启" | "避障关闭")
        || matches!(
            action,
            "emergency_stop" | "clear_emergency_stop" | "avoid_on" | "avoid_off"
        )
}

fn motion_command(command: &str, action: &str) -> bool {
    matches!(
        command,
        "站立"
            | "卧倒"
            | "锁定"
            | "步态行走"
            | "通用模式"
            | "原地模式"
            | "导航模式"
            | "开始巡检"
            | "暂停任务"
            | "继续任务"
            | "召回充电"
            | "重新定位"
            | "下发地图"
    ) || matches!(
        action,
        "stand_up"
            | "lie_down"
            | "lock"
            | "gait_walk"
            | "generic_mode"
            | "in_place_mode"
            | "navigation_mode"
    )
}

/// 门禁返回 `Some(reason)` 表示这条指令被拒绝（调用方负责回执 + 事件）
pub(super) async fn blocked(msg: &WsMessage, state: &Shared<RobotState>) -> Option<String> {
    let command = msg.payload["command"].as_str().unwrap_or("unknown");
    let action = msg.payload["params"]["action"]
        .as_str()
        .or_else(|| msg.payload["action"].as_str())
        .unwrap_or("");

    // 先登记强制接管态：同一批指令里的「远程接管」要靠它放宽下面那条门禁
    if command == "远程接管" {
        state.lock().await.teleop_force = force_flag(msg);
    } else if command == "释放接管" {
        state.lock().await.teleop_force = false;
    }
    if command == "远程接管" && force_flag(msg) {
        warn!("平台强制接管：暂时忽略 ctrl_source 抢占门禁（请确认遥控器已断电）");
    }

    if recovery_command(command, action) || !motion_command(command, action) {
        return None;
    }

    let require_posture = matches!(
        command,
        "通用模式" | "原地模式" | "导航模式" | "开始巡检" | "暂停任务" | "继续任务" | "召回充电"
    ) || matches!(
        action,
        "generic_mode" | "in_place_mode" | "navigation_mode"
    );
    // 强制接管只放行手动动作（站立/卧倒/模式切换），任务与导航类指令仍然要按
    // `ctrl_source = 3` 拒绝：本体在遥控器手里时导航能力不可用。
    let manual_action = matches!(
        command,
        "站立" | "卧倒" | "锁定" | "步态行走" | "通用模式" | "原地模式" | "导航模式"
    ) || matches!(
        action,
        "stand_up"
            | "lie_down"
            | "lock"
            | "gait_walk"
            | "generic_mode"
            | "in_place_mode"
            | "navigation_mode"
    );
    let guard = state.lock().await;
    let allow_preempt = guard.teleop_force && manual_action;
    guard.motion_block_reason_with(require_posture, allow_preempt)
}
