//! 下发前的地图前置校验：业务 `mapId` → 本体目录（4013）、回充点、地图类型（1 / 3）。
//!
//! 三条都不能省：
//! - 业务 `mapId` 不是本体目录名，对不上就不发 5000（本体只会回 13898 missing map.yaml）；
//! - 结束动作是「返航充电」时本体必须有回充点（官方 App 直接置灰返充入口），
//!   否则跑完整条航线才在 5014 收到 `0x3672`；
//! - 地图类型要按本体能力算：服务端说「有路网」但本体这张图没有 `map.geojson`
//!   时只能回退 2D 栅格。

use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MapManager;
use crate::zhpro::mapping::RobotMap;
use crate::zhpro::route::EndTask;
use crate::zhpro::route::FlightPlan;
use robodog_device_client::core::config::Config;
use robodog_device_client::core::config::RoadNetworkMode;
use std::sync::Arc;
use tracing::info;
use tracing::warn;

use super::super::Deps;
use super::super::TaskMeta;

pub(super) async fn prepare(
    deps: &Deps<'_>,
    client: &Arc<ZhProClient>,
    plan: &mut FlightPlan,
    meta: &TaskMeta<'_>,
) -> Result<(), String> {
    let code = meta.code;
    let stage = std::time::Instant::now();
    let manager = MapManager::new(client.clone());
    let robot_map = match manager.resolve(&[&plan.map_path, &plan.map_id]).await {
        Ok(map) => map,
        Err(e) => {
            warn!("任务 {code} 的地图不在本体上，拒绝下发: {e}");
            return Err(e);
        }
    };
    info!(
        "机器人地图就绪: {} 目录={} 路网={} 回充点={}（4013 耗时 {}ms，收到任务后 {}ms）",
        plan.map_id,
        robot_map.map_id,
        robot_map.route_exist,
        robot_map.charge_point_exist,
        stage.elapsed().as_millis(),
        meta.started.elapsed().as_millis()
    );
    if plan.end_task() == EndTask::ReturnToCharge && !robot_map.charge_point_exist {
        // 官方 App 在 charge_point_exist=false 时直接置灰返充入口；
        // 这里提前失败，避免跑完整条航线才在 5014 收到 0x3672。
        warn!("任务 {code} 拒绝下发：地图未设置回充点");
        return Err(
            "该地图未设置回充点（charge_point_exist=false），无法返航充电；\
                    请先在本体设置回充点（4018）或把结束动作改为「原地」"
                .to_string(),
        );
    }
    // 用本体上报的真实目录路径（L2/M1 地图根不同，不能靠平台拼）
    plan.map_path = robot_map.path.clone();
    apply_map_type(deps.config, plan, &robot_map);
    Ok(())
}

/// 对齐官方 cruise_mode：服务端判这张图有路网（mapType=3）且本体地图有 `map.geojson`
/// 时才用路网（map_type=3）；否则一律 2D 栅格（1）。`--road-network on/off` 可强制。
fn apply_map_type(config: &Config, plan: &mut FlightPlan, robot_map: &RobotMap) {
    let target_map_type = config
        .road_network
        .map_type(plan.road_network, robot_map.route_exist);
    info!(
        "地图类型：本体能力 map_type={target_map_type}（导航枚举 1/3）→ {}\
         （road_network 策略={}，这张图有路网={}，本体 map.geojson={}）",
        if config.task_mode.is_navigation() {
            format!("导航 5000 kind=2 直接发 {target_map_type}（1=2D 栅格 / 3=路网）")
        } else {
            format!(
                "巡检 5000 kind=4 会发 {}（0=2D 栅格 / 1=路网）",
                if target_map_type == 3 { 1 } else { 0 }
            )
        },
        config.road_network.as_str(),
        plan.road_network,
        robot_map.route_exist
    );
    if config.road_network == RoadNetworkMode::Auto
        && plan.road_network
        && !robot_map.route_exist
        && target_map_type == 1
    {
        warn!("航线请求路网导航，但本体地图没有 map.geojson，回退 2D 栅格");
    }
    if plan.map_type != target_map_type {
        info!(
            "5000 地图类型: 服务端下发 {} → 实际按本体能力用 {target_map_type}",
            plan.map_type
        );
        plan.map_type = target_map_type;
    }
}
