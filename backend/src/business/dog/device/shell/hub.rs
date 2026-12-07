//! 远程终端代理（shell agent）的连接注册表。
//!
//! 与设备客户端**完全分开**的一条长连接：
//!
//! ```text
//!   现场机器 shell-agent ──dial(出站)──▶ 中台 /api/dogDevice/shell/ws
//!        ◀── exec / cancel ─────────────┘
//!        ──── output / result ─────────▶
//! ```
//!
//! 之所以不做进 `robodog-device-client`：客户端是巡检主链路，升级、重启、崩溃
//! 都会让它重连；远程终端恰恰是**出问题时**要用的手段（客户端起不来、机器上
//! 什么都没了），所以必须是一个独立的 systemd 服务、独立的重连循环、独立的
//! 二进制。
//!
//! 中台侧这张表只做三件事：**按设备编号路由、缓冲输出、记录每条命令的状态**。
//! 落库（审计与回放）由 [`super::store`] 负责，实时滚屏由这里负责。

use crate::common::util::format_datetime;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};

/// 终端代理拨入时携带的服务令牌请求头（与反向控制信道同一套约定）。
pub const SERVICE_TOKEN_HEADER: &str = "x-service-token";

/// 已结束命令在内存里保留多久：页面轮询收尾从这里拿，之后回落到数据库。
const FINISHED_TTL: Duration = Duration::from_secs(300);
/// 一台设备最多同时跑几条命令（再多的请求直接拒绝，避免把板子拖死）。
pub const MAX_CONCURRENT_EXECS: usize = 3;
/// 单条命令在内存里最多缓冲多少输出（超出只计数、标 truncated）。
pub const MAX_BUFFERED_BYTES: usize = 1024 * 1024;

/// 连接上的消息信封（与反向控制信道同形状，便于排查时用同一套工具看）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Frame {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub ts: String,
    #[serde(default)]
    pub payload: Value,
}

impl Frame {
    pub fn new(kind: &str, payload: Value) -> Self {
        Self {
            kind: kind.to_string(),
            ts: format_datetime(Utc::now()),
            payload,
        }
    }

    /// 出错时回给代理一帧可读的原因（代理侧只记日志，不重试）。
    pub fn error(message: impl Into<String>) -> Self {
        Self::new("error", json!({ "message": message.into() }))
    }
}

/// 一条连接上报的机器信息（设备页「远程终端」顶部展示）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub device_code: String,
    pub hostname: String,
    pub version: String,
    pub user: String,
    pub cwd: String,
    pub shell: String,
    pub connected_at: String,
    #[serde(skip)]
    pub since: Instant,
}

impl AgentInfo {
    pub fn from_hello(device_code: String, payload: &Value) -> Self {
        let text = |key: &str, fallback: &str| {
            payload[key]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(fallback)
                .to_string()
        };
        Self {
            device_code,
            hostname: text("hostname", "unknown"),
            version: text("version", "unknown"),
            user: text("user", "unknown"),
            cwd: text("cwd", "/"),
            shell: text("shell", "/bin/sh"),
            connected_at: format_datetime(Utc::now()),
            since: Instant::now(),
        }
    }
}

/// 一段输出。`seq` 由代理递增，中台按它做增量轮询与去重。
#[derive(Debug, Clone, Serialize)]
pub struct Chunk {
    pub seq: u64,
    pub stream: String,
    pub data: String,
}

/// 一条正在跑（或刚跑完、还在内存里）的命令。
#[derive(Debug, Clone)]
pub struct LiveExec {
    pub exec_id: String,
    pub device_code: String,
    pub command: String,
    pub chunks: Vec<Chunk>,
    /// 下一段应有的序号（代理从 1 开始递增）。
    pub next_seq: u64,
    pub bytes: usize,
    pub truncated: bool,
    pub status: String,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub started: Instant,
    pub finished: Option<Instant>,
    pub duration_ms: Option<i64>,
    pub cancel_sent: bool,
}

struct Connection {
    id: u64,
    tx: mpsc::Sender<Frame>,
}

#[derive(Default)]
struct Inner {
    connections: HashMap<String, Connection>,
    agents: HashMap<String, AgentInfo>,
    execs: HashMap<String, LiveExec>,
}

/// 中台侧的终端连接注册表（进程内，不落库）。
#[derive(Clone, Default)]
pub struct ShellHub {
    inner: Arc<Mutex<Inner>>,
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

impl ShellHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// 代理拨入并握手：登记设备 → 返回连接 id 与下行帧接收端。
    ///
    /// 同一设备重复连接时**顶替旧的**（一台机器只应有一个代理；旧的自动退出，
    /// 否则中台不知道该把命令发给谁）。
    pub async fn register(&self, info: AgentInfo) -> (u64, mpsc::Receiver<Frame>) {
        let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
        let device_code = info.device_code.clone();
        let (tx, rx) = mpsc::channel(64);
        let mut inner = self.inner.lock().await;
        inner.connections.insert(device_code.clone(), Connection { id, tx });
        inner.agents.insert(device_code, info);
        (id, rx)
    }

    /// 连接断开：清理注册表，并返回这台设备上「还没等到结果」的命令。
    ///
    /// 调用方要把这些命令标成 `interrupted` 落库 —— 结果未知，但不能一直显示
    /// 「执行中」。
    pub async fn unregister(&self, device_code: &str, conn_id: u64) -> Vec<String> {
        let mut inner = self.inner.lock().await;
        let current = inner
            .connections
            .get(device_code)
            .map(|connection| connection.id);
        if current == Some(conn_id) {
            inner.connections.remove(device_code);
            inner.agents.remove(device_code);
        }
        inner
            .execs
            .values()
            .filter(|exec| exec.device_code == device_code && exec.finished.is_none())
            .map(|exec| exec.exec_id.clone())
            .collect()
    }

    /// 代理是否在线（发送端已关闭的连接视为离线）。
    pub async fn online(&self, device_code: &str) -> bool {
        let mut inner = self.inner.lock().await;
        inner
            .connections
            .retain(|_, connection| !connection.tx.is_closed());
        inner.connections.contains_key(device_code)
    }

    pub async fn agent_info(&self, device_code: &str) -> Option<AgentInfo> {
        self.inner.lock().await.agents.get(device_code).cloned()
    }

    /// 下发一条命令。连接不在 / 已满 / 发送失败都返回可直接给运维看的原因。
    pub async fn start_exec(
        &self,
        exec_id: &str,
        device_code: &str,
        command: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
        max_bytes: usize,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        inner
            .connections
            .retain(|_, connection| !connection.tx.is_closed());
        let Some(connection) = inner.connections.get(device_code) else {
            return Err(format!(
                "设备 {device_code} 的终端代理未在线（现场 shell-agent 未启动或连不上中台）"
            ));
        };
        let running = inner
            .execs
            .values()
            .filter(|exec| exec.device_code == device_code && exec.finished.is_none())
            .count();
        if running >= MAX_CONCURRENT_EXECS {
            return Err(format!(
                "设备 {device_code} 已有 {running} 条命令在执行，请等它们跑完或先取消"
            ));
        }

        let mut payload = json!({
            "execId": exec_id,
            "command": command,
            "timeoutSecs": timeout_secs,
            "maxBytes": max_bytes,
        });
        if let Some(cwd) = cwd.filter(|value| !value.trim().is_empty()) {
            payload["cwd"] = json!(cwd.trim());
        }
        let frame = Frame::new("exec", payload);
        if connection.tx.send(frame).await.is_err() {
            return Err(format!(
                "设备 {device_code} 的终端代理已断开，命令未下发"
            ));
        }

        inner.execs.insert(
            exec_id.to_string(),
            LiveExec {
                exec_id: exec_id.to_string(),
                device_code: device_code.to_string(),
                command: command.to_string(),
                chunks: Vec::new(),
                next_seq: 1,
                bytes: 0,
                truncated: false,
                status: "running".to_string(),
                exit_code: None,
                error: None,
                started: Instant::now(),
                finished: None,
                duration_ms: None,
                cancel_sent: false,
            },
        );
        Ok(())
    }

    /// 追加一段输出（代理的 `output` 帧）。
    ///
    /// 以代理给的 `seq` 为准：重复 / 回退的帧直接丢弃，避免页面出现重复行。
    pub async fn append_output(
        &self,
        device_code: &str,
        exec_id: &str,
        seq: u64,
        stream: &str,
        data: &str,
    ) {
        if data.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().await;
        let Some(exec) = inner.execs.get_mut(exec_id) else {
            return;
        };
        // 只认命令所属设备自己的输出（代理串号 / 别的机器发来的帧一律丢掉）
        if exec.device_code != device_code || exec.finished.is_some() || seq < exec.next_seq {
            return;
        }
        exec.next_seq = seq + 1;
        exec.bytes += data.len();
        if exec.bytes > MAX_BUFFERED_BYTES {
            exec.truncated = true;
            return;
        }
        let stream = if stream == "stderr" { "stderr" } else { "stdout" };
        exec.chunks.push(Chunk {
            seq,
            stream: stream.to_string(),
            data: data.to_string(),
        });
    }

    /// 命令结束：写状态并返回这条命令的最终快照（调用方据此落库）。
    pub async fn finish_exec(
        &self,
        exec_id: &str,
        status: &str,
        exit_code: Option<i32>,
        error: Option<String>,
        duration_ms: Option<i64>,
    ) -> Option<LiveExec> {
        let mut inner = self.inner.lock().await;
        let exec = inner.execs.get_mut(exec_id)?;
        if exec.finished.is_some() {
            // 重复的 result 帧（重连 / 重发）：以第一条为准
            return Some(exec.clone());
        }
        exec.status = status.to_string();
        exec.exit_code = exit_code;
        exec.error = error;
        exec.duration_ms = duration_ms;
        exec.finished = Some(Instant::now());
        Some(exec.clone())
    }

    /// 标记为「已发取消」并下发 `cancel` 帧。
    pub async fn cancel_exec(&self, device_code: &str, exec_id: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        // 先把发送端与状态取出来，再发帧：`MutexGuard` 跨 `await` 会自锁（这里是
        // 同一个 async 函数里的可变借用，编译器也会拦「边借 mut 边借 immut」）。
        let Some(exec) = inner.execs.get(exec_id) else {
            return Err("这条命令已经不在运行（可能已结束），无需取消".to_string());
        };
        if exec.finished.is_some() {
            return Err("这条命令已经结束".to_string());
        }
        if exec.cancel_sent {
            return Ok(());
        }
        let Some(sender) = inner
            .connections
            .get(device_code)
            .map(|connection| connection.tx.clone())
        else {
            return Err("终端代理已断开，无法下发取消（请以设备重启收尾）".to_string());
        };
        let frame = Frame::new("cancel", json!({ "execId": exec_id }));
        if sender.send(frame).await.is_err() {
            return Err("终端代理已断开，取消指令未下发".to_string());
        }
        if let Some(exec) = inner.execs.get_mut(exec_id) {
            exec.cancel_sent = true;
        }
        Ok(())
    }

    /// 读一条命令的实时快照（页面轮询用）。
    pub async fn snapshot(&self, exec_id: &str) -> Option<LiveExec> {
        self.inner.lock().await.execs.get(exec_id).cloned()
    }

    /// 这台设备上正在跑的命令（设备页状态用）。
    pub async fn running(&self, device_code: &str) -> Vec<LiveExec> {
        let inner = self.inner.lock().await;
        inner
            .execs
            .values()
            .filter(|exec| exec.device_code == device_code && exec.finished.is_none())
            .cloned()
            .collect()
    }

    /// 清掉结束很久的命令（内存只留最近 5 分钟，历史在数据库里）。
    pub async fn prune(&self) {
        let mut inner = self.inner.lock().await;
        inner.execs.retain(|_, exec| match exec.finished {
            Some(finished) => finished.elapsed() < FINISHED_TTL,
            None => true,
        });
    }
}

impl LiveExec {
    /// 拼成落库用的纯文本（stdout / stderr 交错，保持原顺序）。
    pub fn merged_output(&self, limit: usize) -> (String, bool) {
        let mut text = String::new();
        let mut cut = false;
        for chunk in &self.chunks {
            if text.len() + chunk.data.len() > limit {
                let keep = limit.saturating_sub(text.len());
                text.push_str(&truncate_on_char_boundary(&chunk.data, keep));
                cut = true;
                break;
            }
            text.push_str(&chunk.data);
        }
        (text, cut || self.truncated)
    }

    pub fn total_bytes(&self) -> i64 {
        self.bytes as i64
    }
}

/// 按字节截断但不要切断 UTF-8 字符（否则页面 / 数据库里会出现乱码方块）。
fn truncate_on_char_boundary(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(code: &str) -> AgentInfo {
        AgentInfo {
            device_code: code.to_string(),
            hostname: "backpack-246".to_string(),
            version: "0.1.0".to_string(),
            user: "root".to_string(),
            cwd: "/root".to_string(),
            shell: "/bin/sh".to_string(),
            connected_at: format_datetime(Utc::now()),
            since: Instant::now(),
        }
    }

    #[tokio::test]
    async fn exec_is_delivered_and_output_streams_back() {
        let hub = ShellHub::new();
        let (id, mut rx) = hub.register(info("RD-100")).await;
        assert!(hub.online("RD-100").await);

        hub.start_exec("e1", "RD-100", "uptime", None, 30, 4096)
            .await
            .expect("exec must be delivered");
        let frame = rx.recv().await.expect("exec frame");
        assert_eq!(frame.kind, "exec");
        assert_eq!(frame.payload["execId"], "e1");
        assert_eq!(frame.payload["command"], "uptime");

        hub.append_output("RD-100", "e1", 1, "stdout", "hello\n").await;
        hub.append_output("RD-100", "e1", 1, "stdout", "hello\n").await; // 重复帧
        hub.append_output("RD-100", "e1", 2, "stderr", "warn\n").await;

        let live = hub.snapshot("e1").await.expect("live exec");
        assert_eq!(live.chunks.len(), 2, "重复的 seq 必须丢掉");
        assert_eq!(live.merged_output(1024).0, "hello\nwarn\n");

        let finished = hub
            .finish_exec("e1", "succeeded", Some(0), None, Some(12))
            .await
            .expect("finish");
        assert_eq!(finished.status, "succeeded");
        assert_eq!(finished.exit_code, Some(0));
        assert!(hub.running("RD-100").await.is_empty());

        hub.unregister("RD-100", id).await;
        assert!(!hub.online("RD-100").await);
    }

    #[tokio::test]
    async fn output_after_finish_is_ignored() {
        let hub = ShellHub::new();
        let (_id, _rx) = hub.register(info("RD-100")).await;
        hub.start_exec("e1", "RD-100", "true", None, 30, 4096)
            .await
            .unwrap();
        hub.finish_exec("e1", "succeeded", Some(0), None, Some(1))
            .await;
        hub.append_output("RD-100", "e1", 1, "stdout", "late\n").await;
        assert!(hub.snapshot("e1").await.unwrap().chunks.is_empty());
    }

    #[tokio::test]
    async fn disconnect_reports_unfinished_execs() {
        let hub = ShellHub::new();
        let (id, _rx) = hub.register(info("RD-100")).await;
        hub.start_exec("e1", "RD-100", "sleep 30", None, 30, 4096)
            .await
            .unwrap();

        let interrupted = hub.unregister("RD-100", id).await;
        assert_eq!(interrupted, vec!["e1".to_string()]);
    }

    #[tokio::test]
    async fn replacing_a_connection_keeps_the_new_one() {
        let hub = ShellHub::new();
        let (old_id, _old_rx) = hub.register(info("RD-100")).await;
        let (new_id, _new_rx) = hub.register(info("RD-100")).await;

        // 旧连接断开不许把新连接清掉
        hub.unregister("RD-100", old_id).await;
        assert!(hub.online("RD-100").await);

        hub.unregister("RD-100", new_id).await;
        assert!(!hub.online("RD-100").await);
    }

    #[tokio::test]
    async fn exec_on_an_offline_device_is_refused() {
        let hub = ShellHub::new();
        let error = hub
            .start_exec("e1", "RD-404", "uptime", None, 30, 4096)
            .await
            .expect_err("offline device must be refused");
        assert!(error.contains("未在线"), "{error}");
    }

    #[tokio::test]
    async fn concurrent_exec_limit_applies() {
        let hub = ShellHub::new();
        let (_id, _rx) = hub.register(info("RD-100")).await;
        for n in 0..MAX_CONCURRENT_EXECS {
            hub.start_exec(&format!("e{n}"), "RD-100", "sleep 1", None, 30, 4096)
                .await
                .expect("within limit");
        }
        let error = hub
            .start_exec("e-x", "RD-100", "sleep 1", None, 30, 4096)
            .await
            .expect_err("over the limit");
        assert!(error.contains("已有"), "{error}");
    }

    #[tokio::test]
    async fn cancel_needs_a_live_exec_and_a_connection() {
        let hub = ShellHub::new();
        let (_id, _rx) = hub.register(info("RD-100")).await;
        assert!(hub.cancel_exec("RD-100", "nope").await.is_err());

        hub.start_exec("e1", "RD-100", "sleep 30", None, 30, 4096)
            .await
            .unwrap();
        hub.cancel_exec("RD-100", "e1").await.expect("cancel");
        // 幂等：重复点取消不再下发
        hub.cancel_exec("RD-100", "e1").await.expect("idempotent");
    }

    #[tokio::test]
    async fn huge_output_is_truncated_not_stored() {
        let hub = ShellHub::new();
        let (_id, _rx) = hub.register(info("RD-100")).await;
        hub.start_exec("e1", "RD-100", "yes", None, 30, 4096)
            .await
            .unwrap();
        let block = "x".repeat(64 * 1024);
        for seq in 1..=32u64 {
            hub.append_output("RD-100", "e1", seq, "stdout", &block).await;
        }
        let live = hub.snapshot("e1").await.unwrap();
        assert!(live.truncated, "超过内存上限要标记截断");
        assert!(live.total_bytes() as usize > MAX_BUFFERED_BYTES);
    }

    #[test]
    fn truncation_respects_utf8_boundaries() {
        let text = "命令输出";
        let cut = truncate_on_char_boundary(text, 4);
        assert_eq!(cut, "命");
    }
}
