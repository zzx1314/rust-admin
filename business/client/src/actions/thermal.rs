//! 航点红外测温：到点调板端 Agent `/api/thermal/measure`，超阈值上报平台告警。
//!
//! 为什么由客户端驱动：测温的时机只有 5009 的状态机知道（到点 / 离开），
//! 而热成像模组只有板端网口能直连（客户端与 Agent 同机 `127.0.0.1:8000`）。
//!
//! ```text
//! 路线动作「红外测温」→ plan.points[i] 的 thermalThreshold / thermalRegion
//!                                    ↓ 到点（patrol.point_arrived / waiting）
//!      板端 Agent POST /api/thermal/measure（读模组 /setting/zoneTempInfo）
//!                                    ↓ 读数 + 是否超阈值
//!      客户端 event(thermal) → 平台告警中心 + 企业微信（仅在超阈值时建告警）
//! ```
//!
//! 三条约定（改这块先看）：
//!
//! 1. **测温失败绝不影响巡检**：模组没上电 / 网线没插 / 老版本 Agent（404）都只打日志，
//!    台账里留一行「测温失败」，任务照跑。
//! 2. **到点同步测一次**：狗可能马上就走，晚一步量到的是下一段路；5009 每 500ms 一帧，
//!    按「(任务, 航点) 已经测过」去重。
//! 3. **告警阈值来自路线动作**（`thermalThreshold`，℃）：客户端只判 `over`，
//!    落库 / 去重 / 推群在业务平台（`event_type = "thermal"`）。

use crate::net::wire::DeviceEventPayload;
use crate::net::wire::WsMessage;
use crate::net::wire::send;
use robodog_device_client::core::config::Config;
use serde_json::Value;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tracing::info;
use tracing::warn;

/// 板端测温请求超时：一次 HTTP 往返几十毫秒，模组没上电时按板端
/// `THERMAL_TIMEOUT_SECS`（默认 3s）超时，这里留足余量。
const MEASURE_TIMEOUT: Duration = Duration::from_secs(8);

/// 没配阈值时的默认告警温度（℃），与板端 `THERMAL_DEFAULT_THRESHOLD` 一致。
pub const DEFAULT_THRESHOLD: f64 = 65.0;
/// 阈值下限（℃）：热成像低量程是 -20~150℃。
pub const MIN_THRESHOLD: f64 = -20.0;
/// 阈值上限（℃）：热成像高量程是 0~400℃。
pub const MAX_THRESHOLD: f64 = 400.0;
/// 最多支持几个测温区域（热成像模组固定 0~9）
const MAX_REGION: i64 = 9;

/// 需要测温的航点
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalPoint {
    /// 航点下标（0 基，与 `routeData.points` / 5009 `detail_index` 一致）
    pub index: i64,
    pub name: String,
    /// 告警阈值（℃）：读数 ≥ 它就上报（客户端只判 over）
    pub threshold: f64,
    /// 测温区域：`None` = 全屏最高温；`Some(0..=9)` = 模组上第 N 个测温区域
    pub region: Option<i64>,
}

/// 一条路线里的测温配置
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThermalPlan {
    pub points: Vec<ThermalPoint>,
}

impl ThermalPlan {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn point_at(&self, index: i64) -> Option<&ThermalPoint> {
        self.points.iter().find(|point| point.index == index)
    }
}

/// 动作是不是「红外测温」。
///
/// 排除「连续测温」（航段动作，语义是行进中持续采样，与到点单次测温不是一回事）。
pub fn is_thermal_action(action_type: &str) -> bool {
    let text = action_type.trim();
    !text.is_empty() && text.contains("测温") && !text.contains("连续")
}

/// 从阈值文案里抠数字（`> 65℃ 生成告警` → 65）：老数据只有 `threshold` 字符串。
fn threshold_from_text(text: &str) -> Option<f64> {
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() || (ch == '-' && current.is_empty()) || ch == '.' {
            current.push(ch);
        } else if !current.is_empty() {
            break;
        }
    }
    current
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

/// 阈值：数字字段 `thermalThreshold` 优先，老数据退回 `threshold` 文案 → 默认 65℃。
///
/// 夹到 [-20, 400]：越界的阈值板端会再夹一次，编辑器里也会拦，这里兜底。
fn threshold_of(action: &Value) -> f64 {
    let raw = action
        .get("thermalThreshold")
        .and_then(Value::as_f64)
        .or_else(|| {
            action
                .get("threshold")
                .and_then(Value::as_str)
                .and_then(threshold_from_text)
        })
        .unwrap_or(DEFAULT_THRESHOLD);
    if !raw.is_finite() {
        return DEFAULT_THRESHOLD;
    }
    raw.clamp(MIN_THRESHOLD, MAX_THRESHOLD)
}

/// 测温区域：`thermalRegion`（0~9）合法才认，其它一律当全屏最高温。
fn region_of(action: &Value) -> Option<i64> {
    action
        .get("thermalRegion")
        .and_then(Value::as_i64)
        .filter(|index| (0..=MAX_REGION).contains(index))
}

/// 解析 `routeData` 里所有「红外测温」动作（同一个航点只认第一条）。
pub fn parse_thermal_plan(route_data: &Value) -> ThermalPlan {
    let mut plan = ThermalPlan::default();
    let Some(points) = route_data.get("points").and_then(Value::as_array) else {
        return plan;
    };
    for (index, point) in points.iter().enumerate() {
        let Some(actions) = point.get("actions").and_then(Value::as_array) else {
            continue;
        };
        let Some(action) = actions.iter().find(|action| {
            action
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(is_thermal_action)
        }) else {
            continue;
        };
        plan.points.push(ThermalPoint {
            index: index as i64,
            name: point
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("航点")
                .to_string(),
            threshold: threshold_of(action),
            region: region_of(action),
        });
    }
    plan
}

#[derive(Default)]
struct State {
    task_code: Option<String>,
    plan: ThermalPlan,
    /// 这条任务已经处理过的航点（5009 每 500ms 一帧，不去重会反复调模组）。
    handled_points: HashSet<i64>,
    /// 这条任务已收尾：迟到的到点帧不再测温
    finished: bool,
    /// 板端 Agent 不支持测温（404 / 老版本）：本轮不再尝试
    unsupported: bool,
}

/// 航点红外测温运行态（进程内唯一）
pub struct Thermal {
    /// 板端 Agent 基地址（与 `ai_patrol` / `lights` / `record` / `photo` 共用）
    agent: String,
    enabled: bool,
    /// 测温用（超时短：它挡着 5009 的到点处理）
    client: reqwest::Client,
    state: Mutex<State>,
}

impl Thermal {
    pub fn new(config: &Config, enabled: bool) -> Self {
        Self {
            agent: config.ai_agent_url.trim_end_matches('/').to_string(),
            enabled,
            client: reqwest::Client::builder()
                .timeout(MEASURE_TIMEOUT)
                .build()
                .unwrap_or_default(),
            state: Mutex::new(State::default()),
        }
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// 新任务开始：换掉测温配置，清掉上一轮状态。
    pub async fn start_task(&self, task_code: &str, plan: ThermalPlan) {
        if !self.enabled {
            return;
        }
        if !plan.is_empty() {
            info!(
                "任务 {task_code} 含 {} 个测温航点（{}）",
                plan.points.len(),
                plan.points
                    .iter()
                    .map(|point| format!(
                        "{}={}℃/{}",
                        point.index,
                        point.threshold,
                        point
                            .region
                            .map(|index| format!("区域 {}", index + 1))
                            .unwrap_or_else(|| "全屏".to_string())
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }
        let mut state = self.state.lock().await;
        state.task_code = Some(task_code.to_string());
        state.plan = plan;
        state.handled_points.clear();
        state.finished = false;
    }

    /// 到点测温（5009 `patrol.point_arrived` / `patrol.waiting`）。
    ///
    /// 同一个点重复调用只测一次；这个点没有测温动作就什么都不做。
    pub async fn point_arrived(
        self: &Arc<Self>,
        out_tx: &mpsc::Sender<WsMessage>,
        task_code: &str,
        point_index: i64,
    ) {
        if !self.enabled {
            return;
        }
        let point = {
            let state = self.state.lock().await;
            if state.finished
                || state.unsupported
                || state.task_code.as_deref() != Some(task_code)
                || state.handled_points.contains(&point_index)
            {
                return;
            }
            state.plan.point_at(point_index).cloned()
        };
        let Some(point) = point else {
            // 没有测温动作也记一笔：这个点以后不再重复判断
            self.state.lock().await.handled_points.insert(point_index);
            return;
        };
        // 先落「已测」再发请求：测温是同步 await（模组超时最长 3s），
        // 5009 的下一帧可能已经排上了，不加这一句会连发好几次。
        {
            let mut state = self.state.lock().await;
            if state.finished
                || state.unsupported
                || state.task_code.as_deref() != Some(task_code)
                || state.handled_points.contains(&point_index)
            {
                return;
            }
            state.handled_points.insert(point_index);
        }
        let body = json!({
            "planId": task_code,
            "pointIndex": point.index,
            "pointName": point.name,
            "threshold": point.threshold,
            "region": point.region,
        });
        let event = match self.post("/api/thermal/measure", body).await {
            Ok(value) => {
                if !value.get("ok").and_then(Value::as_bool).unwrap_or(true) {
                    let error = value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("板端测温失败")
                        .to_string();
                    warn!(
                        "航点测温：任务 {task_code} 航点 {point_index}（{}）未读到温度（{error}）；巡检继续",
                        point.name
                    );
                    Some(failure_event(task_code, &point, &error))
                } else {
                    let over = value.get("over").and_then(Value::as_bool).unwrap_or(false);
                    // 先算好再进宏：`info!` 展开会引入 `tracing::field::Value` trait，
                    // 在参数里直接调 `Value::as_f64` 会被当成那个 trait（E0782）
                    let temperature = value.get("temperature").and_then(Value::as_f64);
                    let region_name = value
                        .get("regionName")
                        .and_then(Value::as_str)
                        .unwrap_or("全屏最高温");
                    let temperature_text = temperature
                        .map(|value| format!("{value:.1}℃"))
                        .unwrap_or_else(|| "读数缺失".to_string());
                    info!(
                        "航点测温：任务 {task_code} 航点 {point_index}（{}）{region_name} {temperature_text}，阈值 {}℃{}",
                        point.name,
                        point.threshold,
                        if over {
                            "（超阈值，已上报平台）"
                        } else {
                            ""
                        }
                    );
                    Some(event_of(task_code, &point, &value))
                }
            }
            Err(error) => {
                warn!(
                    "航点测温：任务 {task_code} 航点 {point_index}（{}）调板端失败（{error}）；巡检继续",
                    point.name
                );
                if error.contains("没有测温接口") {
                    self.state.lock().await.unsupported = true;
                    warn!(
                        "板端 Agent 未升级测温接口：本轮任务不再尝试测温（升级 backpack-agent 后自动恢复）"
                    );
                }
                Some(failure_event(task_code, &point, &error))
            }
        };
        if let Some(event) = event {
            send(
                out_tx,
                "event",
                serde_json::to_value(event).unwrap_or_default(),
            )
            .await;
        }
    }

    /// 任务终态 / 取消 / 本地收尾：迟到的到点帧不再测温。
    pub async fn finish_task(&self, _task_code: &str, _reason: &str) {
        if !self.enabled {
            return;
        }
        let mut state = self.state.lock().await;
        state.finished = true;
        state.handled_points.clear();
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        let response = self
            .client
            .post(format!("{}{path}", self.agent))
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("{path}: {error}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| format!("{path}: {error}"))?;
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err("板端 Agent 没有测温接口（旧版本）".to_string());
        }
        // 板端测温失败会回 400 + `{ok:false, error}`：正文仍然是有用的读数结论
        if !status.is_success() && serde_json::from_str::<Value>(&text).is_err() {
            return Err(format!("{path} HTTP {status}: {text}"));
        }
        serde_json::from_str(&text).map_err(|error| format!("{path} 响应不是 JSON: {error}"))
    }
}

/// 一次成功读数 → 平台事件（超阈值时平台建告警，正常读数只留任务时间线）。
fn event_of(task_code: &str, point: &ThermalPoint, value: &Value) -> DeviceEventPayload {
    let temperature = value.get("temperature").and_then(Value::as_f64);
    let over = value.get("over").and_then(Value::as_bool).unwrap_or(false);
    let region_name = value
        .get("regionName")
        .and_then(Value::as_str)
        .unwrap_or("全屏最高温");
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| match temperature {
            Some(temperature) => format!(
                "任务 {task_code} 航点「{}」红外测温 {region_name} {temperature:.1}℃（阈值 {}℃）",
                point.name, point.threshold
            ),
            None => format!(
                "任务 {task_code} 航点「{}」红外测温 {region_name} 没读到温度（阈值 {}℃）",
                point.name, point.threshold
            ),
        });
    DeviceEventPayload {
        event_type: "thermal".to_string(),
        message,
        data: Some(json!({
            "taskCode": task_code,
            "pointIndex": point.index,
            "pointName": point.name,
            "ok": true,
            "over": over,
            "temperature": temperature,
            "threshold": value
                .get("threshold")
                .and_then(Value::as_f64)
                .unwrap_or(point.threshold),
            "region": point.region,
            "regionName": region_name,
            "range": value.get("range"),
            "measuredAt": value.get("measuredAt"),
        })),
    }
}

/// 测温失败 → 平台事件（`ok=false`：平台只记事件流，不建告警、不推群）。
fn failure_event(task_code: &str, point: &ThermalPoint, error: &str) -> DeviceEventPayload {
    DeviceEventPayload {
        event_type: "thermal".to_string(),
        message: format!(
            "任务 {task_code} 航点「{}」红外测温失败：{error}",
            point.name
        ),
        data: Some(json!({
            "taskCode": task_code,
            "pointIndex": point.index,
            "pointName": point.name,
            "ok": false,
            "over": false,
            "threshold": point.threshold,
            "region": point.region,
            "error": error,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::extract::State;
    use axum::routing::post;
    use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};

    type Calls = Arc<Mutex<Vec<Value>>>;

    fn test_config(agent: &str) -> Config {
        let mut config = Config::resolve(
            &FileConfig::default(),
            &EnvConfig::default(),
            &CliArgs {
                device_id: Some("TEST-DEVICE".to_string()),
                ..CliArgs::default()
            },
            None,
        )
        .expect("测试配置应能解析");
        config.ai_agent_url = agent.to_string();
        config
    }

    fn route() -> Value {
        json!({
            "points": [
                {"name": "P1", "actions": [{"type": "红外测温", "thermalThreshold": 80}]},
                {"name": "P2", "actions": [{"type": "可见光拍照"}]},
                {
                    "name": "P3",
                    "actions": [{
                        "type": "红外测温",
                        "thermalThreshold": 300,
                        "thermalRegion": 1
                    }]
                },
                {"name": "P4", "actions": [{"type": "红外测温", "threshold": "> 55℃ 生成告警"}]}
            ]
        })
    }

    #[test]
    fn thermal_actions_are_parsed_with_threshold_and_region() {
        let plan = parse_thermal_plan(&route());
        assert_eq!(plan.points.len(), 3, "{plan:?}");
        assert_eq!(plan.points[0].index, 0);
        assert_eq!(plan.points[0].threshold, 80.0);
        assert_eq!(plan.points[0].region, None, "没配区域 = 全屏最高温");
        assert_eq!(plan.points[1].index, 2);
        assert_eq!(plan.points[1].threshold, 300.0);
        assert_eq!(plan.points[1].region, Some(1));
        // 老数据只有文案：从「> 55℃ 生成告警」里抠出 55
        assert_eq!(plan.points[2].index, 3);
        assert_eq!(plan.points[2].threshold, 55.0);
    }

    #[test]
    fn thresholds_are_clamped_and_regions_validated() {
        let plan = parse_thermal_plan(&json!({
            "points": [
                {"name": "P1", "actions": [{"type": "红外测温", "thermalThreshold": 999}]},
                {"name": "P2", "actions": [{"type": "红外测温", "thermalThreshold": -80}]},
                {"name": "P3", "actions": [{"type": "红外测温", "thermalThreshold": 70, "thermalRegion": 42}]},
                {"name": "P4", "actions": [{"type": "红外测温"}]}
            ]
        }));
        assert_eq!(plan.points[0].threshold, MAX_THRESHOLD);
        assert_eq!(plan.points[1].threshold, MIN_THRESHOLD);
        assert_eq!(plan.points[2].region, None, "越界的区域当全屏");
        assert_eq!(plan.points[3].threshold, DEFAULT_THRESHOLD);
    }

    #[test]
    fn only_waypoint_thermal_actions_count() {
        assert!(is_thermal_action("红外测温"));
        assert!(is_thermal_action("测温"));
        assert!(
            !is_thermal_action("连续测温"),
            "航段连续测温不是到点单次测温"
        );
        assert!(!is_thermal_action("AI 识别"));
        assert!(!is_thermal_action("录像采集"));
        let plan = parse_thermal_plan(&json!({
            "points": [{"name": "P1", "actions": [{"type": "AI 识别"}]}],
            "legs": [{"actions": [{"type": "连续测温"}]}]
        }));
        assert!(plan.is_empty());
    }

    /// 到点测一次（重复帧不重测）→ 没配测温的点不发请求 → 超阈值上报平台事件
    #[tokio::test]
    async fn measures_once_per_point_and_reports_over_threshold() {
        let calls: Calls = Default::default();
        let agent = spawn_agent(calls.clone(), 200).await;
        let thermal = Arc::new(Thermal::new(&test_config(&agent), true));
        let (tx, mut rx) = mpsc::channel(8);

        thermal
            .start_task("TK-1", parse_thermal_plan(&route()))
            .await;
        thermal.point_arrived(&tx, "TK-1", 0).await;
        thermal.point_arrived(&tx, "TK-1", 0).await; // 5009 重复帧
        thermal.point_arrived(&tx, "TK-1", 1).await; // 没有测温动作
        thermal.point_arrived(&tx, "TK-1", 0).await;

        let calls_now = calls.lock().await.clone();
        assert_eq!(calls_now.len(), 1, "同一个点只测一次：{calls_now:?}");
        assert_eq!(calls_now[0]["body"]["planId"], "TK-1");
        assert_eq!(calls_now[0]["body"]["pointName"], "P1");
        assert_eq!(calls_now[0]["body"]["threshold"], 80.0);
        assert!(calls_now[0]["body"]["region"].is_null());

        let message = rx.try_recv().expect("超阈值应上报平台");
        assert_eq!(message.msg_type, "event");
        assert_eq!(message.payload["eventType"], "thermal");
        assert_eq!(message.payload["data"]["ok"], true);
        assert_eq!(message.payload["data"]["over"], true);
        assert_eq!(message.payload["data"]["temperature"], 72.5);
        assert_eq!(message.payload["data"]["threshold"], 80.0);
        assert_eq!(message.payload["data"]["pointIndex"], 0);
        assert!(
            message.payload["message"]
                .as_str()
                .unwrap_or_default()
                .contains("超阈值")
                || message.payload["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("72.5")
        );
    }

    /// 板端报错（模组不在线 / 区域没配）：上报一条 `ok=false` 事件，不 panic
    #[tokio::test]
    async fn board_failure_is_reported_without_stopping_the_route() {
        let calls: Calls = Default::default();
        let agent = spawn_agent(calls.clone(), 400).await;
        let thermal = Arc::new(Thermal::new(&test_config(&agent), true));
        let (tx, mut rx) = mpsc::channel(8);
        thermal
            .start_task("TK-1", parse_thermal_plan(&route()))
            .await;
        thermal.point_arrived(&tx, "TK-1", 0).await;

        let message = rx.try_recv().expect("失败也要上报事件（任务时间线留痕）");
        assert_eq!(message.payload["eventType"], "thermal");
        assert_eq!(message.payload["data"]["ok"], false);
        assert!(
            message.payload["message"]
                .as_str()
                .unwrap_or_default()
                .contains("测温失败")
        );
    }

    /// 老 Agent（404）：记一次 unsupported，本轮不再每个点都打一次
    #[tokio::test]
    async fn old_agent_disables_thermal_for_the_task() {
        let calls: Calls = Default::default();
        let agent = spawn_agent(calls.clone(), 404).await;
        let thermal = Arc::new(Thermal::new(&test_config(&agent), true));
        let (tx, mut _rx) = mpsc::channel(8);
        thermal
            .start_task("TK-1", parse_thermal_plan(&route()))
            .await;
        thermal.point_arrived(&tx, "TK-1", 0).await;
        assert!(thermal.state.lock().await.unsupported);
    }

    /// 假板端 Agent：`/api/thermal/measure` 按 `status` 回读数 / 报错
    async fn spawn_agent(calls: Calls, status: u16) -> String {
        let app = axum::Router::new()
            .route(
                "/api/thermal/measure",
                post(
                    move |State(calls): State<Calls>, Json(body): Json<Value>| async move {
                        calls.lock().await.push(json!({"body": body}));
                        if status == 404 {
                            return (
                                axum::http::StatusCode::NOT_FOUND,
                                Json(json!({"detail": "Not Found"})),
                            );
                        }
                        if status == 400 {
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({"ok": false, "error": "连不上热成像模组"})),
                            );
                        }
                        (
                            axum::http::StatusCode::OK,
                            Json(json!({
                                "ok": true,
                                "temperature": 72.5,
                                "threshold": body.get("threshold"),
                                "over": true,
                                "region": body.get("region"),
                                "regionName": "全屏最高温",
                                "range": 0,
                                "measuredAt": "2026-12-02 10:00:00",
                                "message": "航点 P1 红外测温 全屏最高温 72.5℃（阈值 80.0℃）超阈值"
                            })),
                        )
                    },
                ),
            )
            .with_state(calls);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定假 Agent 失败");
        let port = listener.local_addr().expect("取端口失败").port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://127.0.0.1:{port}")
    }
}
