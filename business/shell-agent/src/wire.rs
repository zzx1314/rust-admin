//! 连接上的消息信封（与中台 `shell::hub::Frame` 同形状）。
//!
//! 保持与反向控制信道一致：`{"type": "...", "ts": "...", "payload": {...}}`，
//! 现场排查时可以用同一套 websocat / 日志工具看两条链路。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
            ts: String::new(),
            payload,
        }
    }

    pub fn hello(
        device_code: &str,
        hostname: &str,
        version: &str,
        user: &str,
        cwd: &str,
        shell: &str,
    ) -> Self {
        Self::new(
            "hello",
            json!({
                "deviceCode": device_code,
                "hostname": hostname,
                "version": version,
                "user": user,
                "cwd": cwd,
                "shell": shell,
            }),
        )
    }

    pub fn output(exec_id: &str, seq: u64, stream: &str, data: &str) -> Self {
        Self::new(
            "output",
            json!({ "execId": exec_id, "seq": seq, "stream": stream, "data": data }),
        )
    }

    pub fn result(
        exec_id: &str,
        status: &str,
        exit_code: Option<i32>,
        duration_ms: i64,
        bytes: usize,
        truncated: bool,
        error: Option<&str>,
    ) -> Self {
        Self::new(
            "result",
            json!({
                "execId": exec_id,
                "status": status,
                "exitCode": exit_code,
                "durationMs": duration_ms,
                "bytes": bytes,
                "truncated": truncated,
                "error": error,
            }),
        )
    }

    pub fn text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}
