//! 「重新定位」：给地图 → 判「能不能载」→ 登记 → 重启节点 → `4030` → 收尾
//!
//! 抽成模块是因为这条链路里「载图只载一次」有几个放弃点都要提前返回
//! （登记在飞 / 本体自己正在载 / 找不到本体目录），写在 `match` 表达式里会绕成
//! 一堆嵌套。⚠️ 每多发一条 `4030` 就是一份完整地图进内存（现场 5.9 GB 的图两下
//! 就把 16 GB 的算法机打进 OOM），所以宁可放弃也别排队重发。

use crate::body::locate::LOCATE_TIMEOUT;
use crate::body::locate::parse_initial_pose;
use crate::net::wire::WsMessage;
use crate::task::state::RobotState;
use crate::task::state::Shared;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::mapping::MapManager;
use crate::zhpro::mapping::relocalize;
use crate::zhpro::protocol::Pose;
use serde_json::Value;
use std::sync::Arc;
use tracing::info;
use tracing::warn;

/// 从指令载荷里取地图与初始位姿，再走 [`relocate`]
pub(super) async fn run_from_command(
    client: &Arc<ZhProClient>,
    state: &Shared<RobotState>,
    msg: &WsMessage,
) -> Result<String, String> {
    // 服务端把指令附加参数包在 `params.params`（见 server 的 push_command），
    // 这里兼容直接平铺在 `params` 上的写法
    let outer = msg.payload.get("params");
    let params = outer.and_then(|p| p.get("params")).or(outer);
    let map_id = params
        .and_then(|p| p.get("mapId"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(state.lock().await.active_map.clone());
    let pose = parse_initial_pose(params.and_then(|p| p.get("pose")));
    let map_dir_hint = params
        .and_then(|p| p.get("mapDir"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    match map_id {
        None => {
            Err("未指定 mapId，且机器人当前没有已载入地图；请在设备上指定地图后重试".to_string())
        }
        Some(map_id) => relocate(client, state, &map_id, &map_dir_hint, pose).await,
    }
}

/// 「重新定位」的实际执行
async fn relocate(
    client: &Arc<ZhProClient>,
    state: &Shared<RobotState>,
    map_id: &str,
    map_dir_hint: &str,
    pose: Option<Pose>,
) -> Result<String, String> {
    // 4030 的 map_path 必须是本体上真实存在的目录
    let manager = MapManager::new(client.clone());
    let robot_map = manager
        .resolve(&[map_dir_hint, map_id])
        .await
        .map_err(|e| format!("重定位失败：{e}"))?;
    let map_path = robot_map.path.clone();
    // 已经有一次载图在飞（看门狗 / 派单 / 另一次指令）或者本体自己正在载图（120/121）
    // → **本次直接放弃**，不排队、不再发 4030。
    {
        let mut guard = state.lock().await;
        crate::body::locate::refuse_new_locate(&mut guard, &map_path)?;
    }
    info!(
        "重新定位：map={map_id} 目录={} 路径={map_path} 初始位姿={}",
        robot_map.map_id,
        if pose.is_some() {
            "平台指定"
        } else {
            "用上次位姿文件"
        }
    );
    // 登记要排在「重启定位节点」**之前**：那一步最长 ~31s，这段窗口里别人看不到登记
    // 就会各自再发一条 4030（同一张图连发两条 = 两份完整地图进内存）。
    let map_dir = crate::zhpro::mapping::candidate_dir_name(&map_path);
    let flight_id = match map_dir.as_deref() {
        Some(dir) => Some(
            state
                .lock()
                .await
                .begin_locate_flight(
                    dir,
                    crate::task::state::LocateSource::Command,
                    LOCATE_TIMEOUT
                        + crate::body::locate::LOCATE_READY_TIMEOUT
                        + crate::body::locate::LOCATE_READY_SETTLE,
                )
                .ok_or_else(|| {
                    "另一路载图定位刚刚开始，本体同一时刻只允许载一份地图，本次不再重复载图；\
                     请等它出结论后再试"
                        .to_string()
                })?,
        ),
        None => None,
    };
    // 切导航模式**必须在载图定位之前**：`1302 cmd=62` 会把已经收敛的定位上下文重置掉，
    // 先定位再切模式 = 白定位一遍（现场表现：「已重定位」之后位姿马上飘走，再过 30 s
    // 才收敛）。而且不切回导航模式，后续 5000 会被回 13897 capability busy。
    if let Err(e) = crate::zhpro::teleop::enter_navigation_mode(client).await {
        warn!("重定位前切导航模式失败: {e}");
    }
    // 载图前先重启定位节点（`[body] restart_locate_before_load`）：一张图常驻 6.5~8.8 GB，
    // 不重启再载一张会 OOM。这里只记日志、不中断：人工「重新定位」要让他看到下面
    // `4030` 自己的结论（节点没起来时它会明确报 13897 / 无回执）。
    if let Err(error) = crate::body::locate::restart_locate_node(
        client,
        state,
        map_id,
        &map_path,
        &format!("重新定位 {map_id}"),
        false,
    )
    .await
    {
        warn!("{error}");
    }
    let located = relocalize(client, &map_path, pose, LOCATE_TIMEOUT).await;
    // 只收自己那次登记（别人的载图不许替它收尾）
    if let Some(id) = flight_id {
        state.lock().await.finish_locate_flight(id);
    }
    match located {
        Ok(status) => {
            state
                .lock()
                .await
                .set_loaded_map(map_id.to_string(), map_dir.as_deref());
            Ok(format!("重定位完成：{map_id}（status={status}）"))
        }
        Err(e) => Err(format!("重定位失败：{e}")),
    }
}
