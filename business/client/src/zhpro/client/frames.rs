//! 帧日志 / 落盘 / 入站派发。

use super::super::protocol::*;
use super::SessionInfo;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use tokio::sync::Mutex;
use tokio::sync::broadcast;
use tokio::sync::oneshot;
use tracing::{debug, info, trace, warn};

/// 待应答请求：`msg_id → 回复发送端`
pub(super) type ReplySender = oneshot::Sender<Envelope>;

/// 待应答请求：`msg_id → (预期响应类型, 回复发送端)`
///
/// 协议 §2.1 要求「先校验 head.type 和 msg_id，再解析 data」：只按 msg_id 派发时，
/// 任何回显了同一个 msg_id 的非期望消息（历史上心跳就用过同一个号段）都可能被
/// 当成 `5001` 交付，`5000` 于是报出「导航任务未返回 task_id」这种莫名其妙的错误。
pub(super) type PendingReply = (u32, ReplySender);

/// 待应答请求：`预期响应类型 → 回复发送端`
///
/// 网关控制类响应（`1303` / `1311`）不带 `msg_id`（文档示例 head 只有
/// `type` / `time` / `src`），只能按「响应类型 = 请求类型 + 1」关联。
pub(super) type TypeReplySender = oneshot::Sender<Envelope>;

/// 任务 / 地图动作类帧的**完整帧**（含 head）默认就在 `info` 级别打印。
///
/// 这些帧一次任务只出现个位数（每个航点一对 `5000`/`5001`），不像 `1315`/`1317`/`5009`
/// 那样刷屏，所以不藏在 debug 后面：现场 `journalctl -u robodog-device-client`
/// 不用改任何配置，就能直接看到「我们下发了什么、本体回了什么」。
///
/// 需要连周期推送的原文一起看时再加 `RUST_LOG=robodog_device_client=debug|trace`，
/// 或干脆开 [`frame_dump`] 落盘的 `ROBODOG_FRAME_DUMP`。
pub(super) const ALWAYS_LOG_FRAME_TYPES: &[u32] = &[
    // 下发：任务 / 定位 / 避障等级
    T_TASK_CREATE,
    T_TASK_CANCEL,
    T_TASK_PAUSE,
    T_TASK_RESUME,
    T_RETURN_TO_CHARGE,
    T_LOCATE,
    T_SET_AVOID_LEVEL,
    // 对应应答：5001/5003/5005/5007/5015/4031/4045
    T_TASK_CREATE_ACK,
    T_TASK_CANCEL_ACK,
    T_TASK_PAUSE_ACK,
    T_TASK_RESUME_ACK,
    T_RETURN_TO_CHARGE_ACK,
    T_LOCATE_ACK,
    T_SET_AVOID_LEVEL_ACK,
];

/// 值得在 DEBUG 级别看到的类型：**请求应答** + 会话 / 地图 / 控制权通知。
///
/// 其余一律 TRACE。真机实测：`1317`（故障）/`1327`（速度）约 300ms 一条、`1325`（运控）
/// 更快、`1315` 1Hz、`5009` 500ms —— 放 DEBUG 会把现场 journald 刷爆（`.246` 上实测
/// 1317+1327 每秒约 6 条）。用白名单而不是黑名单：将来固件多一种周期推送也不会漏。
pub(super) const DEBUG_FRAME_TYPES: &[u32] = &[
    // 会话 / 控制
    T_HANDSHAKE_ACK,
    T_BIND_BULKDATA_ACK,
    T_TAKE_CONTROL_NOTIFY,
    T_GATEWAY_ERROR,
    T_COMMAND_ACK,
    T_CHARGING_PILE_ACK,
    T_ROAMER_CONTROL_NOTIFY,
    // 地图 / 定位
    T_MAP_SAVED,
    T_MAP_LIST_ACK,
    T_MAP_RENAME_ACK,
    T_MAP_DELETE_ACK,
    T_SET_CHARGE_POINT_ACK,
    T_PATH_QUERY_ACK,
    T_LOCATE_ACK,
    // 任务
    T_SET_AVOID_LEVEL_ACK,
    T_TASK_CREATE_ACK,
    T_TASK_CANCEL_ACK,
    T_TASK_PAUSE_ACK,
    T_TASK_RESUME_ACK,
    T_RETURN_TO_CHARGE_ACK,
    T_CHARGE_RESULT,
];

/// 帧落盘（可选）：`ROBODOG_FRAME_DUMP=/path/frames.jsonl` 时把每一帧原始 JSON 追加进去，
/// 一行一帧 `{"ts":<ms>,"dir":"send|recv","frame":{...原始 head+data...}}`。
static FRAME_DUMP: OnceLock<Option<StdMutex<std::fs::File>>> = OnceLock::new();

fn frame_dump() -> &'static Option<StdMutex<std::fs::File>> {
    FRAME_DUMP.get_or_init(|| {
        let path = std::env::var("ROBODOG_FRAME_DUMP").ok()?;
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            Ok(file) => {
                info!(path, "帧报文落盘已开启（一行一帧，含 head + data）");
                Some(StdMutex::new(file))
            }
            Err(e) => {
                warn!(path, "帧报文落盘开启失败: {e}");
                None
            }
        }
    })
}

/// 写一行原始帧。`text` 已经是一帧完整的 JSON，直接内嵌，不做二次解析。
pub(super) fn dump_frame(dir: &str, text: &str) {
    let Some(file) = frame_dump() else { return };
    if let Ok(mut file) = file.lock() {
        let _ = writeln!(
            file,
            "{{\"ts\":{},\"dir\":\"{dir}\",\"frame\":{text}}}",
            now_ms()
        );
    }
}

/// 收到一帧时打日志 + 可选落盘
fn log_incoming(env: &Envelope) {
    let text = env.to_text();
    dump_frame("recv", &text);
    if ALWAYS_LOG_FRAME_TYPES.contains(&env.head.msg_type) {
        // 任务类应答（5001/5003/…/4031/4045）：默认可见
        info!(packet = %text, "← 智航完整帧（含 head）");
    } else if DEBUG_FRAME_TYPES.contains(&env.head.msg_type) {
        debug!(packet = %text, "← 智航完整帧（含 head）");
    } else {
        // 周期推送（1315/1317/1325/1327/1401/1403/1405/1407/5009/4035…）
        trace!(type = env.head.msg_type, packet = %text, "← 智航推送帧（含 head）");
    }
}

pub(super) async fn handle_incoming(
    env: &Envelope,
    pending: &Arc<Mutex<HashMap<u32, PendingReply>>>,
    pending_types: &Arc<Mutex<HashMap<u32, TypeReplySender>>>,
    pushes: &broadcast::Sender<Envelope>,
    session: &Arc<Mutex<SessionInfo>>,
) {
    // 先原样打一整帧（head + data），再走派发
    log_incoming(env);
    // 响应优先按 msg_id 派发，但必须同时校验 `head.type`（协议 §2.1：
    // 「客户端应先校验 head.type 和 msg_id，再解析 data」）。
    // 只比对 msg_id 时，任何回显了同一个号的通知都会抢走待应答请求。
    if let Some(msg_id) = env.head.msg_id {
        let expected = pending
            .lock()
            .await
            .get(&msg_id)
            .map(|(expected, _)| *expected);
        if let Some(expected) = expected {
            if env.head.msg_type == expected {
                let tx = pending.lock().await.remove(&msg_id).map(|(_, tx)| tx);
                if let Some(tx) = tx {
                    let _ = tx.send(env.clone());
                    return;
                }
            } else {
                // 号对上了但类型不对：不消费待应答请求，当作普通推送处理
                debug!(
                    msg_id,
                    got = env.head.msg_type,
                    expected,
                    "响应的 msg_id 命中但 head.type 不符，按推送处理"
                );
            }
        }
    }
    // 控制类响应（1303/1311）不带 msg_id，按响应类型派发
    // （`pending_types` 里只有登记过的控制类响应类型，不会抢走推送）
    if let Some(tx) = pending_types.lock().await.remove(&env.head.msg_type) {
        let _ = tx.send(env.clone());
        return;
    }
    if env.head.msg_type == T_HANDSHAKE_ACK {
        *session.lock().await = SessionInfo::from_envelope(env);
    }
    let _ = pushes.send(env.clone());
}

pub(super) fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 规范化路径，保证以 `/` 开头
pub(super) fn normalize_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}
