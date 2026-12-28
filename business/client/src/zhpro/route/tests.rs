//! `route` 的单元测试：超时预算、失败分类、卡死判定、载荷字段。

use super::code::*;
use super::failure::*;
use super::payload::*;
use super::plan::*;
use super::runner::*;
use super::stall::*;
use super::timeout::*;
use super::watch::*;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use robodog_device_client::core::config::DispatchMode;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// 测试用本体状态（只需 `status_at` / `body_idle` / `active_map` 三个字段有意义）
fn robot_state() -> crate::task::state::Shared<crate::task::state::RobotState> {
    use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, FileConfig};
    let config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            device_id: Some("TEST-DEVICE".to_string()),
            ..CliArgs::default()
        },
        None,
    )
    .expect("测试配置应能解析");
    Arc::new(Mutex::new(crate::task::state::RobotState::new(&config)))
}

/// 测试用本体状态：直接把 1315 那几项写成确定值（不等假本体的 1Hz 推送）
async fn robot_state_with(
    ctrl_source: i64,
    odometer: f64,
) -> crate::task::state::Shared<crate::task::state::RobotState> {
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        guard.body_status_at = Some(std::time::Instant::now());
        guard.ctrl_source = Some(ctrl_source);
        guard.odometer = odometer;
    }
    state
}

/// 测试用本体状态：1315 已经流了 `still` 这么久、期间**一次没动过**（`still_for` 用它）。
///
/// `robot_state_with` 只写 `body_status_at`，`body_status_since` / `moved_at` 都是 `None`
/// —— 那在 `still_for()` 眼里是「不知道动没动」，判不出「60s 里一厘米没动」。
async fn robot_state_still_for(
    still: Duration,
    ctrl_source: i64,
    odometer: f64,
) -> crate::task::state::Shared<crate::task::state::RobotState> {
    let state = robot_state_with(ctrl_source, odometer).await;
    {
        let mut guard = state.lock().await;
        guard.moved_at = None;
        guard.body_status_since = Some(std::time::Instant::now() - still);
    }
    state
}

/// 最近一帧 5009 说「本体空闲」时，5000 前不要再为等下一帧空转
///
/// 现场「点了开始执行很久才动」的一部分就是这类「每段都等一帧 5009」：5009 是 500ms
/// 周期推送，中间夹几步就是 1~2s 白白花掉。
#[tokio::test]
async fn cached_idle_snapshot_skips_waiting_for_the_next_frame() {
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        guard.status_at = Some(std::time::Instant::now());
        guard.body_idle = true;
    }
    let runner = RouteRunner::new(client);
    runner.set_state(state).await;
    let started = tokio::time::Instant::now();
    runner.wait_body_idle(IDLE_WAIT).await;
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "快照已说空闲，不该等下一帧 5009（耗时 {:?}）",
        started.elapsed()
    );
}

/// 过期 / 「不空闲」/ 没装状态源 → 都不许短路（老老实实等一帧）
#[tokio::test]
async fn only_a_fresh_idle_snapshot_short_circuits() {
    use crate::task::state::STATUS_FRESH;
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));

    // 没装状态源
    let runner = RouteRunner::new(client.clone());
    assert!(!runner.body_idle_recent().await, "没状态源就不能短路");

    // 快照过期（哪怕写着空闲）
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        guard.status_at = Some(std::time::Instant::now() - STATUS_FRESH - Duration::from_secs(1));
        guard.body_idle = true;
    }
    let runner = RouteRunner::new(client.clone());
    runner.set_state(state).await;
    assert!(!runner.body_idle_recent().await, "过期快照不能当现状");

    // 快照新鲜，但本体不空闲（还有任务占着导航能力）
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        guard.status_at = Some(std::time::Instant::now());
        guard.body_idle = false;
    }
    let runner = RouteRunner::new(client);
    runner.set_state(state).await;
    assert!(!runner.body_idle_recent().await, "本体不空闲就得等");
}

fn point(name: &str, x: f64) -> Waypoint {
    Waypoint {
        name: name.to_string(),
        x,
        y: 0.0,
        dwell: 0,
        heading: 90.0,
        actions: vec![],
    }
}

fn plan(loop_mode: &str) -> FlightPlan {
    FlightPlan {
        task_code: "TK-1".to_string(),
        task_name: "测试航线".to_string(),
        map_id: "MAP-ZJ-01@v2.1".to_string(),
        map_path: String::new(),
        map_type: 1,
        waypoints: vec![point("A", 0.0), point("B", 1.0), point("C", 2.0)],
        loop_mode: loop_mode.to_string(),
        speed_limit: 1.2,
        leg_speeds: Vec::new(),
        return_leg_speed: None,
        avoid_level: 40,
        end_task: "返回充电".to_string(),
        end_task_explicit: false,
        road_network: false,
        fence_path: None,
        start_index: 0,
    }
}

#[test]
fn patrol_error_explains_origin_pose_as_low_battery() {
    let raw = "导航失败: patrol step failed: origin pose unavailable for return-to-start";
    let text = explain_patrol_error(raw, 25.0, Some(23));
    assert!(text.contains("低电保护"), "要说清是低电: {text}");
    assert!(
        text.contains("23%") && text.contains("25%"),
        "要带上实测电量和阈值: {text}"
    );
    assert!(
        text.contains("min_recharge_battery"),
        "要给出可操作的配置项: {text}"
    );
    assert!(text.contains(raw), "还要保留本体原话方便对日志: {text}");
}

#[test]
fn patrol_error_explains_capture_image_service() {
    let raw = "payload capture image failed: capture_image(/capture_image): service not ready";
    let text = explain_patrol_error(raw, 25.0, Some(80));
    assert!(text.contains("/capture_image"), "{text}");
    assert!(text.contains("不影响导航"), "要说清「不影响整体」: {text}");
}

/// 电量未知（坏帧 / 过期）时不要把锅甩给低电，实话实说：读数缺失，未用来判低电
#[test]
fn patrol_error_handles_unknown_battery() {
    let raw = "导航失败: patrol step failed: origin pose unavailable for return-to-start";
    let text = explain_patrol_error(raw, 25.0, None);
    assert!(text.contains("读数缺失"), "要说明读数缺失: {text}");
    assert!(!text.contains("0%"), "不能把未知说成 0%: {text}");
    assert!(text.contains("25%"), "仍要给出阈值: {text}");
}

/// 坏帧 / 未知 / 过期（`None`）不能被当成「电量 0%」拒发（2026-11-27 18:10 现场）
#[test]
fn low_battery_guard_ignores_unknown_readings() {
    assert_eq!(low_battery_check(None, 25.0), LowBattery::Unknown);
    assert_eq!(low_battery_check(Some(0), 25.0), LowBattery::Unknown);
    assert_eq!(low_battery_check(Some(-1), 25.0), LowBattery::Unknown);
    // 阈值 0 = 关掉守卫（老配置 / `--min-recharge-battery 0`）
    assert_eq!(low_battery_check(Some(5), 0.0), LowBattery::Pass);
    assert_eq!(low_battery_check(None, 0.0), LowBattery::Pass);
}

/// 真的不高于阈值仍然要拦（否则本体会报含糊的 origin pose unavailable）
#[test]
fn low_battery_guard_still_rejects_real_low_battery() {
    match low_battery_check(Some(22), 25.0) {
        LowBattery::Reject(message) => {
            assert!(message.contains("22%"), "{message}");
            assert!(message.contains("25%"), "{message}");
            assert!(message.contains("min_recharge_battery"), "{message}");
        }
        other => panic!("22% 不高于 25% 应拒发: {other:?}"),
    }
    assert!(matches!(
        low_battery_check(Some(25), 25.0),
        LowBattery::Reject(_)
    ));
    assert_eq!(low_battery_check(Some(26), 25.0), LowBattery::Pass);
}

#[test]
fn patrol_error_passes_through_unknown_messages() {
    let raw = "5001 响应失败: code=13897 resource conflict (capability busy)";
    assert_eq!(explain_patrol_error(raw, 25.0, Some(80)), raw);
}

#[test]
fn patrol_payload_matches_official_shape() {
    let mut p = plan("闭环");
    p.end_task = String::new(); // 未指定 → 闭环按「返回起点」
    let data = patrol_task_payload(&p, "2026_11_10_16_15_06", "平台-TK-1", 25.0);

    assert_eq!(data["kind"], 4, "巡检 = kind 4");
    assert_eq!(data["schedule"], 0);
    assert_eq!(data["priority"], 0);
    assert_eq!(data["record"], true, "巡检要落 5010/5011 记录");
    assert_eq!(data["params"]["map_id"], "2026_11_10_16_15_06");
    assert_eq!(data["params"]["map_type"], 0, "巡检枚举 0 = 2D 栅格");
    assert_eq!(data["params"]["path_id"], "平台-TK-1");
    assert_eq!(
        data["params"]["end_task"], 1,
        "闭环且未指定结束动作 → 返回起点"
    );
    assert_eq!(data["params"]["min_recharge_battery"], 25.0);
    assert_eq!(data["params"]["speed_limit"]["vx"], 1.2);
    assert!(
        data["params"].get("goals").is_none(),
        "巡检请求不带坐标，航点在本体路径文件里"
    );
    // 官方 execute_at 是本地时间字符串，不是毫秒
    let ts = data["execute_at"].as_str().unwrap_or_default();
    assert_eq!(ts.len(), 19, "YYYY-MM-DD HH:MM:SS，实际 {ts:?}");
    assert!(ts.contains('-') && ts.contains(':') && ts.contains(' '));
}

#[test]
fn patrol_enums_follow_patrol_vocabulary() {
    // kind=2 的路网用 3，巡检用 1；end_task 用数字枚举
    let mut p = plan("往返");
    p.map_type = 3;
    p.end_task = "返回充电".to_string();
    let data = patrol_task_payload(&p, "m", "p", 20.0);
    assert_eq!(data["params"]["map_type"], 1, "巡检路网 = 1（不是 3）");
    assert_eq!(data["params"]["end_task"], 2, "返回充电");

    p.end_task = "原地".to_string();
    let data = patrol_task_payload(&p, "m", "p", 20.0);
    assert_eq!(data["params"]["end_task"], 0, "原地待命");

    p.end_task = "返回起点".to_string();
    let data = patrol_task_payload(&p, "m", "p", 20.0);
    assert_eq!(data["params"]["end_task"], 1, "返回起点");

    p.map_type = 1;
    let data = patrol_task_payload(&p, "m", "p", 20.0);
    assert_eq!(data["params"]["map_type"], 0, "2D 栅格 = 0");
}

#[test]
fn explicit_none_overrides_closed_loop_return() {
    // 任务里显式配了「原地」（载荷带 `endTaskMode="none"`）→ end_task_explicit
    let mut p = plan("闭环");
    p.end_task = String::new();
    p.end_task_explicit = true;
    let data = patrol_task_payload(&p, "m", "p", 25.0);
    assert_eq!(
        data["params"]["end_task"], 0,
        "显式原地不能被闭环兜底改成返回起点"
    );
    assert_eq!(p.end_task_label(), "原地待命（任务显式配置）");

    // 没配（跟随路线）才按闭环兜底，保持老行为
    p.end_task_explicit = false;
    assert_eq!(p.end_task_label(), "跟随路线");
    let data = patrol_task_payload(&p, "m", "p", 25.0);
    assert_eq!(data["params"]["end_task"], 1, "闭环 + 未指定 → 返回起点");
}

#[test]
fn nav_path_points_carry_type_and_tasks() {
    let mut p = plan("往返");
    p.waypoints[0].dwell = 3;
    p.waypoints[0].actions = vec![WaypointAction {
        action_type: "可见光拍照".to_string(),
        ..Default::default()
    }];
    let data = add_nav_path_payload("m", "pid", &p.waypoints, false);
    let tuple = data["add_nav_path"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        tuple.len(),
        4,
        "add_nav_path = [map_id, path_id, points, fences]"
    );
    assert_eq!(tuple[0], json!("m"));
    assert_eq!(tuple[1], json!("pid"));
    assert_eq!(tuple[3], json!([]), "无禁区时传空数组");

    let points = tuple[2].as_array().cloned().unwrap_or_default();
    assert_eq!(points.len(), 3);
    assert_eq!(points[0][0], json!("A"));
    // 有停留 + 拍照 → 作业点；dwell=3s 按 2 s 粒度展开成 2 个等待（实际 4 s）
    assert_eq!(points[0][1]["properties"]["type"], 1);
    assert_eq!(points[0][1]["properties"]["tasks"], json!([0, 0, 1]));
    // 纯导航点 → 途径点，tasks 为空
    assert_eq!(points[1][1]["properties"]["type"], 0);
    assert_eq!(points[1][1]["properties"]["tasks"], json!([]));
    // 位姿来自统一的 pose()
    assert_eq!(points[0][1]["position"]["x"], 0.0);
    assert!(points[0][1]["orientation"]["w"].as_f64().is_some());
}

#[test]
fn dwell_seconds_expand_to_repeated_waits() {
    // 粒度 2 s：1~2 → 1 个，5~6 → 3 个
    assert_eq!(wait_task_count(0), 0);
    assert_eq!(wait_task_count(1), 1);
    assert_eq!(wait_task_count(2), 1);
    assert_eq!(wait_task_count(3), 2);
    assert_eq!(wait_task_count(6), 3);
    // 上限 300 s，超了封顶而不是把路径撑爆
    assert_eq!(wait_task_count(3600), MAX_WAIT_TASKS as usize);

    let mut p = plan("往返");
    p.waypoints[0].dwell = 6;
    p.waypoints[0].actions = vec![WaypointAction {
        action_type: "可见光拍照".to_string(),
        ..Default::default()
    }];
    p.waypoints[1].dwell = 0;
    p.waypoints[1].actions = vec![WaypointAction {
        action_type: "可见光拍照".to_string(),
        ..Default::default()
    }];
    let data = add_nav_path_payload("m", "pid", &p.waypoints, false);
    let points = data["add_nav_path"][2]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // dwell=6s + 拍照 → 3 个等待 + 拍照
    assert_eq!(points[0][1]["properties"]["tasks"], json!([0, 0, 0, 1]));
    // 没配停留、只拍照 → 不等待，到点拍完就走
    assert_eq!(points[1][1]["properties"]["tasks"], json!([1]));
}

#[test]
fn modify_nav_path_reuses_point_builder() {
    let p = plan("往返");
    let data = modify_nav_path_payload("m", "old", "new", &p.waypoints, false);
    let tuple = data["modify_nav_path"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        tuple.len(),
        5,
        "modify_nav_path = [map_id, old, new, points, fences]"
    );
    assert_eq!(tuple[1], json!("old"));
    assert_eq!(tuple[2], json!("new"));
    assert_eq!(tuple[3].as_array().map(|v| v.len()), Some(3));
}

#[test]
fn resolves_map_path_from_map_id() {
    let p = plan("闭环");
    assert_eq!(
        p.resolve_map_path("/ota/alg_data/map"),
        "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1"
    );
}

#[test]
fn explicit_map_path_wins() {
    let mut p = plan("闭环");
    p.map_path = "/ota/alg_data/map/history_map/x".to_string();
    assert_eq!(
        p.resolve_map_path("/ignored"),
        "/ota/alg_data/map/history_map/x"
    );
}

#[test]
fn parses_end_task() {
    assert_eq!(EndTask::parse(Some("返回充电")), EndTask::ReturnToCharge);
    assert_eq!(EndTask::parse(Some("返回起点")), EndTask::ReturnToStart);
    assert_eq!(EndTask::parse(None), EndTask::None);
}

/// 只配「录像采集」不配停留：本体也得在点上等够录制时长，否则狗到点就走。
#[test]
fn recording_point_stays_long_enough_for_the_clip() {
    let mut point = Waypoint {
        actions: vec![WaypointAction {
            action_type: "录像采集".to_string(),
            record_seconds: Some(15),
            ..Default::default()
        }],
        ..Default::default()
    };
    let (kind, tasks) = point_path_tasks(&point, false);
    assert_eq!(kind, 1, "有作业动作 → 作业点");
    assert_eq!(
        tasks.iter().filter(|task| **task == 0).count(),
        8,
        "15s 按 2s 粒度向上取整 = 8 个等待任务：{tasks:?}"
    );
    assert_eq!(
        tasks.last().copied(),
        Some(1),
        "等待之后仍要拍照：{tasks:?}"
    );

    // 老数据没有 recordSeconds：从 param 文本里读
    point.actions[0].record_seconds = None;
    point.actions[0].param = "1080P / 25fps / 6s".to_string();
    let (_, tasks) = point_path_tasks(&point, false);
    assert_eq!(tasks.iter().filter(|task| **task == 0).count(), 3);

    // 用户自己配了更长的停留：以停留为准
    point.dwell = 30;
    let (_, tasks) = point_path_tasks(&point, false);
    assert_eq!(tasks.iter().filter(|task| **task == 0).count(), 15);
}

#[test]
fn detects_photo_action() {
    let mut p = point("A", 0.0);
    assert!(!p.wants_photo());
    p.actions.push(WaypointAction {
        action_type: "可见光拍照".to_string(),
        ..Default::default()
    });
    assert!(p.wants_photo());
}

#[test]
fn classifies_body_error_codes() {
    // 现场真实报文：5001 响应失败: code=13897 resource conflict (capability busy)
    let busy = "5001 响应失败: code=13897 resource conflict (capability busy)";
    assert!(is_capability_busy(busy));
    assert!(!is_task_not_found(busy));

    let missing = "5005 响应失败: code=13896 task not found";
    assert!(is_task_not_found(missing));
    assert!(!is_capability_busy(missing));

    // 普通失败不能误判成忙，否则会白等 30s
    assert!(!is_capability_busy(
        "5001 响应失败: code=13898 map not found or invalid"
    ));
}

/// 能力忙重试预算用完的文案**必须**带平台认的那句（`BUSY_MARKER`）。
///
/// 不带的话平台把它当航点作业失败，套用该点的「跳过继续」→ 带 `startIndex` 重派：
/// 2026-12-04 10:48 `TK-1203-29` 狗还在停车点（第 1 个航点，带 AI / 播报 / 测温），
/// 被这么整点跳过，10:59 又跳一次。
#[test]
fn capability_busy_give_up_carries_the_platform_busy_marker() {
    let busy = "5001 响应失败: code=13897 resource conflict (capability busy)";
    for kind in ["导航任务", "巡检任务"] {
        let message = capability_busy_give_up(kind, busy);
        assert!(
            message.contains(crate::handlers::BUSY_MARKER),
            "平台靠这句话认「不是这个航点的错」: {message}"
        );
        assert!(message.contains(kind), "{message}");
        assert!(message.contains("13897"), "{message}");
    }
}

/// 取消**不能**被写成「定位失效」（现场 2026-12-02 11:50 `TK-1127-21`）
///
/// 真实经过：遥控器（`client_id=6`）抢 RoamerX 控制权 → 任务暂停 → 客户端发 5002 →
/// 本体回 `task cancelled: task cancelled by user`；最近 120s 里恰好擦了一下 `13120`
/// （定位精度差）告警，兜底回看就把它写成了「定位失效」→ `failureKind=localization`
/// → 平台按计划级「定位重试」自动重派 → 可以无限循环。取消就是取消。
#[test]
fn a_user_cancel_is_never_reported_as_a_localization_failure() {
    let cancelled = "导航被取消: task cancelled: task cancelled by user";
    assert!(is_cancel_failure(cancelled));
    // 就算最近 120s 里擦到了定位类的告警码，也不能改写成定位失效
    assert_eq!(
        describe_terminal_failure(cancelled, &[13120]),
        cancelled,
        "取消要原样返回（不打「定位失效」、不带故障码）"
    );
    // 也不该被 `is_localization_failure` 认成定位问题（否则 failureKind=localization）
    assert!(!is_localization_failure(&describe_terminal_failure(
        cancelled,
        &[13120]
    )));

    // 反例：本体是因为**定位失败**取消的，仍按定位失效处理
    let loc_cancel = "导航被取消: 13138 Relocalization failed, please reset";
    assert!(!is_cancel_failure(loc_cancel));
    assert!(is_localization_failure(&describe_terminal_failure(
        loc_cancel,
        &[]
    )));

    // 反例：普通失败 + 最近有定位类告警码 → 仍然是定位失效（这条老行为别弄丢）
    assert_eq!(
        describe_terminal_failure("导航失败: step AwaitArrival aborted", &[13120, 13136]),
        "定位失效：导航失败: step AwaitArrival aborted（本体故障码 13120 / 13136）"
    );
    // 没有定位类告警码就保持原文
    assert_eq!(
        describe_terminal_failure("导航失败: step AwaitArrival aborted", &[12608]),
        "导航失败: step AwaitArrival aborted"
    );
}

/// 2026-12-28 `TK-1228-47`：P35 终点被障碍物占了 → 本体每 5s 刷
/// `13380 无有效绕障轨迹，终点附近有障碍物，等待中`，~2 分钟后 `13455 等待超时` 放弃
/// 并报 `robot reported Failed`；同一 120s 窗口里还擦到了级别 1 的 `13381 定位延迟`
/// （现场几乎每 20s 一条的告警噪声，`loc=100`）。老的兜底只挑定位类码，把整条失败写成
/// 「定位失效」→ `failureKind=localization` → 平台走计划级定位重试（1/1 用完就停），
/// P35 配的「跳过继续」永远轮不到。规划类故障与定位类同在窗口里时，规划类要赢。
#[test]
fn a_blocked_target_is_never_reported_as_a_localization_failure() {
    let error =
        "导航任务失败: 导航失败: [step AwaitArrival] navigation aborted: robot reported Failed";
    // 现场真实序列：规划类为主，间或擦到两条 13381
    let faults = [
        13380, 13381, 13380, 13380, 13381, 13380, 13377, 13380, 13377,
    ];
    let message = describe_terminal_failure(error, &faults);
    assert!(message.starts_with("航点进不去："), "{message}");
    assert!(
        message.contains("13377") && message.contains("13380"),
        "要带上规划类码值: {message}"
    );
    assert!(!message.contains("13381"), "不能带定位类码值: {message}");
    assert!(!message.contains("定位"), "不能带「定位」二字: {message}");
    assert!(
        !is_localization_failure(&message),
        "不能打 failureKind=localization: {message}"
    );

    // 新增的「等待超时 / 终点附近有障碍物」码也要认成规划类
    let timeout = describe_terminal_failure(error, &[13380, 13381, 13452, 13455, 13455]);
    assert!(timeout.starts_with("航点进不去："), "{timeout}");
    assert!(
        timeout.contains("13452") && timeout.contains("13455"),
        "{timeout}"
    );
    assert!(!is_localization_failure(&timeout), "{timeout}");

    // 真的只有定位类告警码时仍是定位失效（老行为别弄丢）
    assert_eq!(
        describe_terminal_failure("导航失败: step AwaitArrival aborted", &[13120, 13381]),
        "定位失效：导航失败: step AwaitArrival aborted（本体故障码 13120 / 13381）"
    );
}

/// 定位类失败的分类：中英关键词 / 故障码都认，低电不算
#[test]
fn classifies_localization_failures() {
    // 起步定位守卫的中文文案
    assert!(is_localization_failure(
        "定位未就绪：等待定位收敛超时（90s）"
    ));
    // 巡检途中持续丢定位
    assert!(is_localization_failure(
        "定位失效：5009 定位状态 122（定位丢失）"
    ));
    // 本体原文可能是英文
    assert!(is_localization_failure(
        "localization lost while navigating"
    ));
    // 只给故障码
    assert!(is_localization_failure(
        "导航失败: pose jump dropped（code=13381）"
    ));
    // 低电 / 普通失败不能让平台去重定位重派
    assert!(!is_localization_failure(
        "origin pose 缺失：低电保护中断巡检（min_recharge_battery）"
    ));
    assert!(!is_localization_failure(
        "终点进不去：无有效绕障轨迹（code=13377）"
    ));
}

/// 5009 定位状态：121/122/203/210 算丢了，刚起步的 0/1/120 不算
#[test]
fn loc_status_loss_classification() {
    for lost in [121, 122, 203, 210] {
        assert!(loc_status_lost(lost), "status={lost} 应判定位丢失");
    }
    for ready in [0, 1, 100, 120] {
        assert!(!loc_status_lost(ready), "status={ready} 不应判定位丢失");
    }
}

/// 只剩最后一个点 + 反复规划失败 → 立刻给「终点进不去」的结论
#[test]
fn final_point_stall_needs_last_point_and_planning_faults() {
    let window = FINAL_POINT_STALL_WINDOW;
    let faults = [13377, 13377, 13446];
    // 5 个点，已到达第 4 个（0 基 3）→ 只剩最后一个
    let reason = final_point_stall_reason(5, Some(3), window, &faults).expect("应判终点不可达");
    assert!(
        reason.contains("13377") && reason.contains("13446"),
        "{reason}"
    );
    assert!(
        reason.contains("原地待命"),
        "文案要说明停车位语义: {reason}"
    );
    assert!(reason.contains("0.5 m"), "文案要给出可执行的改法: {reason}");

    // 已到达的点更靠前（还在中途）→ 不归这条管
    assert!(final_point_stall_reason(5, Some(2), window, &faults).is_none());
    // 故障次数不够
    assert!(final_point_stall_reason(5, Some(3), window, &[13377, 13377]).is_none());
    // 时间没到窗口
    assert!(
        final_point_stall_reason(5, Some(3), window - Duration::from_secs(1), &faults).is_none()
    );
    // 只有定位类故障：要说的是「修定位」，不能被报成「终点被障碍占据」
    assert!(final_point_stall_reason(5, Some(3), window, &[13120, 13136, 13381]).is_none());
    // 单点航线没有「只剩最后一个点」这回事
    assert!(final_point_stall_reason(1, Some(-1), window, &faults).is_none());
}

/// 返回起点 / 充电的任务到过最后一个点后不会再命中（`last_arrived` 已经是 total-1）
#[test]
fn final_point_stall_ignores_return_leg() {
    let window = FINAL_POINT_STALL_WINDOW;
    let faults = [13377, 13446, 13377];
    assert!(final_point_stall_reason(3, Some(2), window, &faults).is_none());
}

/// 2026-12 现场：前往下一个航点一直刷 `13378 离障碍物太近，等待中`，
/// 5009 停在「前往 P3」——配了「跳过继续」的现场也得先等段预算跑完才有人管。
#[test]
fn a_blocked_mid_route_point_is_reported_before_the_segment_budget_expires() {
    let stalled = WAYPOINT_STALL_WINDOW + Duration::from_secs(6);
    let faults = [13378, 13378, 13378, 13378];
    let reason = waypoint_stall_reason(2, 5, WAYPOINT_STALL_WINDOW, stalled, &faults)
        .expect("中途中点卡住要判出来");
    assert!(reason.contains("P3"), "文案要点名卡住的点: {reason}");
    assert!(reason.contains("13378"), "文案要带码值: {reason}");
    assert!(
        reason.contains("跳过继续") && reason.contains("P4"),
        "文案要写清策略会怎么处理: {reason}"
    );
    // 服务端靠这几个关键字分流：命中任何一个都会绕开航点策略（定位重试 / 不碰）
    assert!(
        !reason.contains("定位")
            && !reason.contains("低电")
            && !reason.contains("急停")
            && !reason.contains("离线"),
        "不能把「目标点被占」写成定位 / 电量 / 急停类失败: {reason}"
    );
}

#[test]
fn a_mid_route_stall_needs_a_next_point_time_and_planning_faults() {
    let window = WAYPOINT_STALL_WINDOW;
    let faults = [13377, 13378, 13446];
    // 刚好到窗口就判（不用再多等）
    assert!(waypoint_stall_reason(2, 5, window, window, &faults).is_some());
    // 时间没到 / 故障不够 / 只有定位类 / 规划类之外的码
    assert!(
        waypoint_stall_reason(2, 5, window, window - Duration::from_secs(1), &faults).is_none()
    );
    assert!(waypoint_stall_reason(2, 5, window, window, &[13378, 13378]).is_none());
    assert!(waypoint_stall_reason(2, 5, window, window, &[13120, 13136, 13381]).is_none());
    assert!(waypoint_stall_reason(2, 5, window, window, &[12672, 13504, 12608]).is_none());
    // 2026-12-28 `TK-1228-47` 现场码：「终点附近有障碍物」与「等待超时」也算规划类
    assert!(
        waypoint_stall_reason(2, 5, window, window, &[13380, 13380, 13377]).is_some(),
        "13380/13377 要能判成航点进不去"
    );
    assert!(
        waypoint_stall_reason(2, 5, window, window, &[13452, 13455, 13380]).is_some(),
        "13452/13455 等待超时也要能判成航点进不去"
    );
    // 最后一个点归终点那条（停车位文案），单点航线没有「下一个点」
    assert!(waypoint_stall_reason(4, 5, window, window, &faults).is_none());
    assert!(waypoint_stall_reason(0, 1, window, window, &faults).is_none());
}

/// 「卡住的是哪个点」= 最近到过的点 + 1；一个点都没到就是本轮起点
/// （断点续跑不能算成 P1，否则 P4 会被报成 P1）。
#[test]
fn the_stalled_target_is_the_point_we_are_heading_to() {
    assert_eq!(stalled_target(Some(1), 0, 5), 2);
    assert_eq!(stalled_target(None, 3, 5), 3);
    assert_eq!(stalled_target(Some(-1), 3, 5), 3);
    // 全部到过（返程 / 收尾）不会算出越界下标
    assert_eq!(stalled_target(Some(9), 0, 5), 4);
}

/// 一段多个目标时，失败 / 进不去的点不能拿段尾兜底（2026-12-15 `TK-1208-34`）。
///
/// P2 跳过之后从 P3 起重派，P3（纯导航点）+ P4（段尾作业点）在同一段；狗还没到
/// 第一个目标就失败，报出来的必须是 P3，否则平台套 P4 的「跳过继续」发现它是最后
/// 一个点就停在异常，真正过不去的 P3 一次都没被跳过。
#[test]
fn segment_failed_target_is_the_next_unreached_goal_not_the_segment_tail() {
    // 下标 2..=3（P3、P4），一个都没到 → P3（原始下标 2）
    assert_eq!(segment_failed_target(None, 2, 2, 4), 2);
    // 段内第一个目标到过 → 下一目标 P4（下标 3）
    assert_eq!(segment_failed_target(Some(0), 2, 2, 4), 3);
    // 三个目标的段：到过第 1 个 → 第 2 个（不是段尾第 3 个）
    assert_eq!(segment_failed_target(Some(0), 2, 3, 5), 3);
    // 段内目标全到过 / 异常下标 → 夹在段尾，不能越界到下一段
    assert_eq!(segment_failed_target(Some(9), 2, 2, 4), 3);
    // 单目标段没变化：就是它自己
    assert_eq!(segment_failed_target(None, 0, 1, 1), 0);
    assert_eq!(segment_failed_target(Some(0), 1, 1, 4), 1);
}

/// 「航点进不去」的时钟：基线是「本段开始要求它动」，不是「上一次动」。
///
/// 2026-12-04 现场：狗在航点上做作业（停留 + AI + 拍照）一动不动 80 s，下一段刚下发
/// 就快满窗了，行人一挡（`13378` 每 5 s 一条，3 条只要 15 s）就被判「P{n} 进不去」，
/// 平台随即按「跳过继续」把整个航点的作业跳掉。
#[tokio::test(start_paused = true)]
async fn the_stall_clock_starts_when_the_segment_asks_for_motion() {
    let window = WAYPOINT_STALL_WINDOW;
    let mut stall = StallWatch::new();
    // 上一个航点的停留 / 作业让它 5 分钟没动过
    let unmoved = Some(Duration::from_secs(300));
    stall.observe("navigation.navigating", unmoved, window);
    assert_eq!(
        stall.waiting(unmoved),
        Some(Duration::ZERO),
        "刚下发这一段还不算「停住」"
    );
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(stall.waiting(unmoved), Some(Duration::from_secs(60)));

    // 狗在走（`unmoved` 掉到窗口以内）→ 下一次卡住重新给一次「让一让」的机会
    stall.observe(
        "navigation.navigating",
        Some(Duration::from_secs(1)),
        window,
    );
    assert!(!stall.excused);

    // 到点停留（巡检由本体执行作业）：阶段不是行进 → 不计时；再起步时重新起算
    tokio::time::advance(Duration::from_secs(600)).await;
    stall.observe("patrol.waiting", Some(Duration::from_secs(600)), window);
    stall.observe("patrol.navigating", unmoved, window);
    assert_eq!(
        stall.waiting(unmoved),
        Some(Duration::ZERO),
        "停留期间的时间不能算成「这个点进不去」"
    );

    // 第一次满窗只让一次（临时障碍物一会儿就走），第二次仍不动才给结论
    tokio::time::advance(window).await;
    assert_eq!(stall.waiting(unmoved), Some(window));
    assert!(stall.excuse(), "第一次满窗应当先让一次");
    assert_eq!(stall.waiting(unmoved), Some(Duration::ZERO));
    tokio::time::advance(window).await;
    assert!(!stall.excuse(), "让过之后就该给结论了");
}

/// 短航线不能因为几何估算变宽容：下界仍是 `180 s/点`（老行为）
#[test]
fn patrol_timeout_keeps_the_per_point_floor() {
    // 5 个点、相邻 1 m：几何估出来不到 400 s，但下界 5×180 = 900 s
    let points: Vec<Waypoint> = (0..5)
        .map(|i| point(&format!("P{i}"), f64::from(i)))
        .collect();
    assert_eq!(patrol_timeout_secs(&points, 1.2, 5), 900);
    // 单点也是 180 s
    assert_eq!(patrol_timeout_secs(&points[..1], 1.2, 1), 180);
    // 断点续跑只算本轮的 2 个点
    assert_eq!(patrol_timeout_secs(&points[3..], 1.2, 2), 360);
}

/// 长航段要按几何放宽：2026-11-27 现场 181 m 的两个点只给 360 s，
/// 狗差 1 秒跑完却被判「巡检任务超时」
#[test]
fn patrol_timeout_grows_with_long_legs() {
    let mut far = point("A", 0.0);
    let mut far2 = point("B", 0.0);
    far2.y = 181.0;
    far.dwell = 5;
    far2.dwell = 5;
    let budget = patrol_timeout_secs(&[far, far2], 1.0, 2);
    // 181 m / 0.4 m/s ≈ 453 s + 作业 + 15% 余量 + 固定开销 → 远超老的 360 s
    assert!(
        budget > 600,
        "181 m 的航段必须给足预算（实际 {budget}s，老逻辑只有 360s）"
    );
    assert!(
        budget < 1800,
        "也不能宽到「狗卡住了要干等半小时」：{budget}s"
    );

    // 里程为 0（原地转圈的配置错误）时不能算成 0 秒
    assert_eq!(
        patrol_timeout_secs(&[point("A", 1.0), point("B", 1.0)], 1.0, 2),
        360
    );
}

/// 导航模式是**按段**下发的：段预算必须把「进入本段的那条腿」算进去。
///
/// 2026-12-03 `TK-1203-30`：P9→P10 直线 80.8 m、一段只有一个目标，预算却只有
/// 180 s（`points` 里只有目标点，`route_length` 算出的里程是 0），平台看到的文案是
/// 「本段 1 个目标，超时预算 180s」。上一腿 P8→P9 的 114 m 同样是 180 s，实测跑了
/// ~145 s，只差 35 s 就误判。
#[test]
fn navigation_budget_counts_the_leg_into_the_segment() {
    let p9 = Waypoint {
        name: "新航点 9".to_string(),
        x: -97.49,
        y: -130.335,
        dwell: 10,
        heading: 0.0,
        actions: vec![],
    };
    let p10 = Waypoint {
        name: "新航点 10".to_string(),
        x: -16.984,
        y: -136.827,
        dwell: 10,
        heading: 0.0,
        actions: vec![],
    };
    let leg = (p10.x - p9.x).hypot(p10.y - p9.y);
    assert!((leg - 80.77).abs() < 0.1, "两点直线距离应当 ~80.8 m：{leg}");

    // 不带进入腿：单目标段永远只有 180 s 下界（老逻辑）
    assert_eq!(patrol_timeout_secs(std::slice::from_ref(&p10), 1.0, 1), 180);
    // 带进入腿：80.8 m / 0.4 m/s ≈ 202 s 行进 + 固定开销 → ~351 s
    let budget = patrol_timeout_secs_from(Some(&p9), std::slice::from_ref(&p10), 1.0, 1);
    assert!(
        (300..=400).contains(&budget),
        "80.8 m 的一段应当拿到 ~351 s 预算（实际 {budget}s）"
    );

    // 进入腿只算里程、不算作业：上一个点配 300 s 录像也不能把本段预算抬起来
    let mut heavy = p9.clone();
    heavy.actions = vec![WaypointAction {
        action_type: "录像采集".to_string(),
        record_seconds: Some(300),
        ..Default::default()
    }];
    assert_eq!(
        patrol_timeout_secs_from(Some(&heavy), std::slice::from_ref(&p10), 1.0, 1),
        budget,
        "上一段的停留 / 录像已经做完了，不许算进本段预算"
    );
}

/// 段预算到期但狗还在走：**延长**，不按超时收尾。
///
/// 2026-12-10 15:59 现场（`TK-1208-34` 第二跑）：载图刚收敛、拿不到可信的起步位姿，
/// 第一段退回 `180 s` 地板，而这一腿实际要 ~360 s（取消那帧 `progress=50.1%`）——
/// 平台收到「超时」后按航点策略「跳过继续」把 P1 整个跳掉（AI / 拍照 / 播报一次没跑）。
#[test]
fn a_segment_budget_is_extended_while_the_body_keeps_walking() {
    // 还在走（1315 5s 前动过）→ 延长
    assert!(should_extend_segment(Some(Duration::from_secs(5)), 0));
    assert!(should_extend_segment(
        Some(Duration::from_secs(5)),
        NAV_BUDGET_EXTENSIONS - 1
    ));
    // 次数用完 → 不再延长
    assert!(!should_extend_segment(
        Some(Duration::from_secs(5)),
        NAV_BUDGET_EXTENSIONS
    ));
    // 走到一半卡住（`still` 涨过窗口）→ 不延长，照旧给超时 / 「没驱动底盘」
    assert!(!should_extend_segment(Some(NAV_STILL_MOVING_WINDOW), 0));
    // 不知道动没动（1315 过期）→ 不能把「不知道」当在走
    assert!(!should_extend_segment(None, 0));

    // 延长真的把预算与截止时间一起后移
    let mut clock = PauseClock::new(Duration::from_secs(180));
    clock.extend(Duration::from_secs(180));
    assert_eq!(clock.budget, Duration::from_secs(360));
    assert!(!clock.expired());
}

/// 起步点是「起步位姿」而不是路线 P1：**第一段的预算**要算「起点 → P1」这段里程。
///
/// 2026-12-10 `TK-1208-34` 现场：第一段只有 1 个目标、`route_length` 算出的里程是 0
/// （路线里没有「起点」这个点），预算永远只有 `180 s` 地板；起点离 P1 一远，狗还没走到
/// 就被判「超时 / 没驱动底盘」，接着去重启 `dog_task`（现场看到「变蓝灯、直接趴下」）。
#[test]
fn segment_entry_uses_the_departure_pose_for_the_first_leg() {
    let route = vec![point("P1", 0.0), point("P2", 10.0)];
    // 狗停在 P1 以西 50 m 的停车位上
    let start = Waypoint::at_pose("起步点", &Pose::new(-50.0, 0.0, 0.0));

    assert_eq!(
        segment_entry(&route, 0, Some(&start)).map(|point| point.name.as_str()),
        Some("起步点"),
        "全量起步的第一段用起步位姿当进入腿"
    );
    assert_eq!(
        segment_entry(&route, 1, Some(&start)).map(|point| point.name.as_str()),
        Some("P1"),
        "后续段 / 断点续跑用上一个航点，不能用起步位姿"
    );
    assert!(
        segment_entry(&route, 0, None).is_none(),
        "没拿到可信的 1401 位姿时退回地板"
    );

    // 确实抬起了预算：50 m / 0.4 m/s ≈ 125 s 行进，远超 180 s 的地板
    let budget = patrol_timeout_secs_from(
        segment_entry(&route, 0, Some(&start)),
        std::slice::from_ref(&route[0]),
        1.0,
        1,
    );
    assert!(
        budget > 180,
        "起步点到 P1 的 50 m 必须算进第一段预算（实际 {budget}s）"
    );
    assert!(budget < 600, "也不能宽到半小时：{budget}s");
}

/// 「到底动没动」不能看阶段串：本体受理后第一帧就是
/// `lifecycle=running stage=navigation.navigating`，那时狗可能一厘米都没走
/// （2026-12-03 `TK-1203-30`：`progress` 卡在 3.2%、里程不变）。
#[test]
fn motion_watch_needs_real_movement_not_the_stage_string() {
    let mut watch = MotionWatch::default();
    // 5009 说在跑、`progress` 纹丝不动、里程只漂了 0.1 m：不算走
    assert!(!watch.observe(Some(3.2), Some(12.4), None, None));
    assert!(!watch.observe(Some(3.2), Some(12.5), None, None));
    assert!(!watch.moved());
    // 里程涨够 0.5 m：算真的在走
    assert!(watch.observe(Some(3.2), Some(12.9), None, None));
    assert!(watch.moved());

    // 只有 progress 的固件（没有里程）也能判
    let mut progress_only = MotionWatch::default();
    assert!(!progress_only.observe(Some(0.0), None, None, None));
    assert!(!progress_only.observe(Some(1.5), None, None, None));
    assert!(progress_only.observe(Some(3.0), None, None, None));

    // 到点下标前进也算（多目标段到达了下一个目标）；0 不算，见 [`MotionWatch`]
    let mut by_index = MotionWatch::default();
    assert!(!by_index.observe(Some(0.0), Some(0.0), Some(-1), None));
    assert!(!by_index.observe(Some(0.0), Some(0.0), Some(0), None));
    assert!(by_index.observe(Some(0.0), Some(0.0), Some(1), None));
}

/// 这台固件的三个「在走」信号全哑（`progress` 整段 `None`、`mile_data` 恒 0、
/// `detail_index` 到点前为空）：1315 的「多久没动」在段内**变小过**（= 又动了一次）
/// 必须算「真的在走」，否则正常行走的长航段会被当成「没驱动底盘」去重启 `dog_task`。
///
/// 2026-12-10 `TK-1208-34` 现场：起步点一厘米没动 3 分钟 → 180s 预算到期被判
/// 「没驱动底盘」→ 重启 `dog_task`，现场看到狗「变蓝灯、直接趴下、约 1 分钟后
/// 才站起来继续走」。同一个信号反过来也不能乱用：派单前刚被人开过（`still` 一开始
/// 就只有几秒）不算「在走」。
#[test]
fn a_recent_movement_in_1315_counts_as_walking() {
    let mut watch = MotionWatch::default();
    // 停着不动：`still` 只涨不跌（progress / 里程 / 下标全哑）
    assert!(!watch.observe(None, Some(0.0), None, Some(Duration::from_secs(62))));
    assert!(!watch.observe(None, Some(0.0), None, Some(Duration::from_secs(63))));
    assert!(!watch.moved(), "停着不动不许算成在走");
    // 新的一次移动：`still` 从 63s 掉到 0.2s
    assert!(watch.observe(None, Some(0.0), None, Some(Duration::from_millis(200))));

    // 派单前刚被人开过（`still` 一开始就只有 2s，然后只涨）→ 不能当在走
    let mut warm = MotionWatch::default();
    assert!(!warm.observe(None, Some(0.0), None, Some(Duration::from_secs(2))));
    assert!(!warm.observe(None, Some(0.0), None, Some(Duration::from_secs(20))));
    assert!(!warm.moved(), "刚开过来的余温不是「这一段在走」");
}

/// 断链后旧 `client` 永久死掉：runner 必须立刻失败，
/// 不能等满 `180 s/点` 的预算才误报「巡检任务超时」
/// （2026-11-27 `TK-1127-22`：17:14:03 遥控器抢权断链，17:18:46 判超时，狗 17:22:23 还在跑）
#[tokio::test]
async fn body_link_loss_fails_fast_instead_of_waiting_for_the_deadline() {
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client.clone());
    // 3 个点 → 预算是 540 s；按老逻辑这个用例要跑 9 分钟
    runner.prepare(plan("往返")).await;
    client.force_link_down();

    let started = tokio::time::Instant::now();
    let error = runner.run().await.expect_err("链路断了必须失败");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "断链要立刻失败，实际等了 {:?}",
        started.elapsed()
    );
    assert!(
        error.contains("本体连接已断开"),
        "要说清是断链，不是「超时」: {error}"
    );
    assert!(!runner.is_running(), "退出后必须复位执行中标记");
}

/// 「被新一轮顶替」的标记只属于这一轮：`prepare()` 必须清掉，
/// 否则同一个 runner 被复用时新版永远不报终态
#[tokio::test]
async fn superseded_flag_is_per_round() {
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    assert!(!runner.is_superseded());
    runner.mark_superseded();
    assert!(runner.is_superseded());
    runner.prepare(plan("往返")).await;
    assert!(
        !runner.is_superseded(),
        "新一轮 prepare 必须清掉上一轮的顶替标记"
    );
}

/// 起步卡住：`5001` 已经给了 task_id，但本体一直没驱动底盘（现场：定位已收敛、
/// 手柄能看到任务地图，狗就是不动、尾巴灯停在普通遥控色，人工点「暂停 → 继续」
/// 立刻变绿运动）。客户端必须**自动补那一下**，而不是无声挂住。
#[tokio::test]
async fn accepted_but_stalled_task_gets_an_automatic_pause_resume() {
    let (host, events) =
        crate::body::mock_body::start_stalled_patrol(0, Duration::from_millis(50), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    // 起步看门狗是**巡检（kind=4）**独有的行为（默认形态已是 navigation，这里显式切回来）
    runner.set_mode(DispatchMode::Patrol).await;
    // 把看门狗窗口缩短到用例尺度（现场默认 60s / 150s）
    runner
        .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(5))
        .await;
    runner.prepare(plan("往返")).await;
    let outcome = tokio::time::timeout(Duration::from_secs(30), runner.run())
        .await
        .expect("看门狗应该把卡住的任务踢起来，而不是干等到总超时")
        .expect("巡检应该跑完");
    assert!(
        outcome.success,
        "自动补暂停/恢复后任务必须能跑完: {outcome:?}"
    );

    let log = events.lock().await.clone();
    let create = log
        .iter()
        .position(|event| event == "5000:4")
        .unwrap_or_else(|| panic!("应该发过 5000 kind=4：{log:?}"));
    let after: Vec<&String> = log.iter().skip(create + 1).collect();
    let pause = after
        .iter()
        .position(|event| *event == "5004")
        .unwrap_or_else(|| panic!("起步卡住必须自动补一次暂停（5004）：{log:?}"));
    assert!(
        after.iter().skip(pause + 1).any(|event| *event == "5006"),
        "暂停之后必须补恢复（5006），否则本体一直停在暂停态：{log:?}"
    );
    // 只踢一次：跑起来之后不许再反复暂停/恢复（会打断真实航点作业）
    assert_eq!(
        log.iter().filter(|event| *event == "5004").count(),
        1,
        "看门狗只该踢一次：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|event| *event == "5000:4").count(),
        1,
        "踢一下就够，不该重新下发任务：{log:?}"
    );
}

/// 导航段「受理了但没驱动底盘」：补一次「暂停 → 继续」把狗踢起来，这一段应当正常跑完。
///
/// 现场 2026-12-03 `TK-1203-30` 第 10 点：本体给了 task_id、5009 一路
/// `lifecycle=running stage=navigation.navigating`，狗在 P9 上一厘米没动（本体停在
/// `remote` 模式、`ctrl_source=1`），老逻辑只能干等到 180 s 报一句「导航任务超时」。
#[tokio::test]
async fn navigation_segment_nudges_when_the_body_never_moves() {
    let (host, events) = crate::body::mock_body::start_stalled_navigation(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    // 1315 的 1Hz 推送要一会儿才到，先把控制源写成现场那个值（APP 占着控制权）
    runner.set_state(robot_state_with(1, 12.4).await).await;
    // 把看门狗窗口缩到用例尺度（现场默认 60s / 150s）
    runner
        .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(10))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("看门狗应该把卡住的段踢起来，而不是干等到段预算");
    assert!(
        outcome.is_ok(),
        "补一次暂停/恢复后本体真的起步，这一段应当成功: {outcome:?}"
    );

    let log = events.lock().await.clone();
    let pause = log
        .iter()
        .position(|event| event == "5004")
        .unwrap_or_else(|| panic!("底盘没动必须自动补一次暂停（5004）：{log:?}"));
    // 现场口径（2026-12-03）：光重发 1204 不够（第一次会「回了 1205 但没真生效」），
    // 卡住时要连切导航模式一起做（与远程接管同一条路），而且要在补暂停之前。
    let mode_switch = log
        .iter()
        .position(|event| event == "1302:62")
        .unwrap_or_else(|| panic!("卡住时必须强制切一次导航模式（1302 cmd=62）：{log:?}"));
    assert!(
        mode_switch < pause,
        "顺序应该是「先强制拿控制权 + 切模式，再补暂停/恢复」：{log:?}"
    );
    assert!(
        log.iter().skip(pause + 1).any(|event| event == "5006"),
        "暂停之后必须补恢复（5006），否则本体一直停在暂停态：{log:?}"
    );
    // 只踢一次：跑起来之后不许再反复暂停/恢复（会打断段内作业）
    assert_eq!(
        log.iter().filter(|event| *event == "5004").count(),
        1,
        "看门狗只该踢一次：{log:?}"
    );
}

/// 段首已经确认「控制权没交给本体任务」时，不许再白等 60s。
///
/// 2026-12-14 `TK-1208-34` 11:15:19 返程段现场：`1204` 回了 `1205 client_id=4`、
/// `1302 cmd=62` 也发了，5000 受理后 1315 60s 一直 `ctrl_source=1` / `mode=remote`，
/// 狗原地停了整整一个 `START_STALL_GRACE`（60s）才被看门狗用那对 `5004 → 5006` 踢起来。
#[test]
fn unaligned_segment_control_shrinks_the_start_watchdog() {
    // 正常段：不动
    assert_eq!(
        start_watchdog_for(
            START_STALL_GRACE,
            START_STALL_TIMEOUT,
            SegmentControl::Ready
        ),
        (START_STALL_GRACE, START_STALL_TIMEOUT),
        "控制权在对的位置时不许改看门狗窗口"
    );
    // 段首补过 1204 / 1302：60s → 15s，150s → 90s
    assert_eq!(
        start_watchdog_for(START_STALL_GRACE, START_STALL_TIMEOUT, SegmentControl::Sent),
        (CONTROL_UNALIGNED_GRACE, CONTROL_UNALIGNED_TIMEOUT),
        "已经知道控制权没转过时，不该对着它白等 60s"
    );
    // 联调 / 回归已经把窗口调小：只收紧不放大
    let small = (Duration::from_millis(300), Duration::from_secs(2));
    assert_eq!(
        start_watchdog_for(small.0, small.1, SegmentControl::Sent),
        small,
        "用例里调小的窗口不能被这个策略撑回去"
    );
}

/// 固件不采纳 `1302 cmd=62`（`ctrl_source` 一直 1）时，5000 受理后要复核 1315，
/// 确认没转过来就把起步宽限收紧，而不是等到默认的 60s。
///
/// 真机现场（2026-12-14 `TK-1208-34` 11:15:19）：前两段（11:14:07 / 11:14:42）
/// 同一套帧受理后 0.1~0.3s 就变 `ctrl_source=3`；返程段 60s 都没变，直到看门狗补的
/// `5004 → 5006` 之后 0.5s 才变。假本体按同一个时序复刻：1302 被丢掉、5006 才接手。
#[tokio::test]
async fn navigation_segment_rechecks_the_takeover_after_the_5000() {
    let (host, events) = crate::body::mock_body::start_stalled_navigation_ignoring_mode_switch(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    // 段与段之间本体会把控制权交回 APP（现场 3 → 1、mode=remote）
    runner.set_state(robot_state_with(1, 12.4).await).await;
    runner
        .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(10))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    // 段首对齐：1204 拿到 owner，1302 被固件丢掉 —— 所以这一段的 5000 之后要复核
    runner.ensure_segment_control().await;
    assert!(
        runner.segment_control.lock().await.needs_confirm(),
        "补过 1204 / 1302 的段必须在 5001 之后复核控制权"
    );
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("复核之后应当很快补「暂停 → 继续」，而不是干等 60s");
    assert!(
        outcome.is_ok(),
        "5006 之后本体接手，这一段应当成功: {outcome:?}"
    );

    let log = events.lock().await.clone();
    let create = log
        .iter()
        .position(|event| event == "5000:2")
        .unwrap_or_else(|| panic!("应该发过 5000 kind=2：{log:?}"));
    let pause = log
        .iter()
        .skip(create + 1)
        .position(|event| event == "5004")
        .map(|offset| offset + create + 1)
        .unwrap_or_else(|| panic!("控制权没转过来时必须自动补一次暂停（5004）：{log:?}"));
    assert!(
        log.iter().skip(pause + 1).any(|event| *event == "5006"),
        "暂停之后必须补恢复（5006）：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|event| *event == "5004").count(),
        1,
        "看门狗只该踢一次：{log:?}"
    );
}

/// 控制权没交回本体任务，但车在坡上**溜车**让 `progress` / 里程涨起来：
/// 假位移不能把「控制权未对齐」的起步看门狗挡掉。
///
/// 2026-12-17 `TK-1217-40` 现场：到点停在坡上后往后滑约 2 m（`progress` 涨到 27%、
/// 里程也在变），`MotionWatch` 判成 `moved=true`，旧逻辑因此绕过了看门狗；nav2 的
/// 转向指令全被丢，直到 180 s 段预算到期只报一句「导航任务超时」。
#[tokio::test]
async fn slipping_navigation_without_task_control_still_nudges() {
    let (host, events) = crate::body::mock_body::start_slipping_navigation_ignoring_mode_switch(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    // 1315 一直说 ctrl_source=1 / mode=remote，而且 1302 被固件丢掉；
    // 5009 progress 由假本体每 500ms 涨 5 点（溜车）。
    runner.set_state(robot_state_with(1, 12.4).await).await;
    // 宽限 1.5s > 两次 5009 快照：确保溜车先让 `moved=true`，再考验看门狗
    runner
        .set_start_watchdog(Duration::from_millis(1500), Duration::from_secs(8))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let outcome = tokio::time::timeout(
        Duration::from_secs(12),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("溜车不能把起步看门狗挡掉，应该补暂停/恢复而不是等到段预算");
    assert!(
        outcome.is_ok(),
        "5006 之后本体接手，这一段应当成功: {outcome:?}"
    );

    let log = events.lock().await.clone();
    let pause = log
        .iter()
        .position(|event| event == "5004")
        .unwrap_or_else(|| panic!("控制权没对齐 + 溜车时也必须补一次暂停（5004）：{log:?}"));
    assert!(
        log.iter().skip(pause + 1).any(|event| *event == "5006"),
        "暂停之后必须补恢复（5006）：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|event| *event == "5004").count(),
        1,
        "看门狗只该踢一次：{log:?}"
    );
}

/// 控制权没交回本体任务、车一直在溜（`moved=true`）且 `5006` 也不动：结论必须是
/// 「没驱动底盘 + ctrl_source」，不能因为假位移放行就只报「导航任务超时」。
#[tokio::test]
async fn slipping_navigation_without_task_control_reports_no_drive() {
    let (host, _events) = crate::body::mock_body::start_slipping_navigation_never_driven(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(robot_state_with(1, 12.4).await).await;
    // 宽限 1.2s 留给假本体先溜出 `moved=true`，3s 内看门狗给结论（段预算默认 180s）
    runner
        .set_start_watchdog(Duration::from_millis(1200), Duration::from_secs(3))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("溜车不能拖到段预算 180s 才给结论")
    .expect_err("本体一直不接手，这一段必须失败");
    assert!(
        error.contains("没驱动底盘"),
        "文案要说清是底盘没被驱动，而不是「超时」: {error}"
    );
    assert!(
        error.contains("ctrl_source=1"),
        "要写清是谁占着控制权: {error}"
    );
    assert!(
        !error.contains("导航任务超时"),
        "已经能判定「没驱动底盘」了，不许再报成「超时」: {error}"
    );
}

/// `ctrl_source=3`（本体自己在跑任务）且三个「在走」信号全哑时，看门狗也不能沉默。
///
/// 现场 2026-12-10 `TK-1208-34`：5009 一路 `running / navigation.navigating`、
/// `progress` 整段是 `None`、`mile_data` 恒 0、`detail_index` 到点前为空，而
/// `ctrl_source=3` 让老看门狗整段不判 —— 结果干等到 180s 段预算到期被判「没驱动底盘」，
/// 然后重启 `dog_task`：现场看到的是「变为蓝灯、直接趴下、大约 1 分钟站起来继续走」。
/// 而人工点一次「暂停 → 继续」本体立刻就走。
/// 现在用 1315 的「多久没动」当第二个来源：60s 一点没动就先补那一下。
#[tokio::test]
async fn navigation_segment_nudges_a_body_driven_task_that_stands_still() {
    let (host, events) = crate::body::mock_body::start_stalled_navigation_body_driven(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    // 1315 已经流了 2 分钟、期间一帧都没动过（`still_for`），`ctrl_source=3`
    runner
        .set_state(robot_state_still_for(Duration::from_secs(120), 3, 12.4).await)
        .await;
    runner
        .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(5))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("看门狗应该把卡住的段踢起来，而不是干等到段预算");
    assert!(
        outcome.is_ok(),
        "补一次暂停/恢复后本体真的起步，这一段应当成功: {outcome:?}"
    );

    let log = events.lock().await.clone();
    let pause = log
        .iter()
        .position(|event| event == "5004")
        .unwrap_or_else(|| panic!("ctrl_source=3 但一厘米没动也要补一次暂停（5004）：{log:?}"));
    assert!(
        log.iter().skip(pause + 1).any(|event| *event == "5006"),
        "暂停之后必须补恢复（5006）：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|event| *event == "5004").count(),
        1,
        "看门狗只该踢一次：{log:?}"
    );
}

/// 补过「暂停 / 恢复」还是不动：结论必须是「没驱动底盘 + 谁占着控制权」，
/// 而不是一句看不出原因的「导航任务超时」。
#[tokio::test]
async fn navigation_segment_reports_no_drive_instead_of_a_bare_timeout() {
    let (host, _events) = crate::body::mock_body::start_never_moving_navigation(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(robot_state_with(1, 12.4).await).await;
    runner
        .set_start_watchdog(Duration::from_millis(300), Duration::from_millis(1200))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("看门狗必须给结论，而不是干等到段预算")
    .expect_err("本体一直不动，这一段必须失败");
    assert!(
        error.contains("没驱动底盘"),
        "文案要说清是底盘没被驱动，而不是「超时」: {error}"
    );
    assert!(
        error.contains("ctrl_source=1"),
        "要写清是谁占着控制权（现场是 APP / 平板）: {error}"
    );
    assert!(
        error.contains("progress="),
        "要带上本体自己报的进度，便于对日志: {error}"
    );
    assert!(
        !error.contains("导航任务超时"),
        "已经能判定「没动」了，不许再报成「超时」: {error}"
    );
}

/// 导航形态（2026-12-02 起的**默认**形态）也要有「5009 定位持续丢失 → 定位失效」的判决。
///
/// 以前只有巡检形态有这条（`runner/patrol.rs`）：同样的现场在导航段只能等段预算到期，
/// 结论是「导航任务超时」/「本段底盘未被驱动」——文案不含「定位」，平台按**航点异常
/// 策略**处理（配了「跳过继续」就把整点作业静默跳掉），而不是按计划级「定位重试」
/// 从断点重派。
#[tokio::test]
async fn navigation_segment_fails_fast_when_localization_is_lost() {
    let (host, _events) = crate::body::mock_body::start_lost_localization_navigation(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(robot_state_with(3, 12.4).await).await;
    // 30s 的窗口缩到用例尺度（现场不需要动）
    runner.set_loc_lost_grace(Duration::from_millis(200)).await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("定位持续丢失必须在段预算之前给结论")
    .expect_err("5009 一直报 122，这一段必须判失败");
    assert!(
        error.contains("定位失效"),
        "要能被 `is_localization_failure` 认成定位类失败（平台才会按定位重试重派）: {error}"
    );
    assert!(
        error.contains("122") && error.contains("定位丢失"),
        "文案要带本体给的定位状态，现场才能对上 5009: {error}"
    );
    assert!(
        !error.contains("导航任务超时"),
        "已经能判定定位掉了，不许再报成「超时」: {error}"
    );
}

/// 目标点被障碍物占了：本体停在原地反复报 `13378 离障碍物太近，等待中`。
///
/// 现场 2026-12（用户反馈）：狗在去下一个航点的路上一路刷这条（级别1），5009 停在
/// 「前往 P{n}」，既不终态也不报错；配了「跳过继续」的计划也只能等到段预算跑完才
/// 轮到平台处理。现在客户端当场给结论并**点名卡住的点**，平台的航点异常策略
/// （`跳过继续` / `重试 N 次`）随即接管（重派载荷带 `startIndex`）。
#[tokio::test]
async fn a_blocked_waypoint_fails_fast_with_the_point_name() {
    let (host, _events) = crate::body::mock_body::start_blocked_navigation(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    // 本体在旁边每 5s 重推一条（`4021`）；用例里缩成每 50ms 一条，免得“让一次”之后
    // 旧的那几条已经出了计数窗（现场 90s 窗口里会一直重推）
    let feeder = tokio::spawn({
        let client = client.clone();
        async move {
            loop {
                client.note_fault(13378).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    });
    for _ in 0..3 {
        client.note_fault(13378).await;
    }
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    // 判定窗缩到 300ms：现场是 90 s，用例不干等（两段窗口 = 600ms）
    let window = Duration::from_millis(300);
    runner.set_waypoint_stall_window(window).await;
    // `ctrl_source=3`（本体自己在跑任务）：起步看门狗不插手，只验「规划不出来」这一条
    let state = robot_state_with(3, 12.4).await;
    {
        let mut guard = state.lock().await;
        // 上一个航点的停留 / 作业已经让它一动不动很久了：这段时间**不能**算进
        // 「要求它为 P2 动」的时钟（2026-12-04 现场就是被它凑够了 90 s）
        guard.moved_at =
            Some(std::time::Instant::now() - WAYPOINT_STALL_WINDOW - Duration::from_secs(30));
    }
    runner.set_state(state).await;
    let started = tokio::time::Instant::now();

    let plan = plan("原地待命");
    // 5 个点的路线，这一段从 P2（下标 1）起、目标是 P2：卡住的就是 P2
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&point("A", 0.0)),
            &[point("C", 20.0)],
            1,
            5,
            false,
        ),
    )
    .await
    .expect("停在原地 + 反复规划失败应当当场给结论，而不是等段预算");
    feeder.abort();
    let reason = outcome.expect_err("这一段本来就到不了，必须报失败");
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "第一次满窗先让一次（障碍物可能一会儿就走），不许一满窗就判死：实际 {:?}",
        started.elapsed()
    );
    assert!(reason.contains("P2 进不去"), "文案要点名卡住的点: {reason}");
    assert!(reason.contains("13378"), "文案要带本体码值: {reason}");
    assert!(
        reason.contains("跳过继续"),
        "要告诉现场平台的异常策略会怎么处理: {reason}"
    );
    // 失败点要带给平台（`failedIndex`）：导航模式一段多个目标时，
    // `waypointIndex` 只是「最近到过」，平台套错 `onFail` 就会停在异常。
    assert_eq!(
        runner.failed_index().await,
        Some(1),
        "卡住的是 P2（0 基下标 1），终态上报要带这个点"
    );
}

/// 一段多个目标，狗在去第一个目标（P3）的路上就被本体 `navigation.error` 中止：
/// 终态上报必须点名 / 带 `failedIndex = 2`（P3），不能拿段尾 P4 兜底（`failedIndex = 3`）。
///
/// 2026-12-15 `TK-1208-34` 现场：P2 被挡住 → 平台按「跳过继续」从 P3 重派；这一轮
/// P3（无作业，纯导航点）和 P4（段尾作业点）在同一段（2 个 goals）；狗在去 P3 的路上
/// 160s 后被本体 abort。旧兜底 `seg_points.last()` 把失败写成 P4（`failedIndex=3`），
/// 平台套 P4 的「跳过继续」发现它是最后一个点、无法跳过，任务停在异常；而 P3 自己的
/// 「跳过继续」一次都没生效（P4 其实能走）。
#[tokio::test]
async fn multi_goal_segment_failure_before_first_goal_reports_the_first_point() {
    let (host, _events) = crate::body::mock_body::start_navigation_failing_before_first_goal(
        0,
        Duration::from_millis(50),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(robot_state_with(3, 12.4).await).await;

    let mut route = plan("原地待命");
    let mut p4 = point("P4", 3.0);
    p4.dwell = 60; // 到点有作业 → 段尾边界；P3 没有作业 → 和 P4 同在一段
    route.waypoints = vec![point("P1", 0.0), point("P2", 1.0), point("P3", 2.0), p4];
    route.start_index = 2; // 断点续跑：从 P3 起，本轮 2 个点 → 1 段 2 个 goals
    runner.prepare(route).await;

    let outcome = tokio::time::timeout(Duration::from_secs(20), runner.run())
        .await
        .expect("多目标段失败应当及时收尾")
        .expect("run 应返回执行结果");
    assert!(!outcome.success);
    assert!(
        outcome.message.contains("航点 P3"),
        "失败点必须是本段第一个目标 P3（不是段尾 P4）: {}",
        outcome.message
    );
    assert!(
        !outcome.message.contains("航点 P4"),
        "不能把还没走到的段尾 P4 报成失败: {}",
        outcome.message
    );
    assert_eq!(
        runner.failed_index().await,
        Some(2),
        "failedIndex 必须是 P3（0 基下标 2），平台才会套 P3 的「跳过继续」"
    );
}

/// 上一个航点停留 / 作业一动不动，**不能**算进「要求它为这个点动」的时钟。
///
/// 2026-12-04 现场：狗刚到点上做作业（停留 + AI + 拍照）站了 80 s，下一段刚下发又
/// 碰上有人挡路，十几秒就被当成「停了 90 s + 3 次规划失败」，平台按「跳过继续」把整个
/// 航点跳掉——而那个人一会儿就走开了。这里的窗口缩到 2 s：老逻辑（基线是「上一次动」）
/// 在**第一帧**就满窗，新逻辑要 2 × 2 s 才给结论。
#[tokio::test]
async fn a_long_dwell_before_the_segment_is_not_a_stall() {
    let (host, _events) = crate::body::mock_body::start_blocked_navigation(
        0,
        Duration::from_millis(100),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    for _ in 0..3 {
        client.note_fault(13378).await;
    }
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner
        .set_waypoint_stall_window(Duration::from_secs(2))
        .await;
    let state = robot_state_with(3, 12.4).await;
    {
        let mut guard = state.lock().await;
        // 上一个航点的停留 / 作业：已经一动不动 200 s
        guard.moved_at = Some(std::time::Instant::now() - Duration::from_secs(200));
    }
    runner.set_state(state).await;

    let plan = plan("原地待命");
    let outcome = tokio::time::timeout(
        Duration::from_millis(2500),
        runner.run_navigation_segment(
            &plan,
            Some(&point("A", 0.0)),
            &[point("C", 20.0)],
            1,
            5,
            false,
        ),
    )
    .await;
    assert!(
        outcome.is_err(),
        "上一段停留的时间不许算成「这一段 P2 进不去」: {outcome:?}"
    );
}

/// 本体自己在跑任务时（`ctrl_source = 3`）不许乱判：那类固件的 `progress` 可能是
/// 「到点数」口径（一段一个目标时永远是 0），拿它判死会把健康任务错杀。
#[tokio::test]
async fn navigation_segment_owned_by_the_body_is_never_nudged() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(50), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(robot_state_with(3, 12.4).await).await;
    runner
        .set_start_watchdog(Duration::from_millis(10), Duration::from_millis(200))
        .await;

    let plan = plan("原地待命");
    let entry = point("A", 0.0);
    let target = point("B", 80.8);
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_navigation_segment(
            &plan,
            Some(&entry),
            std::slice::from_ref(&target),
            1,
            2,
            false,
        ),
    )
    .await
    .expect("段执行不该挂住");
    assert!(outcome.is_ok(), "健康的一段必须跑完: {outcome:?}");
    let log = events.lock().await.clone();
    assert!(
        !log.iter().any(|event| event == "5004" || event == "5006"),
        "控制权在本体的任务里时不许插暂停/恢复：{log:?}"
    );
}

/// 暂停不从预算里扣时长的话，一段 180 s 的导航 / 巡检任务只要暂停满 3 分钟
/// 就会被判「超时」（2026-12-02 `TK-1127-21` 现场就是这样：16:05:45 点「暂停」→
/// 16:08:22 发 `5002` → 16:08:45 上报「异常」→ 平台 20 s 后自动重派，狗又跑了起来）。
#[tokio::test(start_paused = true)]
async fn pausing_does_not_burn_the_segment_budget() {
    let mut clock = PauseClock::new(Duration::from_secs(180));

    // 正常跑 100 s：还剩 80 s
    tokio::time::advance(Duration::from_secs(100)).await;
    assert!(!clock.expired());
    assert!(clock.remaining() <= Duration::from_secs(80));

    // 暂停：等 10 分钟也不许判超时，等帧窗口换成短轮询
    assert_eq!(clock.sync(true), None, "刚进入暂停没有「恢复时长」可报");
    assert!(clock.is_paused());
    tokio::time::advance(Duration::from_secs(600)).await;
    assert!(!clock.expired(), "暂停期间不许判超时");
    assert_eq!(clock.remaining(), PAUSED_POLL);

    // 恢复：暂停的 600 s 全部退回预算，剩的还是那 ~80 s
    let paused_for = clock
        .sync(false)
        .expect("恢复要报暂停时长，调用方拿它后移看门狗起点");
    assert_eq!(paused_for, Duration::from_secs(600));
    assert!(!clock.is_paused());
    assert!(!clock.expired(), "恢复瞬间不能直接判超时");
    assert!(clock.remaining() > Duration::from_secs(70));

    // 恢复后还要再走满剩下的预算才超时
    tokio::time::advance(Duration::from_secs(79)).await;
    assert!(!clock.expired());
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(clock.expired(), "恢复后按剩余预算判超时");
    assert_eq!(clock.paused_total, Duration::from_secs(600));
}

/// 暂停期间**不许**补「暂停 / 恢复」：那一下等于替操作员把暂停解开
///
/// 起步看门狗（`nudge_stalled_start`）本来是为了「受理了但狗不动」，
/// 而人工暂停时「不动」正是期望行为。
#[tokio::test]
async fn a_paused_task_never_gets_the_start_nudge() {
    let (host, events) =
        crate::body::mock_body::start_stalled_patrol(0, Duration::from_millis(50), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = Arc::new(RouteRunner::new(client));
    // 看门狗窗口缩到用例尺度（现场默认 60s / 150s）
    runner
        .set_start_watchdog(Duration::from_millis(300), Duration::from_secs(30))
        .await;
    runner.prepare(plan("往返")).await;
    // 人工暂停（`prepare` 会清标记，所以要在它之后按）
    runner.control(Control::Pause).await.expect("暂停失败");

    let run = tokio::spawn({
        let runner = runner.clone();
        async move { runner.run().await }
    });
    // 看门狗 300 ms 就到点；等 1.5 s，若有“帮忙”就会看到 5004 / 5006
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let log = events.lock().await.clone();
    assert!(
        !log.iter().any(|event| event == "5004"),
        "暂停期间不能补 5004（会把操作员按下的暂停解开）：{log:?}"
    );
    assert!(
        !log.iter().any(|event| event == "5006"),
        "暂停期间更不能补 5006（那就是继续跑）：{log:?}"
    );

    // 人工取消收尾（否则用例会挂到预算用完）
    runner.control(Control::Cancel).await.expect("取消失败");
    let outcome = tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .expect("取消后必须尽快退出，不能干等 180 s 预算")
        .expect("run 任务不应 panic")
        .expect("取消是正常收尾（`ExecutionOutcome{success:false}`），不是 panic / 报错");
    assert!(
        !outcome.success && outcome.message.contains("取消"),
        "暂停 + 取消的任务不该跑完：{outcome:?}"
    );
}

/// 起步阶段（载图 / 重定位 / 采起点位姿）的 `121` 是**过程**，不能算「定位失效」
#[test]
fn start_stages_do_not_count_as_localization_lost() {
    for stage in [
        "patrol.preparing",
        "patrol.localizing",
        "patrol.capturing_origin",
    ] {
        assert!(
            in_patrol_start_stage("running", stage),
            "{stage} 阶段本体正在载图重定位，不能判定位失效"
        );
    }
    // 还在等本体停稳（current_task 为空、在 pending_task 里）
    assert!(in_patrol_start_stage("pending", ""));
    // 真的在路上才算
    for stage in [
        "patrol.navigating",
        "patrol.point_arrived",
        "patrol.retrying",
    ] {
        assert!(
            !in_patrol_start_stage("running", stage),
            "{stage} 是在跑途中，定位掉了就该报"
        );
    }
}

/// 切导航模式（`1302 cmd=62`）必须在载图定位（`4030`）**之前**发出（真要重定位时）。
///
/// 反过来（定位收敛后再切模式）会把定位上下文重置掉，现场表现就是：
/// 「下发后 5 s 内定位准确一次 → 1~2 s 后位姿飘走 → 再过半分钟才重新收敛、狗才动」。
/// 切模式现在由 `handlers/task.rs` → `body/locate.rs::ensure_localized` 在**确定要走
/// 4030** 时才发（已是「本任务地图 + 100」时连它一起跳过，免得把好定位重置掉），
/// 所以 runner 里**不许**再补一发 cmd=62。
#[tokio::test]
async fn navigation_mode_is_switched_before_locating_not_after() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    // 照 `handlers/task.rs` 的真实顺序走一遍：切导航模式 → 4030 定位收敛 → 执行
    crate::zhpro::teleop::enter_navigation_mode(&client)
        .await
        .expect("切导航模式失败");
    crate::zhpro::mapping::relocalize(
        &client,
        "/ota/alg_data/map/history_map/2026_11_10_16_15_06",
        None,
        Duration::from_secs(5),
    )
    .await
    .expect("载图定位失败");
    let runner = RouteRunner::new(client.clone());
    // 这条用例断言的是巡检（kind=4）的报文顺序：默认形态已是 navigation，显式切回来
    runner.set_mode(DispatchMode::Patrol).await;
    runner.prepare(plan("往返")).await;
    runner.run().await.expect("巡检应该能跑完");

    let log = events.lock().await.clone();
    let locate = log
        .iter()
        .position(|event| event == "4030")
        .unwrap_or_else(|| panic!("应该发过 4030：{log:?}"));
    assert!(
        !log.iter().skip(locate + 1).any(|event| event == "1302:62"),
        "4030 收敛之后又在切导航模式（会把定位重置、白白多花 30s 重定位）：{log:?}"
    );
    assert!(
        log.iter().skip(locate + 1).any(|event| event == "5000:4"),
        "定位之后仍要下发巡检任务：{log:?}"
    );
}

/// `13897` 重试时**不许**补 `1302 cmd=62`：`4030` 刚收敛的定位会被它重置掉。
///
/// 2026-12-01 `TK-1201-24` 现场：11:46:05 定位 100 → 11:46:06 5000 回 13897 →
/// 重试前补的 cmd=62 在 11:46:11 把定位重置成 0 → 11:46:12~11:46:31 白做一次
/// 全量重定位，狗 11:46:33 才动（「准过一次 → 飘走 → 过半分钟」）。
#[tokio::test]
async fn capability_busy_retry_does_not_reset_localization() {
    let (host, events) =
        crate::body::mock_body::start_busy_patrol_once(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    // 照 `handlers/task.rs` 的真实顺序：切导航模式 → 4030 收敛 → 执行
    crate::zhpro::teleop::enter_navigation_mode(&client)
        .await
        .expect("切导航模式失败");
    crate::zhpro::mapping::relocalize(
        &client,
        "/ota/alg_data/map/history_map/2026_11_10_16_15_06",
        None,
        Duration::from_secs(5),
    )
    .await
    .expect("载图定位失败");
    let runner = RouteRunner::new(client.clone());
    // 同上：断言的是巡检（kind=4）的 5000 重试顺序
    runner.set_mode(DispatchMode::Patrol).await;
    runner.prepare(plan("往返")).await;
    runner.run().await.expect("13897 重试后巡检应该能跑完");

    let log = events.lock().await.clone();
    let locate = log
        .iter()
        .position(|event| event == "4030")
        .unwrap_or_else(|| panic!("应该发过 4030：{log:?}"));
    assert!(
        !log.iter().skip(locate + 1).any(|event| event == "1302:62"),
        "13897 重试时又切了导航模式，会把刚收敛的定位重置掉：{log:?}"
    );
    assert!(
        log.iter().filter(|event| *event == "5000:4").count() >= 2,
        "应该有一次 5000 被 13897 拒、重试后再发一次：{log:?}"
    );
}

/// 导航模式分段：只在「到点要做作业」的航点（或最后一个点）切段。
#[test]
fn navigation_segments_break_at_work_points() {
    let mut points = vec![
        point("A", 0.0),
        point("B", 1.0),
        point("C", 2.0),
        point("D", 3.0),
    ];
    // 全都只有纯导航 → 一条任务跑完
    let same = [1.2, 1.2, 1.2, 1.2];
    assert_eq!(plan_segments(&points, &same), vec![0..4]);

    // B 停留 / C 拍照 → 切成 A-B（B 停作业）、C、D 三段
    points[1].dwell = 5;
    points[2].actions.push(WaypointAction {
        action_type: "可见光拍照".to_string(),
        ..Default::default()
    });
    assert_eq!(plan_segments(&points, &same), vec![0..2, 2..3, 3..4]);
}

/// 航段速度优先：到达速度不一样就在速度边界切段（一段 5000 只有一个 speed_limit）。
#[test]
fn navigation_segments_break_at_speed_changes() {
    let points = vec![
        point("A", 0.0),
        point("B", 1.0),
        point("C", 2.0),
        point("D", 3.0),
    ];
    // A(1.2) B(1.2) C(0.6) D(0.6) → 切在 B→C 之间：A-B 一段、C-D 一段
    let speeds = [1.2, 1.2, 0.6, 0.6];
    assert_eq!(plan_segments(&points, &speeds), vec![0..2, 2..4]);
    // 到达速度逐点不同 → 一点一段
    let speeds = [1.2, 0.6, 0.8, 1.0];
    assert_eq!(
        plan_segments(&points, &speeds),
        vec![0..1, 1..2, 2..3, 3..4]
    );
}

/// 航段速度优先于全局 `speedLimit`（`legs[i].speed` 配了就按它跑）。
#[test]
fn leg_speed_overrides_global_speed_limit() {
    let mut p = plan("往返");
    p.speed_limit = 1.2;
    p.leg_speeds = vec![Some(0.6), Some(0.8)];
    p.return_leg_speed = Some(0.5);
    assert_eq!(p.leg_speed(0), 0.6);
    assert_eq!(p.leg_speed(1), 0.8);
    // 没配的航段 / 起点前那一段退回全局兜底
    assert_eq!(p.leg_speed(2), 1.2);
    assert_eq!(p.arrival_speed(0), 1.2);
    assert_eq!(p.arrival_speed(1), 0.6, "到达 P2 走的是 legs[0]");
    assert_eq!(p.arrival_speed(2), 0.8, "到达 P3 走的是 legs[1]");
    assert_eq!(p.return_speed(), 0.5);
    // 巡检只有整任务一个速度：取最慢那段，不能拿默认速度顶上去超速
    assert_eq!(p.patrol_speed(), 0.5);

    // 航段速度缺省 / <=0 才用全局兜底
    let mut p = plan("往返");
    p.speed_limit = 1.5;
    p.leg_speeds = vec![None, Some(0.0), Some(0.7)];
    assert_eq!(p.leg_speed(0), 1.5);
    assert_eq!(p.leg_speed(1), 1.5);
    assert_eq!(p.leg_speed(2), 0.7);
    assert_eq!(p.return_speed(), 1.5);
    assert_eq!(p.patrol_speed(), 0.7);
}

/// 导航载荷严格按协议 §2.5.1.4：`kind=2` + 有序 `goals` + `map_type/goal_type` 一致。
#[test]
fn navigation_payload_matches_protocol() {
    let mut p = plan("往返");
    p.map_path = "/ota/alg_data/map/history_map/M".to_string();
    p.road_network = true;
    // 服务端可能透传 0（SDK 的 kGrid）：导航协议只认 1/3，必须归一化
    p.map_type = 0;
    let points = p.waypoints.clone();
    let data = navigation_task_payload(&p, &points, false, p.default_speed());

    assert_eq!(data["kind"], TaskKind::Navigation.code());
    assert_eq!(data["record"], false);
    let params = &data["params"];
    assert_eq!(params["map_path"], "/ota/alg_data/map/history_map/M");
    assert_eq!(params["need_locate"], false);
    assert_eq!(params["map_type"], 1, "0 要归一化成 2D 栅格的 1");
    assert_eq!(params["goal_type"], 1, "goal_type 必须与 map_type 一致");
    assert_eq!(params["goals"].as_array().map(Vec::len), Some(3));
    assert_eq!(params["goals"][1]["position"]["x"], 1.0);
    assert!(
        params.get("fence_path").is_none(),
        "没配置围栏就不能带 fence_path（空串会被固件当成非法路径）"
    );

    // 路网地图 → 3/3；有围栏才带 fence_path
    p.map_type = 3;
    p.fence_path = Some("/ota/alg_data/map/fence.geojson".to_string());
    let data = navigation_task_payload(&p, &points, true, p.default_speed());
    assert_eq!(data["params"]["map_type"], 3);
    assert_eq!(data["params"]["goal_type"], 3);
    assert_eq!(data["params"]["need_locate"], true);
    assert_eq!(
        data["params"]["fence_path"],
        "/ota/alg_data/map/fence.geojson"
    );
}

/// 导航模式真跑一遍（假本体）：按段下发 `5000 kind=2`、不写本体路径、进度按整条路线算。
#[tokio::test]
async fn navigation_mode_runs_one_task_per_segment() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;

    // 把业务任务上下文接上：导航模式按段写段起点 / 最后一段标记
    let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
        Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
            task_code: "TK-1".to_string(),
            ..Default::default()
        })));
    runner.set_active(active.clone()).await;

    let mut p = plan("往返");
    p.end_task = "原地".to_string();
    // P2 停留 1s → 第一段停在 P2，第二段跑 P3
    p.waypoints[1].dwell = 1;
    runner.prepare(p).await;
    let out = runner.run().await.expect("导航模式应该能跑完");

    assert!(out.success, "导航模式应该成功: {}", out.message);
    assert_eq!(out.completed_points, 3);
    let log = events.lock().await.clone();
    assert_eq!(
        log.iter().filter(|event| *event == "5000:2").count(),
        2,
        "P2 有停留 → 切成两段导航任务：{log:?}"
    );
    assert!(
        !log.iter().any(|event| event == "4024" || event == "4028"),
        "导航模式不需要写本体 nav_paths：{log:?}"
    );

    let guard = active.lock().await;
    let task = guard.as_ref().expect("业务上下文还在");
    assert!(task.nav_mode);
    assert_eq!(task.nav_total, 3);
    assert_eq!(task.nav_offset, 2, "最后一段从 P3（下标 2）开始");
    assert!(
        !task.nav_final_segment,
        "路线段的终态不是业务终态（段尾还要停住做作业）"
    );
    assert!(!task.nav_return_trip);
}

/// 假本体记下的最后一条 `5000` 目标点数组（`goals:<json>`，见 `mock_body`）
fn last_goals(log: &[String]) -> Vec<serde_json::Value> {
    let raw = log
        .iter()
        .rev()
        .find_map(|event| event.strip_prefix("goals:"))
        .expect("假本体没收到带 goals 的 5000");
    serde_json::from_str(raw).expect("goals 不是合法 JSON")
}

/// 导航模式的「返回起点」：最后一段路线**不算**业务终态（active 留着），
/// 返程另发一段单目标导航，并打上 `nav_return_trip`（不重跑起点作业）。
#[tokio::test]
async fn navigation_mode_returns_to_start_as_a_separate_segment() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
        Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
            task_code: "TK-1".to_string(),
            ..Default::default()
        })));
    runner.set_active(active.clone()).await;

    let mut p = plan("往返");
    p.end_task = "返回起点".to_string();
    runner.prepare(p).await;
    let out = runner.run().await.expect("导航模式应该能跑完");
    assert!(out.success, "导航模式应该成功: {}", out.message);
    assert_eq!(out.completed_points, 3);

    let log = events.lock().await.clone();
    assert_eq!(
        log.iter().filter(|event| *event == "5000:2").count(),
        2,
        "整条路线一段 + 返程一段：{log:?}"
    );
    assert!(
        !log.iter().any(|event| *event == "5014"),
        "返回起点不该走 5014（那是返充）：{log:?}"
    );

    let guard = active.lock().await;
    let task = guard
        .as_ref()
        .expect("返程结束前 active 不能被业务终态清掉");
    assert!(task.nav_return_trip, "返程段不能重跑起点航点的作业");
    assert!(task.nav_final_segment);
    assert_eq!(task.nav_offset, 2, "返程期间进度保持在最后一个航点");
    drop(guard);

    // 没装状态源（拿不到起步位姿）→ 退回路线 P1，而不是地图原点
    let goals = last_goals(&log);
    assert_eq!(goals.len(), 1, "返程只有目标一个点：{goals:?}");
    let x = goals[0]["position"]["x"].as_f64().unwrap();
    let y = goals[0]["position"]["y"].as_f64().unwrap();
    assert!(
        (x - 0.0).abs() < 1e-6 && (y - 0.0).abs() < 1e-6,
        "没有起步位姿就退回路线 P1（A 在 0,0），不能跑回地图原点以外的其它点：{goals:?}"
    );
}

/// 返程段也是 `5000 kind=2` 导航段：发之前必须和正段一样先对齐控制权。
///
/// 2026-12-14 `TK-1208-34` 现场：P3 到点后本体把控制权交回 APP（`ctrl_source` 3 → 1、
/// `mode=remote`），客户端直接发「返回起步点」5000 —— 本体受理了但 nav2 的 `cmd_vel`
/// 全被丢掉，狗原地停了 60s，直到起步看门狗补 `1204 + 1302 cmd=62 + 5004/5006` 才走；
/// 那对暂停/恢复让平台进度里冒出一条「任务已暂停」（100%）。返程段漏了
/// `ensure_segment_control`，回归这里（正段一直有，见 `run_navigation` 的段循环）。
#[tokio::test]
async fn navigation_return_trip_aligns_control_before_the_5000() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    // 段与段之间本体会把控制权交回 APP（现场 10:12:34 的 3 → 1、mode=remote）：
    // 1204 拿回 owner 也不会把 1315 的 ctrl_source 拉回 3，所以必须再补 1302 cmd=62。
    runner.set_state(robot_state_with(1, 0.0).await).await;

    let mut p = plan("往返");
    p.end_task = "返回起点".to_string();
    runner.prepare(p).await;
    let out = runner.run().await.expect("导航模式应该能跑完");
    assert!(out.success, "导航模式应该成功: {}", out.message);

    let log = events.lock().await.clone();
    let creates: Vec<usize> = log
        .iter()
        .enumerate()
        .filter_map(|(index, event)| (event == "5000:2").then_some(index))
        .collect();
    assert_eq!(creates.len(), 2, "正段一段 + 返程一段：{log:?}");
    let (first, ret) = (creates[0], creates[1]);
    for frame in ["1204", "1302:62"] {
        let at = (first + 1..ret)
            .rev()
            .find(|index| log[*index] == frame)
            .unwrap_or_else(|| {
                panic!("返程 5000 之前必须补 {frame}（控制权不在本体任务里）：{log:?}")
            });
        assert!(
            at < ret,
            "顺序：{frame} 要在返程 5000 之前，否则底盘不会开动：{log:?}"
        );
    }
}

/// 导航模式「返回起点」的目标是**本体起步时站的那个点**（与巡检 `capture_origin_pose`
/// 同一口径），不是路线 P1：现场狗经常停在 P1 之外的停车位 / 建图原点 / 断点继续的位置。
#[tokio::test]
async fn navigation_return_trip_targets_the_departure_pose() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
        Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
            task_code: "TK-1".to_string(),
            ..Default::default()
        })));
    runner.set_active(active.clone()).await;

    // 起步位姿：狗停在 (7.5, -2.5)，朝 45°（与路线 P1「A」在 0,0 差很远）
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        // `1401` 只在定位就绪（`loc_status == 100`）时记账（载图 / 重定位期间的是 (0,0) 旧值）
        guard.on_status_snapshot(true, "boot-1", 100, None);
        guard.apply_pose(&json!({
            "pose": {
                "position": { "x": 7.5, "y": -2.5, "z": 0.0 },
                "orientation": { "x": 0.0, "y": 0.0, "z": 0.38268343, "w": 0.92387953 }
            }
        }));
    }
    runner.set_state(state).await;

    let mut p = plan("往返");
    p.end_task = "返回起点".to_string();
    runner.prepare(p).await;
    let out = runner.run().await.expect("导航模式应该能跑完");
    assert!(out.success, "导航模式应该成功: {}", out.message);

    let log = events.lock().await.clone();
    assert_eq!(
        log.iter().filter(|event| *event == "5000:2").count(),
        2,
        "整条路线一段 + 返程一段：{log:?}"
    );
    let goals = last_goals(&log);
    assert_eq!(goals.len(), 1, "返程只有目标一个点：{goals:?}");
    let position = &goals[0]["position"];
    assert!(
        (position["x"].as_f64().unwrap() - 7.5).abs() < 1e-6
            && (position["y"].as_f64().unwrap() + 2.5).abs() < 1e-6,
        "返程要回起步点 (7.5, -2.5)，不是路线 P1 (0,0)：{goals:?}"
    );
    let yaw = Quaternion {
        x: goals[0]["orientation"]["x"].as_f64().unwrap(),
        y: goals[0]["orientation"]["y"].as_f64().unwrap(),
        z: goals[0]["orientation"]["z"].as_f64().unwrap(),
        w: goals[0]["orientation"]["w"].as_f64().unwrap(),
    }
    .yaw();
    assert!(
        (yaw - std::f64::consts::FRAC_PI_4).abs() < 1e-2,
        "返程目标要保留起步时的朝向：{yaw}"
    );
}

/// 断点续跑（自动重派 / 「从断点继续」）：**返回起点仍回整条任务最初起步的位置**。
///
/// 现场 2026-12：任务在 P4 失败（配了「跳过继续」），平台 20s 后带 `startIndex` 重派；
/// 新一轮 runner 起步时站的位姿就是 P4 附近（异常点），拿它当「返回起点」的目标，
/// 跑完整条路线后狗回到了**异常点**，而不是任务一开始出发的停车位。
#[tokio::test]
async fn a_resumed_run_returns_to_the_original_start_not_the_abnormal_point() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;

    let mut p = plan("往返");
    p.task_code = "TK-RESUME-ORIGIN".to_string();
    p.end_task = "返回起点".to_string();
    // 整条任务最初起步在 (30, 40)：首轮已落盘，重派这一轮要沿用它
    let original = Pose::new(30.0, 40.0, 0.0);
    crate::task::start_pose::remember(&p.task_code, &p.robot_map_dir(), original);
    // 断点续跑：从 P2 开始（P1 已被跳过 / 异常）
    p.start_index = 1;

    let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
        Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
            task_code: p.task_code.clone(),
            ..Default::default()
        })));
    runner.set_active(active).await;

    // 狗此刻站在异常点 (7.5, -2.5)：**不能**拿它当返程目标
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        guard.on_status_snapshot(true, "boot-1", 100, None);
        guard.apply_pose(&json!({
            "pose": {
                "position": { "x": 7.5, "y": -2.5, "z": 0.0 },
                "orientation": { "x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0 }
            }
        }));
    }
    runner.set_state(state).await;

    runner.prepare(p).await;
    let out = runner.run().await.expect("断点续跑的导航模式应该能跑完");
    assert!(out.success, "导航模式应该成功: {}", out.message);

    let log = events.lock().await.clone();
    let goals = last_goals(&log);
    assert_eq!(goals.len(), 1, "返程只有目标一个点：{goals:?}");
    let position = &goals[0]["position"];
    assert!(
        (position["x"].as_f64().unwrap() - 30.0).abs() < 1e-6
            && (position["y"].as_f64().unwrap() - 40.0).abs() < 1e-6,
        "返程要回整条任务最初起步的 (30, 40)，不是异常点 (7.5, -2.5)，也不是路线 P1 (0, 0)：{goals:?}"
    );
}

/// 「返回起点」目标点的选取：起步位姿优先；拿不到 / 与 P1 重合时用路线 P1。
#[test]
fn return_start_goal_prefers_the_departure_pose() {
    let first = point("A", 0.0);
    let departure = Pose::new(12.0, -3.0, 0.5);

    let goal = return_start_goal(&first, Some(departure));
    assert_eq!(goal.name, "起步点");
    assert!((goal.x - 12.0).abs() < 1e-9 && (goal.y + 3.0).abs() < 1e-9);
    assert!((goal.pose().yaw() - 0.5).abs() < 1e-9, "朝向也要带上");
    assert_eq!(goal.dwell, 0, "返程到点不做作业");
    assert!(goal.actions.is_empty(), "返程不能重跑起点航点的作业");

    // 没有起步位姿 → 路线 P1（绝不是地图原点 / 其它点）
    assert_eq!(return_start_goal(&first, None).name, "A");

    // 狗就是从 P1 起步（≤ 0.2 m）→ 仍用路线 P1，日志里不会冒出「起步点」
    let same = Pose::new(0.1, 0.0, 0.0);
    assert_eq!(return_start_goal(&first, Some(same)).name, "A");
}

/// 「本体没驱动底盘」这条结论要能被段循环识别出来（它决定要不要重启算法服务）。
/// 触发重启却认不出文案 = 强制手段永远不生效，所以这条文案与识别用同一个词。
#[test]
fn no_drive_failure_is_recognisable_from_the_message() {
    let message = nav_stall_message(
        1,
        Duration::from_secs(180),
        "running",
        "navigation.navigating",
        Some(19.1),
        Some(1),
        Some("remote"),
    );
    assert!(message.contains("没驱动底盘"), "{message}");
    assert!(is_no_drive_failure(&message), "{message}");
    assert!(message.contains("ctrl_source=1"), "{message}");
    // 「跑得慢」类的超时不算：那是另一条结论，不该触发重启本体
    let timeout = nav_timeout_message(3, Duration::from_secs(540));
    assert!(!is_no_drive_failure(&timeout), "{timeout}");
}

/// 强制恢复默认开、但没配 ssh 时 `can_restart_body()` 必须为假：
/// 现场没配 `[body] ssh_password` 的时候不能去 ssh 一顿乱试。
#[tokio::test]
async fn recovery_without_a_restart_job_never_restarts_the_body() {
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    assert!(!runner.can_restart_body().await, "默认没有重启任务");

    let mut recovery = Recovery::default();
    assert!(recovery.force_control, "强制拿控制权默认开");
    recovery.force_control = false;
    runner.set_recovery(recovery).await;
    assert!(!runner.can_restart_body().await);
}

/// 强制恢复阶梯的决策：只有「底盘没被驱动 + 还没重启过 + 配了 ssh」才重启本体。
/// 别的失败（跑得慢、定位失效、取消、断链）一条都不能去动狗。
#[test]
fn only_a_no_drive_failure_restarts_the_body_once() {
    let stalled = nav_stall_message(
        1,
        Duration::from_secs(180),
        "running",
        "navigation.navigating",
        Some(19.1),
        Some(1),
        Some("remote"),
    );
    assert!(should_restart_body(&stalled, false, true));
    assert!(
        !should_restart_body(&stalled, true, true),
        "一条任务只重启一次，第二次仍不动就报结论"
    );
    assert!(
        !should_restart_body(&stalled, false, false),
        "没配 ssh / 关掉开关时不能去重启"
    );
    assert!(!should_restart_body("任务已取消", false, true));
    assert!(!should_restart_body(BODY_LINK_LOST, false, true));
    assert!(!should_restart_body("定位失效：not converged", false, true));
}

/// 段首 `1204` 回了 1205，但 1315 的 `ctrl_source` 仍是 1（控制权没真回到本体任务）：
/// 必须当场补 `1302 cmd=62`，不能等 60s 起步看门狗。
///
/// 2026-12-09 `TK-1209-36` P16 → P17 现场：停留 10s 之后又原地等了 60s 才走，
/// 用户看到的是「设置 10s、实际停了 30 多秒」。根因就是这里只发了 `1204`。
#[tokio::test]
async fn a_segment_control_that_did_not_take_is_retried_with_the_navigation_mode() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    // 1315 说控制权还在 APP / 平板手里（现场 `TK-1209-36` 段首都报这个）
    runner.set_state(robot_state_with(1, 12.4).await).await;

    runner.ensure_segment_control().await;

    // `send()` 是异步的：给假本体一点时间把 `1302` 读进来（生产里也是同一套 fire-and-forget）
    for _ in 0..50 {
        if events.lock().await.iter().any(|event| event == "1302:62") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let log = events.lock().await.clone();
    let take = log
        .iter()
        .position(|event| event == "1204")
        .unwrap_or_else(|| panic!("段首必须先把控制权拿回来（1204）：{log:?}"));
    let mode = log
        .iter()
        .position(|event| event == "1302:62")
        .unwrap_or_else(|| panic!("1204 没把 ctrl_source 拉回 3，必须补 1302 cmd=62：{log:?}"));
    assert!(take < mode, "顺序必须是先 1204、再补 1302：{log:?}");
}

/// 段首 `1204` 已经生效（`ctrl_source=3`）：不许再补 `1302`。
///
/// 有些固件切模式会重置已收敛的定位；能不动就不动。
#[tokio::test]
async fn a_segment_control_that_took_is_not_switched_again() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_state(robot_state_with(3, 12.4).await).await;

    let started = std::time::Instant::now();
    runner.ensure_segment_control().await;
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "控制权本来就在本体任务里时不该白等确认窗口：{:?}",
        started.elapsed()
    );

    let log = events.lock().await.clone();
    assert!(
        !log.iter().any(|event| event == "1302:62"),
        "1204 已经生效时不该再切模式（会重置定位）：{log:?}"
    );
}

/// 暂停态的残留任务只能靠「暂停 → 取消 / 恢复 → 取消」收掉（按 5009 上报的任务号）。
///
/// 现场背景：厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录凭据，
/// `robot-launch restart dog_task` 那条兜底路用不了了；而暂停态的任务对 `5002`
/// **只回回执、不动手**（2026-12-08 `TK-1208-34`：那条任务挂了 8 分钟，每次下发都被拒成
/// 「本体正在执行上一轮任务」）。所以清理必须带阶梯，并且以「本体回到 idle」为准。
#[tokio::test]
async fn a_paused_residual_task_is_cleared_by_pause_then_cancel() {
    let (host, events) = crate::body::mock_body::start_ignore_cancel_while_paused(
        0,
        Duration::from_secs(30),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));

    let created = client
        .call(
            T_TASK_CREATE,
            json!({ "kind": 2, "name": "残留任务", "params": { "goals": [ { "x": 1.0, "y": 0.0 } ] } }),
        )
        .await
        .expect("建任务失败");
    let task_id = created["task_id"]
        .as_str()
        .expect("5001 要回 task_id")
        .to_string();
    client
        .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
        .await
        .expect("暂停失败");
    // 5009 是 500ms 一拍：等两拍，让 `lifecycle=paused` 真的推出来
    tokio::time::sleep(Duration::from_millis(1200)).await;

    assert!(
        super::cancel::clear_body_task(&client, &task_id, Duration::from_secs(2)).await,
        "暂停态的任务应该能被「暂停 → 取消 / 恢复 → 取消」清掉"
    );

    let log = events.lock().await.clone();
    assert!(
        log.iter().filter(|event| event.starts_with("5002")).count() >= 2,
        "暂停态的第一条 5002 会被吞掉，必须再发一次：{log:?}"
    );
    assert!(
        log.iter().any(|event| event == "5004"),
        "要补 5004 让它显式进入 paused：{log:?}"
    );
    assert!(
        log.iter().any(|event| event == "5006"),
        "还不走就要补 5006 把状态机重新驱动一下：{log:?}"
    );
}

/// 取消 / 清理残留任务前**必须先拿回 RoamerX 控制权**：网关对非 owner 的
/// `5002` / `5004` / `5006` 是**静默丢弃、不回 `5003`**，客户端只能看到超时。
///
/// 现场 2026-12-10 `TK-1210-37`：16:23 暂停（当时平台是 owner）→ 16:28:23 官方 App
/// 抢走控制权 → 之后 19 条补发的 `5002` 全被 `.234` gateway 丢弃，那条任务一直占着
/// 导航能力，平台每次下发都被拒成「本体正在执行上一轮任务」。
#[tokio::test]
async fn clearing_a_residual_task_takes_control_back_first() {
    let (host, events) = crate::body::mock_body::start_control_hijacked_after_pause(
        0,
        Duration::from_secs(30),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));

    // 我们本来是 owner：建任务 → 暂停（随后假本体把控制权丢给 client_id=9）
    client.ensure_control().await.expect("先拿控制权");
    let created = client
        .call(
            T_TASK_CREATE,
            json!({ "kind": 2, "name": "残留任务", "params": { "goals": [ { "x": 1.0, "y": 0.0 } ] } }),
        )
        .await
        .expect("建任务失败");
    let task_id = created["task_id"]
        .as_str()
        .expect("5001 要回 task_id")
        .to_string();
    client
        .call(T_TASK_PAUSE, json!({ "task_id": task_id }))
        .await
        .expect("暂停失败");
    // 5009 是 500ms 一拍：等两拍，让 `lifecycle=paused` 真的推出来
    tokio::time::sleep(Duration::from_millis(1200)).await;

    assert!(
        super::cancel::clear_body_task(&client, &task_id, Duration::from_secs(2)).await,
        "控制权被抢走后，先 1204 再 5002 应该能把暂停任务收掉"
    );

    let log = events.lock().await.clone();
    assert!(
        !log.iter().any(|event| event.starts_with("dropped:")),
        "取消前必须先把控制权拿回来，否则 5002/5004/5006 会被网关丢弃：{log:?}"
    );
    let last_take = log.iter().rposition(|event| event == "1204");
    let last_cancel = log.iter().rposition(|event| event.starts_with("5002"));
    assert!(
        last_take.is_some() && last_take < last_cancel,
        "1204 必须排在最后一条 5002 之前：{log:?}"
    );
}

/// 后台补取消**不抢人手里的控制权**：owner 是别的客户端时只把原因写进日志、不发 `5002`。
///
/// 无人值守的 60s 节拍一旦发 `1204`，就会把现场正拿着 App 开狗的人踢出去（狗当场停住）。
/// 真正要取消的两条路径（派单门禁 / 人工点「开始执行」）会先拿回控制权再清理。
#[tokio::test]
async fn background_cancel_retry_does_not_steal_control_from_a_human() {
    let (host, events) = crate::body::mock_body::start_control_owned_by_other(
        0,
        Duration::from_secs(30),
        vec![],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    // 等假本体那条「当前 owner 是 client_id=9」的 1205 广播（建链 500ms 后才发）
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        client.external_control_owner().await,
        Some(9),
        "握手后应该知道控制权在别人手里"
    );

    let sent = super::cancel::flush_cancels(
        &client,
        vec!["残留任务".to_string()],
        Duration::from_secs(1),
        "定时重试补发",
    )
    .await;
    assert_eq!(sent, 0, "控制权在别人手里时不该发 5002（会被网关丢弃）");

    let log = events.lock().await.clone();
    assert!(
        !log.iter().any(|event| event == "1204"),
        "后台补发不该从人手里抢控制权：{log:?}"
    );
    assert!(
        !log.iter().any(|event| event.starts_with("5002")),
        "已知会被网关丢弃，就不该白发 5002：{log:?}"
    );
}

/// 本体上已经没有这条任务（`13896`）：直接算清完，不再走阶梯。
#[tokio::test]
async fn clearing_a_task_the_body_never_had_is_a_no_op() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));

    assert!(
        // 5009 是 500ms 一拍：等够一拍才看得到「本体已 idle」
        super::cancel::clear_body_task(&client, "no-such-task", Duration::from_secs(2)).await,
        "本体上没有这条任务 = 已经清完"
    );
    let log = events.lock().await.clone();
    assert!(
        !log.iter().any(|event| event == "5004" || event == "5006"),
        "已经不在了就不该再走阶梯：{log:?}"
    );
}

/// 测试用本体状态：1315 刚推过一帧**可信**的低电读数（`battery_min` = 双电池较低那节）。
async fn robot_state_with_battery(
    percent: i64,
) -> crate::task::state::Shared<crate::task::state::RobotState> {
    let state = robot_state();
    {
        let mut guard = state.lock().await;
        guard.body_status_at = Some(std::time::Instant::now());
        guard.battery = percent;
        guard.battery_min = percent;
        guard.battery_known = true;
        guard.battery_at = Some(std::time::Instant::now());
        guard.charging = false;
    }
    state
}

/// 执行中低电守卫：只认**可信**读数、要持续够久，充电 / 暂停 / 阈值 0 都不动手。
///
/// 下发前那道低电守卫（`run_navigation` / `run_patrol` 的开头）只判一次；跑起来以后
/// 导航形态的载荷里**没有** `min_recharge_battery`，本体只会按它自己的配置走 ——
/// 现场就是「电量 20% 了还在跑，跑到自己趴下」。所以补这条执行期守卫。
#[tokio::test]
async fn low_battery_abort_needs_fresh_sustained_readings() {
    let host = crate::body::mock_body::start(0, Duration::from_millis(100), vec![], true)
        .await
        .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_patrol_options("平台", 25.0).await;
    runner
        .set_low_battery_grace(Duration::from_millis(100))
        .await;

    // 没装状态源 = 不知道电量：不判（宁可晚一点，也不要拿未知读数掐任务）
    assert!(!runner.low_battery_abort().await);

    runner.set_state(robot_state_with_battery(8).await).await;
    // 阈值 0 = 关掉守卫（与下发前那道同一口径）
    runner.set_patrol_options("平台", 0.0).await;
    assert!(
        !runner.low_battery_abort().await,
        "min_recharge_battery = 0 时不许中断"
    );
    runner.set_patrol_options("平台", 25.0).await;

    // 充电中不判：那时电量本来就低，而且狗没在跑
    {
        let state = robot_state_with_battery(8).await;
        state.lock().await.charging = true;
        runner.set_state(state).await;
    }
    assert!(!runner.low_battery_abort().await, "充电中不许中断任务");

    runner.set_state(robot_state_with_battery(8).await).await;
    // 暂停中不判：操作员明确要求「别动」，别替他决定返航
    runner.control(Control::Pause).await.expect("暂停只置标记");
    assert!(!runner.low_battery_abort().await, "暂停中不许中断任务");
    runner.control(Control::Resume).await.ok();

    // 第一帧只记账，持续够久才动手（挡双电池切换那类瞬时抖动）
    assert!(!runner.low_battery_abort().await, "第一帧不许立刻动手");
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(runner.low_battery_abort().await, "持续低电必须触发");
    assert!(
        runner.low_battery_abort().await,
        "触发之后一直为真（只置位一次，不反复打日志）"
    );

    let note = runner.low_battery_note().await;
    assert!(
        note.contains(LOW_BATTERY_ABORT_MARKER) && note.contains("8%") && note.contains("25%"),
        "结论要带「低电中断」+ 实测电量 + 阈值: {note}"
    );
    assert!(
        !crate::zhpro::route::is_localization_failure(&note),
        "低电结论不能被当成定位失效（平台会按定位预算自动重派，狗合上电又被派出去）: {note}"
    );
    assert!(
        note.contains("低电"),
        "平台 `is_untouchable_failure` 认「低电」这个词：命中才不会套航点异常策略 / 自动重派: {note}"
    );
}

/// 执行中低电：停掉当前任务并返航，结论带「低电中断」。
///
/// 三条一起回归（原来只判下发前那一次，所以三段里只有第一段开头会看电量）：
/// 1. 本体的导航任务要**停掉**（`5002`），不是让它继续跑到趴下；
/// 2. 停掉之后还要**再发一段**单目标导航回起步点（`5000 kind=2`）——这就是「返航」；
/// 3. 返航段**静默**发（`mark_returning_quietly`）：只报「正在回起步点」，不绑本体任务号、
///    不改 `nav_offset`。返程帧的 `waypointIndex` 是最后一个航点，一旦被 5009 pump 采纳，
///    平台会把 `tasks.last_waypoint_index` 推到末尾、`resume_index` 变 NULL，
///    「补完电从断点继续」就再也点不动了。
#[tokio::test]
async fn low_battery_mid_task_stops_the_body_and_returns_to_start() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_patrol_options("平台", 25.0).await;
    runner
        .set_low_battery_grace(Duration::from_millis(10))
        .await;
    runner.set_state(robot_state_with_battery(9).await).await;

    let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
        Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
            task_code: "TK-1".to_string(),
            ..Default::default()
        })));
    runner.set_active(active.clone()).await;

    let mut p = plan("往返");
    p.end_task = "返回起点".to_string();
    runner.prepare(p).await;

    let out = tokio::time::timeout(Duration::from_secs(30), runner.run())
        .await
        .expect("低电中断不能挂死")
        .expect("低电中断是正常收尾（异常结论），不是报错");
    assert!(!out.success, "低电中断的任务不能算成功: {out:?}");
    assert!(
        out.message.contains(LOW_BATTERY_ABORT_MARKER),
        "结论必须带「低电中断」: {}",
        out.message
    );
    assert!(
        out.message.contains("返航"),
        "要说清已经返航，而不是只留一句「异常」: {}",
        out.message
    );
    assert!(
        !crate::zhpro::route::is_localization_failure(&out.message),
        "文案里不许出现定位类词: {}",
        out.message
    );

    let log = events.lock().await.clone();
    let create = log
        .iter()
        .position(|event| event == "5000:2")
        .unwrap_or_else(|| panic!("任务本身要先发下去：{log:?}"));
    let cancel = log
        .iter()
        .position(|event| event.starts_with("5002"))
        .unwrap_or_else(|| panic!("低电必须把本体上的任务停掉（5002）：{log:?}"));
    assert!(cancel > create, "先下发、后停掉：{log:?}");
    assert!(
        log.iter().skip(cancel + 1).any(|event| event == "5000:2"),
        "停掉之后还要再发一段回起步点的导航任务（返航）：{log:?}"
    );
    // 返航的目标是起步点（没装状态源 → 退回路线 P1「A」在 0,0），只有这一个目标
    let goals = last_goals(&log);
    assert_eq!(goals.len(), 1, "返航段只有一个目标：{goals:?}");
    assert!(
        goals[0]["position"]["x"].as_f64().unwrap().abs() < 1e-6,
        "返航要去起步点 / 路线 P1，不是别的点：{goals:?}"
    );

    let guard = active.lock().await;
    let task = guard.as_ref().expect("active 上下文还在");
    assert!(
        task.nav_return_trip,
        "平台要看到「正在回起步点」（点级 AI 窗口也跟着收掉）"
    );
    assert_eq!(
        task.nav_offset, 0,
        "返航段不许把段起点改成最后一个航点：平台会把「都到过了」记成断点，\
         `resume_index` 变 NULL，「补完电从断点继续」就点不动了"
    );
    assert!(
        task.nav_task_id.is_none(),
        "返航段的本体任务号不许绑进业务上下文（返程帧会把 waypointIndex 推到末尾）"
    );
}

/// 低电中断时**还没到第一个航点**：断点 / 进度都不能被「静默返航段」的到点记账带偏。
///
/// 现场 2026-12-15 `TK-1209-36`：刚起步前往 P1（还没到）就低电中断，狗静默返航回
/// 起步点；时间线却写成「进度 37/38（99%）· 中断于第 38 个航点」，平台还给出
/// 「从 P38 继续」（等于把前 37 个没跑的航点全跳过）。根因是返航段复用了
/// `create_navigation_task`，把「回到起步点」当成到达了最后一个航点
/// （`absolute_start = total - 1`），既推进了 `completed` 又写了 `failed_index`。
#[tokio::test]
async fn low_battery_before_the_first_waypoint_keeps_the_break_at_p1() {
    // 每个目标 400ms：低电（10ms 宽限）一定在到达第一个航点之前触发
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(400), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_patrol_options("平台", 25.0).await;
    runner
        .set_low_battery_grace(Duration::from_millis(10))
        .await;
    runner.set_state(robot_state_with_battery(9).await).await;

    let active: crate::task::state::Shared<Option<crate::task::state::ActiveTask>> =
        Arc::new(Mutex::new(Some(crate::task::state::ActiveTask {
            task_code: "TK-1".to_string(),
            ..Default::default()
        })));
    runner.set_active(active.clone()).await;

    let mut p = plan("往返");
    p.end_task = "返回起点".to_string();
    runner.prepare(p).await;

    let out = tokio::time::timeout(Duration::from_secs(30), runner.run())
        .await
        .expect("低电中断不能挂死")
        .expect("低电中断是正常收尾（异常结论），不是报错");
    assert!(!out.success && out.message.contains(LOW_BATTERY_ABORT_MARKER));
    assert_eq!(
        out.completed_points, 0,
        "一个航点都没到，静默返航回起步点不能把进度算成完成: {out:?}"
    );
    assert_eq!(
        runner.failed_index().await,
        Some(0),
        "断点必须是第一个航点（P1，0 基下标 0），不能是返航目标（最后一个航点）"
    );
    // 返航段确实发出去了（两段 5000：正段 + 静默返航段）
    let log = events.lock().await.clone();
    assert_eq!(
        log.iter().filter(|event| *event == "5000:2").count(),
        2,
        "正段 + 返航段各一条 5000:2：{log:?}"
    );
}

/// 计划配置「返回充电点」时，低电中断走 `5014`（召回充电）而不是发返程导航段。
#[tokio::test]
async fn low_battery_with_return_to_charge_sends_the_recall_command() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_patrol_options("平台", 25.0).await;
    runner
        .set_low_battery_grace(Duration::from_millis(10))
        .await;
    runner.set_state(robot_state_with_battery(9).await).await;

    let mut p = plan("往返");
    p.end_task = "返回充电".to_string();
    runner.prepare(p).await;

    let out = tokio::time::timeout(Duration::from_secs(30), runner.run())
        .await
        .expect("低电中断不能挂死")
        .expect("低电中断是正常收尾");
    assert!(!out.success, "{out:?}");
    assert!(
        out.message.contains("返回充电点"),
        "计划配了返充就该走返充: {}",
        out.message
    );

    let log = events.lock().await.clone();
    assert!(
        log.iter().any(|event| event == "5014"),
        "返回充电点要走 5014（召回充电）：{log:?}"
    );
    assert_eq!(
        log.iter().filter(|event| *event == "5000:2").count(),
        1,
        "走返充就不该再发一段回起点的导航任务：{log:?}"
    );
}

/// 到点停留期溜车 → 下发 `1302 cmd=13` 锁定驻车；停留结束用 `1302 cmd=10` 站立解锁。
///
/// 2026-12-17 `TK-1217-40`：到点停在坡上做作业期间往下滑了约 2 m。锁定的现场实测
/// （2026-12-23 `.236`）：`cmd=13` → 1315 `motion_status=locked`（不是急停，`estop.software`
/// 不变）；解锁发 `cmd=10` 站立 → `stand_up` → `walk`。
#[tokio::test]
async fn slipping_during_the_point_hold_locks_and_unlocks_by_standing() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let state = robot_state_with(3, 12.4).await;

    // 喂 1315：停留期溜车（speed 非零 + 里程在涨），一旦锁定就不滑了（现实里锁住就停）；
    // 收到站立解锁后 `motion_status` 回到 `stand_up`。
    let feeder = {
        let state = state.clone();
        let events = events.clone();
        tokio::spawn(async move {
            let mut mile = 12.4_f64;
            loop {
                tokio::time::sleep(Duration::from_millis(150)).await;
                let log = events.lock().await.clone();
                let locked = log.iter().any(|event| event == "1302:13");
                let unlocked = log
                    .iter()
                    .rev()
                    .position(|event| event == "1302:10")
                    .is_some_and(|unlock| {
                        log.iter()
                            .rev()
                            .position(|e| e == "1302:13")
                            .is_none_or(|lock| unlock < lock)
                    });
                let motion = if unlocked {
                    "stand_up"
                } else if locked {
                    "locked"
                } else {
                    "walk"
                };
                if !locked {
                    mile += 0.1;
                }
                let speed = if locked {
                    json!({ "x": 0.0, "y": 0.0, "yaw": 0.0 })
                } else {
                    json!({ "x": 0.25, "y": 0.0, "yaw": 0.0 })
                };
                state.lock().await.apply_robot_status(&json!({
                    "speed": speed,
                    "mile_data": mile,
                    "motion_status": motion,
                }));
            }
        })
    };

    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(state).await;
    let mut route = plan("原地");
    route.end_task = "原地".to_string();
    route.waypoints = vec![point("P1", 0.0)];
    route.waypoints[0].dwell = 2;
    runner.prepare(route).await;

    let out = tokio::time::timeout(Duration::from_secs(30), runner.run())
        .await
        .expect("溜车驻车不能挂死")
        .expect("run 应返回执行结果");
    feeder.abort();
    assert!(
        out.success,
        "锁定 + 站立解锁后任务应正常收尾: {}",
        out.message
    );

    let log = events.lock().await.clone();
    let lock_at = log
        .iter()
        .position(|event| event == "1302:13")
        .unwrap_or_else(|| panic!("停留期溜车应下发 1302 cmd=13 锁定: {log:?}"));
    let unlock_at = log
        .iter()
        .rposition(|event| event == "1302:10")
        .unwrap_or_else(|| panic!("停留结束应下发 1302 cmd=10 站立解锁: {log:?}"));
    assert!(lock_at < unlock_at, "先锁定、停留结束再解锁: {log:?}");
    assert!(
        !log.iter().any(|event| event == "1302:62"),
        "溜车驻车不需要切导航模式（切模式会重置已收敛的定位）: {log:?}"
    );
}

/// 锁了之后还在滑（坡太陡 / 固件没锁住）：不能带着不可信的位姿去跑下一段，
/// 断点留在当前点（`failedIndex`），并且**仍然尝试解锁**，别把狗锁在坡上。
#[tokio::test]
async fn slipping_after_lock_fails_the_point_and_still_unlocks() {
    let (host, events) =
        crate::body::mock_body::start_with_log(0, Duration::from_millis(100), vec![], true)
            .await
            .expect("假本体启动失败");
    let client = Arc::new(ZhProClient::connect(&host).await.expect("连接假本体失败"));
    let state = robot_state_with(3, 12.4).await;

    // 一直滑（锁定也不停）：第一次触发锁定后，下一帧就该判「已锁定仍滑动」
    let feeder = {
        let state = state.clone();
        let events = events.clone();
        tokio::spawn(async move {
            let mut mile = 12.4_f64;
            loop {
                tokio::time::sleep(Duration::from_millis(150)).await;
                let locked = events.lock().await.iter().any(|event| event == "1302:13");
                mile += 0.1;
                state.lock().await.apply_robot_status(&json!({
                    "speed": { "x": 0.3, "y": 0.0, "yaw": 0.0 },
                    "mile_data": mile,
                    "motion_status": if locked { "locked" } else { "walk" },
                }));
            }
        })
    };

    let runner = RouteRunner::new(client);
    runner.set_mode(DispatchMode::Navigation).await;
    runner.set_state(state).await;
    let mut route = plan("原地");
    route.end_task = "原地".to_string();
    route.waypoints = vec![point("P1", 0.0), point("P2", 1.0)];
    route.waypoints[1].dwell = 3;
    runner.prepare(route).await;

    let out = tokio::time::timeout(Duration::from_secs(30), runner.run())
        .await
        .expect("溜车失败要及时收尾")
        .expect("run 应返回执行结果");
    feeder.abort();
    assert!(!out.success, "锁了还在滑不能当成功: {out:?}");
    assert!(
        out.message.contains("溜车") && out.message.contains("P2"),
        "结论要说清是哪个点溜车: {}",
        out.message
    );
    assert_eq!(
        runner.failed_index().await,
        Some(1),
        "断点必须留在溜车的那个点（P2，0 基下标 1）"
    );
    let log = events.lock().await.clone();
    assert!(
        log.iter().any(|event| event == "1302:10"),
        "失败路径也要解锁（别把狗锁在坡上）: {log:?}"
    );
}
