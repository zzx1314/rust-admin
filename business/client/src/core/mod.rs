//! 基础设施：配置解析、设备 SN、TLS 信任、信号处理。
//!
//! 这些模块没有副作用耦合，既被二进制使用，也被集成测试（`tests/`）直接引用。

pub mod backpack;
pub mod config;
pub mod device_sn;
pub mod signal;
pub mod tls;
