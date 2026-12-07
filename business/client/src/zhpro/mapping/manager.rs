//! 地图管理：4013 列表、改名 / 删除、回充点、按候选名解析本体目录。

use super::util::candidate_dir_name;
use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use std::sync::Arc;
use tracing::info;

/// 机器人上的一张地图目录（4013 的 map_path_list 元素）
#[derive(Debug, Clone)]
pub struct RobotMap {
    /// 目录真实绝对路径 `<map_dir_prefix>/history_map/<目录名>`
    pub path: String,
    /// 目录名（地图 ID，4018/5014 用）
    pub map_id: String,
    /// 是否存在 map.geojson，决定是否支持路网导航
    pub route_exist: bool,
    /// 是否已设置可用回充点
    pub charge_point_exist: bool,
}

impl RobotMap {
    pub(crate) fn from_value(value: &serde_json::Value) -> Option<Self> {
        let path = value.get("path").and_then(|v| v.as_str())?.to_string();
        // 目录名即地图 ID：`<prefix>/history_map/<目录名>`
        let map_id = path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        if map_id.is_empty() {
            return None;
        }
        Some(Self {
            path,
            map_id,
            route_exist: value
                .get("map_route_exist")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            charge_point_exist: value
                .get("charge_point_exist")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        })
    }

    /// 是否同时具备路网与回充点，可直接跑巡检
    pub fn patrol_ready(&self) -> bool {
        self.route_exist && self.charge_point_exist
    }
}

/// 地图管理 API
pub struct MapManager {
    client: Arc<ZhProClient>,
}

impl MapManager {
    pub fn new(client: Arc<ZhProClient>) -> Self {
        Self { client }
    }

    /// 4012/4013 获取地图列表
    pub async fn list(&self) -> Result<Vec<RobotMap>, String> {
        let data = self
            .client
            .call(T_MAP_LIST, serde_json::Value::Null)
            .await?;
        let prefix = data
            .get("map_dir_prefix")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let maps: Vec<RobotMap> = data
            .get("map_path_list")
            .and_then(|v| v.as_array())
            .map(|items| items.iter().filter_map(RobotMap::from_value).collect())
            .unwrap_or_default();
        info!("机器人现有地图 {} 张（根目录 {prefix}）", maps.len());
        Ok(maps)
    }

    /// 按地图 ID（目录名）查一张地图
    pub async fn find(&self, map_id: &str) -> Result<Option<RobotMap>, String> {
        Ok(self
            .list()
            .await?
            .into_iter()
            .find(|map| map.map_id == map_id))
    }

    /// 按候选目录名/路径解析出本体上真实存在的地图。
    ///
    /// 业务侧的 `mapId`（`ROS-MAP-…@v1.0`）**不是**本体目录名：目录名由建图会话决定，
    /// 平台只能从设备回传的 `source_ref` 里拿到真实目录。这里按「服务端给的目录名 →
    /// 服务端给的路径 → 业务 ID 合成名」的顺序在 4013 列表里匹配，
    /// 全部对不上就报错——调用方必须拒绝下发，否则 5000 会指向一个空目录，
    /// 本体只会回 `13898 map not found or invalid (missing map.yaml)`。
    pub async fn resolve(&self, candidates: &[&str]) -> Result<RobotMap, String> {
        let maps = self.list().await?;
        let mut tried: Vec<String> = Vec::new();
        for candidate in candidates {
            let Some(name) = candidate_dir_name(candidate) else {
                continue;
            };
            if tried.contains(&name) {
                continue;
            }
            if let Some(map) = maps.iter().find(|map| map.map_id == name) {
                return Ok(map.clone());
            }
            tried.push(name);
        }

        let mut available: Vec<String> = maps.iter().map(|map| map.map_id.clone()).collect();
        available.sort();
        let shown = if available.is_empty() {
            "（本体上一张地图都没有）".to_string()
        } else if available.len() > 8 {
            format!("{}, …共 {} 张", available[..8].join(", "), available.len())
        } else {
            available.join(", ")
        };
        Err(format!(
            "本体上没有该地图目录（尝试过：{}）；本体现有目录：{}。\
             请先在平台「设备管理 → 同步地图」把该地图回传（或确认地图基线里登记的本体目录名），再重试",
            tried.join(" / "),
            shown
        ))
    }

    /// 4014/4015 修改地图目录名
    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        self.client
            .call(T_MAP_RENAME, serde_json::json!({ "from": from, "to": to }))
            .await
            .map(|_| ())
    }

    /// 4016/4017 删除地图（`map_id` 为目录名数组）
    pub async fn delete(&self, map_ids: &[String]) -> Result<(), String> {
        if map_ids.is_empty() {
            return Ok(());
        }
        self.client
            .call(T_MAP_DELETE, serde_json::json!({ "map_id": map_ids }))
            .await
            .map(|_| ())
    }

    /// 4018/4019 设置返航回充点位（幂等覆盖）
    pub async fn set_charge_point(&self, map_id: &str, pose: &Pose) -> Result<(), String> {
        if pose.orientation.is_zero() {
            return Err("回充点姿态四元数不能为零".to_string());
        }
        self.client
            .call(
                T_SET_CHARGE_POINT,
                serde_json::json!({ "map_id": map_id, "pose": pose }),
            )
            .await
            .map(|_| ())
    }

    /// 4036/4037 删除返航回充点位（幂等）
    pub async fn delete_charge_point(&self, map_id: &str) -> Result<(), String> {
        self.client
            .call(
                T_DELETE_CHARGE_POINT,
                serde_json::json!({ "map_id": map_id }),
            )
            .await
            .map(|_| ())
    }
}
