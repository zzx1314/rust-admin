//! robodog-device-client
//!
//! 四足机器人（设备端）运行时：把业务服务下发的任务，翻译成智航 Pro 本体协议并执行。
//!
//! ```text
//!   业务服务 (robodog-ops-server)                 机器人本体 (智航 Pro)
//!   ws://server:3100/ws/device                   ws://192.168.168.100:10010/control
//!        │  task_dispatch / task_control              │  5000 建图/导航、5014 返充
//!        │  ← task_progress / event / heartbeat        │  5009 状态、4001 保存结果、4013 地图列表
//!        ▼                                             ▼
//!   ┌───────────────────────────────────────────────────────┐
//!   │  设备客户端：任务编排（建图 / 航线 / 回充）+ 进度回传   │
//!   └───────────────────────────────────────────────────────┘
//! ```
//!
//! # 模块划分
//!
//! `main.rs` 只做进程装配（配置 → 日志 → 连本体 → 连业务），其余按职责分目录：
//!
//! | 目录 / 文件 | 职责 |
//! |------|------|
//! | `core/`（库） | 配置解析、设备 SN、TLS 信任、信号处理（见 `lib.rs`） |
//! | [`handlers`] | 下行消息分发（`handle_server_message`）+ `task` / `control` / `command` 三个业务分支 |
//! | [`net`] | 业务连接主循环（`session`）与 WS 线协议（`wire`） |
//! | [`body`] | 本体建链与断线原地重连（`link`）、算法服务重启、载图定位、未送达取消 |
//! | [`zhpro`] | 智航 Pro 协议层、建图、地图管理、航线执行 |
//! | [`task`] | 任务运行时：`state` / `pump` / `dispatch` / `report` |
//! | [`actions`] | 航点动作：`lights` / `speak` / `record` / `photo` / `ai_patrol` |
//! | [`maps`] | 地图推送 / 回读、增量同步、中台上传（`mod` + `mapupload`） |
//! | [`media`] | 媒体回传、电话对讲、板端 Agent 隧道 |
//!
//! 新增下行消息请加到 `handlers` 对应的业务分支，不要在 `net::session` 里写业务逻辑：
//! 主循环只负责「等事件 → 分发」。
//!
//! # 运行
//!
//! 内置默认值就是正式环境值：业务服务 `ws://39.107.55.13:3100`、本体 `192.168.234.234:10010`。
//! **设备编号不用配**：启动时自动读本体 SN 分区 `/dev/mmcblk0p5`
//! （等价 `hexdump -C /dev/mmcblk0p5 | sed -n '3s/.*|\(.*\)|.*/\1/p' | tr -d ' '`）。
//!
//! ```bash
//! # 现场：连业务服务 + 机器狗本体
//! cargo run --
//!
//! # 纯模拟模式（不接本体，便于前端联调）
//! cargo run -- --robot sim
//!
//! # 只有本体、没有业务服务时，本地跑一次建图
//! cargo run -- --robot 192.168.234.234 --map-only --map-name A区新图
//! ```

// 业务平台连接与下行消息
mod handlers;
mod net;
// 本体链路与智航 Pro 协议
mod body;
mod zhpro;
// 任务运行时
mod task;
// 进程级运行态（跨业务连接存活，见 `runtime.rs`）
mod runtime;
// 航点动作
mod actions;
// 地图
mod maps;
// 媒体与语音
mod media;
// 内部依赖（顺序无关，rustfmt 会保持字母序）

use crate::body::link::{connect_body, run_mapping_once};
use crate::net::session::{next_retry, run_client};
use crate::runtime::Runtime;
use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, print_help};
use std::time::Duration;
use tracing::{debug, error, info, warn};

/// 日志初始化：RUST_LOG > client.toml `[log].filter` > 默认
fn init_tracing(file_filter: Option<&str>) {
    let fallback = file_filter
        .map(str::to_string)
        .unwrap_or_else(|| "robodog_device_client=info".to_string());
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| fallback.into()),
        )
        .init();
}

#[tokio::main]
async fn main() {
    // 1) 命令行 → 配置文件 → 环境变量三层合并，先于日志初始化拿到 [log].filter
    let cli = match CliArgs::from_env() {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("{error}");
            print_help();
            std::process::exit(1);
        }
    };
    let print_config = cli.print_config;
    let config = match Config::load(cli, EnvConfig::from_env()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };

    init_tracing(config.log_filter.as_deref());

    if print_config {
        println!("{}", config.redacted_report());
        return;
    }

    info!(
        "启动设备客户端: device_id={}, 业务服务={}, 本体={}",
        config.device_id,
        config.server_url,
        config.robot.as_deref().unwrap_or("模拟模式")
    );

    // 平台只开 https 入口（公网明文端口关掉）时设备走 wss://，而现场证书是自签的：
    // 必须在连之前把 `server.tls_ca` 钉成根。读不到 / 不是 PEM 就**直接起不来**——
    // 否则现场只看到「一直重连 timed out」，根本想不到是证书没拷过来。
    if let Err(error) = robodog_device_client::core::tls::init(config.tls_ca.as_deref()) {
        eprintln!("TLS 配置错误: {error}");
        std::process::exit(1);
    }
    if let Some(ca) = &config.tls_ca {
        info!("平台证书已钉为信任根: {}", ca.display());
    }

    debug!("生效配置（脱敏）:\n{}", config.redacted_report());

    // 先连本体：配了本体就必须连上，连不上直接退出交给 systemd 重启
    // （以前一次失败就永久降级为模拟模式，页面还在报电量，属于假在线）
    let zhpro = match connect_body(&config).await {
        Ok(zhpro) => zhpro,
        Err(error) => {
            // 退出而不是降级成模拟模式：systemd `Restart=always` 会带退避重启，
            // 避免用假电量/假信号冒充真机往业务平台上报
            error!("{error}；进程退出，等待 systemd 重启重试");
            std::process::exit(1);
        }
    };

    if config.map_only {
        let Some(zhpro) = zhpro else {
            eprintln!("--map-only 需要 --robot 参数");
            std::process::exit(1);
        };
        run_mapping_once(&config, zhpro).await;
        return;
    }

    let mut retry = 0_u64;
    // 进程级运行态：任务上下文（`active` / `local_runner` / `RobotState`）、航点动作
    // 运行态与常驻发件箱都在这里，**跨业务连接存活**。重连只重建连接与本体链路，
    // 正在跑的任务不会因此变成平台看不见的孤儿（见 `runtime` 模块的注释）。
    let runtime = Runtime::new(&config, zhpro.is_some());
    loop {
        let started = std::time::Instant::now();
        match run_client(&config, zhpro.clone(), &runtime).await {
            Ok(()) => {
                info!("收到中断信号，连接正常关闭，进程退出");
                break;
            }
            Err(e) => {
                // 平台重启 / 发布 / 网络抖动：进程不退，原地按 1s → 30s 退避重连。
                // 注意任务上下文（`runtime`）不跟着重建：`RouteRunner` 还在后台驱动
                // 本体，重连后由同一个 `active` / `local_runner` 继续上报进度，
                // 不要再让它变成平台看不见的孤儿。
                retry = next_retry(retry, started.elapsed());
                let delay = retry.min(30);
                warn!(
                    "业务连接断开 ({e})，{delay}s 后原地重连（第 {retry} 次）；任务上下文保留，重连后补报进度"
                );
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
        }
    }
}
