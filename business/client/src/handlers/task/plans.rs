//! `task_dispatch` 载荷里那些**动作表**的纯解析（AI / 灯光 / 录像 / 播报 / 拍照 / 测温）。
//!
//! ⚠️ 这里只解析、**不改任何状态**：真正的 `start_task` / `active` 赋值统一放在门禁
//! 之后（见 [`super::dispatch`] 的 ④ 段）。排在门禁前面的话，被拒掉的那次下发会先把
//! **正在跑的那一轮**的上下文（含 `nav_task_id`）整个换掉，5009 从此不再跟随它、进度
//! 定时器停报，平台看门狗再判一次「异常」（现场看到的就是「报了异常，狗还在跑」）。

use crate::actions::ai_patrol::AiPoint;
use crate::actions::ai_patrol::parse_ai_legs;
use crate::actions::ai_patrol::parse_ai_points;
use crate::actions::lights;
use crate::actions::lights::parse_light_points;
use crate::actions::photo::PhotoPlan;
use crate::actions::photo::parse_photo_plan;
use crate::actions::record::RecordPlan;
use crate::actions::record::parse_record_plan;
use crate::actions::speak::SpeakPlan;
use crate::actions::speak::parse_speak_plan;
use crate::actions::thermal::ThermalPlan;
use crate::actions::thermal::parse_thermal_plan;
use serde_json::Value;
use tracing::info;

pub(super) struct TaskPlans {
    /// 路线里带「AI 识别」动作的航点：到点由 5009 的 detail_index 查表触发
    pub(super) ai_points: Vec<AiPoint>,
    /// 航段「AI 识别」：起步（离开起点航点）开窗、到达下一个航点 / 终态收口
    pub(super) ai_legs: Vec<AiPoint>,
    pub(super) light_points: Vec<lights::LightPoint>,
    /// 计划级自动开灯（配了就**以计划为准**，航点 / 航段动作里的开灯全部不生效）
    pub(super) plan_lights: Option<lights::LightPoint>,
    pub(super) light_night_only: bool,
    /// 计划里自定义的夜间时段（HH:MM）：只搬运给板端判夜，客户端不自己算
    pub(super) light_window: Option<lights::NightWindow>,
    /// 断点续跑起点（0 基）
    pub(super) start_index: i64,
    pub(super) record: RecordPlan,
    pub(super) speak: SpeakPlan,
    pub(super) photo: PhotoPlan,
    pub(super) thermal: ThermalPlan,
}

/// 只为了日志好看：数一数航点灯 / 航段灯各有多少个（同一份 `light_points` 里的两种 scope）
fn count_light_scope(points: &[lights::LightPoint], scope: lights::LightScope) -> usize {
    points.iter().filter(|point| point.scope == scope).count()
}

pub(super) fn parse(task_code: &str, payload: &Value) -> TaskPlans {
    let ai_points = parse_ai_points(&payload["routeData"]);
    if !ai_points.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个 AI 识别航点: {:?}",
            ai_points.len(),
            ai_points
                .iter()
                .map(|point| (point.index, point.name.as_str()))
                .collect::<Vec<_>>()
        );
    }
    // 与航点 AI 同一套字段（场景 / 类别 / 阈值 / 数量核对），只是时机跟着「这一段」走。
    let ai_legs = parse_ai_legs(&payload["routeData"]);
    if !ai_legs.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个 AI 识别航段: {:?}",
            ai_legs.len(),
            ai_legs
                .iter()
                .map(|leg| (leg.index, leg.name.as_str()))
                .collect::<Vec<_>>()
        );
    }
    // 灯光（与 AI 动作分开：有点只开灯不识别）+ 计划级「自动开灯 / 仅夜间」。
    // 同一份列表里有航点灯（scope=Point，离开航点关）和航段灯（scope=Leg，亮完整段），
    // 用起点航点下标索引，详见 `lights::parse_light_points`。
    let light_points = parse_light_points(&payload["routeData"]);
    // 现场要的是「整个计划期间灯亮着」，不是每个点翻一遍；夜间限制仍交给板端。
    let plan_fill = payload["lightFill"].as_bool().unwrap_or(false);
    let plan_led = payload["lightLed"].as_bool().unwrap_or(false);
    let plan_lights = (plan_fill || plan_led).then_some(lights::LightPoint {
        index: lights::PLAN_LIGHT_INDEX,
        scope: lights::LightScope::Point,
        fill: plan_fill,
        led: plan_led,
    });
    if let Some(plan) = plan_lights.as_ref() {
        info!(
            "任务 {task_code} 计划级自动开灯（补光={} LED={}）：以计划为准，航点 / 航段动作里的 \
             开灯 / 关灯不生效（{} 个灯光航点 + {} 个灯光航段被忽略）",
            plan.fill,
            plan.led,
            count_light_scope(&light_points, lights::LightScope::Point),
            count_light_scope(&light_points, lights::LightScope::Leg)
        );
    } else if !light_points.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个灯光航点，{} 个灯光航段: {:?}",
            count_light_scope(&light_points, lights::LightScope::Point),
            count_light_scope(&light_points, lights::LightScope::Leg),
            light_points
                .iter()
                .map(|point| (point.scope.label(), point.index, point.fill, point.led))
                .collect::<Vec<_>>()
        );
    }
    // 老平台不发 `lightNightOnly`：按「到点就开」跑（历史行为=不开灯）
    let light_night_only = payload["lightNightOnly"].as_bool().unwrap_or(false);
    let light_window = lights::NightWindow::from_payload(payload);
    if let Some(window) = light_window.as_ref() {
        info!(
            "任务 {task_code} 夜间时段：{}-{}（板端按板子本地时间判定）",
            window.start, window.end
        );
    }
    // 断点续跑起点（0 基）：业务平台「从断点继续」时下发 `startIndex`，本轮本体路径里
    // 只有这之后的航点。5009 的 `detail_index` 是本轮下标，后面所有按航点下标查表的地方
    // （AI / 灯光 / 录像 / 播报 / 拍照）与上报平台的 `waypointIndex` 都要加回这个偏移。
    let start_index = payload["startIndex"].as_i64().unwrap_or(0).max(0);
    if start_index > 0 {
        info!(
            "任务 {task_code} 断点续跑：从 P{} 开始，前 {start_index} 个航点不再执行",
            start_index + 1
        );
    }
    // 航点 / 航段「录像采集」：与 AI / 灯光同源（路线动作），
    // 但起停时机在 5009 上（航点：到点 / 离开；航段：起步 / 下一个航点；终态兜底），
    // 见 `record` 模块。
    let record = parse_record_plan(&payload["routeData"]);
    if !record.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个录像航点，{} 段录像航段",
            record.points.len(),
            record.legs.len()
        );
    }
    // 航点「语音播报」+ 航段「语音播报」：起停时机同样在 5009 上（到点 / 离开 / 终态）。
    let speak = parse_speak_plan(&payload["routeData"]);
    if !speak.is_empty() {
        info!(
            "任务 {task_code} 含 {} 个播报航点，{} 个播报航段",
            speak.points.len(),
            speak.legs.len()
        );
    }
    // 航点「可见光拍照」：到点由客户端调板端 Agent 抓 JPEG，任务终态回传平台。
    let photo = parse_photo_plan(&payload["routeData"]);
    if !photo.is_empty() {
        info!("任务 {task_code} 含 {} 个拍照航点", photo.points.len());
    }
    // 航点「红外测温」：到点由客户端读板端热成像模组（`thermal` 模块），
    // 超阈值上报平台告警；模组不在线只记日志，不影响巡检。
    let thermal = parse_thermal_plan(&payload["routeData"]);
    if !thermal.is_empty() {
        info!("任务 {task_code} 含 {} 个测温航点", thermal.points.len());
    }

    TaskPlans {
        ai_points,
        ai_legs,
        light_points,
        plan_lights,
        light_night_only,
        light_window,
        start_index,
        record,
        speak,
        photo,
        thermal,
    }
}
