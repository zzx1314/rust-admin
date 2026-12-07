//! `mapping` 的单元测试：目录名映射 / 定位状态分类 / 载图载荷 / 重启前后判据。

use super::*;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use std::time::Duration;

#[test]
fn default_map_path_matches_flight_plan() {
    assert_eq!(
        default_map_path("/ota/alg_data/map", "MAP-ZJ-01@v2.1"),
        "/ota/alg_data/map/history_map/MAP-ZJ-01_v2.1"
    );
    // 尾部斜杠不应产生双斜杠
    assert_eq!(
        default_map_path("/ota/alg_data/map/", "A@1"),
        "/ota/alg_data/map/history_map/A_1"
    );
}

#[test]
fn candidate_dir_name_normalizes_dirs_and_paths() {
    // 服务端可能给目录名（source_ref basename）也可能给绝对路径，都要归一成目录名
    assert_eq!(
        candidate_dir_name("2026_11_10_16_15_06").as_deref(),
        Some("2026_11_10_16_15_06")
    );
    assert_eq!(
        candidate_dir_name("/ota/alg_data/map/history_map/2026_11_10_16_15_06/").as_deref(),
        Some("2026_11_10_16_15_06")
    );
    assert_eq!(candidate_dir_name("  "), None);
}

#[test]
fn loc_status_gate_classification() {
    assert!(loc_status_ready(100));
    assert!(!loc_status_ready(121));
    assert!(loc_status_fatal(203));
    assert!(loc_status_fatal(210));
    // 122 定位丢失还有救，不应当终止等待
    assert!(!loc_status_fatal(122));
    assert_eq!(describe_loc_status(122), "定位丢失");
}

/// 刚重启完的定位节点报 `0 Idle` / `1 Standby`：这才是「可以发 4030」的信号
#[test]
fn only_idle_and_standby_count_as_a_restarted_node() {
    assert!(loc_status_idle(0));
    assert!(loc_status_idle(1));
    for status in [100, 120, 121, 122, 203, 210, 255] {
        assert!(
            !loc_status_idle(status),
            "status={status} 不能当「节点刚起来」（否则没载完图就发 4030）"
        );
    }
}

/// 4030 之后收到的第一帧「100」不能当真（现场 2026-12-04 11:37:09）。
///
/// 本体在 4030 受理后还会再推 1~2 帧**上一轮的** `100`（400ms 就有一帧），
/// 真正的载图从 11:37:11 才开始（`100 → 0 → 120`）。认了那帧就是「以为收敛了」：
/// 5000 撞 13897，随后载图重置定位上下文，只能等看门狗再发一次 4030。
#[test]
fn a_stale_ready_frame_right_after_the_load_is_not_convergence() {
    let mut settle = LocateSettle::new(Duration::from_millis(20));
    // 4030 刚发出去，本体还在报上一轮的 100：不算
    assert!(!settle.accept(100), "载图前的旧 100 不能当收敛");
    // 载图过程（0 / 120 / 121）：这时候不能算收敛
    assert!(!settle.accept(120));
    assert!(!settle.accept(121));
    // 载图完之后真的收敛：立刻算数
    assert!(settle.accept(100));
    // 收敛后又抖了一下（122），下一次 100 也是「看过 pending」的，立刻算数
    assert!(!settle.accept(122));
    assert!(settle.accept(100));
}

/// 本体认为同图重载不用重算（状态一直是 100）：连续保持满 `grace` 才算，不白等超时
#[test]
fn a_status_that_never_left_ready_settles_after_the_grace() {
    let mut settle = LocateSettle::new(Duration::from_millis(30));
    assert!(!settle.accept(100), "刚发完 4030 的第一帧不算");
    std::thread::sleep(Duration::from_millis(40));
    assert!(settle.accept(100), "一直 100 时，过了宽限窗口就该放行");
}

/// 自动重定位只在「没收敛」时重试；SLAM 明确失败（203/210）不白等第二轮
#[test]
fn only_non_fatal_locate_errors_are_retried() {
    assert!(!is_fatal_locate_error(
        "等待定位收敛超时（60s），当前状态：定位丢失（status=122）"
    ));
    assert!(!is_fatal_locate_error("推送通道关闭，无法确认定位状态"));
    assert!(is_fatal_locate_error(
        "SLAM 定位失败：定位异常（status=203）"
    ));
    assert!(is_fatal_locate_error(
        "SLAM 定位失败：定位失败（status=210）"
    ));
}

/// 「不指定初始位姿」必须发零四元数，否则本体把自己种在地图原点（返航就回原点）
#[test]
fn load_map_without_pose_sends_zero_quaternion() {
    let data = load_map_payload("/ota/alg_data/map/history_map/2026_11_10_16_15_06", None);
    assert_eq!(data["op"], 1);
    assert_eq!(
        data["map_path"],
        "/ota/alg_data/map/history_map/2026_11_10_16_15_06"
    );
    // 协议 §2.4.1：四元数全零 = 读上一份位姿文件做完整重定位
    assert_eq!(data["initial_pose"]["orientation"]["w"], 0.0);
    assert_eq!(data["initial_pose"]["orientation"]["x"], 0.0);
    assert_eq!(data["initial_pose"]["orientation"]["z"], 0.0);
    assert_eq!(data["initial_pose"]["position"]["x"], 0.0);

    // 平台显式给了初始位姿时原样下发（手工「重新定位」带 pose 的场景）
    let data = load_map_payload("/m", Some(Pose::new(1.5, -2.0, 90_f64.to_radians())));
    assert_eq!(data["initial_pose"]["position"]["x"], 1.5);
    assert_eq!(data["initial_pose"]["position"]["y"], -2.0);
    assert!(data["initial_pose"]["orientation"]["w"].as_f64().unwrap() > 0.0);
}

#[test]
fn map_dir_name_is_safe() {
    assert_eq!(to_map_dir_name("MAP-ZJ-01@v2.1"), "MAP-ZJ-01_v2.1");
    assert_eq!(to_map_dir_name("A/B C"), "A_B_C");
}

#[test]
fn parses_map_list_item() {
    let item = serde_json::json!({
        "path": "/ota/alg_data/map/history_map/2026_06_12_03_10_49",
        "map_route_exist": true,
        "charge_point_exist": false
    });
    let map = RobotMap::from_value(&item).unwrap();
    assert_eq!(map.map_id, "2026_06_12_03_10_49");
    assert!(map.route_exist);
    assert!(!map.charge_point_exist);
}

/// 重启 `dog_task` 之后「定位一直没丢」（`loc=100`）要**立刻**认，不能死等 `0/1`
///
/// 2026-12-04 17:42 `TK-1204-31` 现场：`robot-launch restart dog_task` 在 `.1`，
/// 根本不动 `.234` 的定位节点，`loc` 一直是 100；旧实现只认 `0/1`，必然白等 90s 超时，
/// 还把一次成功的恢复写成「自动重启算法服务也失败」，紧接着平台自动重发又多载一份
/// 地图（6.5~8.8 GB）→ 把算法机顶到 OOM。
#[tokio::test]
async fn a_body_that_stayed_localized_is_ready_right_after_a_restart() {
    let (host, _events) = crate::body::mock_body::start_with_log(
        0,
        Duration::from_millis(100),
        vec!["2026_11_10_16_15_06".to_string()],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
    let started = std::time::Instant::now();
    let status =
        wait_body_ready_after_restart(&client, Duration::from_secs(5), Duration::from_millis(300))
            .await
            .expect("定位还在就该直接返回，不该等到超时");
    assert_eq!(status, 100);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "定位一直没丢时不能白等：{:?}",
        started.elapsed()
    );
}

/// 重启后本体手上真的没图（`loc=0`）→ 也要立刻认，交给调用方去载图
#[tokio::test]
async fn a_body_without_a_map_is_ready_right_after_a_restart() {
    // `mode_switch_resets_loc`：收 `1302 cmd=62` 就把定位清成 0（模拟没载图的新节点）
    let (host, _events) = crate::body::mock_body::start_mode_switch_resets_loc(
        0,
        Duration::from_millis(100),
        vec!["2026_11_10_16_15_06".to_string()],
        true,
    )
    .await
    .expect("假本体启动失败");
    let client = ZhProClient::connect(&host).await.expect("连接假本体失败");
    let _ = crate::zhpro::teleop::enter_navigation_mode(&client).await;
    let status =
        wait_body_ready_after_restart(&client, Duration::from_secs(5), Duration::from_millis(300))
            .await
            .expect("loc=0 也是「起来了」，应直接返回");
    assert!(super::loc_status_idle(status), "应当是 0/1：{status}");
}
