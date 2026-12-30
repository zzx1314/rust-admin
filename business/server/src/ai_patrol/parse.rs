//! 纯函数：状态/阶段判定、阈值与数量解析、场景与类别解析、SSE 切帧。

// 同一模块拆出来的几块共用一个词汇表（`Window` / `WindowConfig` / `Hit` …），
// 逐个列名只会在每次加类型时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/* ------------------------------- 纯函数 ------------------------------- */

pub(crate) fn is_terminal_status(status: &str) -> bool {
    crate::core::status::is_terminal(status)
}

pub(crate) fn is_arrival_stage(stage: &str) -> bool {
    matches!(
        stage,
        // 导航模式（`5000 kind=2`）的目标点到达事件（§2.6.8）：index/total 在
        // `last_event.data` 与 `detail.last_arrived_goal` 里，客户端已换算成路线下标。
        "patrol.point_arrived" | "patrol.waiting" | "navigation.goal_arrived"
    )
}

/// 动作是否属于「AI 识别」：动作名含 `AI` 或 `识别`。
///
/// 注意排除「红外测温」这类同样带中文的动作——它不含「识别」二字，不受影响。
pub(crate) fn is_ai_action(kind: &str) -> bool {
    kind.to_ascii_uppercase().contains("AI") || kind.contains("识别")
}

/// 窗口秒数：跟着停留时长走（`dwell + 8`），下限 10 s，上限由配置给（默认 300 s）。
///
/// 这里**不再**把长停留截断成 30 s：截断会让 `dwell=100` 的点只覆盖前 30 s，后面 70 s
/// 狗还站在那儿却不识别。离开航点由阶段收口（见 `is_point_stage`），不靠时长兜。
pub(crate) fn window_secs(dwell: i64, max_secs: u64) -> u64 {
    let base = dwell.max(4) + 8;
    let max = max_secs.max(WINDOW_MIN_SECS);
    (base as u64).clamp(WINDOW_MIN_SECS, max)
}

/// 「还在航点上」的阶段：这些阶段窗口可以继续识别。
///
/// 其余阶段（`patrol.navigating` 前往下一点、`patrol.returning*` 返航、建图/导航任务的
/// 阶段）说明狗已经离开，窗口必须立刻关掉——否则相机会把路过的东西当成这个点的目标。
pub(crate) fn is_point_stage(stage: &str) -> bool {
    matches!(
        stage,
        "patrol.point_arrived"
            | "patrol.waiting"
            | "patrol.photographing"
            | "patrol.point_completed"
            // 导航模式的到点阶段：段尾航点停在这里等客户端作业；
            // 中断在点上时平台要重跑这个点（`resume_point_index`）。
            | "navigation.goal_arrived"
            // 导航模式「到点收尾 / 段完成」（`lifecycle` 还是 running）：狗还站在点上，
            // 窗口不能关。2026-12-02 `TK-1202-28`：本体到点后连发
            // `goal_arrived` → `settling`，`settling` 不在白名单里就被当成
            // 「已离开航点」关窗（点级 AI 只活了 300ms，一条告警都没有）。
            | "navigation.settling"
            | "navigation.succeeded"
    )
}

/// 5009 阶段是不是「正在走某一段」（航段窗口该活着的时候）。
///
/// 巡检的行进 / 返航阶段，加上导航模式（`5000 kind=2`）的 `navigation.navigating`
/// ——客户端把路线切成段后，段与段之间就是靠它起步。`recharge.*` / `mapping.*`
/// 不是路线航段，不能拿来开航段窗口。
pub(crate) fn is_travel_stage(stage: &str) -> bool {
    matches!(
        stage,
        "patrol.navigating"
            | "patrol.returning"
            | "patrol.returning_to_charge"
            // 导航模式（`5000 kind=2`）的「前往目标点」：客户端把路线切成段后，
            // 段与段之间就是靠这个阶段起步（航段 AI / 录像 / 播报 / 灯光都从这里开始）。
            // 建图任务是 `mapping.*`，普通导航任务也不会绑业务 taskCode，不会误触发。
            | "navigation.navigating"
    )
}

/// 置信度：`0.85` / `> 0.85` / `85%` 都认；`65℃` 这种温度阈值不算（>1 又会误判成 65 → 0.65）。
///
/// 规则：取第一个数字；`0 < x <= 1` 直接用，`1 < x <= 100` 且原文带 `%` 或整数时才 /100；
/// 其它情况返回 `None`，由场景默认值兜底。
pub(crate) fn parse_conf(text: &str) -> Option<f64> {
    let number = first_number(text)?;
    if (0.0..=1.0).contains(&number) && number > 0.0 {
        return Some(number);
    }
    if text.contains('%') && (1.0..=100.0).contains(&number) {
        return Some(number / 100.0);
    }
    None
}

pub(crate) fn first_number(text: &str) -> Option<f64> {
    let mut buf = String::new();
    let mut started = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() || (ch == '.' && started) {
            buf.push(ch);
            started = true;
        } else if started {
            break;
        }
    }
    if buf.is_empty() {
        return None;
    }
    buf.trim_end_matches('.').parse::<f64>().ok()
}

/// 动作里的「检查目标数量」：接受数字或数字字符串（编辑器可能是输入框），
/// 空/0/非法一律当「不核对数量」（`None`），上限 999 防脏数据。
pub(crate) fn parse_expect_count(value: Option<&Value>) -> Option<i64> {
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
    if number < 1 {
        return None;
    }
    Some(number.min(999))
}

/// 航段「近距离」判定默认方位：画面下方。
pub(crate) const DEFAULT_LEG_NEAR_ZONE: &str = "bottom";
/// 航段「近距离」判定默认范围：所选方位占画面该轴的 1/3（历史行为）。
pub(crate) const DEFAULT_LEG_NEAR_FRACTION: f64 = 1.0 / 3.0;
/// 航段「近距离」范围允许区间（5% ~ 95%），越界按边界钳制。
pub(crate) const LEG_NEAR_FRACTION_MIN: f64 = 0.05;
pub(crate) const LEG_NEAR_FRACTION_MAX: f64 = 0.95;
/// 航段目标占比过滤缺省下限（开关打开时的默认最小值，2% 面积）
pub(crate) const DEFAULT_LEG_MIN_BOX_RATIO: f64 = 0.02;
/// 航段目标占比过滤缺省上限（开关打开时的默认最大值，100% 面积）
pub(crate) const DEFAULT_LEG_MAX_BOX_RATIO: f64 = 1.0;
/// 航段同类别采集 / 上报默认间隔（秒）
pub(crate) const DEFAULT_LEG_ALERT_INTERVAL_SECS: u64 = 10;

/// 航段近距离判定方位归一化：`bottom`（默认）/ `top` / `left` / `right`。
/// 接受中文别名（上/下/左/右等），未知值一律回落 `bottom`（老路线行为不变）。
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

/// 解析动作字段 `aiLegNearZone`（缺省 / 非法用默认 `bottom`）。
pub(crate) fn parse_leg_near_zone(value: Option<&Value>) -> String {
    normalize_leg_near_zone(value.and_then(Value::as_str))
}

/// 航段近距离范围归一化：非有限 / 缺省回落 1/3，其余钳制到 5%~95%。
pub(crate) fn normalize_leg_near_fraction(value: Option<f64>) -> f64 {
    value
        .filter(|fraction| fraction.is_finite())
        .map(|fraction| fraction.clamp(LEG_NEAR_FRACTION_MIN, LEG_NEAR_FRACTION_MAX))
        .unwrap_or(DEFAULT_LEG_NEAR_FRACTION)
}

/// 解析动作字段 `aiLegNearFraction`（0~1 小数，缺省 / 非法用默认 1/3）。
pub(crate) fn parse_leg_near_fraction(value: Option<&Value>) -> f64 {
    let Some(value) = value else {
        return DEFAULT_LEG_NEAR_FRACTION;
    };
    if value.is_null() {
        return DEFAULT_LEG_NEAR_FRACTION;
    }
    let raw = value.as_f64().or_else(|| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .and_then(|text| text.parse::<f64>().ok())
    });
    normalize_leg_near_fraction(raw)
}

/// 解析航段目标占比下限（`aiLegMinBoxRatio`，0~0.95），缺省 / 非法用默认 2%。
/// 只在 `aiLegBoxRatioEnabled` 开关打开时参与过滤（关 = 不过滤，老路线行为不变）。
pub(crate) fn parse_leg_min_box_ratio(value: Option<&Value>) -> f64 {
    let Some(value) = value else {
        return DEFAULT_LEG_MIN_BOX_RATIO;
    };
    if value.is_null() {
        return DEFAULT_LEG_MIN_BOX_RATIO;
    }
    let raw = value.as_f64().or_else(|| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .and_then(|text| text.parse::<f64>().ok())
    });
    raw.filter(|ratio| ratio.is_finite())
        .map(|ratio| ratio.clamp(0.0, 0.95))
        .unwrap_or(DEFAULT_LEG_MIN_BOX_RATIO)
}

/// 解析航段目标占比上限（`aiLegMaxBoxRatio`，0~1.0），缺省 / 非法用默认 100%。
pub(crate) fn parse_leg_max_box_ratio(value: Option<&Value>) -> f64 {
    let Some(value) = value else {
        return DEFAULT_LEG_MAX_BOX_RATIO;
    };
    if value.is_null() {
        return DEFAULT_LEG_MAX_BOX_RATIO;
    }
    let raw = value.as_f64().or_else(|| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .and_then(|text| text.parse::<f64>().ok())
    });
    normalize_leg_max_box_ratio(raw)
}

/// 航段目标占比上限归一化：非有限 / 缺省回落 100%，其余钳制到 0%~100%。
pub(crate) fn normalize_leg_max_box_ratio(value: Option<f64>) -> f64 {
    value
        .filter(|ratio| ratio.is_finite())
        .map(|ratio| ratio.clamp(0.0, DEFAULT_LEG_MAX_BOX_RATIO))
        .unwrap_or(DEFAULT_LEG_MAX_BOX_RATIO)
}

/// 航段目标占比范围归一化：钳制后若 min > max 自动互换（与客户端 / 板端同口径）。
pub(crate) fn normalize_leg_box_ratio_range(min: f64, max: f64) -> (f64, f64) {
    let lo = min.clamp(0.0, 0.95);
    let hi = normalize_leg_max_box_ratio(Some(max));
    if lo > hi { (hi, lo) } else { (lo, hi) }
}

/// 解析动作字段 `aiLegBoxRatioEnabled`（默认关）。
pub(crate) fn parse_leg_box_ratio_enabled(value: Option<&Value>) -> bool {
    let Some(value) = value else {
        return false;
    };
    if let Some(flag) = value.as_bool() {
        return flag;
    }
    if let Some(number) = value.as_i64() {
        return number != 0;
    }
    value
        .as_str()
        .map(|text| {
            matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// 解析航段采集间隔（`aiLegAlertInterval`，秒，0~3600），缺省 / 非法用默认 10s。
pub(crate) fn parse_leg_alert_interval(value: Option<&Value>) -> u64 {
    let Some(value) = value else {
        return DEFAULT_LEG_ALERT_INTERVAL_SECS;
    };
    if value.is_null() {
        return DEFAULT_LEG_ALERT_INTERVAL_SECS;
    }
    let raw = value.as_u64().or_else(|| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .and_then(|text| text.parse::<u64>().ok())
    });
    raw.map(|secs| secs.min(3600))
        .unwrap_or(DEFAULT_LEG_ALERT_INTERVAL_SECS)
}

/// AI 识别的推理引擎归一化：`local`（板端 RKNN，默认）/ `cloud`（云端视觉大模型，
/// 阿里云 DashScope 推理验证）/ `hybrid`（本地先筛，低置信度才发云端确认）。
/// 中文 / 别名宽松识别，未知值一律回落到 `local`。
pub(crate) fn normalize_engine(value: Option<&str>) -> String {
    let text = value
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    // 混合引擎（本地先筛 + 低置信度才云端确认）必须**先于**云端判断：
    // 中文别名「本地+云端确认」里也含「云端」。
    if matches!(
        text.as_str(),
        "hybrid"
            | "mixed"
            | "auto"
            | "local_first"
            | "local+cloud"
            | "local_cloud"
            | "local-cloud"
            | "hybrid_confirm"
    ) || text.contains("混合")
        || text.contains("本地优先")
        || (text.contains("本地") && text.contains("云端"))
    {
        return "hybrid".to_string();
    }
    match text.as_str() {
        "cloud" | "ai" | "vlm" | "llm" | "dashscope" | "qwen" => "cloud".to_string(),
        _ if text.contains("云端") || text.contains("大模型") => "cloud".to_string(),
        _ => "local".to_string(),
    }
}

/// 标签说明归一（内置 / 自定义类别均可）：`{标签: 补充说明}`，trim / 去空 / 限长 500 字（最多 50 条）。
/// 未知 / 非对象一律空表（老路线没有这个字段）。
pub(crate) fn parse_label_notes(
    value: Option<&Value>,
) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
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

/// 云端模型名归一：空 → `None`（板端默认 `DASHSCOPE_MODEL`）；显式指定就原样保留
/// （`deepseek-v4.1-flash-1214` / `qwen3.8-omni-flash` …；不可用由板端报错，不静默换模型）。
pub(crate) fn normalize_cloud_model(value: Option<&str>) -> Option<String> {
    let text = value.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    Some(text.chars().take(120).collect())
}

/// 任务类型归一化：`exist`（检测是否存在）/ `count`（检测数量是否正确）。
///
/// 兼容三种来源：路线编辑器写 `checkType`；老数据只有 `expectCount`（给了数量就按
/// 数量任务算）；两者都没有就是存在性任务。中文别名也认（手改 route_data 时不踩坑）。
pub(crate) fn normalize_check_type(explicit: Option<&str>, expect: Option<i64>) -> String {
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

/// `exist` 任务告警条件：检出目标时告警（默认，适合「不该出现」的目标）。
pub(crate) const ALERT_ON_PRESENT: &str = "present";
/// `exist` 任务告警条件：看满停留时长仍零检出时告警（适合「必须有」的目标）。
pub(crate) const ALERT_ON_MISSING: &str = "missing";

/// 存在性任务的告警条件归一化：显式 `alertOn` 优先（`present` / `missing`），
/// 老数据只有 `alertWhenMissing` 时按 `missing` 映射，其余一律 `present`。
///
/// 注意：`alertWhenMissing` 以前的语义是「命中告警之外，未检出**也**告警」，
/// 现场配在「必须有」的灭火器上会每轮都报；现在 `missing` 模式下命中只写任务
/// 时间线、不落告警，语义才真的对得上「不存在触发告警」。
pub(crate) fn normalize_alert_on(
    explicit: Option<&str>,
    legacy_alert_when_missing: bool,
) -> String {
    let text = explicit.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return if legacy_alert_when_missing {
            ALERT_ON_MISSING
        } else {
            ALERT_ON_PRESENT
        }
        .to_string();
    }
    let lower = text.to_ascii_lowercase();
    if lower == "missing"
        || lower == "absent"
        || lower == "none"
        || text.contains("不存在")
        || text.contains("未检出")
        || text.contains("未找到")
        || text.contains("缺失")
    {
        ALERT_ON_MISSING.to_string()
    } else {
        ALERT_ON_PRESENT.to_string()
    }
}

/// 一次识别最多同时用几路相机（`dogcam` + `cam0`~`cam3` = 5 路，与板端
/// `DETECT_ALLOWED_CAMS` 一致）。超出的按顺序丢掉：板端 NPU 是分时轮询，
/// 路数越多每路帧率越低，不能让脏数据把帧率摊薄。
pub(crate) const MAX_AI_CAMERAS: usize = 5;

/// 识别用哪几路相机（**多选**）：路线动作优先，否则看客户端报上来的。
///
/// **两级都是空就不指定**（返回空 `Vec`），而不是猜一个默认值：
///
/// - 历史路线没这个字段，板端 `DETECT_CAMS` 才是它的默认，平台不该替它决定；
/// - 操作员在「实时视频」里把 AI 手动切到 `cam0`，下一个航点开窗时如果平台又把
///   `cams` 写回 `dogcam`，那次手动切换连一个航点都活不过（2026-12-01 现场：挡住
///   机器狗前置后 AI 全是黑画面，切到背包相机也活不过一个航点）。
///
/// 只有非空时才随 `ai_start` / `detect/*` 下发 `cams`。
pub(crate) fn resolve_cameras(route_cameras: &[String], client_cameras: &[String]) -> Vec<String> {
    // 客户端上报的数组没经过 `parse_cameras`（那是解析 `Value` 的）：这里再清一遍，
    // 免得脏数据 / 超多路把板端帧率摊薄。
    let clean = |cams: &[String]| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for cam in cams {
            let text = cam.trim();
            if text.is_empty() || out.len() >= MAX_AI_CAMERAS {
                continue;
            }
            if !out.iter().any(|item| item == text) {
                out.push(text.to_string());
            }
        }
        out
    };
    let route = clean(route_cameras);
    if route.is_empty() {
        clean(client_cameras)
    } else {
        route
    }
}

/// 解析「用哪几路识别」：新字段 `aiCameras`（数组，多选）优先，老字段
/// `aiCamera`（字符串，单选 / 历史数据）兜底。
///
/// 去掉空白、去重、只留字符串，并限制在 [`MAX_AI_CAMERAS`] 路以内；
/// 具体路名（`dogcam` / `cam0`~`cam3`）的合法性由板端 `_norm_cams` 兜底，
/// 平台不抄一份白名单（多一个地方要同步）。
pub(crate) fn parse_cameras(multi: Option<&Value>, single: Option<&Value>) -> Vec<String> {
    fn push(out: &mut Vec<String>, value: &str) {
        let text = value.trim();
        if text.is_empty() || out.len() >= MAX_AI_CAMERAS {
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

/// 日志 / 状态输出里显示「哪几路」：没指定就写「板端默认」（板端 `DETECT_CAMS`）。
pub(crate) fn cam_label(cameras: &[String]) -> String {
    if cameras.is_empty() {
        "板端默认".to_string()
    } else {
        cameras.join("/")
    }
}

/// `plan_hit` 里的「结论帧是哪一路拍的」：`(found_cam, found_cam_title)`。
fn plan_hit_cam(event: &Value) -> (String, String) {
    let cam = event
        .get("found_cam")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let title = event
        .get("found_cam_title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (cam, title)
}

/// 板端 `plan_hit` 事件里的数量核对结论：只在 `countAlert` 为真时返回
/// （期望数量, 实际检出, 证据图路径, 相机, 相机中文名, 判断原因）。
pub(crate) fn plan_hit_alert(event: &Value) -> Option<(i64, i64, String, String, String, String)> {
    if event.get("type").and_then(Value::as_str) != Some("plan_hit") {
        return None;
    }
    if event.get("count_alert").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let expect = event.get("expect_count").and_then(Value::as_i64)?;
    let found = event
        .get("found_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let evidence = event
        .get("evidence")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (cam, cam_title) = plan_hit_cam(event);
    let reason = event
        .get("judge_reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    Some((expect, found, evidence, cam, cam_title, reason))
}

/// 板端 `plan_hit` 事件里的「数量核对一致」：只有**数量任务 + 开了「一致也通知」+
/// `count_ok=true`** 才返回（期望数量, 实际检出, 证据图路径, 相机, 相机中文名）。
///
/// 服务端直连板端时走这条路；客户端代调模式下由客户端把同一事件转成 `ai_count`
/// （见 [`AiPatrol::on_client_count`]），两边最后都到 [`record_count_ok`]。
pub(crate) fn plan_hit_count_ok(
    event: &Value,
    config: &WindowConfig,
) -> Option<(i64, i64, String, String, String)> {
    if config.check_type != "count" || !config.notify_when_ok {
        return None;
    }
    if event.get("type").and_then(Value::as_str) != Some("plan_hit") {
        return None;
    }
    if event.get("count_ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let expect = event.get("expect_count").and_then(Value::as_i64)?;
    let found = event
        .get("found_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if found != expect {
        return None;
    }
    let evidence = event
        .get("evidence")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (cam, cam_title) = plan_hit_cam(event);
    Some((expect, found, evidence, cam, cam_title))
}

/// `[name, {properties:{...}}]` 之类都无所谓的宽松查找：把 SSE 里的一帧 `detect` 事件
/// 翻成「第一个超过阈值的类别」。
///
/// 返回（类别, 置信度, 相机, 相机中文名, 判断原因）：`cam` 是**这一帧**是哪一路推理出来的
/// （多路分时轮询，每帧只有一路），告警正文靠它写「摄像头 左后(cam3)」。
pub(crate) fn detect_hit(
    event: &Value,
    threshold: f64,
) -> Option<(String, f64, String, String, String)> {
    if event.get("type").and_then(Value::as_str) != Some("detect") {
        return None;
    }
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
    let boxes = event.get("boxes").and_then(Value::as_array)?;
    boxes.iter().find_map(|item| {
        // 云端只返回 counts 数量没坐标时生成的占位框：无画面证据，不触发告警
        if item
            .get("synthetic")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return None;
        }
        let conf = item.get("conf").and_then(Value::as_f64)?;
        if conf < threshold {
            return None;
        }
        let label = item
            .get("zh")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .or_else(|| item.get("label").and_then(Value::as_str))
            .unwrap_or("未知目标");
        // judge_reason 是顶层一句话总结（覆盖本帧所有检出，多处都写到），
        // 逐框 reason 只描述这一处；优先用总结，避免告警里只描述一处。
        let reason = event
            .get("judge_reason")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .or_else(|| item.get("reason").and_then(Value::as_str))
            .unwrap_or_default()
            .trim()
            .to_string();
        Some((
            label.to_string(),
            conf,
            cam.clone(),
            cam_title.clone(),
            reason,
        ))
    })
}

/// 归一化画框（0~1，左上原点）：判断航段上是不是同一个目标。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NormRect {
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

fn box_label(item: &Value) -> Option<&str> {
    item.get("zh")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .or_else(|| item.get("label").and_then(Value::as_str))
}

/// 服务端直连模式的一帧检出（带画框几何，航段策略要用）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HitCandidate {
    pub(crate) label: String,
    pub(crate) conf: f64,
    pub(crate) cam: String,
    pub(crate) cam_title: String,
    /// 云端模型给的判断原因（本地模型为空）
    pub(crate) reason: String,
    pub(crate) rect: Option<NormRect>,
}

#[derive(Clone, Debug)]
struct LegLabelState {
    last_alert_at: f64,
}

/// 直连模式的窗口检出跟踪：航点窗口仍是「同类别整窗只报一次」，航段窗口按
/// 「所选方位 1/3 为近距 + 采集间隔（默认 10s）」去重（与客户端代调模式同一套口径）。
pub(crate) struct DirectHitTracker {
    leg: bool,
    interval_secs: f64,
    near_zone: String,
    near_fraction: f64,
    /// 航段目标占比过滤（`legBoxRatioEnabled`，默认关）
    box_ratio_enabled: bool,
    min_box_ratio: f64,
    max_box_ratio: f64,
    seen: HashSet<String>,
    leg_seen: std::collections::HashMap<String, LegLabelState>,
}

impl DirectHitTracker {
    pub(crate) fn new(config: &WindowConfig) -> Self {
        Self {
            leg: config.scope == SCOPE_LEG,
            interval_secs: config.leg_alert_interval_secs as f64,
            near_zone: normalize_leg_near_zone(Some(&config.leg_near_zone)),
            near_fraction: normalize_leg_near_fraction(Some(config.leg_near_fraction)),
            box_ratio_enabled: config.leg_box_ratio_enabled,
            min_box_ratio: config.leg_min_box_ratio,
            max_box_ratio: config.leg_max_box_ratio,
            seen: HashSet::new(),
            leg_seen: std::collections::HashMap::new(),
        }
    }

    pub(crate) fn take(&mut self, event: &Value, threshold: f64) -> Vec<HitCandidate> {
        if !self.leg {
            let Some((label, conf, cam, cam_title, reason)) = detect_hit(event, threshold) else {
                return Vec::new();
            };
            if !self.seen.insert(label.clone()) {
                return Vec::new();
            }
            return vec![HitCandidate {
                label,
                conf,
                cam,
                cam_title,
                reason,
                rect: None,
            }];
        }
        if event.get("type").and_then(Value::as_str) != Some("detect") {
            return Vec::new();
        }
        let now = event
            .get("ts")
            .and_then(Value::as_f64)
            .filter(|ts| ts.is_finite() && *ts > 0.0)
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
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
        let mut candidates: std::collections::HashMap<String, (f64, Option<NormRect>, String)> =
            std::collections::HashMap::new();
        for item in boxes {
            if item
                .get("synthetic")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let Some(conf) = item.get("conf").and_then(Value::as_f64) else {
                continue;
            };
            if conf < threshold {
                continue;
            }
            let Some(label) = box_label(item) else {
                continue;
            };
            let rect = norm_rect(event, item);
            let ratio = rect.map(NormRect::area);
            // 只报近距离：画框要进入所选方位（默认下方）的 1/3；坐标/尺寸缺失时放行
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
                .map(|(old_conf, old_rect, _)| {
                    let old_rank = old_rect.map(NormRect::area).unwrap_or(-1.0);
                    rank > old_rank || (rank == old_rank && conf > *old_conf)
                })
                .unwrap_or(true);
            if replace {
                candidates.insert(label.to_string(), (conf, rect, reason));
            }
        }
        let mut out = Vec::new();
        for (label, (conf, rect, reason)) in candidates {
            let Some(state) = self.leg_seen.get_mut(&label) else {
                self.leg_seen
                    .insert(label.clone(), LegLabelState { last_alert_at: now });
                out.push(HitCandidate {
                    label,
                    conf,
                    cam: cam.clone(),
                    cam_title: cam_title.clone(),
                    reason,
                    rect,
                });
                continue;
            };
            let interval_ok =
                self.interval_secs <= 0.0 || now - state.last_alert_at >= self.interval_secs - 1e-9;
            if interval_ok {
                state.last_alert_at = now;
                out.push(HitCandidate {
                    label: label.clone(),
                    conf,
                    cam: cam.clone(),
                    cam_title: cam_title.clone(),
                    reason,
                    rect,
                });
            }
        }
        out
    }
}

/// 从 SSE 文本缓冲里切出完整事件（按空行分隔，取 `data:` 行）。
pub(crate) fn take_sse_events(buffer: &mut String) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(position) = buffer.find("\n\n") {
        let block: String = buffer.drain(..position + 2).collect();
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

pub(crate) struct Scene {
    pub(crate) task: String,
    pub(crate) conf: f64,
}

/// 动作里**明确配了**模型包（`scene`），但板端模型目录里没有它 → 返回那个名字。
///
/// 为什么不能让它悄悄换成别的模型跑：模型包被删 / 改名之后，关键词兜底会挑一个「最像」
/// 的（一个都不像就退回列表第一个），现场看到的是「路线里配的是 `model_1207_*`、
/// 告警正文写的也是它、实际跑的是另一个模型」——数量核对与「未检出」结论全是错的，
/// 而且从任何界面都看不出来（2026-12 广汇园区二期 v1.1-东区 P3 / P8 引用了已删除的
/// `model_1207_*`，狗照跑、任务照绿）。调用方拿到 `Some` 时应当**跳过这个动作**并在
/// 任务时间线留一行，而不是换模型。
///
/// `tasks` 读不到（没接背包 / 目录接口失败 / 老客户端不带）时一律返回 `None`：
/// **不知道 ≠ 不存在**，不能因为读不到目录就把所有 AI 动作停掉。
pub(crate) fn missing_scene(tasks: Option<&Value>, scene: Option<&str>) -> Option<String> {
    let wanted = scene.map(str::trim).filter(|value| !value.is_empty())?;
    let list = tasks?.get("tasks")?.as_array()?;
    let found = list.iter().any(|item| {
        item.get("task")
            .and_then(Value::as_str)
            .is_some_and(|task| task.eq_ignore_ascii_case(wanted))
    });
    if found {
        None
    } else {
        Some(wanted.to_string())
    }
}

/// 把动作参数对到 Agent 的模型场景上。
///
/// 两个来源，优先级从高到低：
///
/// 1. `scene`：路线编辑器从「实时视频 → AI 识别」模型目录里选的模型包 id（如 `fire`），
///    精确匹配 `task`，不做猜词——现场选什么就跑什么；
/// 2. `hint`（动作 `param`）：历史数据 / 手填的中文提示（「烟火 / 人员 / 仪表读数」）。
///    按 `/ 、 , 空格` 切词，匹配 `task` / `name` / `desc` 与每个类别的 `name`、`zh`，
///    命中最多者胜；一个都不命中时退回第一个可用场景（并打 WARN），总比「什么都不跑」好排查。
///
/// ⚠️ 关键词兜底**只在 `scene` 压根没配时**生效。配了 `scene` 却在目录里找不到时
/// 返回 `None`（不换模型跑），调用方用 [`missing_scene`] 写任务时间线并跳过这个动作——
/// 否则现场看到的是「配的 A、跑的 B」。
pub(crate) fn resolve_scene(
    tasks: Option<&Value>,
    hint: &str,
    scene: Option<&str>,
) -> Option<Scene> {
    let list = tasks?.get("tasks")?.as_array()?;
    let wanted = scene.map(str::trim).filter(|value| !value.is_empty());

    if let Some(wanted) = wanted
        && let Some(found) = list.iter().find(|item| {
            item.get("task")
                .and_then(Value::as_str)
                .is_some_and(|task| task.eq_ignore_ascii_case(wanted))
        })
    {
        let scene = Scene {
            task: found
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            conf: found.get("conf").and_then(Value::as_f64).unwrap_or(0.5),
        };
        debug!(
            "AI 识别场景：按路线编辑器选的模型包直接命中 → {}",
            scene.task
        );
        return Some(scene);
    }
    if let Some(wanted) = wanted {
        warn!(
            "AI 识别：路线里指定的场景「{wanted}」不在板端模型列表里（模型包可能已被删除 /\
             改名），不再退回关键词匹配（那会跑成另一个模型），请到路线编辑里重选场景"
        );
        // 配了模型包却没找到：**不许**换成别的模型跑。关键词兜底只留给「压根没配场景」
        // 的老数据（下面那段），调用方用 [`missing_scene`] 判断要不要写任务时间线。
        return None;
    }

    let tokens: Vec<String> = hint
        .split(['/', '、', ',', '，', ' '])
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect();

    let mut best: Option<(usize, Scene)> = None;
    let mut fallback: Option<Scene> = None;
    for item in list {
        let ok = item.get("ok").and_then(Value::as_bool).unwrap_or(true);
        let task = item
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if task.is_empty() {
            continue;
        }
        let scene = Scene {
            task: task.clone(),
            conf: item.get("conf").and_then(Value::as_f64).unwrap_or(0.5),
        };
        if ok && fallback.is_none() {
            fallback = Some(Scene {
                task: scene.task.clone(),
                conf: scene.conf,
            });
        }
        let mut haystack = String::new();
        for key in ["task", "name", "desc"] {
            if let Some(text) = item.get(key).and_then(Value::as_str) {
                haystack.push_str(&text.to_lowercase());
                haystack.push(' ');
            }
        }
        if let Some(labels) = item.get("labels").and_then(Value::as_array) {
            for label in labels {
                for key in ["name", "zh"] {
                    if let Some(text) = label.get(key).and_then(Value::as_str) {
                        haystack.push_str(&text.to_lowercase());
                        haystack.push(' ');
                    }
                }
            }
        }
        let score = tokens
            .iter()
            .filter(|token| haystack.contains(token.as_str()))
            .count();
        if score > 0 && best.as_ref().map(|(top, _)| score > *top).unwrap_or(true) {
            best = Some((score, scene));
        }
    }

    if let Some((score, scene)) = best {
        debug!(
            "AI 识别场景匹配：提示「{hint}」命中 {} 个关键词 → {}",
            score, scene.task
        );
        return Some(scene);
    }
    if let Some(scene) = fallback {
        warn!(
            "AI 识别：动作参数「{hint}」没有匹配到任何模型场景，退回 {}（可在动作参数里填模型中文名）",
            scene.task
        );
        return Some(scene);
    }
    None
}

/// 场景自带类别（`(name, ignored)`）：读不到目录返回空。
fn scene_label_entries(tasks: Option<&Value>, scene: &str) -> Vec<(String, bool)> {
    let Some(item) = tasks
        .and_then(|value| value.get("tasks"))
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|item| item.get("task").and_then(Value::as_str) == Some(scene))
        })
    else {
        return Vec::new();
    };
    item.get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|label| {
                    let name = label.get("name").and_then(Value::as_str)?;
                    let ignored = label
                        .get("ignored")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    Some((name.to_string(), ignored))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 把动作里勾选的识别类别对到解析出的场景上。
///
/// 只保留该场景真实存在（且未被板端标记 `ignored`）的类别名——英文 `name`，
/// 与「实时视频」下发的 `labels` 是同一套。全部失效时返回空，调用方传
/// `labels: null` 让 Agent 用该场景的全部类别（比「一个都不识别」安全）。
pub(crate) fn scene_labels(tasks: Option<&Value>, scene: &str, wanted: &[String]) -> Vec<String> {
    if wanted.is_empty() {
        return Vec::new();
    }
    let known: Vec<String> = scene_label_entries(tasks, scene)
        .into_iter()
        .filter(|(_, ignored)| !ignored)
        .map(|(name, _)| name)
        .collect();
    if known.is_empty() {
        return Vec::new();
    }
    let keep: Vec<String> = wanted
        .iter()
        .filter(|name| known.iter().any(|item| item == *name))
        .cloned()
        .collect();
    if keep.len() != wanted.len() {
        warn!(
            "AI 识别：场景 {scene} 上不存在的类别已忽略（勾了 {} 个，保留 {} 个）：{wanted:?}",
            wanted.len(),
            keep.len()
        );
    }
    keep
}

/// 按推理引擎过滤勾选类别（在 [`scene_labels`] 之上多认云端自定义标签）：
///
/// - `local`（板端 RKNN）：类别由模型包 `labels.txt` 固定，未知类别必须丢掉（老口径）；
/// - `cloud` / `hybrid`（云端视觉大模型）：提示词是按类别清单生成的，允许操作员手动
///   输入板端模型包之外的标签（云端可以认任意类别），这些未知标签**原样保留**。
///
/// 已知类别照旧过滤 `ignored` 并用目录里的写法；自定义标签 trim / 去空 / 忽略大小写去重。
pub(crate) fn scene_labels_for_engine(
    tasks: Option<&Value>,
    scene: &str,
    wanted: &[String],
    engine: &str,
) -> Vec<String> {
    if normalize_engine(Some(engine)) == "local" {
        return scene_labels(tasks, scene, wanted);
    }
    let known = scene_label_entries(tasks, scene);
    let mut out: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in wanted {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        let (value, ignored) = match known
            .iter()
            .find(|(item, _)| item.eq_ignore_ascii_case(name))
        {
            Some((canonical, ignored)) => (canonical.clone(), *ignored),
            None => (name.to_string(), false),
        };
        if ignored {
            continue;
        }
        if seen.insert(value.to_lowercase()) {
            out.push(value);
        }
    }
    out
}
