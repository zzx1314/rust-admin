//! 进程级运行时：**跨业务连接存活**的那一半状态。
//!
//! 为什么必须有这一层（2026-12-08 `TK-1208-35` 现场事故）：
//!
//! - 平台发版 / 4G 抖动会让设备 WS 断开，`main` 走「原地重连」再调一次 `run_client`；
//! - 以前 `state` / `active` / `local_runner` / `monitor` / `local_mapping` / `teleop`
//!   都是 `run_client` 的**局部变量**，重连等于全部重建；
//! - 而任务是被 `handlers::task::route::finish::spawn` 抛到**后台任务**里跑的，它拿着
//!   旧的 `active` / `state` 继续驱动本体。于是「平台看到的」和「狗正在干的」变成两个
//!   世界：新 session 的 `active == None` → 5s 进度定时器与 5009 pump 一条都不报 →
//!   平台 120s 看门狗判「执行中断 / 异常」，狗却把剩下 12 个航点跑完并返航。
//!
//! 所以把这些**与连接无关**的东西提到进程级：连接断了只重建 `BodyLink` 与读写半边
//! （见 `net::outbox`），任务上下文、`RobotState`（含 5009/1315 最新快照、载图留痕、
//! 下发标记）与航点动作运行态全部原样留着，重连后进度、AI、录像、播报接着干。
//!
//! 顺带修掉一个同源的坑：以前每次重连都 `RobotState::new()`，`active_map` / `locate_target`
//! 这类内存态一起丢，下一次派单会为一个「早就载好的图」重做一次 6.5~8.8 GB 的全量载图
//! （→ `.234` 的 OOM 现场）。

use std::sync::Arc;

use tokio::sync::Mutex;

use crate::actions::ai_patrol::AiPatrol;
use crate::actions::lights::PointLights;
use crate::actions::photo::Photographer;
use crate::actions::record::Recorder;
use crate::actions::speak::Speaker;
use crate::actions::thermal::Thermal;
use crate::media::phone_relay::PhoneRelay;
use crate::net::outbox::Outbox;
use crate::task::report::ProgressReporter;
use crate::task::state::ActiveTask;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::mapping::MappingSession;
use crate::zhpro::route::RouteRunner;
use crate::zhpro::status::TaskMonitor;
use crate::zhpro::teleop::SharedTeleop;
use crate::zhpro::teleop::TeleopState;
use robodog_device_client::core::backpack::BackpackProbe;
use robodog_device_client::core::config::Config;
use robodog_device_client::core::signal::SignalProbe;
use tracing::info;

/// 进程级运行时（进程启动时建一次，重连只借用）。
pub(crate) struct Runtime {
    /// 稳定的上报发件箱：`sender()` 拿到的句柄跨连接有效（见 `net::outbox`）
    pub(crate) outbox: Outbox,
    /// 本体状态快照（5009/1315/1401…）与下发标记
    pub(crate) state: Shared<RobotState>,
    /// 当前业务任务（导航模式按段下发时由 runner 实时写入）
    pub(crate) active: Shared<Option<ActiveTask>>,
    /// 5009 任务监视器（阶段 / 终态去重）
    pub(crate) monitor: Arc<Mutex<TaskMonitor>>,
    /// 本地航线 runner：任务跑在后台任务里，**不能在重连时丢**
    pub(crate) local_runner: Shared<Option<Arc<RouteRunner>>>,
    /// 本地建图会话（可选）
    pub(crate) local_mapping: Shared<Option<Arc<MappingSession>>>,
    /// 遥控接管态
    pub(crate) teleop: SharedTeleop,
    /// 5s 进度上报器：内容不变时降频。重连后由 [`Runtime::reset_progress`] 强制补一条
    pub(crate) progress: Mutex<ProgressReporter>,
    // ── 航点动作运行态：与 outbox 一样必须跨连接，否则断线后 AI / 灯光 / 录像跟着停 ──
    pub(crate) ai: Arc<AiPatrol>,
    pub(crate) lights: Arc<PointLights>,
    pub(crate) recorder: Arc<Recorder>,
    pub(crate) photographer: Arc<Photographer>,
    pub(crate) thermal: Arc<Thermal>,
    pub(crate) speaker: Arc<Speaker>,
    pub(crate) phone_relay: Arc<PhoneRelay>,
    pub(crate) signal: Arc<SignalProbe>,
    /// 板端背包服务（backpack-agent）健康探针：随心跳 backpackOk/backpackError 上报
    pub(crate) backpack: Arc<BackpackProbe>,
}

impl Runtime {
    /// 建进程级运行态。
    ///
    /// `body_online` 只影响 `RobotState.mode`（robot / sim），必须在**第一次**建的时候
    /// 就定下来：后来连上 / 断开本体不代表进程换了模式（模拟推演那条逻辑自己也判）。
    pub(crate) fn new(config: &Config, body_online: bool) -> Self {
        let outbox = Outbox::new();
        let state = {
            let mut initial = RobotState::new(config);
            initial.mode = if body_online { "robot" } else { "sim" };
            Arc::new(Mutex::new(initial))
        };
        let active: Shared<Option<ActiveTask>> = Arc::new(Mutex::new(None));
        let monitor = Arc::new(Mutex::new(TaskMonitor::default()));
        let local_runner: Shared<Option<Arc<RouteRunner>>> = Arc::new(Mutex::new(None));
        let local_mapping: Shared<Option<Arc<MappingSession>>> = Arc::new(Mutex::new(None));
        let teleop: SharedTeleop = Arc::new(Mutex::new(TeleopState::default()));

        // 航点 AI 识别：板端 Agent 与客户端同机（127.0.0.1 一定通），
        // 业务平台在公网够不到板端，所以由客户端本地代调 Agent（见 `ai_patrol` 模块）
        let ai = Arc::new(
            AiPatrol::with_jobs_dir(
                config.ai_agent_url.clone(),
                config.ai_enabled,
                config.ai_jobs_dir.clone(),
            )
            .with_keep_evidence(config.ai_keep_evidence)
            .with_platform(Arc::new(config.clone())),
        );
        if config.ai_enabled {
            info!(
                "航点 AI 识别已启用：板端 Agent = {}（到点且有「AI 识别」动作时本地开识别）",
                ai.agent()
            );
            if config.ai_keep_evidence {
                info!(
                    "板端 AI 存证保留已开启（[ai] keep_evidence / ROBODOG_AI_KEEP_EVIDENCE=1）：\
                     推完图、任务结束都不删 detect_jobs，排查完记得手动清理"
                );
            }
        } else {
            info!("航点 AI 识别已关闭（--no-ai / ROBODOG_AI_ENABLED=0）");
        }

        // 航点 / 航段灯光（补光灯 / LED）：与 AI 同一个板端 Agent、同一个总开关（`--no-ai`）。
        // 到点由 5009 `detail_index` 查路线动作：航点灯到点开、离开关；航段灯到点只记账、
        // 起步（离开航点）才开，走完这一段（下一个航点到点）关；夜间判定在板端。
        let lights = Arc::new(PointLights::new(
            config.ai_agent_url.clone(),
            config.ai_enabled,
        ));
        if config.ai_enabled {
            info!(
                "灯光已启用：板端 Agent = {}（计划自动开灯 lightFill/lightLed 优先，没配才按航点 / 航段动作；夜间 lightNightOnly）",
                lights.agent()
            );
        }

        // 航点 / 航段录像：起停都在 5009 状态机上（`record` 模块），这里只建运行态。
        // 与 AI / 灯光共用同一个板端 Agent 地址，但开关独立（`--no-record`）。
        let recorder = Arc::new(Recorder::new(
            Arc::new(config.clone()),
            config.record_enabled,
        ));
        if config.record_enabled {
            info!(
                "航点 / 航段录像已启用：板端 Agent = {}（到点按路线动作起 ffmpeg，录像留在板端，等平台下发「回传录像」再传）",
                recorder.agent()
            );
        } else {
            info!("航点 / 航段录像已关闭（--no-record / ROBODOG_RECORD_ENABLED=0）");
        }

        // 航点拍照：到点抓一张（`photo` 模块），任务收尾回传平台。
        // 与 AI / 录像 / 播报共用板端 Agent，但开关独立（`--no-photo`）。
        let photographer = Arc::new(Photographer::new(
            Arc::new(config.clone()),
            config.photo_enabled,
        ));
        if config.photo_enabled {
            info!(
                "航点拍照已启用：板端 Agent = {}（到点抓 JPEG，任务终态回传平台）",
                photographer.agent()
            );
            // 上次没传完的照片（断网 / 客户端重启）：起进程时补传一次
            photographer.sync_pending();
        } else {
            info!("航点拍照已关闭（--no-photo / ROBODOG_PHOTO_ENABLED=0）");
        }

        // 航点红外测温：到点读热成像模组（`thermal` 模块），超阈值上报平台告警。
        // 与 AI / 录像 / 播报 / 拍照共用板端 Agent，但开关独立（`--no-thermal`）。
        let thermal = Arc::new(Thermal::new(config, config.thermal_enabled));
        if config.thermal_enabled {
            info!(
                "航点红外测温已启用：板端 Agent = {}（到点读热成像模组的区域温度，超阈值上报告警）",
                thermal.agent()
            );
        } else {
            info!("航点红外测温已关闭（--no-thermal / ROBODOG_THERMAL_ENABLED=0）");
        }

        // 航点 / 航段语音播报：起停同样在 5009 状态机上（`speak` 模块），
        // 与 AI / 录像共用板端 Agent，但开关独立（`--no-speak`）。
        let speaker = Arc::new(Speaker::new(
            config.ai_agent_url.clone(),
            config.speak_enabled,
        ));
        if config.speak_enabled {
            info!(
                "航点 / 航段语音播报已启用：板端 Agent = {}（航点播报：到点播、离开该点收；航段播报：起步播、到下一个航点 / 终态收）",
                speaker.agent()
            );
        } else {
            info!("航点 / 航段语音播报已关闭（--no-speak / ROBODOG_SPEAK_ENABLED=0）");
        }

        // 网页对讲中继：平台把浏览器的音频丢上来，这里转成板端 UDP（见 `phone_relay`）。
        // 与 AI / 播报共用 `[ai] agent_url`；总开关也跟 `--no-ai` 走（都靠板端 Agent）。
        // 注意它拿的是**常驻发件箱**：重连期间浏览器那边的对讲不会因为换连接就哑掉。
        let phone_relay = Arc::new(PhoneRelay::new(
            config.ai_agent_url.clone(),
            outbox.sender().clone(),
        ));
        if config.ai_enabled {
            info!(
                "网页对讲已启用：板端 Agent = {}（浏览器 ⇄ 板端音频经本进程当 UDP 对端）",
                phone_relay.agent()
            );
        } else {
            info!("网页对讲已关闭（--no-ai / ROBODOG_AI_ENABLED=0）");
        }

        // 板端联网信号：客户端与 Agent 同机，信号强弱只有板子自己知道（本体 1315 没有
        // rssi）。板端 `/api/network` 已把「WiFi 优先、没连 WiFi 退 4G CSQ」统一好，
        // 这里起一个 30s 轮询，随心跳 `signal` / `signalSource` 上报。
        // 与 AI 共用一个开关（`--no-ai` = 不要板端 Agent 代调）。
        let signal = SignalProbe::new(config.ai_agent_url.clone());
        if config.ai_enabled {
            signal.spawn();
            info!(
                "联网信号上报已启用：板端 Agent = {}（读 /api/network，WiFi 优先、未连 WiFi 退 4G）",
                signal.agent()
            );
        } else {
            info!("联网信号上报已关闭（--no-ai / ROBODOG_AI_ENABLED=0）");
        }

        // 板端背包服务健康：客户端与 Agent 同机，30s 探一次 `/api/cameras`，
        // 随心跳 `backpackOk` / `backpackError` 上报。平台下发计划前按它拦
        // 「计划含 AI / 拍照 / 录像 / 播报 / 测温 / 灯光动作但背包服务挂了」的任务。
        // 不受 `--no-ai` 影响：录像 / 拍照 / 播报 / 测温各有独立开关，都可能要用 Agent。
        let backpack = BackpackProbe::new(config.ai_agent_url.clone());
        backpack.spawn();
        info!(
            "背包服务健康探针已启用：板端 Agent = {}（读 /api/cameras，30s 一次随心跳上报）",
            backpack.agent()
        );

        // 兜一把残留：`detect_jobs` 下的计划目录本该在任务结束时删（`finish_plan`），
        // 但客户端被 kill / 断电时收尾没跑到，那些目录就永远留在板子上。这里只清
        // 「早就该走了」的（`STALE_PLAN_AGE`），不碰正在跑的和刚跑完的。
        {
            let ai = ai.clone();
            tokio::spawn(async move {
                ai.sweep_stale_plans().await;
            });
        }

        Self {
            outbox,
            state,
            active,
            monitor,
            local_runner,
            local_mapping,
            teleop,
            progress: Mutex::new(ProgressReporter::default()),
            ai,
            lights,
            recorder,
            photographer,
            thermal,
            speaker,
            phone_relay,
            signal,
            backpack,
        }
    }

    /// 重连后必须**立刻**补一条进度：平台看门狗按 `tasks.updated_at` 判 120s 静默。
    ///
    /// 只清去重窗口不够（还有 5s 定时器要等），所以 `run_client` 里第一次 `tick()`
    /// 也不吃掉，两件事合起来保证新连接上 1s 内就有一条 `task_progress`。
    pub(crate) async fn reset_progress(&self) {
        self.progress.lock().await.reset();
    }
}
