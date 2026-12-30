//! 航点 AI 识别（设备端）
//!
//! 为什么放在客户端而不是业务平台：
//!
//! - 板端 Agent（背包 FastAPI，`http://127.0.0.1:8000`）只在内网可达。正式环境的
//!   业务平台在公网，服务端直连 Agent 必然超时（现场表现是「配了 AI 识别却从来没
//!   告警」）；而本客户端就跑在板子（`.246`）上，`127.0.0.1` 一定通。
//! - 到点判定本来就在本地：5009 快照的 `stage` / `detail.last_arrived_point` 就是
//!   客户端翻译成业务进度的，顺手拿来做触发点。
//!
//! 职责边界（**决策仍在服务端**，避免两处阈值/场景规则各说一套）：
//!
//! 1. 到点：本模块探测 Agent 的模型目录与运行态，把「动作参数 + 模型目录」上报
//!    平台（`ai_point`）；
//! 2. 平台用同一套 `resolve_scene` / `parse_conf` / 窗口时长规则算出场景、类别、
//!    置信度、窗口秒数，下发 `ai_start`；
//! 3. 本模块照着启停 Agent、读 SSE，把**超过阈值且本窗口没报过**的类别逐条上报
//!    （`ai_detect`），窗口结束再上报 `ai_end`；
//! 4. 告警落库、企业微信推送仍由服务端做。
//!
//! 已知边界（与服务端版本一致）：
//!
//! - Agent 是单路单任务，窗口进程内唯一：新窗口顶替旧窗口；操作员在「实时视频」
//!   页手动开的识别只做热更新（`/api/detect/config`），窗口结束**不会**把它停掉；
//! - Agent 连不上时只打 WARN 并跳过，巡检照常跑完（识别失败不影响任务）。

use super::route_actions::RouteActions;
use crate::net::wire::{WsMessage, send};
use robodog_device_client::core::config::Config;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::Instant;
use tracing::{debug, info, warn};

/// 探测用的短超时：Agent 与客户端同机，3s 足够；超时就按「没接背包」处理
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// 证据图体积上限（**原图字节**）：企业微信图片消息的硬限制是 2MB，超了整条被拒。
/// 板端 `dogcam_*.jpg`（1080p 抓拍）通常几百 KB，真超了就不带图（卡片里仍有路径）。
const EVIDENCE_IMAGE_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 存证图的「新鲜度」余量：只有 mtime 在本轮窗口开始（减这个余量）之后的图才认。
/// 板端写图和 SSE 事件之间差几百毫秒，留 5s 免得刚写下的图被当成上一轮的。
const EVIDENCE_MTIME_SLACK: Duration = Duration::from_secs(5);
/// 检出「等证据图」的上限：命中帧不是检出那一刻就落盘的，板端要先连采
/// `DETECT_PLAN_COUNT_SAMPLE`（默认 3）帧命中、画框存证，再发带 `evidence` 的
/// `plan_hit`。2026-11-18 现场那次（垃圾桶模型 0.05 阈值）：第一帧检出 18:54:48.8，
/// 命中帧不连续，第二/三帧到 18:54:53.0 才凑够，图 18:54:53.7 落盘——比检出晚
/// **4.6s**。所以命中先挂起等 `plan_hit`，最多等这么久；还是等不到就先发卡片保告警。
const EVIDENCE_PENDING_WAIT: Duration = Duration::from_secs(8);
/// 标记视频体积上限（原文件字节）：企业微信普通文件消息（`msgtype=file`）硬上限 20MB。
const EVIDENCE_VIDEO_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// 等板端后台线程把带框标记视频拼完的上限：`ai_video.py` 收口后在后台线程
/// 逐帧画框 + ffmpeg 拼 mp4（几秒；本地模型 3fps 判过的帧可到 120 张，板端并行画框
/// 后也要十几秒，留 45s 免得本地模型视频还没写完就被判超时）。
const EVIDENCE_VIDEO_WAIT: Duration = Duration::from_secs(45);
/// 板端存证根目录（`detect_jobs`）的默认位置：Agent 把命中帧写在
/// `<jobs_dir>/<planId>/pt<航点下标>/` 下。
///
/// 板子上的部署路径不止一种（官方镜像 `/root/backpack_dashboard/backend`；
/// 现场那台 `.246` 2026-11-20 从 `/root/261113/backpack_dashboard/backend` 迁到了
/// `/opt/xjpt/backpack_dashboard/backend`，旧路径已删），所以这里只是「先试的候选」，
/// 真正以板端 `plan_hit.evidence` 反推出来的目录为准（见 [`jobs_root_from_evidence`]）；
/// 也可以直接配 `[ai] jobs_dir` / `ROBODOG_AI_JOBS_DIR` 钉死。
const DEFAULT_JOBS_DIRS: [&str; 3] = [
    "/root/backpack_dashboard/backend/detect_jobs",
    "/opt/xjpt/backpack_dashboard/backend/detect_jobs",
    "/root/261113/backpack_dashboard/backend/detect_jobs",
];
/// 计划跑完之后等窗口收尾的重试节奏：任务终态时最后一个窗口可能还在收尾
/// （停识别 → 板端 `_plan_flush` 落盘 → 扫盘补图，见 [`AiPatrol::finish`]），
/// 那段代码还在读存证图，删早了会把还没推出去的图毁掉。
const PLAN_CLEANUP_RETRY: Duration = Duration::from_secs(5);
/// 计划收尾最多等这么久（24 × 5s）：窗口一直不收尾就先留着，交给下次启动的
/// [`AiPatrol::sweep_stale_plans`]。
const PLAN_CLEANUP_ATTEMPTS: usize = 24;
/// 启动时兜底清理的年龄阈值：`detect_jobs` 下超过这么久没动过的计划目录，说明
/// 「那次计划收尾没跑到」（客户端被 kill / 断电 / 老版本只删推过图的航点）。
/// 这里全是临时存证（画框 JPG + `result.json`，图已经进过企业微信群），留 3 天
/// 只是为了出问题还能人工翻一翻。
const STALE_PLAN_AGE: Duration = Duration::from_secs(3 * 24 * 3600);
/// 启停识别要等模型加载（板端实测 1~3s），给足余量
const ACTION_TIMEOUT: Duration = Duration::from_secs(60);
/// SSE 单条缓冲上限：Agent 事件每条几十字节，超过说明流里没有 `\n\n`，丢弃重来
const SSE_BUF_LIMIT: usize = 64 * 1024;
/// 航段 AI 识别「近距离」判定：画框近侧边进入所选方位、占画面该轴 `fraction` 才算近。
/// 默认方位画面下方、默认范围 1/3（`y2 >= 画面高度 × 2/3`，历史行为）；支持上/下/左/右。
pub(crate) const DEFAULT_LEG_NEAR_ZONE: &str = "bottom";
/// 航段近距离默认范围：所选方位占画面该轴的 1/3（历史行为）。
pub(crate) const DEFAULT_LEG_NEAR_FRACTION: f64 = 1.0 / 3.0;
/// 航段近距离范围允许区间（5% ~ 95%），越界按边界钳制。
pub(crate) const LEG_NEAR_FRACTION_MIN: f64 = 0.05;
pub(crate) const LEG_NEAR_FRACTION_MAX: f64 = 0.95;
/// 航段目标占比过滤缺省下限（开关打开时的默认最小值，2% 面积）
pub(crate) const DEFAULT_LEG_MIN_BOX_RATIO: f64 = 0.02;
/// 航段目标占比过滤缺省上限（开关打开时的默认最大值，100% 面积）
pub(crate) const DEFAULT_LEG_MAX_BOX_RATIO: f64 = 1.0;
/// 航段 AI 识别采集频率（秒）：同一类别默认每 10 秒采集 / 上报一次。
pub(crate) const DEFAULT_LEG_ALERT_INTERVAL_SECS: u64 = 10;
/// 到点后最多等这么久「真正停稳」（5009 `patrol.waiting`）。
///
/// 5009 的 `patrol.point_arrived` 只是「位置到了」：本体随后还要原地转到路线里配的
/// `heading` 才进 `patrol.waiting`（= 真正开始停留）。现场实测这段恒定 **2~3 s**
/// （2026-11-25 15:31 广汇二期 `gh-test2` / `TK-1125-19`：15:31:40.39 到点 →
/// 15:31:43.36 才 `waiting`，当天每个航点都一样），那几秒画面在转：推理出来基本是
/// 无效帧，还会误检（数量任务更麻烦：转动扫过的瞬时命中会被算进结论）。
///
/// 所以窗口分两步（见 `run_window`）：
///
/// 1. 到点就来——板端先**预热**（RKNN 模型 / 抓帧 / 画框 OSD 都在这 3s 里起来，
///    不占额外时间），但不登记航点计划；
/// 2. **停稳后才开始算**：此时才把计划（`plan_id` / 数量核对 / 存证）热更新给板端、
///    才开始读 SSE —— 转身那几秒的帧不进结论。
///
/// 老本体 / 某些场景不报 `waiting` 时由这个 grace 兜底（退回“到点就开始算”），
/// 另有一条更早的放行：本体阶段越过到点（`photographing` / `point_completed`）。
const WAITING_GRACE: Duration = Duration::from_secs(5);

/// 识别窗口挂在哪儿：决定**开窗 / 关窗时机**（与 `lights::LightScope` 同一套写法）。
///
/// - [`AiScope::Point`]：航点动作（`points[].actions[]`）——到点开、**离开航点就关**；
/// - [`AiScope::Leg`]：航段动作（`legs[].actions[]` / `returnLeg.actions[]`）——
///   **离开起点航点（起步）才开**、走完这一段（到达下一个航点）才关。
///   到点那一刻不开：那时狗还要跑航点的作业（拍照 / 停留），而窗口要跟着「这一路」走。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiScope {
    /// 航点动作
    #[default]
    Point,
    /// 航段动作
    Leg,
}

impl AiScope {
    /// 载荷 / 日志里的英文名（与服务端 `ai_point.scope` 一致）
    pub fn as_str(self) -> &'static str {
        match self {
            AiScope::Point => "point",
            AiScope::Leg => "leg",
        }
    }

    /// 中文名（日志 / 告警文案）
    pub fn label(self) -> &'static str {
        match self {
            AiScope::Point => "航点",
            AiScope::Leg => "航段",
        }
    }

    /// 解析载荷 / 配置里的 scope：`leg` 之外一律当航点（老平台 / 老客户端没有这个字段）
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(text) if text.eq_ignore_ascii_case("leg") => AiScope::Leg,
            Some(text) if text.eq_ignore_ascii_case("point") => AiScope::Point,
            _ => AiScope::Point,
        }
    }
}

/// 路线里一个航点 / 航段的「AI 识别」动作
/// （航点来自 `routeData.points[]`，航段来自 `routeData.legs[]` / `returnLeg`）。
#[derive(Debug, Clone, PartialEq)]
pub struct AiPoint {
    /// 下标（0-based）：航点动作 = 航点下标；航段动作 = **起点航点下标**
    /// （`legs[i]` 从 P{i+1} 出发）
    pub index: i64,
    /// 挂在航点上还是航段上（决定开窗 / 关窗时机）
    pub scope: AiScope,
    pub name: String,
    /// 航点停留时长：**航段动作恒为 0**（段级窗口不按停留时长算）
    pub dwell: i64,
    /// 动作 `param`：历史数据 / 手填的中文提示（「灭火器 · 灭火器」）
    pub hint: String,
    /// 动作 `scene`：编辑器从「实时视频 → AI 识别」模型目录里选的模型包 id
    pub scene: Option<String>,
    /// 动作 `aiEngine`：推理引擎 `local`（板端 RKNN，默认）/ `cloud`（云端视觉大模型）/
    /// `hybrid`（本地先筛 + 低置信度才发云端确认）
    pub engine: String,
    /// 动作 `aiCloudModel`：云端引擎用哪个模型（空 = 板端 `DASHSCOPE_MODEL` 默认；
    /// 例如 `deepseek-v4.1-flash-1214` / `qwen3.8-omni-flash`）
    pub cloud_model: Option<String>,
    /// 动作 `aiLabelNotes`：自定义标签说明 `{标签: 补充说明}`（云端 / 混合引擎写进提示词）
    pub label_notes: HashMap<String, String>,
    /// 动作 `labels`：勾选的识别类别（Agent 的 label `name`）
    pub labels: Vec<String>,
    /// 动作 `threshold` 原文（「置信度 ≥ 0.35」），由服务端解析
    pub threshold: String,
    /// 动作 `expectCount`：检查目标数量（数量任务必填；存在性任务不参与判定）
    pub expect_count: Option<i64>,
    /// 任务类型：`exist` = 检测是否存在 / `count` = 检测数量是否正确
    pub check_type: String,
    /// 动作 `alertWhenMissing`：老字段（`exist` 未检出时告警，新平台映射为 `alertOn=missing`）
    ///
    /// 客户端不判定告警，只把配置转给平台（告警文案/去重都在服务端）。
    pub alert_when_missing: bool,
    /// 动作 `notifyWhenCountOk`：老字段（`count` 数量一致时也通知；新平台字段 `notifyWhenOk`）
    ///
    /// 只影响「要不要把板端的 `plan_hit.count_ok=true` 转成 `ai_count`」；
    /// 平台收到后**只推群消息，不落告警、不建工单**（见 `server/src/alert/notify/`）。
    pub notify_when_count_ok: bool,
    /// 动作 `aiCameras`（多选，新字段）/ `aiCamera`（单选，历史数据）：这个航点 /
    /// 航段用哪几路识别（`dogcam` / `cam0`~`cam3`）
    ///
    /// 空 = 没配（历史路线）：随 `ai_point` 不带 `aiCameras` / `aiCamera`，平台也就不下发
    /// `cams`，板端用它自己那几路。挡住机器狗前置的现场靠它把 AI 换到背包相机。
    pub cameras: Vec<String>,
    /// 同一个航点 / 航段里的第几个 AI 动作（0 基，按路线 `actions[]` 的顺序）。
    ///
    /// 平台据此挑路线里的第几个动作（`ai_point.actionIndex`），告警去重键也要带上它，
    /// 否则同一个点上两个模型的「未检出 / 数量不一致」会互相顶掉。
    ///
    /// 新平台会把**整点的全部动作**放进同一个窗口（`ai_start.models`），板端一个模型
    /// 一个推理进程同时识别；只有**老平台**（没有 `models`）才按这个顺序一窗一动作
    /// 地推进（见 [`AiPatrol::advance`]）。
    pub ordinal: usize,
}

/// 解析 `routeData`（`{"points":[...]}`）里所有带 AI 识别动作的航点。
///
/// 没有 AI 动作的航点不进结果——到点时查不到就说明「这个点不用识别」。
/// **一个航点配了多个「AI 识别」动作时每个动作一条**（同 `index`、`ordinal` 递增），
/// 由 [`AiPatrol`] 按顺序各开一个窗口跑（板端单模型，不能同时跑）。
pub fn parse_ai_points(route_data: &Value) -> Vec<AiPoint> {
    let mut out: Vec<AiPoint> = Vec::new();
    for node in RouteActions::parse(route_data).points() {
        for (ordinal, action) in ai_actions(node.actions).enumerate() {
            out.push(ai_point_from_action(
                node.index,
                AiScope::Point,
                &node.name,
                node.dwell,
                ordinal,
                action,
            ));
        }
    }
    out
}

/// 一个节点上的全部 AI 识别动作（按路线里的顺序）。
fn ai_actions<'a>(actions: &'a [Value]) -> impl Iterator<Item = &'a Value> + 'a {
    actions.iter().filter(|action| {
        action
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(is_ai_kind)
    })
}

/// 解析 `routeData` 里所有带 AI 识别动作的**航段**。
///
/// - `legs[].actions[]` → 从 P{i+1} 出发那一段，下标用**起点航点下标**；
/// - `returnLeg.actions` → 返航段，起点是最后一个航点（闭环路线）。
///
/// 语义与航段录像 / 航段播报 / 航段灯一致：**起步（离开起点航点）才开窗，
/// 到达下一个航点（这一段走完）/ 任务终态 / 取消时关**。
/// 没有 AI 动作的航段不进结果。
pub fn parse_ai_legs(route_data: &Value) -> Vec<AiPoint> {
    let mut out: Vec<AiPoint> = Vec::new();
    for node in RouteActions::parse(route_data).legs() {
        let actions: Vec<&Value> = ai_actions(node.actions).collect();
        if actions.is_empty() {
            continue;
        }
        // 返航段与「从这里出发的段」撞了同一个起点（脏数据）：出发段优先
        if node.yields_to_start_leg(|index| out.iter().any(|leg| leg.index == index)) {
            continue;
        }
        // 航段解析出全部动作（按路线 `actions[]` 顺序）：新平台会把整段的全部模型放进
        // 同一个窗口（`ai_start.models`，板端一个模型一个进程同时识别）；老板端 / 老平台
        // 只跑第一个（平台按 `ai_point.agentMultiModel` 判断并写任务时间线留痕）。
        for (ordinal, action) in actions.into_iter().enumerate() {
            out.push(ai_point_from_action(
                node.index,
                AiScope::Leg,
                &node.name,
                0,
                ordinal,
                action,
            ));
        }
    }
    out
}

/// 一条 AI 动作 → [`AiPoint`]（航点 / 航段共用同一份字段解析）
fn ai_point_from_action(
    index: i64,
    scope: AiScope,
    name: &str,
    dwell: i64,
    ordinal: usize,
    action: &Value,
) -> AiPoint {
    AiPoint {
        index,
        ordinal,
        scope,
        name: name.to_string(),
        dwell,
        hint: action
            .get("param")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        scene: action
            .get("scene")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        engine: normalize_engine(action),
        cloud_model: normalize_cloud_model(action),
        label_notes: parse_label_notes(
            action
                .get("aiLabelNotes")
                .or_else(|| action.get("labelNotes")),
        ),
        labels: action
            .get("labels")
            .and_then(Value::as_array)
            .map(|labels| {
                labels
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        threshold: action
            .get("threshold")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        expect_count: parse_expect_count(action.get("expectCount")),
        check_type: normalize_check_type(
            action.get("checkType").and_then(Value::as_str),
            parse_expect_count(action.get("expectCount")),
        ),
        alert_when_missing: action
            .get("alertWhenMissing")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        notify_when_count_ok: action
            .get("notifyWhenCountOk")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        // 识别用哪几路：板端 `DETECT_ALLOWED_CAMS` 之外的名字由板端 `_norm_cams` 兜底，
        // 客户端**不再抄一份白名单**（多一个地方要同步）。多选优先，老单选字段兜底。
        cameras: parse_ai_cameras(action.get("aiCameras"), action.get("aiCamera")),
    }
}

/// 动作类型是不是「AI 识别」：与业务平台 `ai_patrol::is_ai_action` 同一规则
/// （含 `AI` 或 `识别`；「红外测温」这类不受影响）。
pub(crate) fn is_ai_kind(kind: &str) -> bool {
    kind.to_ascii_uppercase().contains("AI") || kind.contains("识别")
}

/// 完整动作上的判定（带 `type` 字段的 `Value`）：测试用
#[cfg(test)]
fn is_ai_action(action: &Value) -> bool {
    action
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(is_ai_kind)
}

/// 从 `ai_points` 里取指定下标的**第一个** AI 动作（单测里断言「这个点有没有 AI」用）。
#[cfg(test)]
pub fn ai_point_at(points: &[AiPoint], index: i64) -> Option<&AiPoint> {
    points.iter().find(|point| point.index == index)
}

/// 指定下标上的全部 AI 动作，**按 `ordinal` 排序**（= 路线 `actions[]` 的顺序）。
///
/// 一个航点配了几个「AI 识别」就返回几条：客户端按顺序各开一个窗口
/// （见 [`AiPatrol::point_arrived`] / [`AiPatrol::advance`]）。
pub fn ai_points_at(points: &[AiPoint], index: i64) -> Vec<&AiPoint> {
    let mut found: Vec<&AiPoint> = points.iter().filter(|point| point.index == index).collect();
    found.sort_by_key(|point| point.ordinal);
    found
}

/// 5009 阶段是否仍在航点上：与业务平台 `ai_patrol::is_point_stage` 同一规则。
///
/// 窗口时长跟着停留时间算（不再截断成 30 s），所以「离开航点」必须由阶段来收口：
/// `patrol.navigating` / `patrol.returning*` 这些一出现就关窗，否则相机会把路过的
/// 东西当成这个点的目标。
///
/// `navigation.succeeded`（与 `goal_arrived` / `settling`）也是「在航点上」：导航模式的
/// 到点收尾 / 段完成阶段 `lifecycle` 还是 `running`，狗**还站在点上**，后面还有
/// `hold_at_point` 停留，点级窗口必须继续活。2026-12-02 `TK-1202-28`：本体到点后连发
/// `goal_arrived` → `settling`，这两个阶段不在白名单里就会被当成「已离开航点」，
/// 点级 AI 窗口开了 300ms 就被关掉（一帧都没识别完），现场表现就是「只有航段有告警、
/// 航点一条都没有」。
pub fn is_point_stage(stage: &str) -> bool {
    matches!(
        stage,
        "patrol.point_arrived"
            | "patrol.waiting"
            | "patrol.photographing"
            | "patrol.point_completed"
            // 导航模式（`5000 kind=2`）：每个目标点到达时本体会发这个阶段。
            // 段尾航点就停在这里等客户端做作业；中间纯导航点没有动作表，什么都不做。
            | "navigation.goal_arrived"
            | "navigation.settling"
            | "navigation.succeeded"
    )
}

/// 5009 阶段是不是「在航点上」：与业务平台 `ai_patrol::is_arrival_stage` 同一规则。
///
/// 同一个点会连报多帧（`point_arrived` 一次，`waiting` 每秒数次），
/// 去重交给 [`AiPatrol::point_arrived`] 里的 `requested` 记录。
pub fn is_arrival_stage(stage: &str) -> bool {
    matches!(
        stage,
        // 导航模式：每个目标点到达（`detail.last_arrived_goal.index`）。
        // 与巡检的 `patrol.point_arrived` 同一语义，到点作业从这里开。
        "patrol.point_arrived" | "patrol.waiting" | "navigation.goal_arrived"
    )
}

/// 推理引擎归一化：`local`（板端 RKNN）/ `cloud`（云端视觉大模型）/
/// `hybrid`（本地先筛 + 低置信度才发云端确认）。
/// 路线动作写得宽一点（`ai` / `云端` / 中文）也认；未知值一律回落 `local`。
pub(crate) fn normalize_engine(action: &Value) -> String {
    let raw = action
        .get("aiEngine")
        .and_then(Value::as_str)
        .or_else(|| action.get("engine").and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    // 混合引擎先判：中文别名「本地+云端确认」里也含「云端」。
    if matches!(
        raw.as_str(),
        "hybrid"
            | "mixed"
            | "auto"
            | "local_first"
            | "local+cloud"
            | "local_cloud"
            | "local-cloud"
            | "hybrid_confirm"
    ) || raw.contains("混合")
        || raw.contains("本地优先")
        || (raw.contains("本地") && raw.contains("云端"))
    {
        return "hybrid".to_string();
    }
    match raw.as_str() {
        "cloud" | "ai" | "vlm" | "llm" | "dashscope" | "qwen" => "cloud".to_string(),
        _ if raw.contains("云端") || raw.contains("大模型") => "cloud".to_string(),
        _ => "local".to_string(),
    }
}

/// 航段近距离判定方位归一化：`bottom`（默认）/ `top` / `left` / `right`。
/// 接受中文别名（上/下/左/右等），未知值一律回落 `bottom`（老平台行为不变）。
pub(crate) fn normalize_leg_near_zone(value: Option<&str>) -> String {
    let text = value
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    match text.as_str() {
        "top" | "up" | "上方" | "上" => "top",
        "left" | "左方" | "左" | "左侧" => "left",
        "right" | "右方" | "右" | "右侧" => "right",
        "bottom" | "down" | "下方" | "下" | "底部" => "bottom",
        _ => DEFAULT_LEG_NEAR_ZONE,
    }
    .to_string()
}

/// 航段近距离范围归一化：非有限 / 缺省回落 1/3，其余钳制到 5%~95%。
pub(crate) fn normalize_leg_near_fraction(value: Option<f64>) -> f64 {
    value
        .filter(|fraction| fraction.is_finite())
        .map(|fraction| fraction.clamp(LEG_NEAR_FRACTION_MIN, LEG_NEAR_FRACTION_MAX))
        .unwrap_or(DEFAULT_LEG_NEAR_FRACTION)
}

/// 航段目标占比上限归一化：非有限 / 缺省回落 100%，其余钳制到 0%~100%。
pub(crate) fn normalize_leg_max_box_ratio(value: Option<f64>) -> f64 {
    value
        .filter(|ratio| ratio.is_finite())
        .map(|ratio| ratio.clamp(0.0, DEFAULT_LEG_MAX_BOX_RATIO))
        .unwrap_or(DEFAULT_LEG_MAX_BOX_RATIO)
}

/// 航段目标占比范围归一化：钳制后若 min > max 自动互换（与服务端 / 板端同口径）。
pub(crate) fn normalize_leg_box_ratio_range(min: f64, max: f64) -> (f64, f64) {
    let lo = if min.is_finite() {
        min.clamp(0.0, 0.95)
    } else {
        DEFAULT_LEG_MIN_BOX_RATIO
    };
    let hi = normalize_leg_max_box_ratio(Some(max));
    if lo > hi { (hi, lo) } else { (lo, hi) }
}

/// 云端模型名：路线动作 `aiCloudModel`（新字段）/ `cloudModel` / `model` 都认。
/// 空 / 非字符串 → `None`（板端用自己的默认模型）。
pub(crate) fn normalize_cloud_model(action: &Value) -> Option<String> {
    for key in ["aiCloudModel", "cloudModel", "model"] {
        if let Some(text) = action.get(key).and_then(Value::as_str) {
            let text = text.trim();
            if !text.is_empty() {
                return Some(text.chars().take(120).collect());
            }
        }
    }
    None
}

/// 标签说明（内置 / 自定义类别均可）：路线动作 `aiLabelNotes`（新字段）/ `labelNotes` 都认。
/// 空 / 非对象 → 空表；键 trim（≤64）、值 trim（≤500，与前端 / ai_label_memory 一致），最多 50 条。
pub(crate) fn parse_label_notes(value: Option<&Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(map) = value.and_then(Value::as_object) else {
        return out;
    };
    for (key, raw) in map {
        let name = key.trim();
        let Some(note) = raw.as_str().map(str::trim).filter(|note| !note.is_empty()) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        out.insert(
            name.chars().take(64).collect(),
            note.chars().take(500).collect(),
        );
        if out.len() >= 50 {
            break;
        }
    }
    out
}

/// 一个航点 / 航段上同时识别的一个模型（`ai_start.models[]`）。
///
/// 板端一个模型一个推理进程、同一帧同时识别，所以一个窗口里可以有多个模型；
/// 每个模型有自己的类别 / 阈值 / 数量核对规则，检出按 `task` + `actionIndex` 归位。
#[derive(Debug, Clone, PartialEq)]
pub struct AiModel {
    /// 这是节点上的第几个「AI 识别」动作（0 基，与路线 `actions[]` 顺序一致）
    pub action_index: i64,
    /// 板端模型名（= 场景 id），`/api/detect/start|config` 的 `models[*].task`
    pub task: String,
    /// 推理引擎：`local`（板端 RKNN）/ `cloud`（云端视觉大模型）/ `hybrid`（本地先筛 + 云端确认）
    pub engine: String,
    /// 云端引擎用哪个模型（`models[*].model`；空 = 板端默认 `DASHSCOPE_MODEL`）
    pub cloud_model: Option<String>,
    /// 自定义标签说明（`models[*].labelNotes`）：云端 / 混合引擎写进提示词当判定依据
    pub label_notes: HashMap<String, String>,
    /// 这个模型勾选的类别（空 = 该模型全部类别）
    pub labels: Vec<String>,
    pub conf: f64,
    /// `exist` / `count`
    pub check_type: String,
    pub expect_count: Option<i64>,
    pub alert_when_missing: bool,
    pub notify_when_count_ok: bool,
    /// 这个动作自己的识别相机（`models[*].cams`，路线动作 `aiCameras`）。
    ///
    /// 空 = 平台没给（老平台）/ 只按窗口 `cams`（主动作）跑，行为与以前一致；
    /// 非空时板端只跑这几路 —— 同一航点两个动作「右前识别 / 右后识别」各看各的，
    /// 不再把两个模型都摧到主动作那几路上（2026-12-14 现场 P9）。
    pub cams: Vec<String>,
    /// 这个动作自己的航段策略（`models[*].legNearZone` / `legNearFraction` /
    /// `legAlertInterval` / `legBoxRatioEnabled` / `legMinBoxRatio` / `legMaxBoxRatio`，
    /// 路线动作 `aiLegNearZone` 等）。
    ///
    /// 航段上一个窗口可以同时跑多个模型，每个动作可以配不同的近距方位 / 采集间隔 /
    /// 目标占比过滤：平台下发了就用它，没发（老平台）保持窗口级那份。
    pub leg_box_ratio_enabled: Option<bool>,
    pub leg_min_box_ratio: Option<f64>,
    pub leg_max_box_ratio: Option<f64>,
    pub leg_near_zone: Option<String>,
    pub leg_near_fraction: Option<f64>,
    pub leg_alert_interval_secs: Option<u64>,
}

/// 平台下发的开窗指令（`ai_start`）
#[derive(Debug, Clone, PartialEq)]
pub struct AiStart {
    pub window_id: String,
    /// `start` = 新开识别；`config` = 已有识别在跑，只热更新参数
    pub action: String,
    /// 窗口挂在航点还是航段（决定要不要等本体停稳：航段不需要）
    pub scope: AiScope,
    pub task: String,
    /// 推理引擎（主视图）：`local`（板端 RKNN，默认）/ `cloud`（云端视觉大模型）/
    /// `hybrid`（本地先筛 + 低置信度才发云端确认）
    pub engine: String,
    /// 云端模型名（顶层 `model`；空 = 板端默认 `DASHSCOPE_MODEL`）
    pub cloud_model: Option<String>,
    /// 自定义标签说明（顶层 `labelNotes` / `aiLabelNotes`）：云端 / 混合引擎写进提示词
    pub label_notes: HashMap<String, String>,
    /// 业务任务号 / 航点下标（窗口归属，用于 5009 高频帧去重与迟到事件丢弃）
    pub task_code: String,
    pub point_index: i64,
    /// 航点名 / 航段名（`ai_start.pointName`）：日志里点名用；老平台不带就是空
    pub point_name: String,
    /// 计划 id（= 业务任务号）：板端拿它建存证目录 `detect_jobs/<planId>/pt<下标>/`
    pub plan_id: String,
    /// 检查目标数量（数量任务必填）
    pub expect_count: Option<i64>,
    /// 任务类型：`exist` / `count`（旧平台不下发时按 expectCount 推断）
    pub check_type: String,
    /// 数量**一致**时是否也通知企业微信（动作 `notifyWhenCountOk`，平台据此判）
    pub notify_when_count_ok: bool,
    pub labels: Vec<String>,
    pub conf: f64,
    /// 用哪几路识别（`dogcam` / `cam0`~`cam3`，多选）。
    ///
    /// 空 = 平台没指定（路线动作没配相机）：**不下发 `cams`**，板端用它当前那几路
    /// ——操作员在「实时视频」里手动切到背包相机的选择就不会被每次开窗改回 dogcam。
    /// 平台下发 `cams` 数组（新）/ `cam` 单路（旧平台）都认。
    pub cams: Vec<String>,
    pub fps: u32,
    pub secs: u64,
    /// 板端媒体目录（中台参数配置 `media_picture_dir`，经业务平台下发）。
    /// 板端按它落图，「同步媒体」按同一目录回传；缺省时用板端 `MEDIA_DATA_DIR`。
    pub media_dir: Option<String>,
    /// 每个航点固定保存几帧（中台 `media_frames`，1~10）
    pub media_frames: Option<u32>,
    /// 航点自动采集总开关（中台 `media_capture_enabled`，默认关）：
    /// `Some(false)` 时板端只写告警证据图，不往媒体归档目录攒训练图；
    /// 老平台没这个字段（`None`）时按板端 / 老行为走。
    pub media_capture: Option<bool>,
    /// 开窗前 Agent 是否已在识别（操作员手动开的）：是则窗口结束不停它
    pub was_running: bool,
    /// 这个窗口里要**同时**识别的模型（新平台下发；老平台没有 = 用上面的单模型字段）
    pub models: Vec<AiModel>,
    /// 航段目标占比过滤开关（`legBoxRatioEnabled`，默认关；仅航段生效）
    pub leg_box_ratio_enabled: bool,
    /// 航段目标占比过滤下限（`legMinBoxRatio`，占整帧面积比例，默认 2%）
    pub leg_min_box_ratio: f64,
    /// 航段目标占比过滤上限（`legMaxBoxRatio`，占整帧面积比例，默认 100%）
    pub leg_max_box_ratio: f64,
    /// 航段近距离判定方位（`legNearZone`，默认 `bottom` = 画面下方）。
    pub leg_near_zone: String,
    /// 航段近距离范围（`legNearFraction`，默认 1/3，5%~95%）。
    pub leg_near_fraction: f64,
    /// 航段同类别采集 / 上报的间隔（秒，默认 10）。0 = 不按时间抑制。
    pub leg_alert_interval_secs: u64,
    /// 这个窗口属于节点上的第几个「AI 识别」动作（老平台 / 单模型 = 0）。
    /// 只用于回传 `ai_detect` / `ai_alert` / `ai_count` 时标明「归哪个动作」。
    pub action_index: i64,
    /// 这个窗口是不是「板端**同时**跑多个模型」（`run_window` 按 `multi_model` 决定，
    /// `model_views` 往下带到每个视图上）。
    ///
    /// 只有并行时点目录里的整帧存证才按 `<模型>__` 前缀分（`whole_frame_prefix`）：
    /// 切片降级 / 单模型时几个模型是**先后**跑的，扫目录不会串到别人身上。
    pub models_parallel: bool,
}

impl AiStart {
    pub fn from_value(value: &Value) -> Option<Self> {
        let window_id = value.get("windowId").and_then(Value::as_str)?.to_string();
        if window_id.trim().is_empty() {
            return None;
        }
        // 航段目标占比范围：钳制后 min > max 自动互换（与服务端 / 板端同口径）
        let (leg_min_box_ratio, leg_max_box_ratio) = normalize_leg_box_ratio_range(
            value
                .get("legMinBoxRatio")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_LEG_MIN_BOX_RATIO),
            value
                .get("legMaxBoxRatio")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_LEG_MAX_BOX_RATIO),
        );
        Some(Self {
            window_id,
            action: value
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("start")
                .to_string(),
            scope: AiScope::parse(value.get("scope").and_then(Value::as_str)),
            task: value
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            engine: normalize_engine(value),
            cloud_model: normalize_cloud_model(value),
            label_notes: parse_label_notes(
                value
                    .get("labelNotes")
                    .or_else(|| value.get("aiLabelNotes")),
            ),
            task_code: value
                .get("taskCode")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            point_index: value
                .get("pointIndex")
                .and_then(Value::as_i64)
                .unwrap_or(-1),
            point_name: value
                .get("pointName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            // 计划 id 以平台下发的 `planId` 为准，老平台没这个字段时退回 taskCode
            plan_id: value
                .get("planId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    value
                        .get("taskCode")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_default(),
            expect_count: parse_expect_count(value.get("expectCount")),
            check_type: normalize_check_type(
                value.get("checkType").and_then(Value::as_str),
                parse_expect_count(value.get("expectCount")),
            ),
            notify_when_count_ok: value
                .get("notifyWhenCountOk")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            labels: value
                .get("labels")
                .and_then(Value::as_array)
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            conf: value.get("conf").and_then(Value::as_f64).unwrap_or(0.5),
            cams: parse_ai_cameras(value.get("cams"), value.get("cam")),
            fps: value.get("fps").and_then(Value::as_u64).unwrap_or(3) as u32,
            media_dir: value
                .get("mediaDir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            media_frames: value
                .get("mediaFrames")
                .and_then(Value::as_u64)
                .map(|frames| (frames as u32).clamp(1, 10)),
            media_capture: value.get("captureEnabled").and_then(Value::as_bool),
            secs: value.get("secs").and_then(Value::as_u64).unwrap_or(15),
            was_running: value
                .get("wasRunning")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            models: value
                .get("models")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .enumerate()
                        .filter_map(|(index, item)| {
                            let task = item
                                .get("task")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|text| !text.is_empty())?;
                            Some(AiModel {
                                action_index: item
                                    .get("actionIndex")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(index as i64),
                                task: task.to_string(),
                                engine: normalize_engine(item),
                                cloud_model: normalize_cloud_model(item),
                                label_notes: parse_label_notes(
                                    item.get("labelNotes").or_else(|| item.get("aiLabelNotes")),
                                ),
                                labels: item
                                    .get("labels")
                                    .and_then(Value::as_array)
                                    .map(|labels| {
                                        labels
                                            .iter()
                                            .filter_map(Value::as_str)
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                conf: item.get("conf").and_then(Value::as_f64).unwrap_or(0.5),
                                check_type: normalize_check_type(
                                    item.get("checkType").and_then(Value::as_str),
                                    parse_expect_count(item.get("expectCount")),
                                ),
                                expect_count: parse_expect_count(item.get("expectCount")),
                                alert_when_missing: item
                                    .get("alertWhenMissing")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                notify_when_count_ok: item
                                    .get("notifyWhenCountOk")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                cams: parse_ai_cameras(item.get("cams"), item.get("cam")),
                                leg_box_ratio_enabled: item
                                    .get("legBoxRatioEnabled")
                                    .and_then(Value::as_bool),
                                leg_min_box_ratio: item
                                    .get("legMinBoxRatio")
                                    .and_then(Value::as_f64)
                                    .filter(|ratio| ratio.is_finite())
                                    .map(|ratio| ratio.clamp(0.0, 0.95)),
                                leg_max_box_ratio: item
                                    .get("legMaxBoxRatio")
                                    .and_then(Value::as_f64)
                                    .filter(|ratio| ratio.is_finite())
                                    .map(|ratio| normalize_leg_max_box_ratio(Some(ratio))),
                                leg_near_zone: item
                                    .get("legNearZone")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                                leg_near_fraction: item
                                    .get("legNearFraction")
                                    .and_then(Value::as_f64)
                                    .filter(|fraction| fraction.is_finite())
                                    .map(|fraction| normalize_leg_near_fraction(Some(fraction))),
                                leg_alert_interval_secs: item
                                    .get("legAlertInterval")
                                    .and_then(Value::as_u64)
                                    .map(|secs| secs.min(3600)),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            leg_box_ratio_enabled: value
                .get("legBoxRatioEnabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            leg_min_box_ratio,
            leg_max_box_ratio,
            leg_near_zone: normalize_leg_near_zone(
                value.get("legNearZone").and_then(Value::as_str),
            ),
            leg_near_fraction: normalize_leg_near_fraction(
                value.get("legNearFraction").and_then(Value::as_f64),
            ),
            leg_alert_interval_secs: value
                .get("legAlertInterval")
                .and_then(Value::as_u64)
                .map(|secs| secs.min(3600))
                .unwrap_or(DEFAULT_LEG_ALERT_INTERVAL_SECS),
            action_index: value
                .get("actionIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            // 由 `run_window` 按板端能不能并行识别决定，平台不下发
            models_parallel: false,
        })
    }

    /// 这个窗口要同时识别的模型；老平台（没有 `models`）就是单模型自己。
    pub fn model_views(&self) -> Vec<AiStart> {
        if self.models.is_empty() {
            return vec![self.clone()];
        }
        self.models
            .iter()
            .map(|model| {
                let mut view = self.clone();
                view.task = model.task.clone();
                view.engine = model.engine.clone();
                view.cloud_model = model.cloud_model.clone();
                view.label_notes = model.label_notes.clone();
                view.labels = model.labels.clone();
                view.conf = model.conf;
                view.check_type = model.check_type.clone();
                view.expect_count = model.expect_count;
                view.notify_when_count_ok = model.notify_when_count_ok;
                view.action_index = model.action_index;
                // 每个动作自己的识别相机：平台给了就用它（右前 / 右后各看各的）；
                // 老平台没有 `models[*].cams` 时保持窗口的主相机（改动前行为）。
                if !model.cams.is_empty() {
                    view.cams = model.cams.clone();
                }
                // 每个动作自己的航段策略（近距方位 / 采集间隔 / 目标占比过滤）：
                // 平台给了就用它，老平台没给时保持窗口级那份。
                if let Some(flag) = model.leg_box_ratio_enabled {
                    view.leg_box_ratio_enabled = flag;
                }
                if let Some(ratio) = model.leg_min_box_ratio {
                    view.leg_min_box_ratio = ratio;
                }
                if let Some(ratio) = model.leg_max_box_ratio {
                    view.leg_max_box_ratio = ratio;
                }
                let (min_ratio, max_ratio) = normalize_leg_box_ratio_range(
                    view.leg_min_box_ratio,
                    view.leg_max_box_ratio,
                );
                view.leg_min_box_ratio = min_ratio;
                view.leg_max_box_ratio = max_ratio;
                if let Some(zone) = model.leg_near_zone.as_deref() {
                    view.leg_near_zone = normalize_leg_near_zone(Some(zone));
                }
                if let Some(fraction) = model.leg_near_fraction {
                    view.leg_near_fraction = normalize_leg_near_fraction(Some(fraction));
                }
                if let Some(secs) = model.leg_alert_interval_secs {
                    view.leg_alert_interval_secs = secs;
                }
                // 单模型视图：`models` 只留自己（下游拼 `/api/detect` 的载荷时用）
                view.models = vec![model.clone()];
                view
            })
            .collect()
    }
}

/// 一条待上报的检出：类别 + 置信度 + **是哪一路相机拍的**。
///
/// 现场是多路（机器狗前置 `dogcam` + 背包四路 `cam0`~`cam3`，路线动作里还能多选），
/// 只写「检出灭火器」看不出该去哪一路画面回看（2026-12-03 现场反馈）。
/// 板端 `detect` 事件带 `cam` / `cam_title`，这里原样带下去，平台写进告警正文。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Detected {
    pub(crate) label: String,
    pub(crate) conf: f64,
    /// 板端相机 id（`dogcam` / `cam0`~`cam3`）
    pub(crate) cam: String,
    /// 板端给的中文名（`左后` / `机器狗前置`）；老板端没有这个字段时为空
    pub(crate) cam_title: String,
    /// 命中框面积占整帧面积的比例（`None` = 老板端事件没带坐标 / 尺寸）。
    ///
    /// 只用于航段窗口的「近距离才报 + 去重」策略，随 `ai_detect.boxRatio` 带回平台便于排查。
    pub(crate) box_ratio: Option<f64>,
    /// 云端模型给的判断原因（一句话；本地模型为空），随 `ai_detect.reason` 发给平台
    pub(crate) reason: String,
}

impl Detected {
    /// 日志 / 告警里怎么称呼这一路：`左后(cam3)`，只有 id 时就写 id。
    pub(crate) fn cam_label(&self) -> String {
        cam_label(&self.cam, &self.cam_title)
    }
}

/// 相机标注：`左后(cam3)` / `cam3` / 空串。
pub(crate) fn cam_label(cam: &str, title: &str) -> String {
    let cam = cam.trim();
    let title = title.trim();
    match (cam.is_empty(), title.is_empty()) {
        (true, _) => String::new(),
        (_, true) => cam.to_string(),
        _ if cam == title => cam.to_string(),
        _ => format!("{title}({cam})"),
    }
}

/// 窗口收尾要补的活（[`AiPatrol::consume`] → [`AiPatrol::finish`]）。
///
/// 板端命中帧不是检出那一刻就落盘：`_plan_frame` 要连采 3 帧命中才画框存证。命中帧
/// 稀疏时（2026-11-18 19:35 那次只命中 1 帧）采样要到窗口收尾 `_plan_flush` 才结束，
/// 所以图只能在停识别之后才拿到，收尾时按下面两种情况补：
///
/// - `pending`：卡片都还没发（命中后 8s 内没等到图），补发时直接带上图；
/// - `missing`：卡片早就发了（8s 兜底），图只能单独再发一条（`ai_evidence`）。
#[derive(Default)]
pub(crate) struct Leftover {
    /// 还没上报的检出（带是哪一路相机拍的）
    pending: Vec<Detected>,
    /// 卡片发出时没带上图的类别（按类别补 `ai_evidence`，别拿别人的画面顶替）
    missing: Vec<String>,
    /// 按类别落盘的命中帧（`evidence_by_label`）：`label → (路径, base64)`。
    ///
    /// 一个航点板端只写一张整帧图时，「检出车」「检出垃圾桶」两条告警会共用同一张图，
    /// 而那张图上往往只有其中一类的框。新版板端按类别另存一份，每类各用自己的图；
    /// 老板端没有这个字段（空表）就退回整帧图。
    label_evidence: HashMap<String, (String, String)>,
    /// 整帧图上画着哪几类（`plan_hit.counts`）：`None` = 不知道（老板端没这个字段）。
    ///
    /// 航段窗口里第二类命中常常比第一类晚几十秒甚至几分钟，那时板端的整帧图是
    /// **第一类**的（`_plan_write` 一个窗口只写一次，`plan["done"]` 之后不再写）：
    /// 拿它给后面那类当证据就是「两条告警一张图」（2026-12-03 现场 AL-1715 / AL-1716）。
    frame_labels: Option<HashSet<String>>,
    /// 本窗口已经随告警发过的证据图路径：航段窗口同类再次告警时不能把上一张
    /// 旧图再贴一遍（板端落新图后路径会变，见 `event_label_paths`）。
    used_paths: HashSet<String>,
    /// 本窗口是否收到过云端模型调用失败（`cloud_error`）。收尾 `ai_end` 带上它，
    /// 平台就不会把「云端全失败」当成「没找到 = 数量 0 ≠ N」。
    cloud_failed: bool,
    /// 本窗口的数量结论（`ai_alert` / `ai_count`）是否已经随 SSE 上报过。
    /// 板端 `_plan_flush` 在窗口收尾（停识别 / 换计划）时才发 `plan_hit`，SSE 往往已经
    /// 断开；收尾按板端 `result.json` 补发结论时靠它避免重复告警（同一窗口只发一条）。
    count_reported: bool,
}

/// 某一类的某张证据图是不是已经随告警 / 补图发过（键 = 类别 + 路径）。
pub(crate) fn evidence_used(label: &str, path: &str, used: &HashSet<String>) -> bool {
    used.contains(&format!("{label}\0{path}"))
}

/// 只把**这个类别还没发过**的证据图交出去：航段同类别再次告警不能贴上一张旧图，
/// 但不同类别共用同一张整帧图（老板端没有按类别存证）是正常回退，不能互相挡掉。
pub(crate) fn take_fresh_evidence<'a>(
    label: &str,
    found: Option<&'a (String, String)>,
    used: &mut HashSet<String>,
) -> Option<&'a (String, String)> {
    let found = found?;
    if !used.insert(format!("{label}\0{}", found.0)) {
        return None;
    }
    Some(found)
}

/// 当前窗口（进程内唯一：Agent 单路推理）
struct Window {
    id: String,
    task_code: String,
    /// 计划 id（= 业务任务号）：板端拿它建存证目录 `detect_jobs/<planId>/pt<下标>/`。
    /// 老平台不下发 `planId` 时等于 `task_code`（见 [`AiStart::from_value`]）。
    plan_id: String,
    point_index: i64,
    /// 航点 / 航段（去重、日志、收尾时机都看它）
    scope: AiScope,
    /// 停止信号：`notify_one` 留 permit，窗口任务即使在 `chunk().await` 里也能立刻醒
    cancel: Arc<Notify>,
    /// 同一个「停止」的布尔镜像（配合 [`Self::cancel`] 用）。
    ///
    /// 多模型时**每个模型各有一个消费者**在等 `cancel`，而 `Notify::notify_one` 只会
    /// 唤醒其中一个 —— 另一个要干等到窗口到期（8~18s），期间还会把「离开航点之后」
    /// 的画面算成这个点的检出。所以停窗时同时置位这个标志（+ `notify_waiters`），
    /// 消费者每轮循环先看它。
    cancelled: Arc<AtomicBool>,
}

/// 待清理的板端存证目标：（计划 id, 航点下标）
type CleanupTarget = (String, i64);

/// 「本体在这个点上已经停稳了」（5009 `patrol.waiting` / 过了到点阶段）。
///
/// 窗口在**到点**就开了（板端提前预热，见 [`WAITING_GRACE`]），但**计数/上报要等停稳**：
/// 存成（任务, 航点）是为了只认当前这个点（上一个点的标记不能用）。
type SettledPoint = (String, i64);

/// 一个节点（航点 / 航段）上待执行的 AI 动作队列。
///
/// 板端单模型（`--task` + `SWITCH`），同一时刻只能识别一个场景，所以一个节点配了多个
/// 「AI 识别」动作时只能按顺序各开一窗：本结构记着「这个节点是谁、一共几个、还剩哪些」。
struct ActionQueue {
    /// (任务号, 航点下标 / 航段起点下标, 航点还是航段)：换节点才重建队列
    key: (String, i64, AiScope),
    /// 这个节点一共配了几个 AI 动作（随 `ai_point.aiActions` 下发，平台据此平分停留）
    total: usize,
    /// 还没开过窗的动作（按路线 `actions[]` 的顺序）
    remaining: Vec<AiPoint>,
    /// 已经请求过、还没收尾的那个动作的 `ordinal`：它跑完之前不许开下一个。
    ///
    /// 没有这个标记时，「到点」的后续帧（`patrol.waiting` 每秒好几帧）会一路
    /// `advance` 下去：第一个动作刚请求完、窗口还没开，第二个 `ai_point` 就发出去了
    /// （两个模型同时开窗，板端单模型只能二选一）。
    in_flight: Option<usize>,
}

/// 航点 AI 识别运行态
pub struct AiPatrol {
    /// 板端 Agent 基地址（默认 `http://127.0.0.1:8000`）
    agent: String,
    enabled: bool,
    /// 平台配置（异步把标记视频上传到任务录像 / 换观看链接用；测试里可为空走老 base64 路）
    platform: Option<Arc<Config>>,
    probe: reqwest::Client,
    action: reqwest::Client,
    stream: reqwest::Client,
    window: Mutex<Option<Window>>,
    /// 已经为哪个 (任务, 下标, 航点/航段, 动作序号) 发过 `ai_point`：5009 每 500ms 一帧，
    /// 没有这个去重就会把同一个动作请求几十次。窗口建立或换点/结束时清掉。
    requested: Mutex<Option<(String, i64, AiScope, usize)>>,
    /// 当前节点上还没开过窗的 AI 动作（一个航点 / 航段配了多个「AI 识别」时按顺序来）。
    ///
    /// 板端 Agent 是单模型的（`--task` + `SWITCH`），同一时刻只能识别一个场景，所以不能
    /// 同时开几个窗口。队列在「同一个节点」的 5009 帧里保持不变（否则每帧都会从头重来），
    /// 换点 / 离开 / 终态时清掉。
    queue: Mutex<Option<ActionQueue>>,
    /// 本体已经在这个点停稳过（`patrol.waiting` / 阶段越过到点）：
    ///
    /// 窗口在到点就开了（板端提前预热），但计数/上报要等停稳 —— 见
    /// [`WAITING_GRACE`] 与 [`AiPatrol::wait_settled`]。
    settled: Mutex<Option<SettledPoint>>,
    /// 等停稳的兜底时长（生产是 [`WAITING_GRACE`]，测试里调小）
    settle_grace: Duration,
    /// 板端能不能**同时**跑多个模型（`/api/detect/status` 的 `multi_model`）。
    ///
    /// 新板端（`detect.py` 多进程）为 true：一个窗口里全部模型同时识别；
    /// 老板端（单进程 + `SWITCH`）为 false/未知：同一个窗口里按切片依次跑（降级），
    /// 停留时长不变、每个模型分到的时间少一些。每次到点探状态时顺手刷新。
    parallel: Mutex<Option<bool>>,
    /// 板端存证根目录（`detect_jobs`）：检出告警要的证据图从这里读。
    ///
    /// 三类来源，优先级从高到低：显式配置（`[ai] jobs_dir` / `ROBODOG_AI_JOBS_DIR`）→
    /// 板端 `plan_hit.evidence` 反推出来的真实根 → 内置默认候选
    /// （[`DEFAULT_JOBS_DIRS`]）。都没有就不带图，告警照发。
    /// 显式配置的值不会被板端事件覆盖（[`AiPatrol::jobs_dir_pinned`]）。
    jobs_dir: Mutex<Option<String>>,
    /// `jobs_dir` 是不是运维显式配的：配了就**不**被板端事件学到的新路径覆盖
    /// （现场可能把存证目录 bind-mount 到别处，客户端比板端日志更可信）
    jobs_dir_pinned: bool,
    /// 平台已经推完图、等窗口收尾才删的板端存证（计划 id, 航点下标）。
    ///
    /// 为什么不当场删：告警推送往往在窗口中间就完成了，那时板端可能还在写图，
    /// 客户端收尾时也要再扫一次存证目录补图（`ai_evidence`）。删早了会把还没推出去的
    /// 那张图毁掉——图只在板端，删了不可逆。所以窗口开着就先记账，收尾后再删
    /// （见 [`AiPatrol::cleanup_evidence`] / [`AiPatrol::finish`]）。
    pending_cleanup: Mutex<Vec<CleanupTarget>>,
    /// 已经跑完（终态 / 取消）、等窗口收尾后要**整个**删掉的计划 id。
    ///
    /// 只删「推过图的航点」（`ai_cleanup`）清不干净：数量任务的检出只落任务时间线、
    /// 一个都没命中的航点只留一份 `result.json`、图被拒 / 设备不在线也一样，这些点
    /// 永远等不到 `ai_cleanup`，`detect_jobs/<计划>/` 就一直留在板子上。所以任务结束时
    /// 把整个计划目录删掉（见 [`AiPatrol::finish_plan`]）；新一轮同名计划开始时把它
    /// 从这份名单里摘掉，别把新跑出来的存证顺手删了。
    ending_plans: Mutex<Vec<String>>,
    /// 保留板端存证（`[ai] keep_evidence` / `ROBODOG_AI_KEEP_EVIDENCE=1`）。
    ///
    /// 为真时**一条自动清理都不跑**：推完图的 `ai_cleanup`、任务终态的
    /// [`AiPatrol::finish_plan`]、启动时的 [`AiPatrol::sweep_stale_plans`] 全部跳过，
    /// 命中帧 + `result.json` 留在板端给人看（现场排查「AI 判错了 / 当时拍到了什么」）。
    /// 关闸放在 [`AiPatrol::remove_point_dir`] / [`AiPatrol::remove_plan_dir`] /
    /// `sweep_plans_older_than` 三个真删的地方，新加的清理路径也绕不过去。
    keep_evidence: bool,
}

impl AiPatrol {
    /// 不带存证目录的构造（给单元测试用；进程里走 [`AiPatrol::with_jobs_dir`]）
    #[cfg(test)]
    pub fn new(agent: impl Into<String>, enabled: bool) -> Self {
        Self::with_jobs_dir(agent, enabled, None)
    }

    /// 同 [`AiPatrol::new`]，额外指定板端存证目录（`[ai] jobs_dir`）
    pub fn with_jobs_dir(
        agent: impl Into<String>,
        enabled: bool,
        jobs_dir: Option<String>,
    ) -> Self {
        let agent = agent.into().trim().trim_end_matches('/').to_string();
        let jobs_dir = jobs_dir
            .map(|dir| dir.trim().trim_end_matches('/').to_string())
            .filter(|dir| !dir.is_empty());
        Self {
            agent,
            enabled,
            platform: None,
            probe: reqwest::Client::builder()
                .timeout(PROBE_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            action: reqwest::Client::builder()
                .timeout(ACTION_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            // SSE 是长连接：只限制建连时间，不能设总超时
            stream: reqwest::Client::builder()
                .connect_timeout(PROBE_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            window: Mutex::new(None),
            requested: Mutex::new(None),
            queue: Mutex::new(None),
            parallel: Mutex::new(None),
            settled: Mutex::new(None),
            // 单测里「等停稳」不拖时间（每窗 5s 会把测试拖成分钟级）：要验这个行为的
            // 用例自己 `set_settle_grace`；生产走 `WAITING_GRACE`（实测转身 2~3s，留 5s 余量）。
            settle_grace: if cfg!(test) {
                Duration::ZERO
            } else {
                WAITING_GRACE
            },
            jobs_dir_pinned: jobs_dir.is_some(),
            jobs_dir: Mutex::new(jobs_dir),
            pending_cleanup: Mutex::new(Vec::new()),
            ending_plans: Mutex::new(Vec::new()),
            keep_evidence: false,
        }
    }

    /// 保留板端存证、不做任何自动清理（`[ai] keep_evidence`，排查用）。
    ///
    /// 构造后链式调用：`AiPatrol::with_jobs_dir(…).with_keep_evidence(cfg)`。
    pub fn with_keep_evidence(mut self, keep: bool) -> Self {
        self.keep_evidence = keep;
        self
    }

    /// 带上平台配置：AI 标记视频会先报 `uploading` 换观看链接，再异步上传到平台任务录像
    /// （不再把大 mp4 塞进企业微信文件消息）。
    pub fn with_platform(mut self, config: Arc<Config>) -> Self {
        self.platform = Some(config);
        self
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// 读一次板端模型目录（`GET /api/detect/tasks` 原样），给心跳上报平台用。
    ///
    /// 只读不启停识别：平台把它汇总成「平台 AI 模型库」（路线编辑期的数据源）并记录
    /// 这台狗装了哪些场景。Agent 连不上 / AI 已关闭时返回 `Err`，调用方保持上一次快照。
    pub(crate) async fn fetch_catalog(&self) -> Result<Value, String> {
        if !self.enabled {
            return Err("AI 识别已关闭".to_string());
        }
        self.fetch_json("/api/detect/tasks").await
    }

    /// 当前是否有识别窗口（测试与排查用）
    #[cfg(test)]
    async fn status_active(&self) -> bool {
        self.window.lock().await.is_some()
    }

    /// 调小「等停稳」的兜底时长（只给测试：真机上是 [`WAITING_GRACE`]）
    #[cfg(test)]
    pub(crate) fn set_settle_grace(&mut self, grace: Duration) {
        self.settle_grace = grace;
    }

    /// 5009 报「本体已经在这个点上停稳」（`patrol.waiting`，或阶段已越过到点）。
    ///
    /// 窗口在到点就开了（板端借此提前预热模型/抓帧/画框），但**计数与上报要等这里**：
    /// `patrol.point_arrived` 之后本体还要原地转到路线里配的 `heading`，实测 2~3s，
    /// 那几秒画面在转 —— 转身期的帧既没信息量又容易误检（见 [`WAITING_GRACE`]）。
    ///
    /// 只记「哪个点」：`run_window` 拿它对上自己这一窗才放行，上一个点的标记不会串。
    pub async fn mark_settled(&self, task_code: &str, point_index: i64) {
        if !self.enabled {
            return;
        }
        let mut guard = self.settled.lock().await;
        // `patrol.waiting` 在整个停留期间持续上报（500ms 一帧）：重复写同一个值没有意义
        if guard
            .as_ref()
            .is_some_and(|(code, index)| code == task_code && *index == point_index)
        {
            return;
        }
        debug!("航点 AI 识别：任务 {task_code} 航点 {point_index} 已停稳，开始计数/上报");
        *guard = Some((task_code.to_string(), point_index));
    }

    /// 等本体停稳（最多 `settle_grace`）。返回是否真的等到了。
    ///
    /// 100ms 一次查标记，不用 `Notify`：标记可能在窗口建起来**之前**就写下了
    /// （`waiting` 事件比平台往返快的时候），查标记天然没有丢唤醒的问题。
    async fn wait_settled(&self, task_code: &str, point_index: i64) -> bool {
        let deadline = Instant::now() + self.settle_grace;
        loop {
            if self
                .settled
                .lock()
                .await
                .as_ref()
                .is_some_and(|(code, index)| code == task_code && *index == point_index)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// 板端能不能同时识别多个模型（缓存；未知一律按「不能」，走切片降级）。
    pub async fn is_parallel(&self) -> bool {
        self.parallel.lock().await.unwrap_or(false)
    }

    /// 取能力位；不知道就现在探一次（窗口开始时兜底，不依赖派单前的预探）。
    pub async fn ensure_parallel(&self) -> bool {
        if let Some(value) = *self.parallel.lock().await {
            return value;
        }
        self.refresh_parallel().await
    }

    /// 主动探一次板端能力（`/api/detect/status.multi_model`）。
    ///
    /// 派单前调一次，行程里的 `hold_at_point` 就能按「同时识别」压停留时长
    /// （不能再按「每个模型一窗」把停留翻 N 倍）。
    pub async fn refresh_parallel(&self) -> bool {
        let Ok(status) = self.fetch_json("/api/detect/status").await else {
            return self.is_parallel().await;
        };
        let parallel = status
            .get("multi_model")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        *self.parallel.lock().await = Some(parallel);
        parallel
    }

    /// 到点：探测 Agent → 上报 `ai_point`，等平台用同一套规则算好参数再回 `ai_start`。
    ///
    /// `points` 是这个航点上的**全部** AI 识别动作（按路线顺序）。一个航点配了几个模型
    /// 就按顺序各开一窗：每窗跑完（正常到期）自动推进到下一个，见 [`Self::advance`]。
    ///
    /// 探测失败（没接背包 / Agent 挂了）只打 WARN 并返回：不往平台发消息，
    /// 免得每跑一条普通路线就在事件流里留一条「AI 跳过」的噪音。
    pub async fn point_arrived(
        self: &Arc<Self>,
        out_tx: &mpsc::Sender<WsMessage>,
        task_code: &str,
        points: &[AiPoint],
    ) {
        self.begin_node(out_tx, task_code, points, AiScope::Point)
            .await;
    }

    /// 起步：离开起点航点（真正开始走这一段）→ 上报 `ai_point`（scope=leg）开窗。
    ///
    /// 与航段录像 / 播报 / 灯光同一个时机：**到点不开**（那时狗还在跑这个航点的作业，
    /// 窗口会白白消耗到点后的停留）；到达下一个航点 / 任务终态 / 取消时由主循环收口。
    ///
    /// 一段可以配多个「AI 识别」动作：新平台把整段的模型放进同一个窗口
    /// （`ai_start.models`，板端同时识别）；老板端单模型只跑第一个（见 `window::run_window`
    /// 的航段分支与 `ai_end.models`）。这里只负责按起点下标登记这一段的动作队列。
    pub async fn leg_started(
        self: &Arc<Self>,
        out_tx: &mpsc::Sender<WsMessage>,
        task_code: &str,
        legs: &[AiPoint],
    ) {
        debug_assert!(
            legs.iter().all(|leg| leg.scope == AiScope::Leg),
            "航段 AI 动作的 scope 必须是 Leg"
        );
        // 一段配了几个 AI 动作：新平台一个窗口同时跑全部模型（板端 `multi_model`）；
        // 老板端 / 老平台只跑第一个（见 `window::run_window` 的航段分支与
        // `server::ai_patrol::client` 里 `leg_single_only` 的时间线留痕）。
        if legs.len() > 1 {
            debug!(
                "航段 AI 识别：任务 {task_code} 航段 {}「{}」配了 {} 个 AI 动作",
                legs[0].index,
                legs[0].name,
                legs.len()
            );
        }
        self.begin_node(out_tx, task_code, legs, AiScope::Leg).await;
    }

    /// 登记这个节点（航点 / 航段）的动作队列，并把队头的窗口开出去。
    ///
    /// 5009 每 500ms 一帧、`patrol.waiting` 每秒好几帧，所以只有「换了个节点」才重置队列：
    /// 同一节点的后续帧不动队列（否则每帧都从第一个动作重来）。
    async fn begin_node(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        task_code: &str,
        points: &[AiPoint],
        scope: AiScope,
    ) {
        let Some(first) = points.first() else {
            return;
        };
        let key = (task_code.to_string(), first.index, scope);
        {
            let mut guard = self.queue.lock().await;
            let same = guard.as_ref().is_some_and(|queue| queue.key == key);
            if !same {
                *guard = Some(ActionQueue {
                    key,
                    total: points.len(),
                    remaining: points.to_vec(),
                    in_flight: None,
                });
            }
        }
        self.advance(out_tx).await;
    }

    /// 把队列头上的那个动作开出去（**开成功才出队**）。
    ///
    /// **只给老平台用**：新平台的一个窗口已经包含整点的全部模型（`ai_start.models`），
    /// 不再一窗一动作。老平台没有 `models`，窗口正常到期 / 启动失败时由 `run_window`
    /// 再调一次，于是同一个航点上的第二个、第三个模型依次跑。
    /// 被平台 `ai_stop` / 离开航点 / 终态打断时队列已经被清掉
    /// （见 [`Self::leave_point`] / [`Self::stop`]），这里自然什么都不做。
    pub async fn advance(&self, out_tx: &mpsc::Sender<WsMessage>) {
        if !self.enabled {
            return;
        }
        let Some((task_code, point, total)) = self.queue_head().await else {
            return;
        };
        if !self.request_window(out_tx, &task_code, &point, total).await {
            return;
        }
        if let Some(queue) = self.queue.lock().await.as_mut()
            && queue.key == (task_code.clone(), point.index, point.scope)
            && queue
                .remaining
                .first()
                .is_some_and(|head| head.ordinal == point.ordinal)
        {
            queue.remaining.remove(0);
            queue.in_flight = Some(point.ordinal);
        }
    }

    /// 某个动作的窗口收尾了（正常到期 / 启动失败）→ 同一节点上的下一个动作可以开了。
    ///
    /// 只有「窗口还是自己的」才调（见 `window::finish` 的返回值）：被新窗口顶替 /
    /// 离开航点时队列已经清掉，这里自然什么都不做。
    pub async fn advance_after(&self, out_tx: &mpsc::Sender<WsMessage>, start: &AiStart) {
        if let Some(queue) = self.queue.lock().await.as_mut()
            && queue.key == (start.task_code.clone(), start.point_index, start.scope)
        {
            queue.in_flight = None;
        }
        self.advance(out_tx).await;
    }

    /// 队列头：(任务号, 动作, 这个节点一共配了几个动作)。已经有动作在跑时返回 `None`。
    async fn queue_head(&self) -> Option<(String, AiPoint, usize)> {
        let guard = self.queue.lock().await;
        let queue = guard.as_ref()?;
        if queue.in_flight.is_some() {
            return None;
        }
        let head = queue.remaining.first()?;
        Some((queue.key.0.clone(), head.clone(), queue.total))
    }

    /// 探测 Agent 后上报 `ai_point`（航点 / 航段共用同一份载荷）。
    ///
    /// 返回 `true` = 请求已经发出（可以出队）；`false` = Agent 不可达 / 已有窗口在跑 /
    /// 同一动作已经请求过（调用方下次再试）。
    async fn request_window(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        task_code: &str,
        point: &AiPoint,
        total: usize,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        {
            // 窗口已经在这个点 / 这一段上（或请求已发出）：5009 每 500ms 一帧，不能反复开窗
            let current = self.window.lock().await;
            if let Some(window) = current.as_ref()
                && window.task_code == task_code
                && window.point_index == point.index
                && window.scope == point.scope
            {
                return false;
            }
            let mut guard = self.requested.lock().await;
            if guard.as_ref()
                == Some(&(
                    task_code.to_string(),
                    point.index,
                    point.scope,
                    point.ordinal,
                ))
            {
                return false;
            }
            *guard = Some((
                task_code.to_string(),
                point.index,
                point.scope,
                point.ordinal,
            ));
        }

        let tasks = match self.fetch_json("/api/detect/tasks").await {
            Ok(value) => value,
            Err(error) => {
                warn!(
                    "航点 AI 识别：连不上板端 Agent（{}）：{error}；跳过{} {}「{}」",
                    self.agent,
                    point.scope.label(),
                    point.index,
                    point.name
                );
                // 允许下一个点 / 下一段再试（Agent 可能只是刚重启）
                *self.requested.lock().await = None;
                return false;
            }
        };
        let status = self.fetch_json("/api/detect/status").await.ok();
        let running = status
            .as_ref()
            .and_then(|value| value.get("running"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // 顺便学「板端能不能同时识别多个模型」（决定 `ai_start.models` 是并行还是切片降级，
        // 以及航段能不能配多个 AI 动作：平台靠 `agentMultiModel` 判断并写时间线留痕）
        if let Some(parallel) = status
            .as_ref()
            .and_then(|value| value.get("multi_model"))
            .and_then(Value::as_bool)
        {
            *self.parallel.lock().await = Some(parallel);
        }
        // 未知（老板端没有 `multi_model`）一律按「不能」上报，与 `is_parallel` 同一口径。
        let board_parallel = self.is_parallel().await;
        // 板端**当前在跑**的那几路：`cams` 才是真的（`default_cam` 只是配置默认值，
        // 操作员可能在「实时视频」里手动换过）。只用于日志 / 上报信息，平台不会再拿它
        // 覆盖路线动作里配的 `aiCameras`。
        let cam = status
            .as_ref()
            .and_then(|value| value.get("cams"))
            .and_then(Value::as_array)
            .and_then(|cams| cams.first())
            .and_then(Value::as_str)
            .or_else(|| {
                status
                    .as_ref()
                    .and_then(|value| value.get("default_cam"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("dogcam")
            .to_string();

        info!(
            "航点 AI 识别：请求开窗 任务 {task_code} {} {}「{}」场景={:?} 类别={:?} 第 {}/{} 个 AI 动作 板端在跑={running} 板端相机={cam} 动作相机={}",
            point.scope.label(),
            point.index,
            point.name,
            point.scene,
            point.labels,
            point.ordinal + 1,
            total.max(1),
            if point.cameras.is_empty() {
                "板端默认".to_string()
            } else {
                point.cameras.join("/")
            }
        );
        send(
            out_tx,
            "ai_point",
            json!({
                "taskCode": task_code,
                // 服务端靠它区分「航点到点窗口」与「航段行进窗口」：
                // 航段窗口不会被「已离开航点」关掉，而是等下一个航点到点 / 终态
                "scope": point.scope.as_str(),
                "pointIndex": point.index,
                "pointName": point.name,
                // 这个节点配了多个 AI 动作时，平台按 `actionIndex` 挑路线里的第几个动作；
                // `aiActions` 是总数，平台据此把停留时长平分给各个动作（各开一窗）。
                "actionIndex": point.ordinal,
                "aiActions": total.max(1),
                "dwell": point.dwell,
                "hint": point.hint,
                "scene": point.scene,
                // 推理引擎：local（板端 RKNN）/ cloud（云端视觉大模型，推理验证）
                "aiEngine": point.engine,
                // 云端模型名（空 = 板端默认 DASHSCOPE_MODEL）
                "aiCloudModel": point.cloud_model,
                // 自定义标签说明 {标签: 补充说明}（云端 / 混合引擎写进提示词）
                "aiLabelNotes": point.label_notes,
                "labels": point.labels,
                "threshold": point.threshold,
                // 任务类型 + 检查数量：服务端会以路线数据为准，这里带上便于
                // 旧版路线（没有 checkType 字段）也能核对
                "checkType": point.check_type,
                "expectCount": point.expect_count,
                "alertWhenMissing": point.alert_when_missing,
                "notifyWhenCountOk": point.notify_when_count_ok,
                "tasks": tasks,
                "agentRunning": running,
                // 板端能不能同时识别多个模型（`/api/detect/status.multi_model`，未知 = false）：
                // 航段（`scope=leg`）没有可均分的停留时长，老板端单模型只能跑第一个，
                // 平台据此决定下发几个模型并给跳过的动作写任务时间线。
                "agentMultiModel": board_parallel,
                "agentCam": cam,
                // 路线动作配的识别相机（`aiCameras` 多选）：平台以路线数据为准，
                // 这里带上便于平台读不到路线时也能用上（老平台只认 `aiCamera` 单路，
                // 所以首位也按老字段再带一份）
                "aiCameras": point.cameras,
                "aiCamera": point.cameras.first(),
            }),
        )
        .await;
        true
    }

    /// 平台下发 `ai_start`：启停 Agent 并开始收事件
    pub async fn start(self: &Arc<Self>, out_tx: &mpsc::Sender<WsMessage>, start: AiStart) {
        if !self.enabled {
            return;
        }
        let cancel = Arc::new(Notify::new());
        let cancelled = Arc::new(AtomicBool::new(false));
        // 同一计划号又开窗了（任务号复用 / 重跑）：上一次收尾还没删的整个计划目录
        // 现在装着**这一轮**的存证，不能再删（见 [`AiPatrol::ending_plans`]）。
        self.ending_plans
            .lock()
            .await
            .retain(|plan| plan != &start.plan_id);
        {
            let mut guard = self.window.lock().await;
            // 抢占：先让旧窗口收尾（它自己判断要不要停 Agent）。
            // 多模型时旧窗口可能有好几个消费者，必须**全唤醒**（见 `Window::cancelled`）。
            if let Some(previous) = guard.take() {
                previous.cancelled.store(true, Ordering::Release);
                previous.cancel.notify_waiters();
                previous.cancel.notify_one();
            }
            *guard = Some(Window {
                id: start.window_id.clone(),
                task_code: start.task_code.clone(),
                plan_id: start.plan_id.clone(),
                point_index: start.point_index,
                scope: start.scope,
                cancel: cancel.clone(),
                cancelled: cancelled.clone(),
            });
        }

        let this = self.clone();
        let out = out_tx.clone();
        tokio::spawn(async move {
            this.run_window(out, start, cancel, cancelled).await;
        });
    }

    /// 离开航点（5009 阶段不再是 `patrol.point_*`）：**只收航点窗口**。
    ///
    /// 航段窗口正是从这一刻开始的，不能跟着一起停；也**不能**清掉航段的
    /// 「已请求」记录——5009 每 500ms 一帧，清一次就会把同一个航段重报一次
    /// （现场表现是 Agent 每 0.5s 收到一次 `ai_point`，窗口反复重建）。
    pub async fn leave_point(&self, reason: &str) {
        self.stop_scoped(reason, Some(AiScope::Point), None).await;
    }

    /// 平台下发 `ai_stop` 的收口：只收**这条消息指的那个窗口**，别把同刻正在开窗的
    /// 另一类窗口的「已请求」/ 队列一起清掉。
    ///
    /// 现场（2026-12-22 `TK-1222-43` 航段「航段 4→5」/「航段 10→11」）：离开航点那一帧
    /// 客户端刚发出 `ai_point`（scope=leg，正在探板端 `/api/detect/tasks`），平台对
    /// **已离开的航点窗口**下发的 `ai_stop` 恰好这时到达；旧的 `stop()` 无条件清
    /// `requested` + `queue`，下一帧 5009（120ms 后）又发一遍 `ai_point` → 平台开了第二个
    /// 航段窗口 → 两个窗口并发调板端 `/api/detect/start`，后到的必吃「识别已在运行，
    /// 请先停止」，整段航段识别就丢了。
    ///
    /// - 新平台（`ai_stop.scope` 带 `point` / `leg`）：只收这一类窗口、只清这一类的
    ///   已请求 / 队列；`windowId` 对不上（更老的窗口已经收过了）就不动当前窗口。
    /// - 老平台不发 `scope`：按 reason 认「已离开航点」= 航点窗口，其余（终态 / 暂停 /
    ///   取消 / 无原因）= 全停。
    pub async fn stop_from_platform(
        &self,
        reason: &str,
        scope: Option<&str>,
        window_id: Option<&str>,
    ) {
        let scope = match scope.map(str::trim).filter(|text| !text.is_empty()) {
            Some(text) if text.eq_ignore_ascii_case(AiScope::Leg.as_str()) => Some(AiScope::Leg),
            Some(text) if text.eq_ignore_ascii_case(AiScope::Point.as_str()) => {
                Some(AiScope::Point)
            }
            _ if reason.contains("已离开航点") => Some(AiScope::Point),
            _ => None,
        };
        self.stop_scoped(reason, scope, window_id).await;
    }

    /// 停掉当前窗口（任务终态 / 暂停 / 取消时由主循环调用）：**全停**。
    pub async fn stop(&self, reason: &str) {
        self.stop_scoped(reason, None, None).await;
    }

    /// 收窗口 + 清去重记录：`scope = None` 全收；`Some(scope)` 只收这一类（航点窗口
    /// 关掉不能顺手把同刻在开的航段请求清掉）。
    async fn stop_scoped(&self, reason: &str, scope: Option<AiScope>, window_id: Option<&str>) {
        // 停稳标记只对航点窗口有意义（航段不等停稳）：
        // 全停或只收航点窗口时清掉；只收航段窗口时别动在等停稳的航点窗口。
        if scope != Some(AiScope::Leg) {
            self.settled.lock().await.take();
        }
        let taken = {
            let mut guard = self.window.lock().await;
            let matches = guard.as_ref().is_some_and(|window| {
                scope.is_none_or(|scope| window.scope == scope)
                    && window_id.is_none_or(|id| id.is_empty() || window.id == id)
            });
            if matches { guard.take() } else { None }
        };
        if let Some(window) = taken {
            info!(
                "航点 AI 识别窗口关闭（{reason}）：{} {}，窗口 {}",
                window.scope.label(),
                window.point_index,
                window.id
            );
            window.cancelled.store(true, Ordering::Release);
            window.cancel.notify_waiters();
            window.cancel.notify_one();
        }
        match scope {
            None => {
                // 队列也一起清：任务终态 / 取消时不能再开下一个动作的窗
                *self.queue.lock().await = None;
                *self.requested.lock().await = None;
            }
            Some(scope) => {
                // 只清这一类的队列 / 已请求：另一类窗口同刻可能正在开窗
                {
                    let mut queue = self.queue.lock().await;
                    if queue.as_ref().is_some_and(|queue| queue.key.2 == scope) {
                        *queue = None;
                    }
                }
                let mut requested = self.requested.lock().await;
                if requested
                    .as_ref()
                    .is_some_and(|(_, _, requested_scope, _)| *requested_scope == scope)
                {
                    *requested = None;
                }
            }
        }
    }
}

/* ------------------------------- 纯函数 ------------------------------- */

/// 动作里的「检查目标数量」：数字或数字字符串（编辑器是输入框），
/// 空 / 0 / 非法一律当「不核对数量」（`None`），上限 999 防脏数据。
fn parse_expect_count(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    let number = value
        .as_i64()
        .or_else(|| value.as_f64().map(|raw| raw as i64))
        .or_else(|| {
            value
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .and_then(|text| text.parse::<f64>().ok())
                .map(|raw| raw as i64)
        })?;
    (number >= 1).then(|| number.min(999))
}

/// 识别用哪几路相机：新字段 `aiCameras`（数组，多选）优先，老字段 `aiCamera`
/// （字符串，单选 / 历史数据）兜底。去空白、去重，上限 5 路（与板端
/// `DETECT_ALLOWED_CAMS` 一致）。具体路名合法性交给板端 `_norm_cams`。
fn parse_ai_cameras(multi: Option<&Value>, single: Option<&Value>) -> Vec<String> {
    const MAX_CAMERAS: usize = 5;
    fn push(out: &mut Vec<String>, value: &str) {
        let text = value.trim();
        if text.is_empty() || out.len() >= MAX_CAMERAS {
            return;
        }
        if !out.iter().any(|item| item == text) {
            out.push(text.to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(items) = multi.and_then(Value::as_array) {
        for item in items.iter().filter_map(Value::as_str) {
            push(&mut out, item);
        }
    }
    if out.is_empty()
        && let Some(value) = single.and_then(Value::as_str)
    {
        push(&mut out, value);
    }
    out
}

/// 一个节点配了 `actions` 个 AI 动作时，单个动作分到的「停留」秒数。
///
/// 一个航点上的几个模型是**排队**跑的（板端单模型），所以总停留要按动作数平分；
/// 单个动作至少留 4 s（窗口秒数会在它之上再加 8 s 余量）。
///
/// ⚠️ 与业务平台 `ai_patrol::parse::action_dwell_share` 同一口径（两边各自算一次：
/// 客户端用它决定「在这个点停多久」，平台用它决定每窗开多长）——**改一处要同步改另一处**。
/// 不一致的后果：停得比窗口短 → 后面那几个动作永远等不到「看满」的结论。
pub fn action_dwell_share(dwell: i64, actions: usize) -> i64 {
    let dwell = dwell.max(0);
    if actions <= 1 {
        return dwell;
    }
    (dwell / actions as i64).max(4)
}

/// 单个动作的识别窗口秒数：与平台 `window_secs` 同一条公式（分摊停留 + 8 s 余量）。
pub fn action_window_secs(dwell: i64, actions: usize) -> u64 {
    (action_dwell_share(dwell, actions).max(4) + 8) as u64
}

/// 这个节点上 AI 一共要占多久（`hold_at_point` / 巡检路径点等待任务用它压节奏）。
///
/// 只配一个动作（历史路线）时保持原行为 `max(dwell, record)`；配了多个动作时
/// 每个动作各一窗，总时长 = 动作数 × 单窗时长（至少盖住录像时长）。
pub fn node_hold_secs(dwell: i64, record: u64, actions: usize) -> u64 {
    let dwell = dwell.max(0) as u64;
    if actions <= 1 {
        return dwell.max(record);
    }
    (actions as u64 * action_window_secs(dwell as i64, actions)).max(record)
}

/// 任务类型归一化：`exist`（检测是否存在）/ `count`（检测数量是否正确）。
///
/// 兼容三种来源：新编辑器写 `checkType`；老数据只有 `expectCount`（给了数量就按
/// 数量任务算）；两者都没有就是存在性任务。中文别名也认，避免手改路由数据时踩坑。
fn normalize_check_type(explicit: Option<&str>, expect: Option<i64>) -> String {
    let text = explicit.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return if expect.is_some() { "count" } else { "exist" }.to_string();
    }
    let lower = text.to_ascii_lowercase();
    if lower == "count" || lower == "quantity" || text.contains("数量") {
        "count".to_string()
    } else {
        "exist".to_string()
    }
}

/// 板端 `plan_hit.evidence` 指向的命中帧：（路径, base64）。
///
/// `plan_hit` 是板端「已经把这一帧画框存证」的信号，文件在这条事件之前就写好了，
/// 所以正常情况下一次就能读到。读不到（bind-mount / 换盘符）返回 `None`，
/// 由调用方退回扫存证目录（`AiPatrol::window_evidence`）。
async fn plan_hit_evidence(event: &Value) -> Option<(String, String)> {
    let path = event
        .get("evidence")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())?
        .to_string();
    let image = evidence_image_from_path(&path).await?;
    Some((path, image))
}

/// 任何事件里带的「按类别存的命中帧」路径（`evidence_by_label`）：`label → 路径`。
///
/// 同一个航点检出多个类别时，整帧图（[`plan_hit_evidence`]）只能挂一条告警：板端写的
/// 是「总框数最多的那一帧」，图上往往只有其中一类的框（2026-11-30 现场 AL-1673 /
/// AL-1674：检出 car 和 trash_bin 两条告警的图一模一样）。新版板端按类别各写一份，
/// 客户端按类别取图，每条检出带自己那类的画面。
///
/// ⚠️ 不止 `plan_hit` 带这个字段：航段窗口能开几十分钟，第二类命中（垃圾桶）是在
/// **窗口中间**才落盘的，板端把它挂在之后每帧的 `detect` 事件上下发（`detect.py`
/// 的 `evidence_paths`）。只看 `plan_hit` 会让这条告警退回整帧图 —— 而那张图是第一类
/// 的（2026-12-03 现场 AL-1715 / AL-1716 就是这么来的）。
///
/// 这里只拿路径、**不读盘**：这个字段挂在之后每帧 `detect` 事件上（≈3 帧/秒），
/// 路径没变就去重；调用方只在路径真的变了时才读图 + base64（一张 278 KB 的图
/// 否则一秒白读三遍，2026-12-16 现场日志里 13s 打了 35 条「证据图随告警上报」）。
///
/// 老版本板端没有这个字段 → 空表，调用方退回整帧图（行为与今天一致）。
fn event_label_paths(event: &Value) -> Vec<(String, String)> {
    let Some(items) = event.get("evidence_by_label").and_then(Value::as_object) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|(label, path)| {
            let path = path
                .as_str()
                .map(str::trim)
                .filter(|path| !path.is_empty())?;
            Some((label.clone(), path.to_string()))
        })
        .collect()
}

/// 把「数量核对不一致」告警里的证据图读成 base64（供平台发企业微信图片消息）。
///
/// 图片在板端本地磁盘（`detect_jobs/<plan>/pt<n>/dogcam_1.jpg`），平台读不到，
/// 只有本客户端（与 Agent 同机）能读。失败一律返回 `None`——**不带图不能影响告警**：
/// 卡片里仍然有路径，现场可 ssh 上去看。
pub(crate) async fn evidence_image_base64(alert: &Value) -> Option<String> {
    let path = alert
        .get("evidence")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())?;
    evidence_image_from_path(path).await
}

/// 读文件 → 体积/格式校验 → base64（无换行）。
///
/// 只认 JPEG / PNG（按文件头，不信扩展名）：企业微信图片消息只收这两种，
/// 且原图 ≤ 2MB。其余情况打一行 debug 就放弃，不刷 WARN（每轮巡检都会重试）。
async fn evidence_image_from_path(path: &str) -> Option<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;

    if let Ok(meta) = tokio::fs::metadata(path).await
        && meta.len() > EVIDENCE_IMAGE_MAX_BYTES
    {
        debug!(
            "航点 AI 识别：证据图 {} 字节，超过企业微信 2MB 上限，不带图（{path}）",
            meta.len()
        );
        return None;
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            // 客户端不在板端 / 路径不在本机 / 无权限：都不带图，卡片里仍有路径
            debug!("航点 AI 识别：证据图读不到（{path}）: {error}");
            return None;
        }
    };
    if bytes.len() > EVIDENCE_IMAGE_MAX_BYTES as usize
        || !(bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]))
    {
        debug!("航点 AI 识别：证据图不是 JPEG/PNG 或超过 2MB，不带图（{path}）");
        return None;
    }
    debug!(
        "航点 AI 识别：证据图随告警上报（{} 字节，{path}）",
        bytes.len()
    );
    Some(BASE64.encode(&bytes))
}

/// 等板端后台把带框标记视频渲染完（文件出现 + MP4 头校验），返回字节数。
///
/// 不设 20MB 上限：长视频走观看链接 + 异步上传（`upload_ai_video`），不再受企业微信
/// 普通文件 20MB 限制；只有回退老 base64 通路时才由 `evidence_video_base64` 限制体积。
pub(crate) async fn wait_video_file(path: &str, wait: Duration) -> Option<u64> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let deadline = Instant::now() + wait;
    loop {
        match tokio::fs::metadata(path).await {
            Ok(meta) if meta.len() > 1024 => {
                let len = meta.len();
                match tokio::fs::read(path).await {
                    Ok(bytes) if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" => {
                        return Some(len);
                    }
                    _ => {
                        debug!("航点 AI 识别：标记视频不是有效 MP4（{path}）");
                        return None;
                    }
                }
            }
            _ => {
                if Instant::now() >= deadline {
                    debug!("航点 AI 识别：等待标记视频超时（{path}）");
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
}

/// 读板端数量核对的带框标记视频（mp4）→ base64。
///
/// 视频是窗口收口后后台线程渲染的（`ai_video.py`）：`plan_hit.evidence_video`
/// 给的是**将要生成**的路径，文件可能晚几秒才出现，所以要轮询等到 `wait` 到期。
/// 企业微信群机器人**没有 video 消息类型** → 平台按普通文件（`msgtype=file`）发，
/// 单文件硬上限 20MB；超限 / 读不到 / 不是 MP4 都返回 None（不能影响告警）。
pub(crate) async fn evidence_video_base64(path: &str, wait: Duration) -> Option<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let deadline = Instant::now() + wait;
    loop {
        match tokio::fs::metadata(path).await {
            Ok(meta) if meta.len() > 1024 => {
                if meta.len() > EVIDENCE_VIDEO_MAX_BYTES {
                    debug!(
                        "航点 AI 识别：标记视频 {} 字节，超过企业微信 20MB 上限，不上报文件（{path}）",
                        meta.len()
                    );
                    return None;
                }
                break;
            }
            _ => {
                if Instant::now() >= deadline {
                    debug!("航点 AI 识别：等待标记视频超时（{path}）");
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            debug!("航点 AI 识别：标记视频读不到（{path}）: {error}");
            return None;
        }
    };
    if bytes.len() as u64 > EVIDENCE_VIDEO_MAX_BYTES || bytes.len() < 12 || &bytes[4..8] != b"ftyp"
    {
        debug!("航点 AI 识别：标记视频不是 MP4 或超过 20MB，不上报文件（{path}）");
        return None;
    }
    debug!(
        "航点 AI 识别：标记视频随数量结论上报（{} 字节，{path}）",
        bytes.len()
    );
    Some(BASE64.encode(&bytes))
}

/// 从板端 `plan_hit.evidence`（`<存证根>/<计划>/pt<n>/dogcam_1.jpg`）反推存证根目录。
///
/// 板子上的路径前缀不统一（`/root/backpack_dashboard/backend`、
/// `/opt/xjpt/backpack_dashboard/backend`、`/root/261113/backpack_dashboard/backend` …），
/// 拿板端自己写出来的路径当唯一真相，
/// 比硬编码候选靠谱。形如不对就返回 `None`（宁可带不了图，也不要拼出错路径）。
fn jobs_root_from_evidence(event: &Value) -> Option<String> {
    if event.get("type").and_then(Value::as_str) != Some("plan_hit") {
        return None;
    }
    let evidence = event
        .get("evidence")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())?;
    let point_dir = Path::new(evidence).parent()?;
    // 目录名必须是 `pt<n>`：否则说明板端换了存证布局，反推出来的根不可信
    if !point_dir
        .file_name()
        .map(|name| name.to_string_lossy().starts_with("pt"))
        .unwrap_or(false)
    {
        return None;
    }
    let root = point_dir.parent()?.parent()?;
    let root = root.to_string_lossy().trim_end_matches('/').to_string();
    Some(root).filter(|root| !root.is_empty())
}

/// 标签的稳定短哈希（FNV-1a 32bit，大小写敏感、基于 UTF-8 字节）。
///
/// 与板端 `detect.py::_label_hash` 同一份实现（改这里要同步改那边）：
/// 纯中文 / 含非 ASCII 的自定义标签 sanitize 后会变成空串或撞名
/// （`车停在停车位中` / `车未停在停车位中` 旧口径都变成 `label`），必须靠它区分。
fn label_hash(raw: &str) -> String {
    let mut hash: u32 = 2_166_136_261;
    for byte in raw.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    format!("{hash:08x}")
}

/// 类别名 → 板端按类别证据图的文件名前缀。
///
/// 与板端 `detect.py::_safe_label` 同一口径（非 `[A-Za-z0-9_-]` 一律换成 `_`、
/// 去掉首尾 `_`、截 40 字符；原标签含非 ASCII 时追加 `_<fnv1a8>` 短哈希）：
/// 板端写 `labels/<类别>_<时间戳>.jpg`，客户端按前缀认图。
fn safe_label(label: &str) -> Option<String> {
    let raw = label.trim();
    let text: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let text = text.trim_matches('_').to_lowercase();
    if !raw.is_ascii() {
        let base: String = if text.is_empty() {
            "label".to_string()
        } else {
            text.chars().take(31).collect()
        };
        return Some(
            format!("{base}_{}", label_hash(raw))
                .chars()
                .take(40)
                .collect(),
        );
    }
    (!text.is_empty()).then(|| text.chars().take(40).collect())
}

/// 计划 id 能不能安全地拼进存证路径。
///
/// 删目录不可逆，所以对平台下发的 `planId` 只做「拒绝」不做替换：只认字母 / 数字 /
/// 汉字 / `-` / `_`，其余（空、路径分隔符、`..`、控制字符）一律不删。
/// 正常任务号（`TK-1112-11`）和板端 `evidence.py::_safe_job_id` 的产物都落在这个范围里。
fn safe_plan_id(plan_id: &str) -> bool {
    let plan_id = plan_id.trim();
    !plan_id.is_empty()
        && plan_id
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_')
}

/// 板端存证目录：`<存证根>/<计划>/pt<航点下标>`（与 `evidence.py::plan_dir` 对齐）。
fn point_dir(root: &str, plan_id: &str, point_index: i64) -> Option<std::path::PathBuf> {
    if !safe_plan_id(plan_id) || point_index < 0 {
        return None;
    }
    Some(
        Path::new(root)
            .join(plan_id.trim())
            .join(format!("pt{point_index}")),
    )
}

/// 存证目录「最后一次动过」的时间：取自己、直接子目录、以及子目录里文件的 mtime 最大值。
///
/// 为什么不只看目录自己的 mtime：计划目录（`detect_jobs/<计划>/`）只在增删 `pt<n>/`
/// 时变，同一计划每轮巡检都是在同样的航点上**覆盖写**图（`pt<n>/` 和 `<计划>/` 的
/// mtime 都不动），只看目录会把「今天还在用」的计划当成几天前的残留删掉。
async fn dir_last_touch(dir: &Path) -> Option<SystemTime> {
    let newest_of = |a: Option<SystemTime>, b: SystemTime| Some(a.map_or(b, |prev| prev.max(b)));
    let mut newest = tokio::fs::metadata(dir)
        .await
        .ok()
        .and_then(|meta| meta.modified().ok());
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return newest;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Ok(Ok(time)) = entry.metadata().await.map(|meta| meta.modified()) {
            newest = newest_of(newest, time);
        }
        if !entry
            .file_type()
            .await
            .map(|kind| kind.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        if let Ok(mut inner) = tokio::fs::read_dir(entry.path()).await {
            while let Ok(Some(file)) = inner.next_entry().await {
                if let Ok(Ok(time)) = file.metadata().await.map(|meta| meta.modified()) {
                    newest = newest_of(newest, time);
                }
            }
        }
    }
    newest
}

/// 存证目录里「本轮写下的」最新一张图（JPG/PNG）。
///
/// 只认 mtime ≥ `since` 的文件：同一航点每轮巡检覆盖同名文件，不卡时间就会把
/// **上一轮**的图当成这一帧的证据发给群里（比没图更糟）。
///
/// `prefix` = 只认这个文件名前缀（并行识别时是 `<模型>__`，见
/// [`whole_frame_prefix`]）；`None` = 不按名字过滤（单模型 / 切片降级 / 老文件）。
async fn newest_evidence_file(
    dir: &Path,
    since: SystemTime,
    prefix: Option<&str>,
) -> Option<String> {
    let mut entries = tokio::fs::read_dir(dir).await.ok()?;
    let mut best: Option<(SystemTime, String)> = None;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !(name.ends_with(".jpg") || name.ends_with(".jpeg") || name.ends_with(".png")) {
            continue;
        }
        if let Some(prefix) = prefix
            && !name.starts_with(prefix)
        {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if meta.len() > EVIDENCE_IMAGE_MAX_BYTES {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < since {
            continue;
        }
        if best.as_ref().map(|(at, _)| modified > *at).unwrap_or(true) {
            best = Some((modified, path.to_string_lossy().to_string()));
        }
    }
    best.map(|(_, path)| path)
}

/// 多模型**并行**识别时，这个窗口的整帧存证文件名前缀（`<模型>__`）。
///
/// 一个航点同时识别多个模型时，板端把各自的整帧存证写进**同一个** `pt<n>/`
/// （`detect.py::_plan_write`，2026-12-14 起带模型前缀）。不按前缀过滤就会把另一个
/// 模型的画面挂到这一类的告警上（2026-12-14 AL-2426 / AL-2427：`garbage_bin` 的告警
/// 配的是灭火器那张图）。
///
/// 单模型 / 切片降级（几个模型先后跑）返回 `None`：老文件名没有前缀，也串不到别人身上。
pub(crate) fn whole_frame_prefix(start: &AiStart) -> Option<String> {
    if !start.models_parallel {
        return None;
    }
    safe_label(&start.task).map(|task| format!("{task}__"))
}

/// 从 SSE 缓冲里取出完整事件（以空行分隔），残留部分留在缓冲里等下一块
pub(crate) fn take_sse_events(buffer: &mut String) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(index) = buffer.find("\n\n") {
        let block: String = buffer.drain(..index + 2).collect();
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                let payload = rest.trim();
                if !payload.is_empty() {
                    out.push(payload.to_string());
                }
            }
        }
    }
    out
}

/// 一帧 `detect` 事件里「超过阈值、且本窗口还没报过」的类别。
///
/// 阈值过滤与去重都在客户端做：SSE 帧率是 3~6fps，原样转发 30s 窗口会往平台
/// 推上百条同样的框；平台只负责落告警，不再重复判断。
///
/// 这是**航点窗口**的老口径（每个类别整窗只报一次）；航段窗口走 [`HitTracker`]
/// 的「画面下方 1/3 近距 + 采集间隔」策略。
fn take_hits(event: &Value, threshold: f64, seen: &mut HashSet<String>) -> Vec<Detected> {
    if event.get("type").and_then(Value::as_str) != Some("detect") {
        return Vec::new();
    }
    // 这一帧是哪一路拍出来的：板端多路分时轮询，`cam` 每帧只有一路
    let cam = event
        .get("cam")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let cam_title = event
        .get("cam_title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let event_reason = event
        .get("judge_reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut out = Vec::new();
    let Some(boxes) = event.get("boxes").and_then(Value::as_array) else {
        return out;
    };
    for item in boxes {
        // 无坐标占位框（counts 兜底生成）不触发「存在性」告警，避免无画面证据误报
        if item
            .get("synthetic")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        let Some(conf) = item.get("conf").and_then(Value::as_f64) else {
            continue;
        };
        if conf < threshold || seen.contains(label) {
            continue;
        }
        seen.insert(label.to_string());
        // judge_reason 是顶层一句话总结（覆盖本帧所有检出），逐框 reason 只描述
        // 这一处：优先用总结，避免告警里只描述一处。
        let reason = if event_reason.is_empty() {
            item.get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        } else {
            event_reason.clone()
        };
        out.push(Detected {
            label: label.to_string(),
            conf,
            cam: cam.clone(),
            cam_title: cam_title.clone(),
            box_ratio: box_ratio(event, item),
            reason,
        });
    }
    out
}

/// 归一化画框（0~1，左上原点），用于判断「是不是同一个目标」。
#[derive(Clone, Copy, Debug, PartialEq)]
struct NormRect {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
}

impl NormRect {
    fn area(self) -> f64 {
        ((self.x2 - self.x1).max(0.0)) * ((self.y2 - self.y1).max(0.0))
    }

    /// 画框是否进入所选方位的近距区域（该方位占画面 `fraction`）。
    fn in_near_zone(self, zone: &str, fraction: f64) -> bool {
        let fraction = normalize_leg_near_fraction(Some(fraction));
        match zone {
            // 上方：顶边进入画面上方 fraction
            "top" => self.y1 <= fraction + 1e-9,
            // 左方：左边进入画面左方 fraction
            "left" => self.x1 <= fraction + 1e-9,
            // 右方：右边进入画面右方 fraction
            "right" => self.x2 + 1e-9 >= 1.0 - fraction,
            // 下方（默认）：底边进入画面下方 fraction
            _ => self.y2 + 1e-9 >= 1.0 - fraction,
        }
    }
}

/// 从板端 `detect` 事件的框里取归一化矩形：坐标 / 帧尺寸缺失时返回 `None`
/// （老事件没有坐标 → 不拿它当「远处」误杀，只做时间间隔去重）。
fn norm_rect(event: &Value, item: &Value) -> Option<NormRect> {
    let frame_w = event.get("frame_w").and_then(Value::as_f64)?;
    let frame_h = event.get("frame_h").and_then(Value::as_f64)?;
    if frame_w <= 0.0 || frame_h <= 0.0 {
        return None;
    }
    let x1 = item.get("x1").and_then(Value::as_f64)?;
    let y1 = item.get("y1").and_then(Value::as_f64)?;
    let x2 = item.get("x2").and_then(Value::as_f64)?;
    let y2 = item.get("y2").and_then(Value::as_f64)?;
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    Some(NormRect {
        x1: (x1 / frame_w).clamp(0.0, 1.0),
        y1: (y1 / frame_h).clamp(0.0, 1.0),
        x2: (x2 / frame_w).clamp(0.0, 1.0),
        y2: (y2 / frame_h).clamp(0.0, 1.0),
    })
}

/// 画框面积占比：没有坐标 / 帧尺寸返回 `None`（= 不知道，不按大小拦）。
fn box_ratio(event: &Value, item: &Value) -> Option<f64> {
    norm_rect(event, item).map(NormRect::area)
}

/// 一个类别在航段窗口里的采集痕迹。
#[derive(Clone, Debug)]
struct LegLabelState {
    last_alert_at: f64,
}

/// 检出跟踪：航点窗口沿用「整窗同类别只报一次」；航段窗口按「所选方位 1/3 为近距」
/// + 采集间隔（默认 10s）去重。
pub(crate) struct HitTracker {
    scope: AiScope,
    interval_secs: f64,
    near_zone: String,
    near_fraction: f64,
    /// 航段目标占比过滤（`legBoxRatioEnabled`，默认关）
    box_ratio_enabled: bool,
    min_box_ratio: f64,
    max_box_ratio: f64,
    seen: HashSet<String>,
    leg: HashMap<String, LegLabelState>,
}

impl HitTracker {
    pub(crate) fn new(start: &AiStart) -> Self {
        Self {
            scope: start.scope,
            interval_secs: start.leg_alert_interval_secs as f64,
            near_zone: normalize_leg_near_zone(Some(&start.leg_near_zone)),
            near_fraction: normalize_leg_near_fraction(Some(start.leg_near_fraction)),
            box_ratio_enabled: start.leg_box_ratio_enabled,
            min_box_ratio: start.leg_min_box_ratio,
            max_box_ratio: start.leg_max_box_ratio,
            seen: HashSet::new(),
            leg: HashMap::new(),
        }
    }

    pub(crate) fn take(&mut self, event: &Value, threshold: f64) -> Vec<Detected> {
        if self.scope != AiScope::Leg {
            return take_hits(event, threshold, &mut self.seen);
        }
        self.take_leg(event, threshold)
    }

    fn take_leg(&mut self, event: &Value, threshold: f64) -> Vec<Detected> {
        if event.get("type").and_then(Value::as_str) != Some("detect") {
            return Vec::new();
        }
        let now = event
            .get("ts")
            .and_then(Value::as_f64)
            .filter(|ts| ts.is_finite() && *ts > 0.0)
            .unwrap_or_else(|| {
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0)
            });
        let cam = event
            .get("cam")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let cam_title = event
            .get("cam_title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let event_reason = event
            .get("judge_reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let Some(boxes) = event.get("boxes").and_then(Value::as_array) else {
            return Vec::new();
        };
        // 同一帧同一个类别可能有多个框：取「最大/最近」的那个做判定，只报一条。
        let mut candidates: HashMap<String, (f64, Option<NormRect>, f64, String)> = HashMap::new();
        for item in boxes {
            if item
                .get("synthetic")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let Some(label) = item.get("label").and_then(Value::as_str) else {
                continue;
            };
            let Some(conf) = item.get("conf").and_then(Value::as_f64) else {
                continue;
            };
            if conf < threshold {
                continue;
            }
            let rect = norm_rect(event, item);
            let ratio = rect.map(NormRect::area);
            // 只报近距离：画框要进入所选方位（默认下方）的 1/3；坐标/尺寸缺失时不知道远近，放行
            if let Some(rect) = rect
                && !rect.in_near_zone(&self.near_zone, self.near_fraction)
            {
                continue;
            }
            // 航段目标占比过滤（开关打开才生效）：占比 = 画框面积 / 整帧面积；
            // 坐标缺失时放行（未知 ≠ 没有）。
            if self.box_ratio_enabled
                && let Some(area) = ratio
                && (area + 1e-9 < self.min_box_ratio || area > self.max_box_ratio + 1e-9)
            {
                continue;
            }
            let rank = ratio.unwrap_or(-1.0);
            // 同上：judge_reason 总结优先，逐框 reason 兜底
            let reason = if event_reason.is_empty() {
                item.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            } else {
                event_reason.clone()
            };
            let replace = candidates
                .get(label)
                .map(|(old_conf, _, old_rank, _)| {
                    rank > *old_rank || (rank == *old_rank && conf > *old_conf)
                })
                .unwrap_or(true);
            if replace {
                candidates.insert(label.to_string(), (conf, rect, rank, reason));
            }
        }
        let mut out = Vec::new();
        for (label, (conf, rect, rank, reason)) in candidates {
            let _ = rank;
            let Some(state) = self.leg.get_mut(&label) else {
                self.leg
                    .insert(label.clone(), LegLabelState { last_alert_at: now });
                out.push(Detected {
                    label,
                    conf,
                    cam: cam.clone(),
                    cam_title: cam_title.clone(),
                    box_ratio: rect.map(NormRect::area),
                    reason,
                });
                continue;
            };
            let interval_ok =
                self.interval_secs <= 0.0 || now - state.last_alert_at >= self.interval_secs - 1e-9;
            if interval_ok {
                state.last_alert_at = now;
                out.push(Detected {
                    label: label.clone(),
                    conf,
                    cam: cam.clone(),
                    cam_title: cam_title.clone(),
                    box_ratio: rect.map(NormRect::area),
                    reason,
                });
            }
        }
        out
    }
}

mod agent;
mod evidence;
mod window;

// 子模块里的实现与自由函数：窗口 / 存证 / Agent 调用各自成文件。
// 这些再导出只给 `tests` / `agent_flow` 用（`use super::*`）
#[allow(unused_imports)]
pub(crate) use agent::*;
#[allow(unused_imports)]
pub(crate) use evidence::*;
#[allow(unused_imports)]
pub(crate) use window::*;

#[cfg(test)]
mod tests;

/// 端到端：起一个假板端 Agent（HTTP + SSE），把「客户端代调」整条链路跑一遍。
#[cfg(test)]
mod agent_flow;
