//! 板端背包服务（`backpack-agent`）健康探针：读板端 `GET /api/cameras`，随心跳
//! `backpackOk` / `backpackError` 上报平台。
//!
//! 为什么由客户端报：背包 Agent 与设备客户端跑在同一块板子上（现场 `.246`），
//! 业务平台在公网够不到它；而计划的航点 / 航段动作（AI 识别 / 拍照 / 录像 /
//! 语音播报 / 红外测温 / 灯光）全由客户端本地调 `127.0.0.1:8000` 的 Agent。
//! Agent 挂了 / 没起来时巡检本身还能走完，但那些动作一个都执行不了。
//!
//! 平台侧的用法：下发计划前看这份心跳快照（`devices.backpack_ok` / `backpack_at`），
//! 计划含依赖 Agent 的动作且背包异常时当场拦下并给原因（见业务平台
//! `device::dispatch::backpack_block_reason`），不让现场看到「跑了但什么都没做」。
//!
//! 三条约定（改这块先看）：
//!
//! 1. **探测用 `/api/cameras`**：只回静态配置（毫秒级），与 `agent_relay` 的
//!    `agent_hello` / 平台 `media::backpack` 判「Agent 可达」同一个探针；
//!    `/api/temp` 会跑一次传感器子进程（最长 8s），不能拿来做 30s 心跳级探活。
//! 2. **只报事实、不拦住任务**：探不到就报 `ok=false` + 原因，由平台按计划是否
//!    需要 Agent 决定拦不拦；不在这里阻塞任务或重试。
//! 3. **读不到不影响心跳**：探针独立后台任务，HTTP 超时 3s；探测未完成时心跳不带
//!    这两个字段（平台当「不知道」，保持升级前行为）。

use reqwest::Client;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::debug;

/// 单次探测超时：Agent 与客户端同机，3s 足够。
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// 轮询间隔：心跳 10s，30s 一次足够（平台快照有效期 5 分钟），也不会和板端任务抢资源。
const PROBE_INTERVAL: Duration = Duration::from_secs(30);

/// 一次探测的结果
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackpackHealth {
    /// true = Agent HTTP 正常响应；false = 连不上 / 返回非 2xx / 非法 JSON
    pub ok: bool,
    /// 异常原因（`ok = false` 时有值，给平台错误文案用）
    pub error: Option<String>,
}

impl BackpackHealth {
    pub fn healthy() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(error.into()),
        }
    }
}

/// 板端背包服务探针：后台轮询 + 读当前值
pub struct BackpackProbe {
    agent: String,
    client: Client,
    /// 最近一次探测结果；`None` = 还没探过 / 探测进行中（心跳不带字段）
    health: Mutex<Option<BackpackHealth>>,
}

impl BackpackProbe {
    pub fn new(agent: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            agent: agent.into().trim().trim_end_matches('/').to_string(),
            client: Client::builder()
                .timeout(PROBE_TIMEOUT)
                .build()
                .unwrap_or_else(|_| Client::new()),
            health: Mutex::new(None),
        })
    }

    /// 起后台轮询任务（首次立即查一次，之后每 [`PROBE_INTERVAL`] 一次）
    pub fn spawn(self: &Arc<Self>) {
        let probe = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let health = probe.probe().await;
                if let Ok(mut slot) = probe.health.lock() {
                    *slot = Some(health);
                }
                tokio::time::sleep(PROBE_INTERVAL).await;
            }
        });
    }

    /// 当前健康快照；还没探过时为 `None`
    pub fn health(&self) -> Option<BackpackHealth> {
        self.health.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// 探一次板端 Agent：`GET /api/cameras` 2xx + 合法 JSON 才算正常
    pub async fn probe(&self) -> BackpackHealth {
        let url = format!("{}/api/cameras", self.agent);
        match self.client.get(&url).send().await {
            Ok(response) if response.status().is_success() => match response.json().await {
                Ok(serde_json::Value::Object(_)) => BackpackHealth::healthy(),
                Ok(_) => BackpackHealth::failed("响应不是 JSON 对象"),
                Err(error) => {
                    debug!("板端 /api/cameras 响应不是合法 JSON: {error}");
                    BackpackHealth::failed(format!("响应不是合法 JSON: {error}"))
                }
            },
            Ok(response) => BackpackHealth::failed(format!("HTTP {}", response.status().as_u16())),
            Err(error) => {
                debug!("板端 Agent 不可达（背包服务健康暂不上报）: {error}");
                BackpackHealth::failed(format!("请求失败: {error}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn healthy_agent_reports_ok() {
        let app = Router::new().route("/api/cameras", get(|| async { r#"{"cameras":{}}"# }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let probe = BackpackProbe::new(format!("http://{addr}"));
        let health = probe.probe().await;
        assert!(health.ok, "{health:?}");
        assert_eq!(health.error, None);
    }

    #[tokio::test]
    async fn unreachable_agent_reports_error() {
        // 127.0.0.1:1 一定连不上：平台侧据此拦「需要背包服务」的计划
        let probe = BackpackProbe::new("http://127.0.0.1:1");
        let health = probe.probe().await;
        assert!(!health.ok);
        assert!(health.error.unwrap_or_default().contains("请求失败"));
    }

    #[tokio::test]
    async fn non_success_status_reports_error() {
        let app = Router::new().route(
            "/api/cameras",
            get(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let probe = BackpackProbe::new(format!("http://{addr}"));
        let health = probe.probe().await;
        assert!(!health.ok);
        assert_eq!(health.error.as_deref(), Some("HTTP 500"));
    }
}
