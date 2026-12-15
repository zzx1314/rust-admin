//! 端到端：起一个假板端 Agent（HTTP + SSE），把「客户端代调」整条链路跑一遍：
//! `ai_point` 上报 → `ai_start` → 启停 Agent → 收 SSE → 按阈值去重回传 → 收尾。
//!
//! 夹具（假 Agent / 事件流 / 开窗指令 / 收消息）在 `support`，用例按行为分文件：
//! - `settle`：到点沉降 / grace 兜底；
//! - `camera`：`aiCameras` / `cams` / 每模型相机；
//! - `window`：`ai_point` → 开窗 → SSE 去重 → 收尾 / 热更新 / Agent 不可达；
//! - `evidence`：证据图（按类别 / 迟到 / 补发 / 老板端回退）；
//! - `cleanup`：`ai_cleanup` / `finish_plan` / `sweep` / `keep_evidence`；
//! - `leg`：航段窗口；
//! - `board_state`：板端状态机自愈（running 但进程没了 / config 回退 start）；
//! - `multi_model`：多模型并行 / 旧板端切片降级。

mod board_state;
mod camera;
mod cleanup;
mod evidence;
mod leg;
mod multi_model;
mod settle;
mod support;
mod window;
