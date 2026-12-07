//! 从配置里的 host 推导 control / bulkdata 两个连接地址。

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
