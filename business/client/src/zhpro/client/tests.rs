//! `ZhProClient` 的单元测试：故障日志 / 应答派发 / 地址推导 / 控制权通知。

use super::control::{apply_control_owner, describe_control_failure, external_owner_of};
use super::endpoint::endpoint_urls;
use super::frames::handle_incoming;
use super::*;

use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::oneshot;

/// 故障日志：只留码值、按窗口过滤（原点卡死判定与 4021 重推都依赖它）
#[tokio::test]
async fn fault_log_keeps_recent_codes_only() {
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
    assert!(
        client
            .recent_fault_codes(Duration::from_secs(60))
            .await
            .is_empty()
    );
    client.note_fault(13377).await;
    client.note_fault(13377).await;
    client.note_fault(13446).await;
    assert_eq!(
        client.recent_fault_codes(Duration::from_secs(60)).await,
        vec![13377, 13377, 13446],
        "同一故障的重推要各自计数（现场 4021 每 5s 重推一条）"
    );
    // 只有「窗口内」的算数：0 秒窗口什么都看不到
    assert!(
        client
            .recent_fault_codes(Duration::from_secs(0))
            .await
            .is_empty()
    );
}

/// 协议 §2.1：「客户端应先校验 head.type 和 msg_id」。
///
/// 这里模拟「心跳回显了正在等 5001 的 msg_id」这个真实风险：
/// 类型不对就不能交给调用方，否则 5000 会报「导航任务未返回 task_id」。
#[tokio::test]
async fn reply_with_wrong_type_is_not_delivered() {
    let pending: Arc<Mutex<HashMap<u32, PendingReply>>> = Arc::new(Mutex::new(HashMap::new()));
    let pending_types: Arc<Mutex<HashMap<u32, TypeReplySender>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let pushes = broadcast::channel(8).0;
    let session = Arc::new(Mutex::new(SessionInfo::default()));

    let (tx, mut rx) = oneshot::channel();
    pending.lock().await.insert(5, (T_TASK_CREATE_ACK, tx));

    let heartbeat: Envelope =
        serde_json::from_str(r#"{"head":{"type":1301,"time":1,"src":5,"msg_id":5},"data":{}}"#)
            .unwrap();
    handle_incoming(&heartbeat, &pending, &pending_types, &pushes, &session).await;
    assert!(rx.try_recv().is_err(), "1301 不该被当成 5001 交给等待方");
    assert!(
        pending.lock().await.contains_key(&5),
        "待应答请求不能被消费"
    );

    let reply: Envelope = serde_json::from_str(
        r#"{"head":{"type":5001,"time":2,"src":2,"msg_id":5},"data":{"code":0,"task_id":"t-1"}}"#,
    )
    .unwrap();
    handle_incoming(&reply, &pending, &pending_types, &pushes, &session).await;
    let delivered = rx.try_recv().expect("5001 应交付给等待方");
    assert_eq!(delivered.head.msg_type, T_TASK_CREATE_ACK);
    assert!(!pending.lock().await.contains_key(&5));
}

/// 1300 按文档示例不带 msg_id：借用请求号段会和 5000/4030 撞号。
#[test]
fn heartbeat_carries_no_msg_id() {
    let env = Envelope::notify(T_HEARTBEAT, empty());
    assert!(env.head.msg_id.is_none());
    assert!(!env.to_text().contains("msg_id"));
}

#[test]
fn builds_endpoints_from_bare_ip() {
    let (c, b) = endpoint_urls("192.168.168.100");
    assert_eq!(c, "ws://192.168.168.100:10010/control");
    assert_eq!(b, "ws://192.168.168.100:10010/bulkdata");
}

#[test]
fn builds_endpoints_from_full_url() {
    let (c, b) = endpoint_urls("ws://10.0.0.5:10010");
    assert_eq!(c, "ws://10.0.0.5:10010/control");
    assert_eq!(b, "ws://10.0.0.5:10010/bulkdata");
}

#[test]
fn handles_control_suffix() {
    let (c, b) = endpoint_urls("ws://10.0.0.5:10010/control");
    assert_eq!(c, "ws://10.0.0.5:10010/control");
    assert_eq!(b, "ws://10.0.0.5:10010/bulkdata");
}

fn session_of(client_id: u32) -> Arc<Mutex<SessionInfo>> {
    Arc::new(Mutex::new(SessionInfo {
        client_id,
        session_id: String::new(),
        bulkdata_bind_token: String::new(),
        control_path: String::new(),
        bulkdata_path: String::new(),
        bind_timeout_ms: 0,
        device_type: String::new(),
    }))
}

/// 1205 是广播：只有 `client_id` 等于本端时才能认为拿到了控制权
#[tokio::test]
async fn control_notify_only_trusts_own_client_id() {
    let session = session_of(17);
    let owned = Arc::new(Mutex::new(false));
    let notice = Arc::new(Mutex::new(None));

    let own = json!({ "status_code": 0, "client_id": 17 });
    apply_control_owner(&own, 1, &session, &owned, &notice).await;
    assert!(*owned.lock().await);

    // 别的客户端（官方 APP / 另一个平台）把控制权抢走
    let other = json!({ "status_code": 0, "client_id": 18 });
    apply_control_owner(&other, 1, &session, &owned, &notice).await;
    assert!(!*owned.lock().await);

    // 1205 明确失败
    let failed = json!({ "status_code": 3, "client_id": 17, "message": "sdk busy" });
    apply_control_owner(&failed, 1, &session, &owned, &notice).await;
    assert!(!*owned.lock().await);
    let recorded = notice.lock().await.clone().expect("失败也要留原文");
    assert_eq!(recorded.status_code, 3);
    assert_eq!(recorded.owner, Some(17));
    assert_eq!(recorded.message, "sdk busy");
}

/// 1523 没有 status_code，owner 为 UINT32_MAX 表示无人持权（按释放处理）
#[tokio::test]
async fn control_change_notify_handles_release() {
    let session = session_of(17);
    let owned = Arc::new(Mutex::new(true));
    let notice = Arc::new(Mutex::new(None));

    let own = json!({ "client_id": 17 });
    apply_control_owner(&own, 0, &session, &owned, &notice).await;
    assert!(*owned.lock().await);

    let released = json!({ "client_id": u32::MAX });
    apply_control_owner(&released, 0, &session, &owned, &notice).await;
    assert!(!*owned.lock().await);
}

/// 1204 被拒时要把本体的 status/message 与当前 owner 带回平台，
/// 不能只报一句「超时」（分不清是遥控器压着还是本体内部卡住）。
#[test]
fn control_failure_carries_status_and_owner() {
    let rejected = ControlNotice {
        owned: false,
        status_code: 3,
        message: "capability busy".to_string(),
        owner: Some(18),
    };
    let text = describe_control_failure(Some(&rejected));
    assert!(text.contains("status_code=3"), "{text}");
    assert!(text.contains("capability busy"), "{text}");
    assert!(text.contains("client_id=18"), "{text}");

    let no_notice = describe_control_failure(None);
    assert!(no_notice.contains("超时"), "{no_notice}");
}

/// 心跳里的 `controlOwner`（平台据此弹「控制权被其他客户端接管」）：
/// 只有「另一个 client_id 在持有」才上报，本端持有 / 释放 / 老固件不带 owner 都是 0。
#[test]
fn external_control_owner_only_reports_someone_else() {
    let mine = ControlNotice {
        owned: true,
        status_code: 0,
        message: String::new(),
        owner: Some(17),
    };
    assert_eq!(external_owner_of(Some(&mine), 17), None);

    let other = ControlNotice {
        owned: false,
        status_code: 0,
        message: String::new(),
        owner: Some(18),
    };
    assert_eq!(external_owner_of(Some(&other), 17), Some(18));

    let released = ControlNotice {
        owned: false,
        status_code: 0,
        message: String::new(),
        owner: Some(u32::MAX),
    };
    assert_eq!(external_owner_of(Some(&released), 17), None);

    // 老固件不带 client_id：不冒充「别人拿走了」
    let unknown = ControlNotice {
        owned: false,
        status_code: 0,
        message: String::new(),
        owner: None,
    };
    assert_eq!(external_owner_of(Some(&unknown), 17), None);
    assert_eq!(external_owner_of(None, 17), None);

    // 握手还没落地：不知道本端，先不上报，等下一次通知
    assert_eq!(external_owner_of(Some(&other), 0), None);
}
