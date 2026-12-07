//! 中台远程终端代理（独立进程）。
//!
//! ```text
//!   本进程（/opt/robodog/shell-agent，独立 systemd unit）
//!        ──dial(出站 ws)──▶ 中台 GET /api/dogDevice/shell/ws
//!        ◀── exec / cancel ───────────────┘
//!        ──── output / result / pong ─────▶
//! ```
//!
//! **刻意不做进 `robodog-device-client`**：客户端是巡检主链路，升级 / 重启 /
//! 崩溃都会让它重连；而远程终端正是「客户端起不来、机器上什么都连不上」时的
//! 排障手段。两者是独立的 unit、独立的二进制、独立的连接，互不影响。
//!
//! 启动前提（缺一样都拒绝启动）：
//! - `SHELL_AGENT_ENABLED=1`（默认关闭，避免装完就对外开放 root shell）
//! - `SHELL_AGENT_WS_URL` + `SHELL_AGENT_TOKEN`
//! - 设备编号：`SHELL_AGENT_DEVICE_CODE` 或 `/etc/robodog/device-code`
//!
//! 现场部署与 unit 写法见同目录 `README.md`。

mod config;
mod exec;
mod tls;
mod wire;

use config::Config;
use exec::ExecSpec;
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use wire::Frame;

/// 与服务端一致的令牌请求头。
const TOKEN_HEADER: &str = "x-service-token";
/// 重连退避
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// 服务端 execId 最长多少（防止恶意帧把内存撑爆）
const MAX_EXEC_ID_LEN: usize = 128;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    if std::env::args().any(|arg| arg == "--print-config") {
        print_config();
        return Ok(());
    }

    let config = Config::from_env()?;
    info!(
        device = %config.device_code,
        url = %config.ws_url,
        "终端代理启动（独立进程，重启设备客户端不受影响）"
    );
    for (key, value) in config.describe() {
        info!(config = key, value = %value);
    }

    info!(url = %connect_url(&config.ws_url), "终端代理连接地址");
    let connector = tls::build(config.ca_file.as_deref()).map_err(anyhow::Error::msg)?;
    let mut backoff = MIN_BACKOFF;
    loop {
        match connect_once(&config, connector.clone()).await {
            Ok(()) => {
                info!("与中台断开，{}s 后重连", MIN_BACKOFF.as_secs());
                backoff = MIN_BACKOFF;
            }
            Err(error) => {
                warn!(
                    "连接中台失败（{}），{}s 后重试：{error}",
                    config.ws_url,
                    backoff.as_secs()
                );
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
        tokio::time::sleep(backoff).await;
    }
}

/// 建立一次连接并跑到断开为止。`Ok(())` 表示连上过（用于重置退避）。
async fn connect_once(config: &Config, connector: Option<Connector>) -> Result<(), String> {
    let mut request = connect_url(&config.ws_url)
        .as_str()
        .into_client_request()
        .map_err(|error| format!("WS 地址不合法：{error}"))?;
    request.headers_mut().insert(
        TOKEN_HEADER,
        HeaderValue::from_str(&config.token).map_err(|error| format!("令牌非法：{error}"))?,
    );

    let (socket, _response) = tokio_tungstenite::connect_async_tls_with_config(
        request, None, false, connector,
    )
    .await
    .map_err(|error| error.to_string())?;
    let (mut sink, mut stream) = socket.split();

    let hello = Frame::hello(
        &config.device_code,
        &config::hostname(),
        env!("CARGO_PKG_VERSION"),
        &whoami(),
        &std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| config.cwd.clone()),
        &config.shell,
    );
    sink.send(Message::Text(hello.text()))
        .await
        .map_err(|error| format!("发送 hello 失败：{error}"))?;
    info!("已连上中台：{}（设备 {}）", config.ws_url, config.device_code);

    // 输出帧统一从这条队列出，避免多个执行任务同时写 sink
    let (tx, mut rx) = mpsc::channel::<Frame>(128);
    // 正在跑的命令 → 取消信号
    let cancels: std::sync::Arc<Mutex<HashMap<String, oneshot::Sender<()>>>> =
        std::sync::Arc::new(Mutex::new(HashMap::new()));

    loop {
        tokio::select! {
            frame = rx.recv() => {
                let Some(frame) = frame else { break };
                if sink.send(Message::Text(frame.text())).await.is_err() {
                    break;
                }
            }
            incoming = stream.next() => {
                let Some(message) = incoming else { break };
                let text = match message {
                    Ok(Message::Text(text)) => text,
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(_) => continue,
                };
                let frame: Frame = match serde_json::from_str(text.as_str()) {
                    Ok(frame) => frame,
                    Err(error) => {
                        warn!("收到无法解析的消息：{error}");
                        continue;
                    }
                };
                match frame.kind.as_str() {
                    "exec" => spawn_exec(config, frame, &tx, &cancels).await,
                    "cancel" => {
                        let exec_id = frame.payload["execId"].as_str().unwrap_or_default();
                        let sender = cancels.lock().await.remove(exec_id);
                        if let Some(sender) = sender {
                            let _ = sender.send(());
                            info!(exec = %exec_id, "收到取消指令");
                        }
                    }
                    "ping" => {
                        let _ = tx.send(Frame::new("pong", serde_json::json!({}))).await;
                    }
                    "error" => {
                        warn!(
                            message = frame.payload["message"].as_str().unwrap_or_default(),
                            "中台拒绝了这条连接"
                        );
                    }
                    other => warn!(kind = other, "收到未处理的消息类型"),
                }
            }
        }
    }

    // 连接断了：把所有还在跑的命令杀掉（客户端已经拿不到输出了）
    cancels.lock().await.clear();
    Ok(())
}

async fn spawn_exec(
    config: &Config,
    frame: Frame,
    tx: &mpsc::Sender<Frame>,
    cancels: &std::sync::Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
) {
    let exec_id = frame.payload["execId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if exec_id.is_empty() || exec_id.len() > MAX_EXEC_ID_LEN {
        warn!("收到缺少 execId（或过长）的执行请求，忽略");
        return;
    }
    let command = frame.payload["command"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if command.trim().is_empty() {
        let _ = tx
            .send(Frame::result(
                &exec_id,
                "failed",
                None,
                0,
                0,
                false,
                Some("命令为空"),
            ))
            .await;
        return;
    }

    let cwd = frame.payload["cwd"]
        .as_str()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let configured = config.cwd.trim();
            (!configured.is_empty() && configured != "/").then(|| configured.to_string())
        });
    let timeout_secs = frame.payload["timeoutSecs"]
        .as_u64()
        .unwrap_or(config.default_timeout_secs)
        .clamp(5, config.max_timeout_secs);
    let max_output_bytes = frame.payload["maxBytes"]
        .as_u64()
        .map(|value| value as usize)
        .unwrap_or(config.max_output_bytes)
        .min(config.max_output_bytes)
        .max(4096);

    info!(
        exec = %exec_id,
        timeout = timeout_secs,
        "开始执行命令：{}",
        truncate_for_log(&command, 200)
    );

    let (cancel_tx, cancel_rx) = oneshot::channel();
    cancels.lock().await.insert(exec_id.clone(), cancel_tx);

    let spec = ExecSpec {
        exec_id: exec_id.clone(),
        command,
        cwd,
        shell: config.shell.clone(),
        timeout_secs,
        max_output_bytes,
    };
    let tx = tx.clone();
    let cancels = cancels.clone();
    tokio::spawn(async move {
        let outcome = exec::run(spec, tx.clone(), cancel_rx).await;
        let _ = tx
            .send(Frame::result(
                &exec_id,
                outcome.status,
                outcome.exit_code,
                outcome.duration_ms,
                outcome.bytes,
                outcome.truncated,
                outcome.error.as_deref(),
            ))
            .await;
        cancels.lock().await.remove(&exec_id);
        info!(
            exec = %exec_id,
            status = outcome.status,
            exit = ?outcome.exit_code,
            ms = outcome.duration_ms,
            bytes = outcome.bytes,
            "命令结束"
        );
    });
}

/// 中台地址 → WS 端点。
///
/// 配置里写**中台根地址**（`ws://39.107.55.13:3007`，与业务平台
/// `ROBODOG_ZENTAI_WS_URL` 同一个口径）时自动补上端点路径；已经带了路径
/// （现场用 websocat 手连、或中台挂在反代子路径下）就原样使用。
fn connect_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    if without_scheme.contains('/') {
        trimmed.to_string()
    } else {
        format!("{trimmed}/api/dogDevice/shell/ws")
    }
}

fn whoami() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn truncate_for_log(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect::<String>() + "…"
}

/// `--print-config`：给现场部署 / 排障用，令牌打码。
fn print_config() {
    println!("enabled = {}", Config::enabled_flag());
    for key in [
        config::ENV_WS_URL,
        config::ENV_DEVICE_CODE,
        config::ENV_DEVICE_CODE_FILE,
        config::ENV_SHELL,
        config::ENV_CWD,
        config::ENV_DEFAULT_TIMEOUT,
        config::ENV_MAX_TIMEOUT,
        config::ENV_MAX_OUTPUT,
        config::ENV_CA_FILE,
    ] {
        println!(
            "{key} = {}",
            std::env::var(key).unwrap_or_else(|_| "（未设置）".to_string())
        );
    }
    let token = std::env::var(config::ENV_TOKEN).unwrap_or_default();
    let masked = if token.len() <= 6 {
        "***".to_string()
    } else {
        format!("{}***{}", &token[..3], &token[token.len() - 3..])
    };
    println!("{} = {masked}", config::ENV_TOKEN);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls_get_the_shell_path() {
        assert_eq!(
            connect_url("ws://39.107.55.13:3007"),
            "ws://39.107.55.13:3007/api/dogDevice/shell/ws"
        );
        assert_eq!(
            connect_url("wss://example.com/"),
            "wss://example.com/api/dogDevice/shell/ws"
        );
        // 已经带了路径：原样用（反代子路径 / 手连）
        assert_eq!(
            connect_url("wss://example.com/zentai/api/dogDevice/shell/ws"),
            "wss://example.com/zentai/api/dogDevice/shell/ws"
        );
    }

    #[test]
    fn long_commands_are_truncated_in_logs() {
        let text = "x".repeat(300);
        let cut = truncate_for_log(&text, 200);
        assert_eq!(cut.chars().count(), 201, "200 个字符 + 省略号");
    }
}
