//! 智航 Pro 本体 WebSocket 客户端。
//!
//! 一个逻辑客户端由两条连接组成：
//!
//! ```text
//! Logical Client (client_id = N)
//! ├── control   -> ws://host:10010/control    握手 / 控制请求 / 小数据
//! └── bulkdata  -> ws://host:10010/bulkdata   1401/1403/1405/1407 高频推送
//! ```
//!
//! 建链约束（v1.0.3 §1.1.3）：
//! 1. 先建 control，收到 1201 拿到 `session_id` / `bulkdata_bind_token`；
//! 2. 再建 bulkdata，首帧必须是 1202；
//! 3. 收到 1203 后 bulkdata 才可用；未收到不得发送业务数据。

use super::protocol::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, trace, warn};

/// 请求等待响应的默认超时
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// bulkdata 绑定应答超时（网关默认 bind_timeout_ms = 30000，这里取一半复核）
const BIND_TIMEOUT: Duration = Duration::from_secs(10);
/// 网关心跳间隔（1300/1301）
///
/// 协议文档写 20s，但现场固件比文档严得多，而且**不同状态下不一样**：
///
/// - 2026-11-12 白天：`192.168.234.234` 约 **10s** 收不到 `1300` 就断开（原因串 `heartbeat timeout`）；
/// - 同一台本体**重启后**：约 **3s** 就踢（18:57:00 建链、18:57:02.88 就被断开）。
///
/// 所以不能按「文档 20s」也不够按「实测 10s」留余量，直接 1s 心跳：一条空 JSON，
/// 开销可忽略，却能让任何一版固件的超时窗口都吃得下。
const GATEWAY_HEARTBEAT: Duration = Duration::from_secs(1);

/// 待应答请求：`msg_id → 回复发送端`
type ReplySender = oneshot::Sender<Envelope>;
/// 任务 / 地图动作类帧的**完整帧**（含 head）默认就在 `info` 级别打印。
///
/// 这些帧一次任务只出现个位数（每个航点一对 `5000`/`5001`），不像 `1315`/`1317`/`5009`
/// 那样刷屏，所以不藏在 debug 后面：现场 `journalctl -u robodog-device-client`
/// 不用改任何配置，就能直接看到「我们下发了什么、本体回了什么」。
///
/// 需要连周期推送的原文一起看时再加 `RUST_LOG=robodog_device_client=debug|trace`，
/// 或干脆开 [`frame_dump`] 落盘的 `ROBODOG_FRAME_DUMP`。
const ALWAYS_LOG_FRAME_TYPES: &[u32] = &[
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
const DEBUG_FRAME_TYPES: &[u32] = &[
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
fn dump_frame(dir: &str, text: &str) {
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

/// 待应答请求：`msg_id → (预期响应类型, 回复发送端)`
///
/// 协议 §2.1 要求「先校验 head.type 和 msg_id，再解析 data」：只按 msg_id 派发时，
/// 任何回显了同一个 msg_id 的非期望消息（历史上心跳就用过同一个号段）都可能被
/// 当成 `5001` 交付，`5000` 于是报出「导航任务未返回 task_id」这种莫名其妙的错误。
type PendingReply = (u32, ReplySender);
/// 待应答请求：`预期响应类型 → 回复发送端`
///
/// 网关控制类响应（`1303` / `1311`）不带 `msg_id`（文档示例 head 只有
/// `type` / `time` / `src`），只能按「响应类型 = 请求类型 + 1」关联。
type TypeReplySender = oneshot::Sender<Envelope>;

/// 算法侧推送（非请求-响应）投递通道
pub type PushReceiver = broadcast::Receiver<Envelope>;

/// 会话信息（1201 应答）
#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // control_path / bind_timeout_ms 供排障与日志使用
pub struct SessionInfo {
    pub client_id: u32,
    pub session_id: String,
    pub bulkdata_bind_token: String,
    pub control_path: String,
    pub bulkdata_path: String,
    pub bind_timeout_ms: u64,
    pub device_type: String,
}

impl SessionInfo {
    fn from_envelope(env: &Envelope) -> Self {
        let data = &env.data;
        Self {
            client_id: data
                .get("client_id")
                .and_then(Value::as_u64)
                .unwrap_or_default() as u32,
            session_id: str_field(data, "session_id"),
            bulkdata_bind_token: str_field(data, "bulkdata_bind_token"),
            control_path: str_field(data, "control_path"),
            bulkdata_path: str_field(data, "bulkdata_path"),
            bind_timeout_ms: data
                .get("bind_timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(30_000),
            device_type: str_field(data, "type"),
        }
    }
}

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

/// 智航本体客户端：一条 control + 一条 bulkdata
///
/// `bulkdata_tx` / `bulk_bound` 只在 `is_bulk_bound` / `send_bulk` 中使用；
/// 当前协议里外部端不向 bulkdata 写业务数据，保留它们以便后续扩展。
pub struct ZhProClient {
    control_tx: mpsc::Sender<Message>,
    bulkdata_tx: mpsc::Sender<Message>,
    pending: Arc<Mutex<HashMap<u32, PendingReply>>>,
    /// 按「响应类型」等待的请求（控制类 1302 / 1310 用）
    pending_types: Arc<Mutex<HashMap<u32, TypeReplySender>>>,
    msg_seq: AtomicU32,
    pushes: broadcast::Sender<Envelope>,
    session: Arc<Mutex<SessionInfo>>,
    /// bulkdata 是否已完成 1202/1203 绑定
    bulk_bound: Arc<Mutex<bool>>,
    /// RoamerX 控制权是否持有（4000~5999 白名单外的消息需要）
    control_owned: Arc<Mutex<bool>>,
    /// 最近一条 1205 / 1523 的原文（`take_control` 失败时回报给平台）
    last_control_notice: Arc<Mutex<Option<ControlNotice>>>,
    request_timeout: Duration,
    /// 本体链路是否已断（control / bulkdata 任一读循环结束即置 true）
    link_down: watch::Receiver<bool>,
    /// 同一信号的写端：只给测试用（真实链路由读/写循环置位）
    #[cfg(test)]
    link_down_tx: watch::Sender<bool>,
    /// 最近收到的本体故障码（`4021`）与到达时刻。
    ///
    /// 只有航线执行引擎用：巡检卡在最后一个航点时，要能区分「跑得慢」和
    /// 「规划器根本进不去」（`13377` / `13446`），见 `route.rs` 的终点卡死判定。
    recent_faults: Arc<Mutex<Vec<(i64, Instant)>>>,
}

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

    /// 订阅本体链路状态：任一通道（control / bulkdata）断开后置 `true`
    ///
    /// 链路一断，后续所有 4000~5999 请求都只会回「control 通道已关闭」（本体重启、
    /// 网线抖动、网关踢会话都会这样），所以调用方不能带着死链继续跑。设备客户端
    /// （`main.rs` 的 `BodyLink`）拿到信号后做**进程内重连**：重建 control/bulkdata、
    /// 重置接管态、业务 WebSocket 保持不断；只有在重连窗口内始终连不上时才退出
    /// 进程交给 systemd（`Restart=always`）兜底。
    pub fn body_link(&self) -> watch::Receiver<bool> {
        self.link_down.clone()
    }

    /// 测试用：把链路标记成「已断」。
    ///
    /// 真实场景由 control / bulkdata 读写循环置位（本体重启、网关踢会话、网线抖动）。
    /// 单元测试里要复现「断链后旧 client 永久死掉」而模拟本体恰好不会断，只能从这里造。
    #[cfg(test)]
    pub(crate) fn force_link_down(&self) {
        let _ = self.link_down_tx.send(true);
    }

    /// 网关 1300 心跳，保持 control 会话保活
    fn spawn_gateway_heartbeat(&self) {
        let tx = self.control_tx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(GATEWAY_HEARTBEAT);
            loop {
                ticker.tick().await;
                // 文档 §2.3「1300 kHeartbeat」的示例只有 type/time/src，**没有 msg_id**；
                // 以前借用了请求的 msg_id 号段，秒级心跳和 5000/4030 撞号后会把
                // `1301` 误投给正在等 `5001` 的调用方，所以按文档发不带 msg_id 的通知。
                let msg = Envelope::notify(T_HEARTBEAT, empty());
                if tx.send(Message::Text(msg.to_text())).await.is_err() {
                    break;
                }
            }
        });
    }

    /// 订阅 1201/1207/1299 等会话类通知（只做日志与状态维护）
    fn spawn_status_watch(&self) {
        let mut rx = self.pushes.subscribe();
        let control_owned = self.control_owned.clone();
        let last_control_notice = self.last_control_notice.clone();
        let session = self.session.clone();
        tokio::spawn(async move {
            let mut last_modules: Option<String> = None;
            while let Ok(env) = rx.recv().await {
                match env.head.msg_type {
                    T_MODULE_NOTIFY => {
                        // 固件 1Hz 广播一次，只在可用性**变化**时打，避免刷屏
                        if let Some(modules) = env.data.get("modules").and_then(Value::as_array) {
                            let desc: Vec<String> = modules
                                .iter()
                                .map(|m| {
                                    format!(
                                        "{}={}",
                                        str_field(m, "name"),
                                        m.get("available")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false)
                                    )
                                })
                                .collect();
                            let line = desc.join(", ");
                            if last_modules.as_deref() != Some(line.as_str()) {
                                debug!("模块可用性: {line}");
                                last_modules = Some(line);
                            }
                        }
                    }
                    T_TAKE_CONTROL_NOTIFY => {
                        // 1205 在「成功切换 owner」时是**广播**给所有 control 通道客户端的，
                        // 广播里的 client_id 是新的 owner。不比对 client_id 就会把别人的接管
                        // 当成本端拿到控制权，后续 1304/4030/5000 全都没有 owner 被网关丢弃。
                        apply_control_owner(
                            &env.data,
                            1,
                            &session,
                            &control_owned,
                            &last_control_notice,
                        )
                        .await;
                    }
                    T_ROAMER_CONTROL_NOTIFY => {
                        // 1523 是控制权变更推送（无 status_code），同样只看 client_id
                        apply_control_owner(
                            &env.data,
                            0,
                            &session,
                            &control_owned,
                            &last_control_notice,
                        )
                        .await;
                    }
                    T_GATEWAY_ERROR => {
                        error!("网关传输层错误: {}", str_field(&env.data, "message"));
                    }
                    T_HANDSHAKE_ACK => {
                        let info = SessionInfo::from_envelope(&env);
                        *session.lock().await = info;
                    }
                    _ => {}
                }
            }
        });
    }

    fn next_msg_id(&self) -> u32 {
        self.msg_seq.fetch_add(1, Ordering::Relaxed)
    }

    pub fn subscribe(&self) -> PushReceiver {
        self.pushes.subscribe()
    }

    /// `4021` 故障码保留窗口：现场一条故障每 5s 重推一次（`report.rs` 有去重，
    /// 这里要留原样），10 分钟足够覆盖「卡在最后一个点」那几百秒。
    const FAULT_LOG_WINDOW: Duration = Duration::from_secs(600);
    /// 故障日志条数上限：4021 是周期性重推，不封顶会一直涨
    const FAULT_LOG_LIMIT: usize = 256;

    /// 记一条本体故障码（`4021` 的 `code`）。
    ///
    /// 航线执行引擎靠它区分「跑得慢」与「规划器根本进不去」，见
    /// `route.rs::final_point_stall_reason`（只剩最后一个点）与
    /// `route.rs::waypoint_stall_reason`（中途点，含 `13378 离障碍物太近`）。
    /// 只留码值，不留全文：
    /// 平台侧的告警/工单由 `report.rs` 负责，这里纯粹是本地判定用。
    pub async fn note_fault(&self, code: i64) {
        let now = Instant::now();
        let mut guard = self.recent_faults.lock().await;
        guard.push((code, now));
        guard.retain(|(_, at)| now.duration_since(*at) <= Self::FAULT_LOG_WINDOW);
        if guard.len() > Self::FAULT_LOG_LIMIT {
            let excess = guard.len() - Self::FAULT_LOG_LIMIT;
            guard.drain(..excess);
        }
    }

    /// `window` 内收到过的故障码（按到达顺序）
    pub async fn recent_fault_codes(&self, window: Duration) -> Vec<i64> {
        let now = Instant::now();
        let guard = self.recent_faults.lock().await;
        guard
            .iter()
            .filter(|(_, at)| now.duration_since(*at) <= window)
            .map(|(code, _)| *code)
            .collect()
    }

    pub async fn session(&self) -> SessionInfo {
        self.session.lock().await.clone()
    }

    #[allow(dead_code)]
    pub async fn is_bulk_bound(&self) -> bool {
        *self.bulk_bound.lock().await
    }

    /// 发送请求并等待同 msg_id 的响应
    pub async fn request(&self, msg_type: u32, data: Value) -> Result<Envelope, String> {
        self.request_with_timeout(msg_type, data, self.request_timeout)
            .await
    }

    /// 同 [`Self::request`]，但可指定等待应答的时长
    pub async fn request_with_timeout(
        &self,
        msg_type: u32,
        data: Value,
        wait: Duration,
    ) -> Result<Envelope, String> {
        let msg_id = self.next_msg_id();
        let env = Envelope::request(msg_type, msg_id, data);
        let text = env.to_text();
        // 逐帧对账用 trace（含 4012 这类大列表）：只在短时排障时开。
        trace!(msg_type, msg_id, packet = %text, "→ 智航请求");
        // 任务类报文默认在 info 级别就把**完整帧（head + data）**打出来：
        // 只打 data 时看不出 msg_id / src / time，和协议文档 §2.5.1.4 的示例对不上账。
        if ALWAYS_LOG_FRAME_TYPES.contains(&msg_type) {
            info!(msg_type, msg_id, packet = %text, "→ 智航完整帧（含 head）");
        }
        dump_frame("send", &text);
        let (tx, rx) = oneshot::channel();
        // 响应类型固定是请求 type + 1（协议 §2.2.2），双击校验用
        self.pending.lock().await.insert(msg_id, (msg_type + 1, tx));

        if self.control_tx.send(Message::Text(text)).await.is_err() {
            self.pending.lock().await.remove(&msg_id);
            return Err("control 通道已关闭".to_string());
        }

        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err("响应通道被丢弃".to_string()),
            Err(_) => {
                self.pending.lock().await.remove(&msg_id);
                Err(format!("等待 {} 响应超时", msg_type + 1))
            }
        }
    }

    /// 发送请求，应答「可有可无」：等不到应答返回 `Ok(None)`，本体明确拒绝才返回 `Err`
    ///
    /// 用于 `4030` 这类**长耗时操作**：现场固件的 `4031` 常常比 `REQUEST_TIMEOUT` 慢，
    /// 或者干脆只靠 `5009 loc_state` 反馈进度。把它当普通请求等 8s 会把「本体正在载图」
    /// 误判成「定位未就绪」，所以这里只取「有没有被明确拒绝」这一个信息。
    pub async fn call_ack_optional(
        &self,
        msg_type: u32,
        data: Value,
        ack_wait: Duration,
    ) -> Result<Option<Value>, String> {
        match self.request_with_timeout(msg_type, data, ack_wait).await {
            Ok(reply) if reply.is_ok() => Ok(Some(reply.data)),
            Ok(reply) => Err(format!(
                "{} 响应失败: code={} {}",
                msg_type + 1,
                reply.code(),
                reply.message()
            )),
            // 超时 = 本体没回执，不代表被拒：交给 5009 状态流判断
            Err(e) if e.contains("响应超时") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 发送请求并要求 `code` / `status_code` 为 0，返回 data 本体
    pub async fn call(&self, msg_type: u32, data: Value) -> Result<Value, String> {
        let reply = self.request(msg_type, data).await?;
        if reply.is_ok() {
            // 任务类请求的 5001/5015/5003/5005/5007 响应里带 task_id/code，
            // DEBUG 打出来，便于和 5009 对账；4012 这类大列表不在这里打。
            if matches!(
                msg_type,
                T_TASK_CREATE | T_TASK_CANCEL | T_TASK_PAUSE | T_TASK_RESUME | T_RETURN_TO_CHARGE
            ) {
                debug!(
                    response = msg_type + 1,
                    data = %reply.data,
                    "← 智航响应"
                );
            }
            Ok(reply.data)
        } else {
            Err(format!(
                "{} 响应失败: code={} {}",
                msg_type + 1,
                reply.code(),
                reply.message()
            ))
        }
    }

    /// 发送单向消息（不等响应）
    ///
    /// 用于文档里没有响应类型的控制帧，典型是 `1304` 摇杆：没有 `1305`，
    /// 用 [`Self::call`] 发只能等满 8s 超时，还会在 `pending` 里留一个永远
    /// 等不到应答的 oneshot。
    pub async fn send(&self, msg_type: u32, data: Value) -> Result<(), String> {
        let env = Envelope::notify(msg_type, data);
        let text = env.to_text();
        // 1304 摇杆是 50Hz，只有 trace 级别才打印；1302/1304 出问题时可临时打开。
        trace!(msg_type, packet = %text, "→ 智航通知");
        dump_frame("send", &text);
        self.control_tx
            .send(Message::Text(text))
            .await
            .map_err(|_| "control 通道已关闭".to_string())
    }

    /// 发送控制类请求（`1302` / `1310`），按「响应类型 = 请求类型 + 1」等回复
    ///
    /// 网关的 `1303` / `1311` 不回 `msg_id`，只能用类型关联；成功与否看
    /// `data.status_code`（见 [`Envelope::code`]）。
    ///
    /// 注：现场固件的 `1302` 实测**不回 `1303`**（连非法 cmd 都不回），遥控与
    /// 本体动作走 [`Self::send`]；这里留着给 `1310`（充电桩，有 `1311` 应答）这类
    /// 真正会回包的控制请求用。
    #[allow(dead_code)]
    pub async fn call_control(&self, msg_type: u32, data: Value) -> Result<Envelope, String> {
        let reply_type = msg_type + 1;
        let (tx, rx) = oneshot::channel();
        self.pending_types.lock().await.insert(reply_type, tx);

        let msg_id = self.next_msg_id();
        let env = Envelope::request(msg_type, msg_id, data);
        let text = env.to_text();
        trace!(msg_type, msg_id, packet = %text, "→ 智航请求");
        if self.control_tx.send(Message::Text(text)).await.is_err() {
            self.pending_types.lock().await.remove(&reply_type);
            return Err("control 通道已关闭".to_string());
        }

        match tokio::time::timeout(self.request_timeout, rx).await {
            Ok(Ok(reply)) => {
                if reply.is_ok() {
                    Ok(reply)
                } else {
                    Err(format!(
                        "{} 响应失败: status_code={} {}",
                        reply_type,
                        reply.code(),
                        reply.message()
                    ))
                }
            }
            Ok(Err(_)) => Err("响应通道被丢弃".to_string()),
            Err(_) => {
                self.pending_types.lock().await.remove(&reply_type);
                Err(format!("等待 {} 响应超时", reply_type))
            }
        }
    }

    /// 向 bulkdata 通道发送（当前协议中外部端不向 bulkdata 写业务数据，保留备用）
    #[allow(dead_code)]
    pub async fn send_bulk(&self, env: &Envelope) -> Result<(), String> {
        if !self.is_bulk_bound().await {
            return Err("bulkdata 尚未绑定".to_string());
        }
        self.bulkdata_tx
            .send(Message::Text(env.to_text()))
            .await
            .map_err(|_| "bulkdata 通道已关闭".to_string())
    }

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
}

/// 1204 没拿到控制权时的可读原因。
///
/// 本体回 1205 拒绝（`status_code != 0`）时把本体原文与当前 owner 带出来，
/// 平台才能区分「遥控器/别的客户端压着」与「本体内部卡住什么都不给」。
fn describe_control_failure(notice: Option<&ControlNotice>) -> String {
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
async fn apply_control_owner(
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

async fn handle_incoming(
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

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 规范化路径，保证以 `/` 开头
fn normalize_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

/// 从主机配置推导 base url（`192.168.168.100` / `ws://ip:10010` / `ws://ip:10010/control` 均可）
pub fn host_base(host: &str) -> String {
    let trimmed = host.trim().trim_end_matches('/');
    if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        match trimmed.find("://") {
            Some(idx) => {
                let (scheme, rest) = trimmed.split_at(idx + 3);
                match rest.find('/') {
                    Some(slash) => format!("{scheme}{}", &rest[..slash]),
                    None => trimmed.to_string(),
                }
            }
            None => trimmed.to_string(),
        }
    } else {
        format!("ws://{trimmed}:10010")
    }
}

/// control / bulkdata 两个连接地址
pub fn endpoint_urls(host: &str) -> (String, String) {
    let base = host_base(host);
    if base.contains("/control") || base.contains("/bulkdata") {
        return (
            base.replace("/bulkdata", "/control"),
            base.replace("/control", "/bulkdata"),
        );
    }
    (format!("{base}/control"), format!("{base}/bulkdata"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
