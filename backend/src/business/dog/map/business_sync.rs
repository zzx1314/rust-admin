//! 中台「发布」→ 通知业务平台把这一版对齐进业务库。
//!
//! ## 为什么发布要通知业务平台
//!
//! 业务平台的地图行（`map_versions`）**只能由设备回传创建**（`ingest_map`），
//! 中台 `sync_map_statuses` 只按 `source_id` 做 `UPDATE`。而「派生新版本」只在
//! 中台 `dog_map` 里加一行（新 id、同名、版本 +1），发布时再把父版本归档：
//!
//! ```text
//!   中台 dog_map           业务 map_versions
//!   ─────────────────────  ────────────────────────────────
//!   #1 v1.0 已归档    ←──  ROS-MAP-1@v1.0 （被状态同步改成已归档）
//!   #2 v1.1 已发布    ←──  ✗ 根本不存在
//! ```
//!
//! 现场表现就是「中台已发布、业务平台里没有这张图」（2026-11-27
//! `2026_11_27_09_54_17_1`），补救得手工跑 `import-backend` 再重新绑基线 / 路线。
//!
//! 所以发布成功后发一条控制面消息（`kind = map-publish`），由业务平台
//! `handlers/maps/align.rs::apply_align_map` 把这一版**原地接回同一张本体图的业务行**
//! （地图 id 不变 → 路线、园区基线、任务引用全部无缝），认不回来时才新建一行。
//!
//! ## 三条约束
//!
//! 1. **发布不能因为通知失败而失败**：整条通知在独立任务里跑，失败只记日志；
//! 2. 只对**机器人地图**有意义（中台手工上传的图没有 `device_code`，业务平台无从对齐）；
//! 3. 两条链路都走：业务平台拨入的反向控制信道优先（内网部署无入站端口），
//!    否则回退到直连 HTTP——与「同步地图 / 下发地图」同一套口径。

use crate::api::AppState;
use crate::business::dog::device::business_client;
use crate::business::dog::device::control_channel::{ChannelError, DEFAULT_TIMEOUT};
use crate::business::dog::map::domain::{DogMap, MAP_STATUS_PUBLISHED};
use crate::common::error::AppError;
use crate::common::util::generate_id;
use serde_json::{Value, json};
use tracing::{debug, info, warn};

/// 控制面消息类型（业务平台 `control_plane::handle_request` 按它分派）。
pub const KIND: &str = "map-publish";

/// 业务平台侧的对齐接口（HTTP 直连链路）。
const ALIGN_PATH: &str = "/api/zentai/maps/align";

/// 只通知「已发布的机器人地图」：没有上报设备的图（中台手工上传）业务平台认不回本体图。
fn should_notify(map: &DogMap) -> bool {
    map.is_deleted == 0
        && map.map_status.trim() == MAP_STATUS_PUBLISHED
        && map
            .device_code
            .as_deref()
            .map(str::trim)
            .is_some_and(|code| !code.is_empty())
}

/// 发布成功后异步通知业务平台；**绝不**把错误冒泡给发布流程。
pub fn spawn_publish_notify(
    state: &AppState,
    map: &DogMap,
    operator_id: i64,
    operator_admin: bool,
) {
    if !should_notify(map) {
        return;
    }
    let state = state.clone();
    let map = map.clone();
    tokio::spawn(async move {
        let request_id = format!("map-publish-{}-{}", map.id, generate_id());
        match notify(&state, &map, &request_id, operator_id, operator_admin).await {
            Ok(value) => info!(
                map = map.id,
                version = map.map_version.as_deref().unwrap_or_default(),
                "已发布地图已对齐到业务平台：{value}"
            ),
            Err(error) => warn!(
                map = map.id,
                "地图 #{} 发布后对齐业务平台失败（发布本身不受影响）: {error}", map.id
            ),
        }
    });
}

async fn notify(
    state: &AppState,
    map: &DogMap,
    request_id: &str,
    operator_id: i64,
    operator_admin: bool,
) -> Result<Value, AppError> {
    let device_code = map
        .device_code
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let body = json!({ "mapId": map.id, "requestId": request_id });

    // 两条链路都不可用（业务平台不是同一套部署）：安静跳过，别每次发布都刷一条 warn
    if !state.control_channel.online().await && state.business_api_url.is_none() {
        debug!(map = map.id, "未配置业务平台链路，跳过地图发布对齐通知");
        return Ok(Value::Null);
    }

    if state.control_channel.online().await {
        let payload = json!({
            "requestId": request_id,
            "kind": KIND,
            "deviceCode": device_code,
            "action": "发布地图",
            "operatorId": operator_id,
            "operatorAdmin": operator_admin,
            "body": body,
        });
        match state
            .control_channel
            .request(request_id, "request", payload, DEFAULT_TIMEOUT)
            .await
        {
            Ok(data) => return Ok(data),
            // 业务平台的拒绝消息本身就是给运维看的（未发布 / 中台包不可读…）
            Err(ChannelError::Rejected(message)) => return Err(AppError::BadRequest(message)),
            Err(ChannelError::Timeout) => {
                return Err(AppError::BadRequest(
                    "业务平台未在回执超时内完成地图对齐".to_string(),
                ));
            }
            Err(ChannelError::Disconnected) => {
                return Err(AppError::InternalError(
                    "控制信道在等待地图对齐回执时断开".to_string(),
                ));
            }
            // 刚好断开：继续走 HTTP，别因为一次重连把对齐丢掉
            Err(ChannelError::Offline) => {}
        }
    }

    business_client::post(state, ALIGN_PATH, request_id, operator_id, body).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn map(status: &str, device: Option<&str>) -> DogMap {
        DogMap {
            id: 7,
            map_name: "2026_11_27_09_54_17_1".to_string(),
            map_type: None,
            park_code: None,
            park_name: None,
            device_code: device.map(str::to_string),
            map_data: None,
            user_id: 1,
            create_time: Utc::now(),
            update_time: None,
            is_deleted: 0,
            file_name: None,
            file_path: None,
            file_format: None,
            file_size: None,
            remarks: None,
            map_version: Some("v1.1".to_string()),
            frame_id: None,
            crs: None,
            map_origin: None,
            resolution: None,
            floors: None,
            road_count: None,
            nogo_count: None,
            map_status: status.to_string(),
            map_hash: None,
            publish_time: None,
            map_width: None,
            map_height: None,
        }
    }

    #[test]
    fn only_published_robot_maps_are_aligned() {
        assert!(should_notify(&map(MAP_STATUS_PUBLISHED, Some("RD-1"))));
        // 草稿 / 部分标定：业务平台不收（园区基线只认已发布）
        assert!(!should_notify(&map("草稿", Some("RD-1"))));
        assert!(!should_notify(&map("部分标定", Some("RD-1"))));
        // 没有上报设备的图（中台手工上传）：业务平台无从认回本体图
        assert!(!should_notify(&map(MAP_STATUS_PUBLISHED, None)));
        assert!(!should_notify(&map(MAP_STATUS_PUBLISHED, Some("  "))));
        // 已删除的图不通知
        let mut deleted = map(MAP_STATUS_PUBLISHED, Some("RD-1"));
        deleted.is_deleted = 1;
        assert!(!should_notify(&deleted));
    }
}
