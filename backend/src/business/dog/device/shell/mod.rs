//! 远程终端（独立 shell 代理）—— 中台侧。
//!
//! 这是一个**与设备客户端无关**的通道：
//!
//! ```text
//!   现场：/opt/robodog/shell-agent（独立 systemd 服务）
//!        ──dial(出站 ws)──▶ 中台 GET /api/dogDevice/shell/ws
//!        ◀── exec / cancel ──────────────┘
//!        ──── output / result ───────────▶
//! ```
//!
//! 为什么不做进 `robodog-device-client`：客户端是巡检主链路，重启 / 升级 / 崩溃
//! 都会让它重连；而远程终端正是**客户端本身出问题**时要用的排障手段。做成独立
//! 进程 + 独立 unit 之后，`systemctl restart robodog-device-client` 不会把终端一起断掉
//! （现场 unit 名以 `systemctl list-units | grep robodog` 为准，老机器上可能叫
//! `robodog-client`）。
//!
//! 三层：
//! - [`hub`]：进程内的连接注册表与实时输出缓冲（按设备编号路由）；
//! - [`store`]：`dog_shell_exec` 台账（谁在什么时候跑了什么、退出码、截断输出）；
//! - [`handlers`]：WS 拨入端点 + 设备页用的 HTTP 接口。
//!
//! 安全边界：
//! 1. **默认不启用**：中台没配 `APP_DOG__SHELL_TOKEN` 时端点直接拒绝，表也不用建；
//! 2. 令牌是共享服务令牌（与反向控制信道同一套 `x-service-token` 约定），只走
//!    出站连接，中台不需要能连到现场；
//! 3. 默认只允许管理员（`[dog] shell_admin_only`，可在配置里放开给设备分管用户）；
//! 4. 每条命令都落 `dog_shell_exec`（操作人 / 设备 / 命令 / 退出码 / 输出截断）。
//! 5. 输出截断口径统一：下发上限 `[dog] shell_max_output_bytes`（默认
//!    [`DEFAULT_MAX_OUTPUT_BYTES`]）就是历史落库上限（见 [`ShellApi::history_output_limit`]）。

pub mod domain;
pub mod handlers;
pub mod hub;
pub mod store;

pub use hub::{AgentInfo, Chunk, Frame, ShellHub};

use sea_orm::DatabaseConnection;
use std::sync::Arc;

/// 单条命令的超时上限（再长就该用「分批跑 / nohup」而不是占着终端）。
pub const MAX_TIMEOUT_SECS: u64 = 3600;
/// 下发 / 落库的输出上限默认值（`[dog] shell_max_output_bytes`）。
/// 代理按这个上限回传，历史台账也按同一个上限落库（口径一致）。
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// 中台的终端配置与运行时（放在 `AppState` 里）。
#[derive(Clone)]
pub struct ShellApi {
    pub hub: ShellHub,
    pub store: store::ShellStore,
    /// 共享服务令牌；`None` = 未启用。
    pub token: Option<String>,
    /// 是否只允许管理员（默认 true）。
    pub admin_only: bool,
    /// 允许的最长超时（`[dog] shell_timeout_secs`，默认 [`MAX_TIMEOUT_SECS`]）。
    pub max_timeout_secs: u64,
    /// 下发给代理的输出上限（`[dog] shell_max_output_bytes`）。
    pub max_output_bytes: usize,
}

impl ShellApi {
    /// 构造运行时；令牌与开关由 `App::build_state` 按配置填入。
    pub fn new(conn: Arc<DatabaseConnection>) -> Self {
        Self {
            hub: ShellHub::new(),
            store: store::ShellStore::new(conn),
            token: None,
            admin_only: true,
            max_timeout_secs: MAX_TIMEOUT_SECS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    /// 历史台账（`dog_shell_exec.output_text`）的落库上限：
    /// 与下发给代理的输出上限同一个值（代理最多也就回这么多），
    /// 再被实时缓冲上限 [`hub::MAX_BUFFERED_BYTES`] 夹住。
    /// ⚠️ 别在这里单独写死一个更小的数（比如 64 KiB），否则页面回放比
    /// 实时输出少一截，用户会以为「日志丢了」。
    pub fn history_output_limit(&self) -> usize {
        self.max_output_bytes
            .clamp(4096, hub::MAX_BUFFERED_BYTES)
    }

    /// 中台是否启用了远程终端（令牌是唯一开关）。
    pub fn enabled(&self) -> bool {
        self.token
            .as_deref()
            .map(str::trim)
            .is_some_and(|token| !token.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_limit_follows_the_configured_output_limit() {
        // 口径：历史落库上限 = 下发输出上限（默认 256 KiB），不能自己写死 64 KiB
        let conn = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        let mut api = ShellApi::new(Arc::new(conn));
        assert_eq!(api.max_output_bytes, DEFAULT_MAX_OUTPUT_BYTES);
        assert_eq!(api.history_output_limit(), DEFAULT_MAX_OUTPUT_BYTES);
        // 配置调大/调小都跟着走，但夹在 [4 KiB, 实时缓冲上限]
        api.max_output_bytes = 512 * 1024;
        assert_eq!(api.history_output_limit(), 512 * 1024);
        api.max_output_bytes = 8 * 1024 * 1024;
        assert_eq!(api.history_output_limit(), hub::MAX_BUFFERED_BYTES);
        api.max_output_bytes = 0;
        assert_eq!(api.history_output_limit(), 4096);
    }
}
