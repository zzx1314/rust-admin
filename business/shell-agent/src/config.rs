//! 终端代理配置（全部来自环境变量，systemd unit 用 `EnvironmentFile` 读）。
//!
//! **默认不启用**：没有 `SHELL_AGENT_ENABLED=1` 就拒绝启动。远程终端等于这台机器
//! 的 root shell，不该因为「装了个二进制」就自动对外可用。

use anyhow::{bail, Context, Result};
use std::path::PathBuf;

pub const ENV_ENABLED: &str = "SHELL_AGENT_ENABLED";
pub const ENV_WS_URL: &str = "SHELL_AGENT_WS_URL";
pub const ENV_TOKEN: &str = "SHELL_AGENT_TOKEN";
pub const ENV_DEVICE_CODE: &str = "SHELL_AGENT_DEVICE_CODE";
pub const ENV_DEVICE_CODE_FILE: &str = "SHELL_AGENT_DEVICE_CODE_FILE";
pub const ENV_SHELL: &str = "SHELL_AGENT_SHELL";
pub const ENV_CWD: &str = "SHELL_AGENT_CWD";
pub const ENV_DEFAULT_TIMEOUT: &str = "SHELL_AGENT_DEFAULT_TIMEOUT";
pub const ENV_MAX_TIMEOUT: &str = "SHELL_AGENT_MAX_TIMEOUT";
pub const ENV_MAX_OUTPUT: &str = "SHELL_AGENT_MAX_OUTPUT";
pub const ENV_CA_FILE: &str = "SHELL_AGENT_CA_FILE";

/// 设备编号默认读这个文件（现场部署时写一行编号即可，不用改 unit）。
pub const DEFAULT_DEVICE_CODE_FILE: &str = "/etc/robodog/device-code";
/// 单条命令超时上限的硬顶（与中台 `MAX_TIMEOUT_SECS` 对齐）。
pub const HARD_MAX_TIMEOUT_SECS: u64 = 3600;
/// 默认输出上限 256 KiB。
pub const DEFAULT_MAX_OUTPUT: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub ws_url: String,
    pub token: String,
    pub device_code: String,
    pub shell: String,
    pub cwd: String,
    pub default_timeout_secs: u64,
    pub max_timeout_secs: u64,
    pub max_output_bytes: usize,
    pub ca_file: Option<PathBuf>,
}

impl Config {
    /// 是否显式启用（`--print-config` 与启动检查用）。
    pub fn enabled_flag() -> bool {
        matches!(
            std::env::var(ENV_ENABLED)
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes" | "on"
        )
    }

    pub fn from_env() -> Result<Self> {
        if !Self::enabled_flag() {
            bail!("未启用：请设置 {ENV_ENABLED}=1（默认关闭，避免装完就对外开放 root shell）");
        }

        let ws_url = required(ENV_WS_URL)?;
        if !ws_url.starts_with("ws://") && !ws_url.starts_with("wss://") {
            bail!("{ENV_WS_URL} 必须以 ws:// 或 wss:// 开头（当前：{ws_url}）");
        }

        let token = required(ENV_TOKEN)?;
        // 令牌会随每次握手发送；与中台 `[dog] shell_token` 必须一致。
        if token.len() < 16 {
            bail!("{ENV_TOKEN} 太短（至少 16 个字符，建议 openssl rand -hex 32 生成）");
        }

        let device_code = resolve_device_code()?;
        if !valid_device_code(&device_code) {
            bail!(
                "设备编号 {device_code:?} 不合法：只允许字母数字与 - _ .（且不超过 64 字节）"
            );
        }

        let shell = env_or(ENV_SHELL, "/bin/sh");
        let cwd = env_or(ENV_CWD, "/");
        let default_timeout_secs = parse_num(ENV_DEFAULT_TIMEOUT, 120)?
            .clamp(5, HARD_MAX_TIMEOUT_SECS);
        let max_timeout_secs = parse_num(ENV_MAX_TIMEOUT, HARD_MAX_TIMEOUT_SECS)?
            .clamp(default_timeout_secs, HARD_MAX_TIMEOUT_SECS);
        let max_output_bytes = parse_num(ENV_MAX_OUTPUT, DEFAULT_MAX_OUTPUT as u64)? as usize;
        let ca_file = std::env::var(ENV_CA_FILE)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);

        Ok(Self {
            ws_url,
            token,
            device_code,
            shell,
            cwd,
            default_timeout_secs,
            max_timeout_secs,
            max_output_bytes: max_output_bytes.max(4096),
            ca_file,
        })
    }

    /// 打码后的配置（`--print-config` / 日志用，不能把令牌写进日志）。
    pub fn describe(&self) -> Vec<(&'static str, String)> {
        vec![
            ("wsUrl", self.ws_url.clone()),
            ("deviceCode", self.device_code.clone()),
            ("token", mask(&self.token)),
            ("shell", self.shell.clone()),
            ("cwd", self.cwd.clone()),
            (
                "defaultTimeoutSecs",
                self.default_timeout_secs.to_string(),
            ),
            ("maxTimeoutSecs", self.max_timeout_secs.to_string()),
            ("maxOutputBytes", self.max_output_bytes.to_string()),
            (
                "caFile",
                self.ca_file
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "（未配置，走公共根证书）".to_string()),
            ),
        ]
    }
}

fn required(key: &str) -> Result<String> {
    match std::env::var(key) {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => bail!("缺少环境变量 {key}"),
    }
}

fn env_or(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn parse_num(key: &str, fallback: u64) -> Result<u64> {
    match std::env::var(key) {
        Ok(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<u64>()
            .with_context(|| format!("{key} 必须是正整数（当前 {value:?}）")),
        _ => Ok(fallback),
    }
}

/// 设备编号：环境变量优先，其次读 `SHELL_AGENT_DEVICE_CODE_FILE`（默认
/// `/etc/robodog/device-code`），最后退回主机名 —— **主机名只是兜底**，正式部署
/// 一定要写台账里的设备编号，否则中台认不出这是哪台设备。
fn resolve_device_code() -> Result<String> {
    if let Ok(value) = std::env::var(ENV_DEVICE_CODE) {
        let value = value.trim().to_string();
        if !value.is_empty() {
            return Ok(value);
        }
    }

    let path = std::env::var(ENV_DEVICE_CODE_FILE)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DEVICE_CODE_FILE));
    if let Ok(text) = std::fs::read_to_string(&path) {
        let value = text.trim().to_string();
        if !value.is_empty() {
            return Ok(value);
        }
    }

    let hostname = hostname();
    if hostname.is_empty() || hostname == "unknown" {
        bail!(
            "无法确定设备编号：设置 {ENV_DEVICE_CODE}（中台台账里的设备编号），\
             或把编号写进 {DEFAULT_DEVICE_CODE_FILE}"
        );
    }
    tracing::warn!(
        device = %hostname,
        "没有配置设备编号，退回主机名；请把中台台账的设备编号写进 {DEFAULT_DEVICE_CODE_FILE}"
    );
    Ok(hostname)
}

pub fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn valid_device_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

fn mask(token: &str) -> String {
    if token.len() <= 6 {
        return "***".to_string();
    }
    format!("{}***{}", &token[..3], &token[token.len() - 3..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_codes_are_whitelisted() {
        assert!(valid_device_code("TK-1202-28"));
        assert!(!valid_device_code(""));
        assert!(!valid_device_code(" TK-1"));
        assert!(!valid_device_code("TK/1"));
    }

    #[test]
    fn tokens_are_masked() {
        assert_eq!(mask("0123456789abcdef"), "012***def");
        assert_eq!(mask("short"), "***");
    }
}
