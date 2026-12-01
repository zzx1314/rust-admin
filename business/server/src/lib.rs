//! `robodog-ops-server` 的库入口。
//!
//! 二进制 `src/main.rs` 只负责装配进程（读配置 → 连库 → 迁移 → 播种 → 监听），
//! 业务逻辑全部在库里，这样：
//!
//! - 单元测试（`#[cfg(test)]`）继续跟被测代码同文件，编译器在 release 下剔除；
//! - 集成测试放在 `tests/`，像外部调用方一样通过 HTTP 路由验证接口契约。
//!
//! # 模块布局
//!
//! ```text
//! src/
//! ├── app.rs          路由装配 / AppState
//! ├── core/           基础设施：配置、数据库、错误、鉴权、缓存、TLS、ID、状态
//! ├── domain/         领域模型与纯计算：models、协议类型、坐标、路线几何、异常策略
//! ├── maps/           地图领域：本体目录名、建图回传
//! ├── device/         设备接入与任务运行时：WS 网关、下发、调度、Agent 隧道、中台对接
//! ├── media/          媒体：实时视频、WHEP、背包、对讲、照片、录像
//! ├── alert/          告警流与企业微信通知
//! ├── ai_patrol/      航点到点 AI 识别（窗口 / 证据 / Agent 调用）
//! ├── handlers/       HTTP 接口层（一个业务域一个子模块）
//! └── support/        通用工具：Excel、责任人导入、默认数据播种
//! ```

pub mod ai_patrol;
pub mod alert;
pub mod app;
pub mod core;
pub mod device;
pub mod domain;
pub mod handlers;
pub mod maps;
pub mod media;
pub mod support;
