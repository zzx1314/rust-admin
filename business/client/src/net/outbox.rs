//! 业务 WS 的**常驻发件箱**（跨连接存活）。
//!
//! 任务运行时（`RouteRunner`、5009 pump、航点 AI / 录像 / 播报 …）手里都拿着一份
//! `mpsc::Sender<WsMessage>`，而它们比一次 WebSocket 连接活得久：平台发版重启、4G
//! 抖动都会让连接断掉再原地重连（见 `main` 的重连循环）。
//!
//! 以前 channel 建在 `run_client` 里，跟着连接一起重建 —— 重连之后这些任务的上报**全都
//! 发进已经没人读的旧 channel**，`send()` 不报错、静默丢弃。2026-12-08 `TK-1208-35`
//! 现场就是这么挂的：17:26 平台发版 → 设备 WS 断开 → 客户端原地重连 → 后台 runner 照样
//! 把剩下 12 个航点跑完并返航，而平台 17:28 就因「超过 120s 未收到进度上报」判了异常，
//! 17:37 的「已完成」也发丢了，任务永远停在 25%。
//!
//! 所以 channel 在进程启动时建一次就**不再重建**，由本模块的常驻 writer 把消息写进
//! 「当前连接」的写半边：
//!
//! - 连接断开时 [`Outbox::clear`]，消息先进 [`PENDING_CAPACITY`] 的缓冲（**不是立刻丢**：
//!   一条 3 分钟的巡检很可能在断线期间就跑完了，那条「已完成」重连后必须补送到）；
//! - 重连上以后 [`Outbox::install`] 换上新写半边，缓冲里的消息按原顺序先补发。
//!
//! 对 197 处 `send(&out_tx, …)` 调用点完全透明。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use futures_util::SinkExt;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::Message;
use tracing::debug;
use tracing::warn;

use crate::net::wire::WsMessage;

/// 当前连接的写半边。
///
/// 故意用 trait object（而不是 `SplitSink<WebSocketStream<…>>`）：开一条连接就装箱一次，
/// 代价可以忽略，换来的是能在这个模块里用假 sink 测「重连换连接」的行为。
pub(crate) type BoxedSink = Box<dyn futures_util::Sink<Message, Error = Error> + Send + Unpin>;

/// 发件箱容量：与老实现一致（128 条）。满了就在这里阻塞调用方，说明平台收不动。
const OUTBOX_CAPACITY: usize = 128;

/// 断线期间最多攒这么多条（超出丢**最旧**的）。
///
/// 只可能是断线那一小段：心跳 / 进度（5s）/ AI 检出 / 任务终态。留 64 条足够装下
/// 一条巡检跑完的全过程，又不会在长时间断网（4G 失联几小时）时把内存堆爆。
const PENDING_CAPACITY: usize = 64;

/// 换连接的最长等待：写半边卡死（TCP 发送缓冲满、半开连接）时不能让主循环陪着等。
const INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

enum Control {
    /// 装上新连接的写半边；`ack` 回来之后调用方才能继续读连接（保证注册消息先发）
    Install(BoxedSink, oneshot::Sender<()>),
    /// 连接断了：不再写，消息进缓冲
    Clear,
}

/// 进程级发件箱：`sender()` 拿到的那一端在进程生命周期内**恒有效**。
#[derive(Clone)]
pub(crate) struct Outbox {
    tx: mpsc::Sender<WsMessage>,
    control: mpsc::Sender<Control>,
    dropped: Arc<AtomicU64>,
}

impl Outbox {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::channel::<WsMessage>(OUTBOX_CAPACITY);
        let (control, ctl_rx) = mpsc::channel::<Control>(8);
        let dropped = Arc::new(AtomicU64::new(0));
        tokio::spawn(writer(rx, ctl_rx, dropped.clone()));
        Self {
            tx,
            control,
            dropped,
        }
    }

    /// 上报用的那一端（恒定，**不要**跟着连接重建）。
    pub(crate) fn sender(&self) -> &mpsc::Sender<WsMessage> {
        &self.tx
    }

    /// 把新连接的写半边装上，并先补发断线期间攒下的消息。
    /// 返回时后续消息一定走这条连接（注册 / 心跳的先后顺序靠这个 await 保证）。
    pub(crate) async fn install(&self, sink: BoxedSink) {
        let (ack, done) = oneshot::channel();
        if self
            .control
            .send(Control::Install(sink, ack))
            .await
            .is_err()
        {
            warn!("发件箱写循环已退出，本次连接的上报不会送达");
            return;
        }
        let r = tokio::time::timeout(INSTALL_TIMEOUT, done).await;
        if r.is_err() {
            // 上一条连接半死（写卡住）时可能超时：消息仍会在写循环缓过来之后送达，
            // 这里只是不陪它等（主循环要继续读 `register` 的回执）。
            warn!(
                "切换发送连接超时（>{}s），继续读业务消息",
                INSTALL_TIMEOUT.as_secs()
            );
        }
    }

    /// 连接断开：后续消息进缓冲，等重连 `install` 之后补发（不阻塞调用方）。
    pub(crate) fn clear(&self) {
        let _ = self.control.try_send(Control::Clear);
    }

    /// 取走并清零「断了之后丢了多少条」（缓冲溢出才会丢）。
    ///
    /// 重连成功时报一行：现场排查「平台为什么没收到」要能一眼看到断线丢了东西。
    pub(crate) fn take_dropped(&self) -> u64 {
        self.dropped.swap(0, Ordering::Relaxed)
    }
}

/// 单写循环：所有发送集中在一处，避免并发写锁（与老实现同一条口径）。
async fn writer(
    mut rx: mpsc::Receiver<WsMessage>,
    mut control: mpsc::Receiver<Control>,
    dropped: Arc<AtomicU64>,
) {
    let mut sink: Option<BoxedSink> = None;
    // 断线期间攒下的消息（按发送顺序补发：进度 / 终态的顺序不能乱）
    let mut pending: VecDeque<WsMessage> = VecDeque::new();
    loop {
        tokio::select! {
            maybe = rx.recv() => {
                let Some(msg) = maybe else { return };
                match sink.as_mut() {
                    Some(current) => {
                        if write(current, &msg).await.is_err() {
                            // 写半边坏了：这条连同后面的都先攒着，等主循环重连后补发
                            sink = None;
                            pending.push_back(msg);
                            trim(&mut pending, &dropped);
                        }
                    }
                    None => {
                        pending.push_back(msg);
                        trim(&mut pending, &dropped);
                    }
                }
            }
            ctl = control.recv() => {
                    match ctl {
                    Some(Control::Install(new_sink, ack)) => {
                        sink = Some(new_sink);
                        // 先补发断线的这一段（`send` 失败就退回去，等下一次 install）
                        while let Some(msg) = pending.front() {
                            let Some(current) = sink.as_mut() else { break };
                            if write(current, msg).await.is_err() {
                                sink = None;
                                break;
                            }
                            pending.pop_front();
                        }
                        if !pending.is_empty() {
                            debug!("重连后仍有 {} 条上报没补发（等下一次连接）", pending.len());
                        }
                        let _ = ack.send(());
                    }
                    Some(Control::Clear) => sink = None,
                    None => return,
                }
            }
        }
    }
}

async fn write(sink: &mut BoxedSink, msg: &WsMessage) -> Result<(), Error> {
    let text = serde_json::to_string(msg).unwrap_or_default();
    sink.send(Message::Text(text)).await
}

/// 缓冲只保留最近的 [`PENDING_CAPACITY`] 条（丢最旧的，最新的「已完成」必须留住）。
fn trim(pending: &mut VecDeque<WsMessage>, dropped: &Arc<AtomicU64>) {
    while pending.len() > PENDING_CAPACITY {
        pending.pop_front();
        let total = dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if total == 1 || total.is_multiple_of(100) {
            debug!("业务连接长时间未恢复，已丢弃最旧的 {total} 条上报");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BoxedSink;
    use super::Outbox;
    use super::PENDING_CAPACITY;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Error;
    use tokio_tungstenite::tungstenite::Message;

    use crate::net::wire::WsMessage;

    /// 假写半边：把收到的文本塞进一个共享向量，测试里直接断言。
    struct MockSink(Arc<Mutex<Vec<String>>>);

    impl futures_util::Sink<Message> for MockSink {
        type Error = Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Error> {
            match item {
                Message::Text(text) => {
                    self.0.lock().expect("锁").push(text);
                    Ok(())
                }
                _ => Err(Error::ConnectionClosed),
            }
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    fn mock_sink() -> (BoxedSink, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (Box::new(MockSink(seen.clone())), seen)
    }

    fn msg(kind: &str) -> WsMessage {
        WsMessage {
            msg_type: kind.to_string(),
            ts: "2026-12-08 17:26:00".to_string(),
            payload: serde_json::json!({ "taskCode": "TK-1208-35" }),
        }
    }

    async fn settle() {
        // 写循环是另一个任务：给它一点时间把消息搬过去
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    /// 断线期间的上报必须**立刻返回**（不能把任务运行时堵住），并且不能丢：
    /// 一条 3 分钟的巡检很可能就在这段断线里跑完，那条「已完成」重连后要补送。
    #[tokio::test]
    async fn messages_between_connections_are_buffered_and_delivered() {
        let outbox = Outbox::new();
        let tx = outbox.sender().clone();
        for _ in 0..3 {
            tokio::time::timeout(Duration::from_millis(200), tx.send(msg("task_progress")))
                .await
                .expect("没有连接时也不能阻塞任务运行时")
                .expect("channel 恒有效");
        }
        let (sink, seen) = mock_sink();
        outbox.install(sink).await;
        settle().await;
        assert_eq!(
            seen.lock().expect("锁").len(),
            3,
            "断线期间攒下的上报要在重连后按序补发"
        );
    }

    /// **本模块存在的理由**：重连换连接之后，老句柄发出的上报必须落到新连接上。
    #[tokio::test]
    async fn a_stale_sender_still_reaches_the_new_connection() {
        let outbox = Outbox::new();
        // 任务运行时在「第一次连接」时就拿到了这一端，之后再也不换
        let stale = outbox.sender().clone();
        let (first, first_seen) = mock_sink();
        outbox.install(first).await;
        stale.send(msg("heartbeat")).await.expect("发送");
        settle().await;
        assert_eq!(first_seen.lock().expect("锁").len(), 1);

        // 平台发版重启：连接断开 → 后台任务照常上报 → 重连换新连接
        outbox.clear();
        settle().await;
        stale.send(msg("task_progress")).await.expect("发送");
        settle().await;

        let (second, second_seen) = mock_sink();
        outbox.install(second).await;
        stale.send(msg("task_progress")).await.expect("发送");
        settle().await;
        assert_eq!(
            first_seen.lock().expect("锁").len(),
            1,
            "旧连接不该再收到东西"
        );
        assert_eq!(
            second_seen.lock().expect("锁").len(),
            2,
            "断线那条 + 重连后那条都要到新连接（老句柄不失效）"
        );
    }

    /// 长时间断网：只留最近的，最新的终态必须留住，溢出计数要能查到
    #[tokio::test]
    async fn overflow_keeps_the_newest_and_counts_the_drops() {
        let outbox = Outbox::new();
        let tx = outbox.sender().clone();
        let total = PENDING_CAPACITY + 5;
        for i in 0..total {
            let mut item = msg("task_progress");
            item.payload = serde_json::json!({ "n": i });
            tx.send(item).await.expect("发送");
        }
        // 先让写循环把这些消息都收进缓冲（此时还没有连接）
        settle().await;
        let (sink, seen) = mock_sink();
        outbox.install(sink).await;
        settle().await;

        let seen = seen.lock().expect("锁");
        assert_eq!(seen.len(), PENDING_CAPACITY, "缓冲上限");
        assert_eq!(outbox.take_dropped(), 5, "丢了几条要能查到");
        let last: serde_json::Value =
            serde_json::from_str(seen.last().expect("非空")).expect("JSON");
        assert_eq!(last["payload"]["n"], total - 1, "最新的那条必须留住");
    }
}
