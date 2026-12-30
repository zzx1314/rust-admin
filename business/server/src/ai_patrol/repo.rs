//! 数据读取与落库：任务/航点/动作解析、告警与任务事件写入。

// 同一模块拆出来的几块共用一个词汇表（`Window` / `WindowConfig` / `Hit` …），
// 逐个列名只会在每次加类型时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/* ------------------------------- 数据读取 ------------------------------- */

pub(crate) struct TaskRow {
    pub(crate) park_id: Option<i64>,
    pub(crate) device_id: Option<i64>,
    pub(crate) route_id: Option<i64>,
    pub(crate) name: String,
}

pub(crate) struct PointRow {
    pub(crate) name: String,
    pub(crate) dwell: i64,
    pub(crate) actions: Vec<Value>,
}

pub(crate) struct AiAction {
    /// 动作 `param`：场景提示（老数据 / 手填关键词）
    pub(crate) hint: String,
    /// 动作 `threshold`：置信度原文
    pub(crate) threshold: String,
    /// 动作 `scene`：路线编辑器从实时视频模型目录里选的模型包（精确命中，不猜词）
    pub(crate) scene: Option<String>,
    /// 动作 `labels`：勾选的识别类别（Agent 的 label `name`，空 = 该场景全部类别）
    pub(crate) labels: Vec<String>,
    /// 动作 `expectCount`：检查目标数量（数量任务必填）
    pub(crate) expect_count: Option<i64>,
    /// 动作 `checkType`：`exist`（是否存在）/ `count`（数量是否正确）
    pub(crate) check_type: String,
    /// 动作 `alertOn`：`exist` 任务的告警条件（`present` 检出告警 / `missing` 未检出告警）
    ///
    /// 兼容老字段 `alertWhenMissing`：缺 `alertOn` 时 `true` 映射为 `missing`。
    pub(crate) alert_on: String,
    /// 动作 `notifyWhenOk`：未达到告警条件时也推一条企业微信回执（不落告警、不建单）
    ///
    /// `count` 任务兼容老字段 `notifyWhenCountOk`（数量一致时通知）。
    pub(crate) notify_when_ok: bool,
    /// 动作 `aiCameras`（多选，新字段）/ `aiCamera`（单选，历史数据）：识别用哪几路
    ///
    /// 空 = 没配（历史数据）：不下发 `cams`，板端用它自己那一路。
    pub(crate) ai_cameras: Vec<String>,
    /// 航段目标占比过滤开关（`aiLegBoxRatioEnabled`，默认关；仅航段生效）
    pub(crate) leg_box_ratio_enabled: bool,
    /// 航段目标占比过滤下限（`aiLegMinBoxRatio`，默认 2%，仅开关打开时生效）
    pub(crate) leg_min_box_ratio: f64,
    /// 航段目标占比过滤上限（`aiLegMaxBoxRatio`，默认 100%）
    pub(crate) leg_max_box_ratio: f64,
    /// 航段近距离判定方位（`aiLegNearZone`，默认 `bottom` = 画面下方）
    pub(crate) leg_near_zone: String,
    /// 航段近距离范围（`aiLegNearFraction`，默认 1/3，5%~95%）
    pub(crate) leg_near_fraction: f64,
    /// 航段同类别采集 / 上报间隔秒数（`aiLegAlertInterval`，默认 10）
    pub(crate) leg_alert_interval_secs: u64,
    /// 动作 `aiEngine`：推理引擎 `local`（板端 RKNN，默认）/ `cloud`（云端视觉大模型）/
    /// `hybrid`（本地先筛 + 低置信度才发云端确认）
    pub(crate) ai_engine: String,
    /// 动作 `aiCloudModel`：云端引擎用哪个模型（空 = 板端默认 `DASHSCOPE_MODEL`；
    /// 例如 `deepseek-v4.1-flash-1214` / `qwen3.8-omni-flash`）
    pub(crate) ai_cloud_model: Option<String>,
    /// 动作 `aiLabelNotes`：自定义标签说明 `{标签: 补充说明}`（云端 / 混合引擎写进提示词）
    pub(crate) label_notes: std::collections::BTreeMap<String, String>,
}

impl PointRow {
    /// 第一个「AI 识别」动作（老调用方 / 单动作节点）。
    pub(crate) fn find_ai_action(&self) -> Option<AiAction> {
        self.ai_action_at(0)
    }

    /// 这个节点一共配了几个「AI 识别」动作。
    ///
    /// 板端一个模型一个推理进程（同一帧同时识别），客户端按这份数量把全部模型塞进
    /// 同一个窗口（`ai_start.models`）；服务端直连模式只跑第一个（见 `mod.rs::on_progress`）。
    pub(crate) fn ai_action_count(&self) -> usize {
        self.actions
            .iter()
            .filter(|action| {
                action
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(is_ai_action)
            })
            .count()
    }

    /// 第 `ordinal` 个「AI 识别」动作（0 基，按路线 `actions[]` 的顺序）。
    pub(crate) fn ai_action_at(&self, ordinal: usize) -> Option<AiAction> {
        let action = self
            .actions
            .iter()
            .filter(|action| {
                action
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(is_ai_action)
            })
            .nth(ordinal)?;
        let expect_count = parse_expect_count(action.get("expectCount"));
        let alert_on = normalize_alert_on(
            action.get("alertOn").and_then(Value::as_str),
            action
                .get("alertWhenMissing")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        );
        let notify_when_ok = action
            .get("notifyWhenOk")
            .and_then(Value::as_bool)
            .or_else(|| action.get("notifyWhenCountOk").and_then(Value::as_bool))
            .unwrap_or(false);
        // 目标占比范围：钳制后 min > max 自动互换（与客户端 / 板端同口径）
        let (leg_min_box_ratio, leg_max_box_ratio) = normalize_leg_box_ratio_range(
            parse_leg_min_box_ratio(action.get("aiLegMinBoxRatio")),
            parse_leg_max_box_ratio(action.get("aiLegMaxBoxRatio")),
        );
        Some(AiAction {
            hint: action
                .get("param")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            threshold: action
                .get("threshold")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            expect_count,
            check_type: normalize_check_type(
                action.get("checkType").and_then(Value::as_str),
                expect_count,
            ),
            alert_on,
            notify_when_ok,
            // 多选优先（`aiCameras` 数组），老数据的 `aiCamera` 字符串兜底。
            ai_cameras: parse_cameras(action.get("aiCameras"), action.get("aiCamera")),
            leg_box_ratio_enabled: parse_leg_box_ratio_enabled(
                action.get("aiLegBoxRatioEnabled"),
            ),
            leg_min_box_ratio,
            leg_max_box_ratio,
            leg_near_zone: parse_leg_near_zone(action.get("aiLegNearZone")),
            leg_near_fraction: parse_leg_near_fraction(action.get("aiLegNearFraction")),
            leg_alert_interval_secs: parse_leg_alert_interval(action.get("aiLegAlertInterval")),
            ai_engine: normalize_engine(
                action
                    .get("aiEngine")
                    .and_then(Value::as_str)
                    .or_else(|| action.get("engine").and_then(Value::as_str)),
            ),
            ai_cloud_model: normalize_cloud_model(
                action
                    .get("aiCloudModel")
                    .and_then(Value::as_str)
                    .or_else(|| action.get("cloudModel").and_then(Value::as_str))
                    .or_else(|| action.get("model").and_then(Value::as_str)),
            ),
            label_notes: parse_label_notes(
                action
                    .get("aiLabelNotes")
                    .or_else(|| action.get("labelNotes")),
            ),
            scene: action
                .get("scene")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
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
        })
    }
}

/// `tasks` 里 AI 窗口需要的那几列（避免 clippy 的 `type_complexity`）
pub(crate) type TaskColumns = (i64, Option<i64>, Option<i64>, Option<i64>, String);

pub(crate) async fn load_task(
    db: &sqlx::SqlitePool,
    task_code: &str,
) -> Result<Option<TaskRow>, sqlx::Error> {
    let row: Option<TaskColumns> = sqlx::query_as(
        "SELECT id, park_id, device_id, route_id, task_name FROM tasks WHERE task_code = ?1",
    )
    .bind(task_code)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(_, park_id, device_id, route_id, name)| TaskRow {
        park_id,
        device_id,
        route_id,
        name,
    }))
}

/// 读任务**实际下发**的路线数据（优先 `route_snapshot.routeData`，已剔除 `skip=true`
/// 的航点；老任务退回 `routes.route_data` 并同样剔点），保证窗口下标与客户端上报一致。
async fn load_task_route_data(
    db: &sqlx::SqlitePool,
    task_code: &str,
    route_id: i64,
) -> Option<Value> {
    if let Some(data) = crate::domain::waypoint::task_route_data(db, task_code).await {
        return Some(data);
    }
    crate::domain::waypoint::route_data(db, route_id).await
}

pub(crate) async fn load_point(
    db: &sqlx::SqlitePool,
    task_code: &str,
    route_id: i64,
    index: i64,
) -> Result<Option<PointRow>, sqlx::Error> {
    let Some(data) = load_task_route_data(db, task_code, route_id).await else {
        return Ok(None);
    };
    let Some(point) = data
        .get("points")
        .and_then(Value::as_array)
        .and_then(|points| points.get(index as usize))
    else {
        return Ok(None);
    };
    Ok(Some(PointRow {
        name: point
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("航点")
            .to_string(),
        dwell: point.get("dwell").and_then(Value::as_i64).unwrap_or(0),
        actions: point
            .get("actions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    }))
}

/// 读路线里「从 `index` 这个航点出发」那一段的动作（航段窗口用）。
///
/// - `legs[index]`（`legs[i]` 从 P{i+1} 出发）优先；
/// - 没有就用 `returnLeg`（闭环返航段，起点是最后一个航点）；
/// - 都没有 = 这一段没配动作，返回 `None`。
///
/// `dwell` 恒为 0：航段没有「停留时长」，窗口跟着「走了多远」走，
/// 「看够了没有」由 `watched_enough` 的最低 4 s 兜底（见 `ai_patrol::watched_enough`）。
pub(crate) async fn load_leg(
    db: &sqlx::SqlitePool,
    task_code: &str,
    route_id: i64,
    index: i64,
) -> Result<Option<PointRow>, sqlx::Error> {
    let Some(data) = load_task_route_data(db, task_code, route_id).await else {
        return Ok(None);
    };
    let leg = data
        .get("legs")
        .and_then(Value::as_array)
        .and_then(|legs| legs.get(index as usize));
    let (name, node) = match leg {
        Some(leg) => (format!("航段 {}→{}", index + 1, index + 2), leg),
        None => {
            // 返航段：只有「最后一个航点」出发的那一段是 returnLeg
            let last = data
                .get("points")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
                .saturating_sub(1) as i64;
            let Some(return_leg) = data.get("returnLeg").filter(|value| !value.is_null()) else {
                return Ok(None);
            };
            if index != last {
                return Ok(None);
            }
            ("返航段".to_string(), return_leg)
        }
    };
    Ok(Some(PointRow {
        name,
        dwell: 0,
        actions: node
            .get("actions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    }))
}

/// 返回写入的 `alert_code`，供企业微信推送按码回查（见 `notify::alert_created`）。
///
/// `dedup_key` 是这个航点上的「同一个问题」的结构化标识（见
/// `migrations/024_alert_dedup_key.sql`）：自动工单按它去重，不再拿带置信度/证据路径的
/// 标题比相等，否则每轮巡检都会建一张新单。
pub(crate) async fn insert_alert(
    db: &sqlx::SqlitePool,
    config: &WindowConfig,
    content: &str,
    dedup_key: &str,
) -> Result<String, sqlx::Error> {
    let next_id = crate::core::ids::next_id(db, "alerts", "alerts").await?;
    let timestamp = now();
    let alert_code = format!("AL-{next_id:03}");
    sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status,
            occurred_at, handled_at, created_at, dedup_key, task_id)
         VALUES (?1, '警告', ?2, ?3, ?4, '未处理', ?5, NULL, ?5, ?6,
            (SELECT id FROM tasks WHERE task_code = ?7))",
    )
    .bind(&alert_code)
    .bind(content)
    .bind(config.device_id)
    .bind(config.park_id)
    .bind(&timestamp)
    .bind(dedup_key)
    .bind(&config.task_code)
    .execute(db)
    .await?;
    Ok(alert_code)
}

/// 航点 / 航段 AI 告警的结构化去重键：`ai:<device>:<taskCode>:<point>:<what>`
///
/// `what` 区分同一位置上的三件事：`<label>` 检出 / `count` 数量不一致 /
/// `missing` 未检出。同一轮与跨轮的同一件事都能靠它命中同一张在办工单。
///
/// 航段窗口（[`SCOPE_LEG`]）在 `what` 前面多一段 `leg:`：
/// `ai:<device>:<taskCode>:<起点下标>:leg:<what>`。这样「P3 的航点动作」与
/// 「从 P3 出发的航段动作」不会互相顶掉（否则 24h 内在办的工单会被复用）。
/// `notify::evidence_cleanup` 只读前三段（设备 / 计划 / 下标），多这一段不影响
/// 「推完即删板端存证」——两处存证都落在 `<计划>/pt<起点下标>/`。
pub(crate) fn ai_dedup_key(config: &WindowConfig, what: &str) -> String {
    let scope = if config.scope == SCOPE_LEG {
        "leg:"
    } else {
        ""
    };
    // 同一个航点上的第 2、3 个动作要各算各的告警：「未检出 / 数量不一致」的 `what`
    // 都是固定的（`missing` / `count`），不带动作序号时第二个动作会被第一个的去重键
    // 顶掉（24h 内在办工单复用 + 1 分钟推送去重），现场看到的就是「配了不告警」。
    // 第一个动作不加前缀，老数据 / 单动作航点的键与历史完全一致（工单复用不受影响）。
    let action = if config.action_index == 0 {
        String::new()
    } else {
        format!("a{}:", config.action_index + 1)
    };
    format!(
        "ai:{}:{}:{}:{}{}{}",
        config.device_code, config.task_code, config.point_index, scope, action, what
    )
}

pub(crate) async fn insert_task_event(
    db: &sqlx::SqlitePool,
    config: &WindowConfig,
    at: &str,
    content: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('ai', ?1, ?2, ?3,
                 (SELECT id FROM tasks WHERE task_code = ?4), ?5)",
    )
    .bind(format!("AI 识别 · {}", place_label(config)))
    .bind(content)
    .bind(config.device_id)
    .bind(&config.task_code)
    .bind(at)
    .execute(db)
    .await?;
    Ok(())
}
