//! RoamerX 控制权（`1204` / `1205` / `1523`）。

use super::super::protocol::*;
use super::SessionInfo;
use super::ZhProClient;
use super::frames::str_field;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, trace, warn};

/// `1205` / `1523` 控制权通知里值得回报给平台的字段。
///
/// 平台「强制接管」要能说清 **本体到底有没有把 RoamerX 控制权交出来**：
/// `ok=false` + `status_code` / `owner` 就是「本体回 1205 拒绝了，owner 还在 18 手里」。
/// 以前只有一句「获取 RoamerX 控制权超时」，运维看不出是遥控器压着还是本体内部卡住。
#[derive(Debug, Clone, Default)]
pub struct ControlNotice {
    /// 本端当前是否持有 RoamerX 控制权
    pub owned: bool,
    /// `1205.status_code`（0 成功；1523 无该字段时按成功处理）
    pub status_code: u64,
    /// `1205.message`（失败原因是本体给的原文）
    pub message: String,
    /// 通知里的 owner `client_id`（`u32::MAX` = 无人持有）
    pub owner: Option<u32>,
}

impl ZhProClient {
    /// 让本地的“已持有 RoamerX”标记失效。
    ///
    /// 1205 失败、`ctrl_source` 变成 0/3、本体链路重建后都必须调用；否则
    /// `take_control()` 会直接返回 Ok，后续 1304/4030/5000 会在没有 owner
    /// 的情况下被网关丢弃，表面看却是“已下发成功”。
    pub async fn invalidate_control(&self) {
        let mut owned = self.control_owned.lock().await;
        if *owned {
            warn!("本地 RoamerX 控制权标记失效，下次操作会重新发 1204");
        }
        *owned = false;
    }

    /// 当前是否**真的**持有 RoamerX 控制权。
    ///
    /// `teleop` 模块的 `engaged` 只是本地缓存，摇杆前必须以这里为准：遥控器
    /// 抢权（`ctrl_source = 3`）或 `1205` 失败时标记会被清掉，而缓存不会自己
    /// 跟着变。只信缓存会跳过 `1204`，随后 `1304` 在没有 owner 的情况下被网关
    /// 静默丢弃——现场表现就是「平台显示已接管、摇杆按下不动」。
    pub async fn holds_control(&self) -> bool {
        *self.control_owned.lock().await
    }

    /// 确保持有 RoamerX 控制权（`1204`），已持有时直接返回
    ///
    /// 协议 §「4000 ~ 5999 自由数据透传区间」：gateway 的默认 owner 为 UINT32_MAX 时
    /// **不转发任何非白名单 4000~5999 消息**（白名单只有 4012/4022/5010）；owner 存在时
    /// 仅 owner 的消息会被处理。所以 `4030`（载图定位）、`4044`、`5000`（建任务）这些
    /// 都必须先拿到控制权，否则会被网关静默丢弃（表现为等应答超时）。
    pub async fn ensure_control(&self) -> Result<(), String> {
        self.take_control().await
    }

    /// 获取 RoamerX 控制权（1204），发送 4000~5999 前调用
    pub async fn take_control(&self) -> Result<(), String> {
        if *self.control_owned.lock().await {
            return Ok(());
        }
        // 清掉上一轮的 1205 原文：否则这次超时会把「上一次的失败原因」报给平台
        *self.last_control_notice.lock().await = None;
        let msg_id = self.next_msg_id();
        let env = Envelope::request(T_TAKE_CONTROL, msg_id, empty());
        let text = env.to_text();
        trace!(msg_type = T_TAKE_CONTROL, msg_id, packet = %text, "→ 智航请求");
        self.control_tx
            .send(Message::Text(text))
            .await
            .map_err(|_| "control 通道已关闭".to_string())?;
        // 1205 为通知，不走 msg_id 关联，等待状态标志由 status_watch 更新
        //
        // 先查一次再睡：1205 很多时候在本端发出 1204 前就到了（控制权本来就在我们
        // 手里、只是本地标记被 `invalidate_control` 清掉了），硬睡 150ms 只是在派单
        // 路径上白白加一截。
        for attempt in 0..20 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            if *self.control_owned.lock().await {
                return Ok(());
            }
        }
        *self.control_owned.lock().await = false;
        Err(describe_control_failure(
            self.last_control_notice.lock().await.clone().as_ref(),
        ))
    }

    /// 最近一条 1205 / 1523 控制权通知（平台「强制接管」据此展示真实结果）。
    pub async fn control_notice(&self) -> Option<ControlNotice> {
        self.last_control_notice.lock().await.clone()
    }

    /// 当前 RoamerX 控制权是否在**其他客户端**手里，返回它的 `client_id`。
    ///
    /// 只看最近一条 `1205` / `1523` 通知：
    /// - 本端持有（`owned`）/ 已释放（`u32::MAX`）/ 老固件不带 owner → `None`；
    /// - 被别的客户端拿走 → `Some(owner)`（平台据此弹「控制权被其他客户端接管」）。
    ///
    /// 不能拿 `ctrl_source` 代替：别人走 control 通道拿 1204 时固件可能仍报
    /// `ctrl_source=1`（APP），平台按「进 3」判据完全看不到。
    pub async fn external_control_owner(&self) -> Option<u32> {
        let notice = self.last_control_notice.lock().await.clone();
        let me = self.session.lock().await.client_id;
        external_owner_of(notice.as_ref(), me)
    }
}

/// 最近一条控制权通知是否说明「RoamerX owner 在别的客户端手里」
///
/// 抽成纯函数是为了让单元测试能直接覆盖四种判定（本端 / 释放 / 未知 / 别人持有）。
pub(super) fn external_owner_of(notice: Option<&ControlNotice>, me: u32) -> Option<u32> {
    let notice = notice?;
    if notice.owned {
        return None;
    }
    let owner = notice.owner?;
    if owner == u32::MAX {
        return None;
    }
    // 属性未握手时不知道「本端」，宁可不上报（下一次通知就会补上）
    (me != 0 && owner != me).then_some(owner)
}

/// 1204 没拿到控制权时的可读原因。
///
/// 本体回 1205 拒绝（`status_code != 0`）时把本体原文与当前 owner 带出来，
/// 平台才能区分「遥控器/别的客户端压着」与「本体内部卡住什么都不给」。
pub(super) fn describe_control_failure(notice: Option<&ControlNotice>) -> String {
    match notice {
        Some(notice) if notice.status_code != 0 => {
            let owner = notice
                .owner
                .map(|owner| format!("，当前 owner client_id={owner}"))
                .unwrap_or_default();
            format!(
                "本体拒绝交出 RoamerX 控制权（status_code={}：{}）{owner}",
                notice.status_code,
                if notice.message.trim().is_empty() {
                    "无附加说明"
                } else {
                    notice.message.trim()
                }
            )
        }
        Some(notice) if !notice.owned => notice
            .owner
            .map(|owner| format!("获取 RoamerX 控制权超时：控制权仍在 client_id={owner} 手里"))
            .unwrap_or_else(|| "获取 RoamerX 控制权超时（本体未回 1205）".to_string()),
        _ => "获取 RoamerX 控制权超时（本体未回 1205）".to_string(),
    }
}

/// 根据控制权类通知（`1205` / `1523`）更新本地「是否持有 RoamerX 控制权」
///
/// 两个消息都是**广播**，`client_id` 是当前 owner。原来只看 `status_code` 不看
/// `client_id`，别的客户端/APP 把控制权拿走时会被误判为「本端刚拿到」，接着
/// 1304/4030/5000 全都没有 owner 被网关丢弃——现场就是「接管成功但不动」。
///
/// `default_status` 用于没有 `status_code` 字段的消息（`1523` 按成功处理）。
///
/// `last_notice` 记下原文：`take_control` 超时后要靠它告诉平台「本体拒绝了，owner 是谁」。
pub(super) async fn apply_control_owner(
    data: &Value,
    default_status: u64,
    session: &Arc<Mutex<SessionInfo>>,
    control_owned: &Arc<Mutex<bool>>,
    last_notice: &Arc<Mutex<Option<ControlNotice>>>,
) {
    let status = data
        .get("status_code")
        .and_then(Value::as_u64)
        .unwrap_or(default_status);
    let owner = data
        .get("client_id")
        .and_then(Value::as_u64)
        .map(|value| value as u32);
    let message = str_field(data, "message");
    let record = |owned: bool| ControlNotice {
        owned,
        status_code: status,
        message: message.clone(),
        owner,
    };
    if status != 0 {
        *last_notice.lock().await = Some(record(false));
        *control_owned.lock().await = false;
        warn!("获取 RoamerX 控制权失败: {message}");
        return;
    }

    let me = session.lock().await.client_id;
    match owner {
        // 缺字段（老固件）：保持原语义，按「申请者拿到了」处理
        None => {
            // 先写原文再置 owned：`take_control` 一看到 owned=true 就返回，
            // 调用方紧接着读 `control_notice()`，顺序反了会读到 None。
            *last_notice.lock().await = Some(record(true));
            *control_owned.lock().await = true;
            info!("收到控制权通知但无 client_id，按本端取得处理");
        }
        Some(owner) if owner == u32::MAX => {
            *last_notice.lock().await = Some(record(false));
            *control_owned.lock().await = false;
            warn!("RoamerX 控制权已释放（无 owner），下次操作会重新发 1204");
        }
        // 握手还没落地（client_id 未知）时不误判：宁可当成本端，
        // 否则首次接管会被自己的通知清掉标记而空等 3s
        Some(owner) if me == 0 || owner == me => {
            *last_notice.lock().await = Some(record(true));
            *control_owned.lock().await = true;
            info!("已取得 RoamerX 控制权: client_id={owner}（本端 {me}）");
        }
        Some(owner) => {
            *last_notice.lock().await = Some(record(false));
            *control_owned.lock().await = false;
            warn!("RoamerX 控制权已切换到其他客户端: client_id={owner}（本端 {me}）");
        }
    }
}
