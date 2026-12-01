//! 基础设施层：配置、数据库、错误、鉴权、缓存、TLS、ID、运行状态。
//!
//! 这一层不含业务语义，只被上层（`domain` / `device` / `media` / `handlers`）依赖。

pub mod auth;
pub mod cache;
pub mod config;
pub mod db;
pub mod error;
pub mod ids;
pub mod status;
pub mod tls;
