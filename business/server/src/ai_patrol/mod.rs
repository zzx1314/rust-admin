//! 航点到点 AI 识别：巡检走到带「AI 识别」动作的航点时，自动打开背包 Agent 的
//! 实时识别，检出的目标写进平台告警中心。
//!
//! 为什么放在服务端而不是客户端：
//!
//! - 背包 Agent 的 AI 是**推流旁路抽帧**（RTSP → RKNN），事件走 SSE（`/api/events`），
//!   服务端已经在代理这条流（[`crate::media::backpack::events`]），复用现成通道最省事；
//! - 告警落库、去重、与任务/园区/设备的关联都在服务端有现成上下文；
//! - 客户端只报「到点了、第几个点」（`task_progress` 的 `stage` + `pointIndex`），
//!   不引入任何客户端侧状态机，任务执行与识别解耦：AI 挂了巡检照样跑完。
//!
//! 触发条件：`task_progress` 的 `stage` 命中 `patrol.point_arrived` / `patrol.waiting`，
//! 且该航点的 `actions[]` 里有类型含 `AI` / `识别` 的动作。
//!
//! 「哪个航点」只认 `waypointIndex`（0 基下标）：`pointIndex` 在协议里是**已完成航点数**
//! （1 基，5s 定时摘要就靠它显示「进度 n/N」），拿它查路线会查到下一个点，
//! 表现为「AI 窗口刚开 3~5s 就被『到达无 AI 动作的航点』关掉、每 5s 开关一次」。
//! 只有老客户端（不发 `waypointIndex`）才退回 `pointIndex`。
//!
//! ⚠️ 这个下标是**内部**用的：查路线 `points[]`、拼去重键 `ai_dedup_key`、打日志。
//! 告警正文与任务时间线里写成 **1 基的 `P{n}` + 航点名**
//! （`航点 P4「新航点 5」`，见 [`window::place_label`]）：航点名是操作员自己填的，
//! 删点 / 插点后不会重编号（2026-12-04 `TK-1203-29` 三个点叫
//! 「新航点 2 / 新航点 3 / 新航点 3」），只写名字根本看不出「狗站在第几个点」，
//! 现场会把第二个点的告警读成「航点 3」。`P{n}` 与路线编辑器
//! （「航点 P{selIdx+1}」）同一口径；**不能**写成裸的「航点 3」——页面上按 1 基编号，
//! 那样的写法会让人以为凭空多了一个点（2026-11-19「华郅9层巡检」那条
//! `航点 3「新航点 5」` 就是 P4，名字里的 5 是删点后没重编号的残留）。
//!
//! 动作怎么配：路线编辑器「执行参数」直接取**「实时视频 → AI 识别」的模型目录**，
//! 写成动作的 `scene`（模型包 id）+ `labels`（勾选的类别 `name`）+ `threshold`（置信度）；
//! 没有这两个字段的历史数据仍按 `param` 里的中文关键词猜场景（兼容老路线）。
//!
//! ### 计划 id 与「检查目标数量」
//!
//! 开窗时代码把三个跟航点绑定的参数一起传给板端：`planId`（= 业务任务号
//! `taskCode`，板端拿它建存证目录 `detect_jobs/<planId>/pt<航点下标>/`）、
//! `pointIndex`、`checkType` 和 `expectCount`。`checkType` 区分两类任务：
//!
//! - `exist`（检测是否存在）：找到目标就存证/上报，数量不参与判定；
//! - `count`（检测数量是否正确）：除了找到，还要把 AI 检出的目标数与
//!   `expectCount` 比对，不一致（含「一个都没找到」= 0 ≠ N）就上报数量告警。
//!   ⚠️ `count` 任务的**检出只进任务时间线**（不落告警、不建工单、不推企业微信）：
//!   数量任务只有一个结论要处置，检出是它的中间过程。见 [`record_hit`]。
//!   核对**一致**默认也不出声；动作勾了 `notifyWhenOk`（老字段 `notifyWhenCountOk`）时只推一条企业微信群回执
//!   （`ai_count` → [`record_count_ok`]，**不落告警、不建工单**）。
//!
//! 不一致时板端上报 `ai_alert`（客户端代调）或在 SSE 里带 `count_alert`（服务端直连），
//! 两条路都落到同一个 `record_count_alert`：告警中心 + 任务时间线 + 企业微信。
//! 「未命中」的判据是**狗在这个点上看够了没有**，而不是「窗口定时器有没有走到头」：
//! 客户端 `ai_end` 的 `expired=true`，或者窗口从开出来到现在已经 ≥ `dwell` 秒（狗按计划
//! 停满整个停留时长后离开，平台随之「已离开航点」关窗），都算正常结束。
//! 只看 `expired` 是不行的：窗口时长是 `dwell + 8`，而狗停到 `dwell` 就走了，
//! 于是窗口总是先被「已离开航点」摘掉、`expired` 永远是 false——「没找到也告警」
//! 会**永远报不出来**（2026-11-18 办公室巡检「垃圾桶溢出」漏报，pt1 停 65 s、窗口 68 s）。
//! 被任务结束 / 新航点顶替且**没停满** `dwell` 时才不记账（狗还没看够）。
//!
//! 但「看够了」不等于「现在就能下结论」：客户端模式的结论比「已离开航点」晚一步
//! （`ai_stop` → 板端 `_plan_flush` 落盘 → 扫盘/读图 → `ai_detect` / `ai_alert` /
//! `ai_end`）。所以关窗不再当场结算，而是把窗口标成 `closing` 留在 `active` 里，
//! 等客户端 `ai_end` 或最多 [`CLOSE_GRACE`] 秒（见 [`AiPatrol::close_client`]）。
//! 2026-11-20 13:38:03（TK-1112-11 PT2）就是没等：平台写了「检查 2 个，实际检出 0 个」，
//! 板端 `result.json` 却是 `found_count: 1`，客户端 0.6 s 后到的 `ai_alert` + 证据图
//! 还被当成失效窗口丢掉。
//!
//! 窗口时长 = `dwell.max(4) + 8` 秒，下限 10 s（Agent 加载模型要 1~3 s，太短会
//! 「还没开始识别狗就走了」），上限 `[backpack] ai_window_max_secs`（默认 300 s，与
//! 路线停留上限一致）——**停多久就识别多久**，不再把长停留截断成 30 s。
//!
//! 防「离开航点后继续把别的画面当目标」不靠截断时长，而靠阶段收口：`stage` 一旦不再是
//! `patrol.point_*` / `patrol.waiting`（即狗开始走向下一个点），窗口立刻关闭。
//!
//! 两种调用方（`[backpack] point_ai` / `ROBODOG_POINT_AI`，默认 `auto`）：
//!
//! - `server`：本模块直连 Agent（要求服务端能 HTTP 到板端，即配了 `ROBODOG_BACKPACK_URL`）；
//! - `client`：**设备客户端代调**。正式环境的业务平台在公网、Agent 只在现场内网，
//!   服务端直连必然超时（现场表现就是「配了 AI 识别从来没告警」）。客户端与 Agent
//!   同机（`127.0.0.1:8000`），到点把「动作参数 + 板端模型目录」上报（`ai_point`），
//!   本模块用**同一套** `resolve_scene` / `scene_labels` / `parse_conf` / `window_secs`
//!   算好参数下发 `ai_start`，客户端启停 Agent 并把检出回传（`ai_detect` / `ai_end`）。
//!   决策逻辑只有这一份，两边不会各说一套。
//! - `auto`：配了 `backpack_base_url` 走 `server`，否则走 `client`。
//!
//! 已知边界（写在这里以免下次重新踩）：
//!
//! - Agent 的 AI 是**单路单任务**（`single_cam`），所以窗口只能有一份
//!   （状态挂在 [`crate::app::AppState`] 上，生产环境就是一个实例）；
//!   操作员在「实时视频」页手动开的识别会被巡检窗口视为「已在运行」，
//!   我们只做热更新（`/api/detect/config`），窗口结束后**不会**把操作员的识别停掉；
//! - Agent 目前没有「传一张图返回结果」的接口，所以只能这样开窗口，做不到「按张推理」；
//! - 这条链路是**服务端**调 Agent，因此要求服务端能 HTTP 到板端（配 `ROBODOG_BACKPACK_URL`）。
//!   只配 `ROBODOG_BACKPACK_BROWSER_URL`（浏览器直连）时，服务端连不到 Agent，
//!   窗口会立刻收掉并打 WARN——现场「配了 AI 识别却没告警」先查这一点。

use crate::alert::notify::NoticeImage;
use crate::app::AppState;
use crate::core::db::now;
use crate::domain::gateway_types::{
    AiAlertPayload, AiCountPayload, AiDetectPayload, AiEndPayload, AiErrorPayload,
    AiEvidencePayload, AiPointPayload, AiVideoPayload, TaskProgressPayload,
};
use crate::media::backpack;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify};
use tracing::{debug, info, warn};

/// 到点后识别窗口的基础时长（秒）：`dwell.max(4) + 8`，再夹到 `[10, 30]`。
pub(crate) const WINDOW_MIN_SECS: u64 = 10;
/// 窗口时长默认上限（秒）：与路线「停留时长」的单点上限一致（300 s = 150 个 2 s 等待）。
/// 要收紧用 `[backpack] ai_window_max_secs` / `ROBODOG_AI_WINDOW_MAX_SECS`。
pub const DEFAULT_WINDOW_MAX_SECS: u64 = 300;
/// 推理帧率：巡检到点停留才几秒，3 fps 足够抓目标，又不会占满板端算力。
pub(crate) const DETECT_FPS: u32 = 3;
/// 识别窗口挂在哪儿：`point` = 航点动作（到点开、离开关），
/// `leg` = 航段动作（**起步开、到达下一个航点关**）。与客户端 `AiScope`、
/// `lights::LightScope` 同一套命名，载荷字段就是 `ai_point.scope`。
pub(crate) const SCOPE_POINT: &str = "point";
pub(crate) const SCOPE_LEG: &str = "leg";
/// 一个节点最多允许几个「AI 识别」动作（防脏数据把停留时长 / 窗口数放大到不可控）。
/// 板端是**排队**跑的，每个动作至少 4s 停留 + 8s 余量，5 个动作就已经 60s 了。
pub(crate) const MAX_AI_ACTIONS_PER_NODE: usize = 5;

/// 航段窗口的时长上限（秒）：段级窗口由「到达下一个航点 / 终态 / 取消」收口，
/// 这只是客户端掉线时的兜底。一整段按 30 分钟算（巡检航段远到不了），
/// **不能**复用 `ai_window_max_secs`（那是航点停留上限，默认 300 s）:
/// 一段 181 m 的直线按 0.4 m/s 就要 450 s，用 300 会半路把窗口掐掉。
pub(crate) const LEG_WINDOW_SECS: u64 = 1800;

/// 载荷里的 `scope` 归一化：只认 `leg`，其余（含老客户端不发这个字段）都是航点。
pub(crate) fn normalize_scope(value: Option<&str>) -> &'static str {
    match value.map(str::trim) {
        Some(text) if text.eq_ignore_ascii_case(SCOPE_LEG) => SCOPE_LEG,
        _ => SCOPE_POINT,
    }
}
/// 单条 SSE 缓冲上限：Agent 事件每条几十字节，超过说明流里没有 `\n\n`，直接丢弃重来。
pub(crate) const SSE_BUF_LIMIT: usize = 64 * 1024;
/// 客户端代调模式的窗口序号：同一个航点可能被开多次（长停留 / 重试），
/// 必须让每次的 `windowId` 唯一，客户端才能靠它判断「我是不是已经被顶替」。
pub(crate) static WINDOW_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// 已关窗口的留痕保留时长 / 条数：给迟到的 `ai_evidence` 找「该归到哪条告警」用。
pub(crate) const RECENT_WINDOW_TTL: Duration = Duration::from_secs(30 * 60);
pub(crate) const RECENT_WINDOW_KEEP: usize = 32;
/// 客户端代调模式下「同一节点」的重复 `ai_point` 去重窗口（见 `AiPatrol::on_client_point`）：
/// 现场（2026-12-22 `TK-1222-43`）客户端在航段起步那一帧 120ms 内发过两条一样的
/// `ai_point`，开了两个窗口、两个窗口并发调板端 `/api/detect/start`。
/// 只吸收「窗口刚开出来」这种突发重复；超过这个时间的重发可能是客户端重启后重开，照旧重建。
pub(crate) const DUPLICATE_POINT_WINDOW: Duration = Duration::from_secs(3);

/// 客户端模式关窗后的宽限期（秒）：见 [`AiPatrol::close_client`]。
///
/// 平台收到「已离开航点」时**不能立刻**判「一个都没找到」：客户端的结论天然比它晚
/// ——停识别 → 板端 `_plan_flush` 把采样中的命中落盘 → 扫盘/读图 → `ai_detect` /
/// `ai_alert` → `ai_end`。2026-11-20 13:38:03 现场（TK-1112-11 PT2）就是在这条缝里丢的：
/// 平台 03.908 写下「检查 2 个，实际检出 0 个」，板端 `result.json` 其实是
/// `found_count: 1`，客户端 04.506 才把 `ai_alert` + 证据图送上来，被当成失效窗口丢掉。
/// 所以先下发 `ai_stop`、把窗口留在 `active` 里等客户端说完（最多这么久），到点还没
/// 回话才按已上报的检出结算。
pub(crate) const CLOSE_GRACE: Duration = Duration::from_secs(12);
mod agent;
mod client;
mod parse;
mod repo;
#[cfg(test)]
mod tests;
mod window;

// crate 内共享：窗口生命周期、纯函数与数据读取在几个文件之间互相调用。
#[allow(clippy::wildcard_imports)]
pub(crate) use agent::*;
#[allow(clippy::wildcard_imports)]
pub(crate) use parse::*;
#[allow(clippy::wildcard_imports)]
pub(crate) use repo::*;
#[allow(clippy::wildcard_imports)]
pub(crate) use window::*;

/// 窗口里一个「AI 识别」动作的状态（与板端一个模型一一对应）
pub(crate) struct ActionState {
    /// 告警 / 任务事件需要的上下文（任务名、园区、航点名、场景、检查数量…）
    pub(crate) cfg: WindowConfig,
    /// 本动作已上报的类别（同一类别只报一次，避免 3 fps 刷屏）
    pub(crate) hits: Arc<Mutex<Vec<Hit>>>,
    /// 本动作是否已报过「数量不一致 / 未检出」：告警只落一条
    pub(crate) alerted: Arc<AtomicBool>,
    /// 本动作是否已发过「未触发告警」的正常回执（幂等：一个窗口只推一条）
    pub(crate) notified: Arc<AtomicBool>,
    /// 本动作已写进任务事件流的调用失败原因（幂等：客户端 / 直连重复上报不刷屏）
    pub(crate) errors: Arc<Mutex<HashSet<String>>>,
}

/// 已经在跑的一个识别窗口
pub(crate) struct Window {
    /// 客户端代调模式下的窗口 ID（服务端直连模式为空串）
    window_id: String,
    device_code: String,
    task_code: String,
    /// 航点下标 / 航段的**起点航点下标**
    point_index: i64,
    point_name: String,
    /// 挂在航点还是航段（[`SCOPE_POINT`] / [`SCOPE_LEG`]）：决定收口时机
    scope: &'static str,
    scene: String,
    /// 实际下发的识别类别（空 = 该场景全部类别），排查「勾了类别还是报了别的目标」用
    labels: Vec<String>,
    threshold: f64,
    /// 本窗口用哪几路识别：空 = 没指定（板端用它自己那几路，见 [`resolve_cameras`]）
    cams: Vec<String>,
    started_at: String,
    /// 窗口开出来的时刻：判「狗在这个点上看够了没有」用（见 [`settle_no_hit`]）
    started: Instant,
    /// 停止信号：`notify_one` 会留 permit，窗口任务即使在 `chunk().await` 里也能立刻醒
    stop: Arc<Notify>,
    /// 这个窗口里要**同时**识别的动作（0 = 主动作）。
    ///
    /// 板端一个模型一个推理进程：一个航点 / 航段配了几个「AI 识别」就同时识别几个
    /// （见 `detect.py` 的 `models`）。每个动作各有自己的阈值 / 数量核对 / 检出表，
    /// 客户端在 `ai_detect` / `ai_alert` / `ai_count` 里用 `actionIndex` 指明是哪一个。
    /// 老客户端只会有一个动作（`actions.len() == 1`），行为与以前完全一致。
    ///
    /// 与 `scene` / `labels` / `threshold` / `cams` 的关系：后四者是**主动作**的展示
    /// 副本（`/api/backpack/ai-window` 与直连模式的热更新用），真值在 `actions` 里。
    actions: Vec<ActionState>,
    /// 已经下发 `ai_stop`、正等客户端把本窗口的结论说完（见 [`CLOSE_GRACE`]）。
    ///
    /// `Some(原因)` = 窗口已经「下班」（不再对外开窗、也不会再开新的一轮），但还留在
    /// [`AiPatrol::active`] 里十几秒：客户端收尾时回来的 `ai_detect` / `ai_alert` /
    /// `ai_evidence` / `ai_end` 必须还能归到它身上，否则「实际检出 0 个」这种假结论
    /// 和证据图一起丢（2026-11-20 13:38 现场）。
    closing: Option<String>,
}

impl Window {
    /// 这个窗口从开出来到现在过了多久（判「看够了没有」用，见 [`watched_enough`]）
    fn watched(&self) -> Duration {
        self.started.elapsed()
    }

    /// 按 `actionIndex` 取动作状态；越界（脏数据 / 老客户端不带）返回 `None`。
    fn action(&self, index: Option<i64>) -> Option<&ActionState> {
        let idx = index.unwrap_or(0);
        if idx < 0 {
            return None;
        }
        self.actions.get(idx as usize)
    }

    /// 主动作（0 号）：老客户端、状态展示、只跑一个模型的直连模式都用它。
    fn primary(&self) -> &ActionState {
        &self.actions[0]
    }

    /// 所有动作的检出（按动作顺序拍平）：`remember` / 证据图认领用。
    async fn hits_flat(&self) -> Vec<Hit> {
        let mut out = Vec::new();
        for action in &self.actions {
            out.extend(action.hits.lock().await.iter().cloned());
        }
        out
    }

    /// 所有动作一共上报了几类目标（状态 / 日志用）。
    async fn total_hits(&self) -> usize {
        let mut total = 0;
        for action in &self.actions {
            total += action.hits.lock().await.len();
        }
        total
    }
}

/// 已经关掉的窗口留下的薄薄一层痕迹：`windowId → 本窗口的检出/告警`。
///
/// 为什么需要它：平台收到「已离开航点」就摘窗口并下发 `ai_stop`，客户端**正是**
/// 收到这条 `ai_stop` 才开始收尾（停识别 → `_plan_flush` 落盘 → 扫盘 → `ai_evidence`）。
/// 所以证据图永远比窗口活得久，只认 `active` 窗口会把每张晚到的图都丢掉
/// （2026-11-18 21:34 pt1「Trash over flow」卡片发了、图没发）。
pub(crate) struct ClosedWindow {
    window_id: String,
    device_code: String,
    closed_at: Instant,
    /// 整份窗口状态（含每个动作的 `cfg` / `alerted`）：关窗 / 被顶替后客户端才补上来的
    /// 数量结论（`ai_alert` / `ai_count`，板端 `_plan_flush` 落盘晚）也要能归到它身上。
    window: Window,
}

/// 航点 AI 到底谁去调 Agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointAiSource {
    Client,
    Server,
}

/// 按配置解析调用方：`auto` 看有没有配服务端可达的 Agent 地址。
pub fn source_for(config: &crate::core::config::Config) -> PointAiSource {
    resolve_source(&config.point_ai, config.backpack_base_url.is_some())
}

/// [`source_for`] 的纯函数版本（配置解析 + 单测都走这里，规则只写一份）
fn resolve_source(point_ai: &str, has_base_url: bool) -> PointAiSource {
    match point_ai {
        "client" => PointAiSource::Client,
        "server" => PointAiSource::Server,
        // `auto`（含非法值兜底）：服务端能直连板端就自己干，否则交给设备客户端
        _ => {
            if has_base_url {
                PointAiSource::Server
            } else {
                PointAiSource::Client
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Hit {
    at: String,
    label: String,
    conf: f64,
    /// 这条检出对应的告警码：卡片已推、图晚到时靠它补发（`ai_evidence`）
    alert_code: Option<String>,
    /// 告警推的时候是否已经带上了证据图：带过就不用再补发
    image: bool,
}

/// 窗口的两个上报累加器：类别去重表 + 「数量告警已报过」标志。
///
/// 打包成一个参数传，是因为 `consume_events` 的参数个数已到 clippy 的上限（8/7）。
pub(crate) struct WindowSink {
    hits: Arc<Mutex<Vec<Hit>>>,
    alerted: Arc<AtomicBool>,
    /// 本窗口收到过云端调用失败（`detect.cloud_error`）：云端 / 混合引擎收尾不能
    /// 结算「看满没找到」（那是没调成功，不是数量 0 ≠ N）。
    cloud_failed: Arc<AtomicBool>,
}

pub struct AiPatrol {
    active: Mutex<Option<Window>>,
    /// 刚关掉的窗口（最近的几条）：迟到的 `ai_evidence` 靠它找告警
    recent: Mutex<Vec<ClosedWindow>>,
}

impl Default for AiPatrol {
    fn default() -> Self {
        Self::new()
    }
}
impl AiPatrol {
    /// 新建一份识别窗口状态。
    ///
    /// **一份实例 = 一路推理**（板端 Agent 只有一个推理进程，所以窗口也只能有一个）。
    /// 它挂在 [`crate::app::AppState`] 上，不再是进程级 `static`：
    /// 以前那份 `LazyLock<AiPatrol>` 让所有集成测试共用同一个窗口，
    /// 只能靠 `TEST_LOCK` 串行 + 「用独立任务号别串台」的注释兜着；
    /// 现在每个 `test_state()` 都是干净的实例，想跑多实例也不会打架。
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            recent: Mutex::new(Vec::new()),
        }
    }

    /// 停掉当前窗口（清状态、通知窗口任务退出），**不**做「没找到」的记账。
    ///
    /// 任务终态 / 已离开航点这类正常收口走 [`Self::close`]（它会在狗看够了时记账）；
    /// 这里是给测试复位、以及「结论不可信」的场合用的（设备断线时谁也不知道板端看到了什么）。
    pub async fn stop(&self, reason: &str) {
        let mut guard = self.active.lock().await;
        if let Some(window) = guard.take() {
            info!(
                "航点 AI 识别窗口关闭（{reason}）：任务 {} 航点 {}「{}」",
                window.task_code, window.point_index, window.point_name
            );
            window.stop.notify_one();
        }
    }

    /// 给 `GET /api/backpack/ai-window` 用的只读快照。
    pub async fn status(&self) -> Value {
        let guard = self.active.lock().await;
        match guard.as_ref() {
            None => json!({ "active": false }),
            Some(window) => {
                let hits = window.hits_flat().await;
                json!({
                    "active": true,
                    "windowId": if window.window_id.is_empty() {
                        Value::Null
                    } else {
                        json!(window.window_id)
                    },
                    "source": if window.window_id.is_empty() { "server" } else { "client" },
                    "deviceCode": window.device_code,
                    "taskCode": window.task_code,
                    "scope": window.scope,
                    "pointIndex": window.point_index,
                    "pointName": window.point_name,
                    "scene": window.scene,
                    "labels": window.labels,
                    "threshold": window.threshold,
                    // 没指定相机时为 null（不是 "dogcam"）：板端当前那一路可能已经被
                    // 操作员在「实时视频」里换掉了，快照不该报个假的。
                    // `cams` 是完整的多选列表，`cam` 只为老调用方保留首路。
                    "cam": window.cams.first(),
                    "cams": window.cams,
                    "startedAt": window.started_at,
                    "windowSecs": window.primary().cfg.secs,
                    // 这个窗口里同时识别的动作（板端一个模型一个推理进程）
                    "actionIndex": window.primary().cfg.action_index,
                    "actions": window.primary().cfg.actions,
                    "models": window.actions.iter().map(|action| json!({
                        "actionIndex": action.cfg.action_index,
                        "task": action.cfg.scene,
                        "engine": action.cfg.engine,
                        "model": action.cfg.cloud_model,
                        "labels": action.cfg.labels,
                        "threshold": action.cfg.threshold_text,
                        "checkType": action.cfg.check_type,
                        "expectCount": action.cfg.expect_count,
                        "alertOn": action.cfg.alert_on,
                        "notifyWhenOk": action.cfg.notify_when_ok,
                        "cams": action.cfg.cams,
                    })).collect::<Vec<_>>(),
                    // 收尾宽限期里窗口还「在」，但已经不再接受新的一轮（见 `CLOSE_GRACE`）
                    "closing": window.closing,
                    "hits": hits.iter().map(|h| json!({
                        "at": h.at, "label": h.label, "conf": h.conf
                    })).collect::<Vec<_>>(),
                })
            }
        }
    }

    /// 自己是不是被**新窗口顶替**了。
    ///
    /// 收尾时用它决定要不要去停 Agent：
    /// - 被顶替（新窗口已接管，且可能继承着操作员手动开的识别）→ **不能停**；
    /// - 自己到期 / 被 `stop()` 摘掉（任务终态）→ 要停，这里的 `false` 包含这种情况，
    ///   所以不能用「还是当前窗口」作为判据（那时记录已经被摘掉了）。
    async fn replaced_by_other(&self, stop: &Arc<Notify>) -> bool {
        self.active
            .lock()
            .await
            .as_ref()
            .map(|window| !Arc::ptr_eq(&window.stop, stop))
            .unwrap_or(false)
    }

    /// 处理一条任务进度上报：到点且有 AI 动作 → 开窗口；任务终态 → 关窗口。
    pub async fn on_progress(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &TaskProgressPayload,
    ) {
        if payload.task_code.is_empty() {
            return;
        }
        if is_terminal_status(&payload.status) {
            self.close(state, device_code, "任务终态").await;
            return;
        }
        let stage = payload.stage.as_deref().unwrap_or_default();
        if !is_point_stage(stage) {
            // 已经离开航点（前往下一点 / 返航 / 别的任务阶段）。
            //
            // **航段窗口**（`scope=leg`）正好是在这里开始、也是在「走这一路」期间活着的，
            // 不能被「已离开航点」关掉：真正的收口是到达下一个航点（客户端会停窗 / 换窗）
            // 和任务终态（上面那条分支）。见 [`SCOPE_LEG`]。
            if self.active_leg_for(device_code, &payload.task_code).await {
                return;
            }
            if is_travel_stage(stage) && source_for(&state.config) == PointAiSource::Server {
                // 服务端直连模式没有 `ai_point` 上报：航段窗口由这里按「离开哪个航点」开。
                // 客户端代调模式由客户端在起步那一帧上报，服务端不重复开。
                self.server_start_leg(state, device_code, payload, stage)
                    .await;
                if self.active_leg_for(device_code, &payload.task_code).await {
                    return;
                }
                // 这一段没配 AI 动作：照旧把上一个航点的窗口关掉
            }
            // 航点窗口没有继续的意义
            self.close(state, device_code, "已离开航点").await;
            return;
        }
        if !is_arrival_stage(stage) {
            return;
        }
        // 航点下标只认 `waypointIndex`（0 基，= 5009 的 `detail_index`）。
        //
        // 不能用 `point_index`：那是「已完成航点数」，客户端的 5s 定时摘要里它等于
        // 「当前点 + 1」，拿它查路线会查到**下一个**航点——2026-11-17 现场
        // TK-1112-11 就是这么每 5s 把刚开的窗口当成「到达无 AI 动作的航点」关掉的
        // （AI 航点后面跟一个拍照点时必现：窗口活不过 5s，Agent 反复起停、零检出）。
        // 老客户端不发 `waypointIndex`，只能退回 `point_index`（差一位的老行为）。
        let Some(point_index) = payload.waypoint_index.or(payload.point_index) else {
            return;
        };

        // 同一个点在多个阶段（point_arrived / waiting）都会上报，窗口已在这个点就跳过
        {
            let guard = self.active.lock().await;
            if let Some(window) = guard.as_ref()
                && window.task_code == payload.task_code
                && window.point_index == point_index
            {
                return;
            }
        }

        let task = match load_task(&state.db, &payload.task_code).await {
            Ok(Some(task)) => task,
            Ok(None) => return,
            Err(error) => {
                warn!("AI 识别：查任务 {} 失败: {error}", payload.task_code);
                return;
            }
        };
        let Some(route_id) = task.route_id else {
            return;
        };
        let point = match load_point(&state.db, &payload.task_code, route_id, point_index).await {
            Ok(Some(point)) => point,
            Ok(None) => return,
            Err(error) => {
                warn!("AI 识别：读路线 {route_id} 航点 {point_index} 失败: {error}");
                return;
            }
        };
        let Some(action) = point.find_ai_action() else {
            // 这个点没有 AI 动作：如果上一个点的窗口还开着（例如上一轮没有 AI 的点），关掉
            self.close(state, device_code, "到达无 AI 动作的航点").await;
            return;
        };
        if source_for(&state.config) == PointAiSource::Client {
            // 客户端代调：由它到点探测板端目录后上报 `ai_point`，服务端不直连 Agent
            return;
        }

        // 一个点配了几个「AI 识别」动作：**直连模式只跑第一个**（板端同时跑多个模型
        // 需要客户端那套「一个窗口带 `models[]` + 每个模型一条事件流」；生产环境是
        // 客户端代调，见 `ai_patrol::client::on_client_point`）。
        // 窗口时长仍是「整个停留 + 8s」（狗停多久就开多久），不按动作数拆。
        let actions = point.ai_action_count();
        if actions > 1 {
            warn!(
                "航点 AI 识别（服务端直连）：任务 {} 航点 {}「{}」配了 {actions} 个 AI 动作，\
                 直连模式只跑第一个；要多模型同时识别请把 `point_ai` 切到客户端代调 \
                 （auto + 不配 ROBODOG_BACKPACK_URL）",
                payload.task_code, point_index, point.name
            );
        }
        let window_secs = window_secs(point.dwell, state.config.ai_window_max_secs);
        self.open_server_window(
            state,
            device_code,
            &task,
            &payload.task_code,
            point_index,
            &point.name,
            &action,
            window_secs,
            point.dwell.max(0) as u64,
            SCOPE_POINT,
            0,
            actions.max(1),
        )
        .await;
    }

    /// 服务端直连模式的航段窗口：**起步（离开起点航点）时开**，
    /// 到达下一个航点 / 任务终态 / 取消时关（见 [`AiPatrol::on_progress`]）。
    ///
    /// 与航点窗口同一个引擎（`run_window`），只有两个差别：
    /// - 时长用 [`LEG_WINDOW_SECS`]（30 min 兜底），不跟 `dwell` 走；
    /// - `dwell = 0`：段级没有「停留够没够」这回事，只要走过这一段（≥4 s）就算看过。
    async fn server_start_leg(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &TaskProgressPayload,
        stage: &str,
    ) {
        let Some(index) = payload.waypoint_index.or(payload.point_index) else {
            return;
        };
        let task = match load_task(&state.db, &payload.task_code).await {
            Ok(Some(task)) => task,
            Ok(None) => return,
            Err(error) => {
                warn!("AI 识别：查任务 {} 失败: {error}", payload.task_code);
                return;
            }
        };
        let Some(route_id) = task.route_id else {
            return;
        };
        let leg = match load_leg(&state.db, &payload.task_code, route_id, index).await {
            Ok(Some(leg)) => leg,
            Ok(None) => return,
            Err(error) => {
                warn!("AI 识别：读路线 {route_id} 航段 {index} 失败: {error}");
                return;
            }
        };
        let Some(action) = leg.find_ai_action() else {
            return;
        };
        // 直连模式（`ROBODOG_BACKPACK_URL` 配了、服务端自己调 Agent）只跑第一个模型：
        // 多模型并行要客户端那套「一个窗口带 `models[]` + 每模型一条事件流」，
        // 生产环境是客户端代调（`ai_patrol::client::on_client_point`）。
        let actions = leg.ai_action_count();
        if actions > 1 {
            warn!(
                "航段 AI 识别（服务端直连）：任务 {} 航段「{}」配了 {actions} 个 AI 动作，\
                 直连模式只跑第一个；要多模型同时识别请把 `point_ai` 切到客户端代调 \
                 （auto + 不配 ROBODOG_BACKPACK_URL）",
                payload.task_code, leg.name
            );
        }
        self.open_server_window(
            state,
            device_code,
            &task,
            &payload.task_code,
            index,
            &leg.name,
            &action,
            LEG_WINDOW_SECS,
            0,
            SCOPE_LEG,
            0,
            leg.ai_action_count().max(1),
        )
        .await;
        debug!(
            "AI 识别：任务 {} 从 P{} 起步（{stage}），开航段窗口「{}」{}s",
            payload.task_code,
            index + 1,
            leg.name,
            LEG_WINDOW_SECS
        );
    }

    /// 当前窗口是不是「这条任务、这台设备的航段窗口」。
    ///
    /// 航段窗口活着的时候会一路收到 `patrol.navigating`，那不是「该关窗」的信号。
    async fn active_leg_for(&self, device_code: &str, task_code: &str) -> bool {
        self.active.lock().await.as_ref().is_some_and(|window| {
            window.scope == SCOPE_LEG
                && window.device_code == device_code
                && window.task_code == task_code
        })
    }

    /// 服务端直连模式：按算好的参数开窗（航点 / 航段共用）。
    #[allow(clippy::too_many_arguments)]
    async fn open_server_window(
        &self,
        state: &AppState,
        device_code: &str,
        task: &TaskRow,
        task_code: &str,
        point_index: i64,
        point_name: &str,
        action: &AiAction,
        secs: u64,
        dwell: u64,
        scope: &'static str,
        action_index: usize,
        actions: usize,
    ) {
        let threshold = parse_conf(&action.threshold).unwrap_or(0.0);
        let stop = Arc::new(Notify::new());
        let hits = Arc::new(Mutex::new(Vec::new()));
        let alerted = Arc::new(AtomicBool::new(false));
        let notified = Arc::new(AtomicBool::new(false));
        let config = WindowConfig {
            device_code: device_code.to_string(),
            device_id: task.device_id,
            park_id: task.park_id,
            task_code: task_code.to_string(),
            task_name: task.name.clone(),
            point_index,
            point_name: point_name.to_string(),
            scope,
            hint: action.hint.clone(),
            scene: action.scene.clone(),
            labels: action.labels.clone(),
            threshold_text: action.threshold.clone(),
            expect_count: action.expect_count,
            check_type: action.check_type.clone(),
            alert_on: action.alert_on.clone(),
            notify_when_ok: action.notify_when_ok,
            cams: action.ai_cameras.clone(),
            leg_box_ratio_enabled: action.leg_box_ratio_enabled,
            leg_min_box_ratio: action.leg_min_box_ratio,
            leg_max_box_ratio: action.leg_max_box_ratio,
            leg_near_zone: action.leg_near_zone.clone(),
            leg_near_fraction: action.leg_near_fraction,
            leg_alert_interval_secs: action.leg_alert_interval_secs,
            engine: action.ai_engine.clone(),
            cloud_model: action.ai_cloud_model.clone(),
            label_notes: action.label_notes.clone(),
            secs,
            dwell,
            action_index,
            actions,
        };

        // 抢占：Agent 单路，先关旧窗口再开新窗口
        {
            let mut guard = self.active.lock().await;
            if let Some(previous) = guard.take() {
                previous.stop.notify_one();
            }
            *guard = Some(Window {
                window_id: String::new(),
                device_code: device_code.to_string(),
                task_code: task_code.to_string(),
                point_index,
                point_name: point_name.to_string(),
                scope,
                scene: action.hint.clone(),
                labels: Vec::new(),
                threshold,
                cams: action.ai_cameras.clone(),
                started_at: now(),
                started: Instant::now(),
                stop: stop.clone(),
                // 直连模式只跑一个模型（板端多模型要客户端那套「一窗多模型」，
                // 见 `business/docs/ai-parallel.md`）
                actions: vec![ActionState {
                    cfg: config.clone(),
                    hits: hits.clone(),
                    alerted: alerted.clone(),
                    notified: notified.clone(),
                    errors: Arc::new(Mutex::new(HashSet::new())),
                }],
                closing: None,
            });
        }

        let state = state.clone();
        tokio::spawn(async move {
            run_window(state, config, stop, hits, alerted, notified).await;
        });
    }

    /// 关窗并（客户端代调模式下）通知设备：任务终态 / 暂停 / 走到没有 AI 动作的航点。
    ///
    /// 服务端直连模式由窗口任务自己收尾（它知道我停的是不是别人的识别），这里补一次
    /// 「没找到」的记账：狗停满 `dwell` 之后离开时，平台会先收到「已离开航点」而把
    /// 窗口摘掉，客户端随后的 `ai_end` 已经找不到窗口，只认「到期 / `expired=true`」的
    /// 地方根本收不到结论（见 [`settle_no_hit`]）。
    ///
    /// 客户端模式**不**立刻摘窗口：见 [`Self::close_client`]。
    async fn close(&self, state: &AppState, device_code: &str, reason: &str) {
        if source_for(&state.config) == PointAiSource::Client {
            self.close_client(state, device_code, reason).await;
            return;
        }
        // 窗口是进程级单例：别的设备的终态/进度不应该把当前设备的窗口关掉
        let taken = {
            let mut guard = self.active.lock().await;
            match guard.as_ref() {
                Some(window) if window.device_code == device_code => guard.take(),
                _ => None,
            }
        };
        let Some(window) = taken else {
            return;
        };
        info!(
            "航点 AI 识别窗口关闭（{reason}）：任务 {} 航点 {}「{}」",
            window.task_code, window.point_index, window.point_name
        );
        window.stop.notify_one();
        self.settle_and_remember(state, window).await;
    }

    /// 客户端模式的关窗：**先让客户端把话说完**。
    ///
    /// 下发 `ai_stop` 之后，客户端的收尾（停识别 → 板端 `_plan_flush` 落盘 → 扫盘 →
    /// `ai_detect` / `ai_alert` / `ai_end`）才真正开始，本窗口的结论（含证据图）就在
    /// 这几百毫秒到几秒里回来。以前这里立刻 `settle_no_hit` 判「0 ≠ N」，那条真结论
    /// 回来时窗口已经没了，被当成失效上报直接丢弃：群里既写错数量、也丢了命中帧。
    ///
    /// 所以：窗口标成 `closing` 留在 `active` 里（迟到的上报还能归到它身上），超时
    /// `CLOSE_GRACE` 或客户端 `ai_end` 到了才结算（后者在 [`Self::on_client_end`]）。
    async fn close_client(&self, state: &AppState, device_code: &str, reason: &str) {
        let (stop, scope, window_id) = {
            let mut guard = self.active.lock().await;
            let Some(window) = guard.as_mut() else {
                return;
            };
            // 窗口是进程级单例：别的设备的终态/进度不应该把当前设备的窗口关掉
            if window.device_code != device_code {
                return;
            }
            if window.closing.is_some() {
                // 已经收尾过（先「已离开航点」、后任务终态）：`ai_stop` 也发过了
                return;
            }
            window.closing = Some(reason.to_string());
            info!(
                "航点 AI 识别窗口关闭（{reason}）：任务 {} 航点 {}「{}」，等客户端回报结论（最多 {}s）",
                window.task_code,
                window.point_index,
                window.point_name,
                CLOSE_GRACE.as_secs()
            );
            (window.stop.clone(), window.scope, window.window_id.clone())
        };
        // `scope` / `windowId` 告诉客户端「关的是哪一个窗口」：离开航点那一帧客户端可能
        // 正在给下一段（scope=leg）开窗，不能把那条在途请求一起去重掉（2026-12-22
        // `TK-1222-43`）。
        let _ = crate::device::gateway::send_message_to_device(
            &state.device_connections,
            device_code,
            "ai_stop",
            json!({ "reason": reason, "scope": scope, "windowId": window_id }),
        )
        .await;
        spawn_close_grace(state.clone(), stop);
    }

    /// 结算一个窗口（「一个都没找到」记账）+ 留痕。
    ///
    /// 关窗、宽限期到点、被新航点顶替都走这里：判定规则只有 [`settle_no_hit`] 一份。
    async fn settle_and_remember(&self, state: &AppState, window: Window) {
        let enough = watched_enough(&window.primary().cfg, window.watched());
        // 每个动作各结算结论：板端多个模型同时识别，各自的检查数量 / 告警规则不同
        for action in &window.actions {
            let hit_count = action.hits.lock().await.len();
            let hit_seen = hit_count > 0;
            settle_no_hit(
                state,
                &action.cfg,
                hit_seen,
                &action.alerted,
                &action.notified,
                enough,
                hit_count,
            )
            .await;
        }
        self.remember(window).await;
    }

    /// 把一个刚关掉的窗口记到 `recent` 里（只留 30 分钟 / 最近 32 个）。
    ///
    /// 迟到的证据图（`ai_evidence`）要靠它找到「本窗口哪条告警还没图」。
    async fn remember(&self, window: Window) {
        let window_id = window.window_id.clone();
        let device_code = window.device_code.clone();
        let mut recent = self.recent.lock().await;
        recent.retain(|item| item.closed_at.elapsed() < RECENT_WINDOW_TTL);
        recent.push(ClosedWindow {
            window_id,
            device_code,
            closed_at: Instant::now(),
            window,
        });
        let overflow = recent.len().saturating_sub(RECENT_WINDOW_KEEP);
        if overflow > 0 {
            recent.drain(..overflow);
        }
    }

    /// 给一张迟到的证据图认领“该归到哪条告警”：返回告警码，并把这条检出标成「已带图」。
    ///
    /// 先看还开着的窗口，再看刚关掉的（`recent`）——后者才是常态，因为平台
    /// 「已离开航点」关窗在先，客户端收尾扫盘在后（见 [`ClosedWindow`]）。
    ///
    /// `label` = 这张图是哪一类的（新版客户端都带）：一个窗口里两类告警都先发卡片、
    /// 后补图时（航段窗口尤其常见），按类别认领才不会把垃圾桶那张图挂到灭火器那条上。
    /// 带了类别却找不到那条检出（已被清 / 类别对不上）就**不补**——宁可少一张图，
    /// 也不能把别人的画面挂上去。
    async fn claim_alert_for_evidence(
        &self,
        device_code: &str,
        window_id: &str,
        label: Option<&str>,
    ) -> Option<String> {
        let label = label.map(str::trim).filter(|label| !label.is_empty());
        {
            let guard = self.active.lock().await;
            if let Some(window) = guard.as_ref()
                && window.device_code == device_code
                && (window.window_id.is_empty() || window.window_id == window_id)
            {
                // 多模型：按顺序在每个动作的检出里找这条（带类别就只认那一类）
                for action in &window.actions {
                    let mut hits = action.hits.lock().await;
                    if let Some(hit) = claim_hit(&mut hits, label) {
                        hit.image = true;
                        return hit.alert_code.clone();
                    }
                }
                return None;
            }
        }
        let recent = self.recent.lock().await;
        let closed = recent.iter().rev().find(|item| {
            item.device_code == device_code
                && (window_id.is_empty() || item.window_id == window_id)
                && item.closed_at.elapsed() < RECENT_WINDOW_TTL
        })?;
        for action in &closed.window.actions {
            let mut hits = action.hits.lock().await;
            if let Some(hit) = claim_hit(&mut hits, label) {
                hit.image = true;
                return hit.alert_code.clone();
            }
        }
        None
    }

    /// 数量结论（`ai_alert` / `ai_count`）归属的窗口与动作：**先看还开着的，再看
    /// 刚关掉 / 被顶替的 `recent`**。
    ///
    /// 板端航段数量核对的结论只在窗口收口 `_plan_flush` 落盘：客户端停识别 / 换窗口
    /// 之后才把 `ai_alert` / `ai_count` 补上来，这时平台可能已经把窗口摘掉（收尾宽限
    /// 到期）或被下一个航点的新窗口顶替（`active` 已经是别人）。只看 `active`
    /// 会把真正的数量结论丢掉（航段数量任务 0 命中除外，那条走 `settle_no_hit`）。
    pub(crate) async fn resolve_count_action(
        &self,
        device_code: &str,
        window_id: &str,
        action_index: Option<i64>,
    ) -> Option<(WindowConfig, Arc<AtomicBool>, Option<i64>, String)> {
        let from_window = |window: &Window| {
            window.action(action_index).map(|action| {
                (
                    action.cfg.clone(),
                    action.alerted.clone(),
                    action.cfg.expect_count,
                    action.cfg.check_type.clone(),
                )
            })
        };
        {
            let guard = self.active.lock().await;
            if let Some(window) = guard.as_ref()
                && window.device_code == device_code
                && (window.window_id.is_empty() || window.window_id == window_id)
                && let Some(found) = from_window(window)
            {
                return Some(found);
            }
        }
        let recent = self.recent.lock().await;
        let closed = recent.iter().rev().find(|item| {
            item.device_code == device_code
                && (window_id.is_empty() || item.window_id == window_id)
                && item.closed_at.elapsed() < RECENT_WINDOW_TTL
        })?;
        from_window(&closed.window)
    }
}

/// 从本窗口的检出里挑「这张图该归的那条」：带了类别就只认那一类。
///
/// 不带类别（老客户端）保持原样：本窗口最近一条还没带图的检出。
fn claim_hit<'a>(hits: &'a mut [Hit], label: Option<&str>) -> Option<&'a mut Hit> {
    match label {
        Some(label) => hits
            .iter_mut()
            .rev()
            .find(|hit| !hit.image && hit.label == label),
        None => hits.iter_mut().rev().find(|hit| !hit.image),
    }
}
