//! 远程终端的请求 / 参数类型。
//!
//! 字段名与前端一致（camelCase）；`command` 是**原样交给现场 `/bin/sh -lc`** 的
//! 字符串，中台不解析、不改写 —— 所以长度上限与「不能为空」是唯一的输入校验，
//! 真正执行什么由设备上登录的那台机器决定（与直接 ssh 上去等价）。

use serde::Deserialize;

/// 一条命令的默认超时（秒）：调试用命令通常几秒，留 2 分钟给 `journalctl` 之类。
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// 单条命令的最短超时：再短连 shell 启动都不够。
pub const MIN_TIMEOUT_SECS: u64 = 5;
/// 命令字符串上限（防止误贴一整段脚本把帧撑爆）。
pub const MAX_COMMAND_LEN: usize = 4096;
/// 设备编号允许的字符（与业务平台编号口径一致）。
pub const MAX_DEVICE_CODE_LEN: usize = 64;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellExecRequest {
    pub command: String,
    /// 工作目录，缺省用代理配置的 `SHELL_AGENT_CWD`。
    #[serde(default)]
    pub cwd: Option<String>,
    /// 超时秒数，服务端按 `[dog] shell_timeout_secs` 夹紧。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct ShellWsQuery {
    /// 代理也可以在 `hello` 帧里带设备编号；query 只是便于现场排查时手连。
    #[serde(default, rename = "deviceCode")]
    pub device_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ExecPath {
    pub id: i64,
    pub exec_id: String,
}

#[derive(Debug, Deserialize)]
pub struct OutputQuery {
    /// 只返回序号大于它的输出段（增量轮询）。
    #[serde(default, rename = "afterSeq")]
    pub after_seq: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct RecentQuery {
    #[serde(default)]
    pub limit: Option<u32>,
}

/// 设备编号合法性：只认字母数字与 `-` `_` `.`。
///
/// 这个值会出现在日志、数据库与连接路由里，也决定代理能不能认领别人的命令，
/// 所以握手时就按白名单卡死（不做 trim，防止「 RD-1」这种隐形前缀）。
pub fn valid_device_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_DEVICE_CODE_LEN
        && code
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_codes_are_whitelisted() {
        assert!(valid_device_code("RD-1202-28"));
        assert!(valid_device_code("backpack_246.v2"));
        assert!(!valid_device_code(""));
        assert!(!valid_device_code(" RD-1"));
        assert!(!valid_device_code("RD-1\n"));
        assert!(!valid_device_code("RD/1"));
        assert!(!valid_device_code(&"x".repeat(65)));
    }
}
