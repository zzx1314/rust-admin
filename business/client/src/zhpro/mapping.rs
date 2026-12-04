//! 地图构建与地图管理。
//!
//! 覆盖：
//! - 5000 `kind=1` 建图任务（`params.map_type` 0 室外 / 2 室内）
//! - 5009 `mapping.preparing|running|saving|success|error` 阶段跟踪
//! - 4035 建图位姿与里程遥测
//! - 4001 建图保存结果（无论成功失败都会推送一次）
//! - 4012/4013 地图列表、4014/4015 目录改名、4016/4017 删除地图
//! - 4018/4019 设置回充点、4036/4037 删除回充点
//! - 4030/4031 载图定位（导航与巡检的前置动作）
//!
//! 地图管理的增删改查与载图定位属于运维能力，不一定被主流程调用，
//! 因此本模块整体允许 dead_code，保留完整接口以便按文档逐条对接。

#![allow(dead_code)]

use super::client::ZhProClient;
use super::protocol::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// 建图遥测（4035）
#[derive(Debug, Clone, Default)]
pub struct MappingTelemetry {
    pub pose: Option<Pose>,
    pub mileage: f64,
    pub remain_mileage: f64,
    pub received_at_ms: i64,
}

/// 建图结果（4001）
///
/// 4001 是建图收尾的唯一权威信号，无论成败都推送一次。成功时载荷里带有
/// 新地图的落盘路径，这是后续「地图回传中台」的唯一来源，因此必须完整保留。
#[derive(Debug, Clone)]
pub struct MappingSaved {
    pub success: bool,
    pub code: i64,
    pub message: String,
    /// 新地图目录的绝对路径（如 `/ota/alg_data/map/history_map/map_20261110_2312`）
    pub map_path: Option<String>,
    /// 目录名，等价于机器人侧的地图 ID
    pub map_name: Option<String>,
    /// 原始载荷，便于排障与补字段
    pub raw: serde_json::Value,
}

impl MappingSaved {
    /// 地图目录名：优先取显式字段，否则从路径末段推导
    pub fn dir_name(&self) -> Option<String> {
        self.map_name
            .clone()
            .or_else(|| {
                self.map_path
                    .as_deref()
                    .and_then(|path| path.trim_end_matches('/').rsplit('/').next())
                    .map(str::to_string)
            })
            .filter(|name| !name.is_empty())
    }
}

/// 从 4001 载荷中挑出地图路径（文档不同小版本字段名略有差异，按优先级探测）
fn extract_map_path(data: &serde_json::Value) -> Option<String> {
    const KEYS: [&str; 5] = [
        "map_path",
        "map_dir",
        "map_path_name",
        "mapPath",
        "dir_path",
    ];
    for key in KEYS {
        if let Some(value) = data.get(key).and_then(|v| v.as_str())
            && !value.trim().is_empty()
        {
            return Some(value.trim().to_string());
        }
    }
    // 有些版本把结果包在 result / data 里
    for wrapper in ["result", "data"] {
        if let Some(inner) = data.get(wrapper)
            && let Some(found) = extract_map_path(inner)
        {
            return Some(found);
        }
    }
    None
}

/// 从 4001 载荷中挑出地图名
fn extract_map_name(data: &serde_json::Value) -> Option<String> {
    const KEYS: [&str; 3] = ["map_name", "map_id", "name"];
    for key in KEYS {
        if let Some(value) = data.get(key).and_then(|v| v.as_str())
            && !value.trim().is_empty()
        {
            return Some(value.trim().to_string());
        }
    }
    for wrapper in ["result", "data"] {
        if let Some(inner) = data.get(wrapper)
            && let Some(found) = extract_map_name(inner)
        {
            return Some(found);
        }
    }
    None
}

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
    fn from_value(value: &serde_json::Value) -> Option<Self> {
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

/// 建图会话：下发 5000 kind=1 并跟踪到 4001 保存结果
pub struct MappingSession {
    client: Arc<ZhProClient>,
    task_id: Mutex<Option<String>>,
    telemetry: Mutex<MappingTelemetry>,
    saved: Mutex<Option<MappingSaved>>,
    started_at_ms: AtomicI64,
}

impl MappingSession {
    pub fn new(client: Arc<ZhProClient>) -> Self {
        Self {
            client,
            task_id: Mutex::new(None),
            telemetry: Mutex::new(MappingTelemetry::default()),
            saved: Mutex::new(None),
            started_at_ms: AtomicI64::new(0),
        }
    }

    /// 下发建图任务，返回 5001 返回的 task_id
    pub async fn start(&self, name: &str, kind: MappingType) -> Result<String, String> {
        let data = serde_json::json!({
            "kind": TaskKind::Mapping.code(),
            "name": name,
            "schedule": 0,
            "execute_at": now_ms().to_string(),
            "priority": 0,
            "record": false,
            "params": { "map_type": kind.code() }
        });
        let reply = self.client.call(T_TASK_CREATE, data).await?;
        let task_id = reply
            .get("task_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if task_id.is_empty() {
            return Err("建图任务创建成功但未返回 task_id".to_string());
        }
        *self.task_id.lock().await = Some(task_id.clone());
        self.started_at_ms.store(now_ms(), Ordering::Relaxed);
        info!("建图任务已受理: task_id={task_id} 类型={:?}", kind);
        Ok(task_id)
    }

    pub async fn task_id(&self) -> Option<String> {
        self.task_id.lock().await.clone()
    }

    /// 处理 4035 建图遥测
    pub async fn on_telemetry(&self, data: &serde_json::Value) {
        let mut telemetry = self.telemetry.lock().await;
        if let Some(slam) = data.get("slam_odom_pose") {
            telemetry.pose = Some(Pose {
                position: Vector3 {
                    x: f64_at(slam, "position", "x"),
                    y: f64_at(slam, "position", "y"),
                    z: f64_at(slam, "position", "z"),
                },
                orientation: Quaternion {
                    x: f64_at(slam, "orientation", "x"),
                    y: f64_at(slam, "orientation", "y"),
                    z: f64_at(slam, "orientation", "z"),
                    w: {
                        let w = f64_at(slam, "orientation", "w");
                        if w == 0.0 { 1.0 } else { w }
                    },
                },
            });
        }
        telemetry.mileage = data
            .get("mileage")
            .and_then(|v| v.as_f64())
            .unwrap_or(telemetry.mileage);
        telemetry.remain_mileage = data
            .get("remain_mileage")
            .and_then(|v| v.as_f64())
            .unwrap_or(telemetry.remain_mileage);
        telemetry.received_at_ms = now_ms();
    }

    pub async fn telemetry(&self) -> MappingTelemetry {
        self.telemetry.lock().await.clone()
    }

    /// 处理 4001 保存结果（一次建图会话只记录第一次）
    pub async fn on_map_saved(&self, data: &serde_json::Value) -> Option<MappingSaved> {
        let mut slot = self.saved.lock().await;
        if slot.is_some() {
            return None;
        }
        let success = data.get("code").and_then(|v| v.as_i64()) == Some(0);
        let saved = MappingSaved {
            success,
            code: data.get("code").and_then(|v| v.as_i64()).unwrap_or(-1),
            message: data
                .get("msg")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            map_path: extract_map_path(data),
            map_name: extract_map_name(data),
            raw: data.clone(),
        };
        if success {
            match (&saved.map_path, &saved.map_name) {
                (Some(path), _) => info!("地图保存成功: {} → {path}", saved.message),
                (None, Some(name)) => {
                    warn!("地图保存成功但未返回路径，仅有名称 {name}，将按 map_root 推导");
                }
                (None, None) => {
                    warn!("地图保存成功但载荷中没有地图路径/名称，无法自动回传中台");
                }
            }
        } else {
            warn!("地图保存失败: code={} {}", saved.code, saved.message);
        }
        *slot = Some(saved.clone());
        Some(saved)
    }

    pub async fn saved_result(&self) -> Option<MappingSaved> {
        self.saved.lock().await.clone()
    }

    pub async fn reset(&self) {
        *self.task_id.lock().await = None;
        *self.saved.lock().await = None;
        *self.telemetry.lock().await = MappingTelemetry::default();
        self.started_at_ms.store(0, Ordering::Relaxed);
    }

    /// 停止建图：取消任务后等 4001 收尾（最多 `timeout`）
    pub async fn stop(&self, timeout: Duration) -> Option<MappingSaved> {
        let task_id = self.task_id().await?;
        if let Err(e) = self
            .client
            .call(T_TASK_CANCEL, serde_json::json!({ "task_id": task_id }))
            .await
        {
            warn!("取消建图任务失败: {e}");
        }
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if let Some(saved) = self.saved_result().await {
                return Some(saved);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        warn!("等待 4001 地图保存结果超时");
        None
    }
}

fn f64_at(value: &serde_json::Value, outer: &str, inner: &str) -> f64 {
    value
        .get(outer)
        .and_then(|v| v.get(inner))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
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

/// 默认地图根目录（L2 为 `/userdata/alg_data/map`，M1 为 `/ota/alg_data/map`）：
/// 4013 未返回 `map_dir_prefix` 时的兜底值。
/// 地图名（目录名）与业务侧地图版本的映射约定
///
/// 智航侧只认目录名，业务侧使用 `MAP-ZJ-01@v2.1` 形式的版本号。
/// 这里把两边做一层可逆映射：去掉 `@`/空格等不宜做目录名的字符，保留下划线。
pub fn to_map_dir_name(business_map_id: &str) -> String {
    business_map_id
        .chars()
        .map(|c| match c {
            '@' | '/' | '\\' | ' ' => '_',
            other => other,
        })
        .collect()
}

/// 载图定位前置检查：从 5009 心跳里读到的定位状态码给出可读描述。
///
/// 定位状态枚举（§2.6.7）：0 Idle / 1 Standby / 100 Locating / 120 MapLoading /
/// 121 Relocating / 122 Lost / 203 Error / 210 Fail / 255 Unknown。
pub fn describe_loc_status(status: i64) -> &'static str {
    match status {
        0 => "空闲（未载图）",
        1 => "就绪（可加载地图）",
        100 => "定位正常",
        120 => "加载地图中",
        121 => "重定位中",
        122 => "定位丢失",
        203 => "定位异常",
        210 => "定位失败",
        _ => "未知（尚未收到定位状态）",
    }
}

/// 4038/4039 获取机器人时间，用于校准本地与本体时钟差（故障排查与日志对账）
pub async fn robot_time_offset_ms(client: &ZhProClient) -> Result<i64, String> {
    let sent_at = now_ms();
    let data = client.call(T_ROBOT_TIME, serde_json::json!({})).await?;
    let robot_ms = data
        .get("timestamp_ms")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| "4039 未返回 timestamp_ms".to_string())?;
    Ok(robot_ms - sent_at)
}

/// `4031` 回执等待上限
///
/// 现场固件的 `4031` 经常比这更慢（甚至只靠 `5009 loc_state` 表达进度），所以这个
/// 窗口只用来区分「被明确拒绝」和「还在处理」，**不能拿来判失败**。
pub const LOCATE_ACK_WAIT: Duration = Duration::from_secs(3);

/// 4030/4031 载图并定位。
///
/// `initial_pose` 为 `None` 时下发**零四元数**（[`Pose::unspecified`]），由 SLAM 读取上一份
/// 位姿文件做完整重定位——协议 §2.4.1 里「不传 initial_pose」等价的就是这个。
///
/// ⚠️ 这里**不能**用 `Pose::default()` 兜底：`Default` 是单位四元数（`w = 1`），协议把它当
/// 「合法初始位姿 = 你在 (0,0) 朝 0°」，载完图机器人就被种在地图原点，巡检的起点位姿
/// （`capture_origin_pose`）也跟着变成原点，于是 `end_task=1` 返航会跑回地图原点。
///
/// 返回 `Ok(None)` 表示本体没在 [`LOCATE_ACK_WAIT`] 内回 `4031`（继续等 5009 即可），
/// `Ok(Some(data))` 表示 `4031` 已明确受理。
pub async fn load_map(
    client: &ZhProClient,
    map_path: &str,
    initial_pose: Option<Pose>,
) -> Result<Option<serde_json::Value>, String> {
    client
        .call_ack_optional(
            T_LOCATE,
            load_map_payload(map_path, initial_pose),
            LOCATE_ACK_WAIT,
        )
        .await
}

/// 4030 `op=1`（载图 + 定位）的载荷。
///
/// 单独抽出来是为了能直接回归「`initial_pose` 缺省时发的到底是什么」：
/// 必须是零四元数（[`Pose::unspecified`]），不能是 `Pose::default()` 的单位四元数。
pub fn load_map_payload(map_path: &str, initial_pose: Option<Pose>) -> serde_json::Value {
    serde_json::json!({
        "op": 1,
        "map_path": map_path,
        "initial_pose": initial_pose.unwrap_or_else(Pose::unspecified)
    })
}

/// 候选目录名/路径 → 目录名（4013 `path` 的最后一段）
///
/// 服务端可能给 `mapDir`（目录名）也可能给 `mapPath`（绝对路径），两者都归一成目录名。
pub fn candidate_dir_name(candidate: &str) -> Option<String> {
    let name = candidate
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// 地图目录：`<map_root>/history_map/<map_dir>`
///
/// 与 `route::FlightPlan::resolve_map_path` 的推导一致，供「重新定位」这类
/// 只有 mapId、没有路线载荷的场景复用。
pub fn default_map_path(map_root: &str, map_id: &str) -> String {
    format!(
        "{}/history_map/{}",
        map_root.trim_end_matches('/'),
        to_map_dir_name(map_id)
    )
}

/// 定位已收敛：可以直接起步
pub fn loc_status_ready(status: i64) -> bool {
    status == 100
}

/// 定位节点活着但**还没载图**：`0 Idle` / `1 Standby（可加载地图）`
///
/// 刚重启完的 `localization` 就报这两个值，是「可以发 `4030`」的信号。
pub fn loc_status_idle(status: i64) -> bool {
    matches!(status, 0 | 1)
}

/// 本体**正在载图 / 重定位**：`120 加载地图中` / `121 重定位中`
///
/// 这是「已经有一份地图在进内存」的**权威信号**（比我们自己的登记还准）：
/// `robot-launch` 重启定位节点后，节点自己会按 `prior_pose` 再载一遍图，那一次
/// 我们根本没发过 `4030`。这时候任何一方再发一条，本体就同时载两份——
/// 现场 5.9 GB 的图这么来两下就把 16 GB 的算法机打进 OOM。
pub fn loc_status_loading(status: i64) -> bool {
    matches!(status, 120 | 121)
}

/// 等定位节点重启完（`5009` 报 `0` / `1`）：之后才能发 `4030`
///
/// 节点刚起来时 `loc_state` 还是 `255`（未知）/ 根本不推帧，那时发 `4030` 会被网关丢掉
/// 或吃 `13897 capability busy`——现场表现就是「点了重新定位没反应」。
pub async fn wait_locate_ready(client: &ZhProClient, timeout: Duration) -> Result<i64, String> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = 255_i64;
    let mut gate = super::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等定位节点重启超时（{}s），当前状态：{}（status={last}）",
                timeout.as_secs(),
                describe_loc_status(last)
            ));
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => {
                if env.head.msg_type != T_TASK_STATUS {
                    continue;
                }
                let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
                    continue;
                };
                if !gate.accept(&frame).accepted {
                    continue;
                }
                last = frame.loc_status;
                if loc_status_idle(last) {
                    return Ok(last);
                }
            }
            Ok(Err(_)) => return Err("推送通道关闭，无法确认定位节点状态".to_string()),
            Err(_) => continue,
        }
    }
}

/// SLAM 已明确放弃本次定位（继续等待没有意义，需要人工介入）
pub fn loc_status_fatal(status: i64) -> bool {
    matches!(status, 203 | 210)
}

/// 读最近一帧 5009 的定位状态，最多等 `wait`
///
/// 用于起步前预检：先确认是否已经定位好，避免无谓地重载地图。
pub async fn latest_loc_status(client: &ZhProClient, wait: Duration) -> Option<i64> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + wait;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = super::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let Ok(Ok(env)) = tokio::time::timeout(remaining, rx.recv()).await else {
            return None;
        };
        if env.head.msg_type != T_TASK_STATUS {
            continue;
        }
        let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if !gate.accept(&frame).accepted {
            continue;
        }
        return Some(frame.loc_status);
    }
}

/// 切完导航模式（`1302 cmd=62`）之后确认**定位没被重置**：看 `grace` 窗口里的后续帧
///
/// 有些固件切模式会把已收敛的定位上下文清掉（`100` → `0/120/121`），而那些帧要等
/// 1~2 个快照节拍（`5009` 是 500ms）才到——只读「下一帧」看不出重置，所以这里看一整个
/// 窗口：
///
/// - 窗口内**出现过非 `100`** → 立刻返回那个状态（调用方据此退回全量载图重定位）；
/// - 一直是 `100` → 走满窗口返回 `100`（定位没被动过，不用白载一份地图）；
/// - 一帧都没等到 → `None`（没法确认，调用方按「没确认」处理）。
///
/// 这条判据是为了「人工驾驶留痕只切模式、不重载地图」：一次载图在 `robot_localization`
/// 里常驻 6.5~8.8 GB，不敢凭「我记得它没重置」就放过。
pub async fn loc_status_after_mode_switch(client: &ZhProClient, grace: Duration) -> Option<i64> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + grace;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = super::status::SeqGate::default();
    let mut last: Option<i64> = None;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return last;
        }
        let Ok(Ok(env)) = tokio::time::timeout(remaining, rx.recv()).await else {
            return last;
        };
        if env.head.msg_type != T_TASK_STATUS {
            continue;
        }
        let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
            continue;
        };
        if !gate.accept(&frame).accepted {
            continue;
        }
        last = Some(frame.loc_status);
        if !loc_status_ready(frame.loc_status) {
            // 被重置了，不用再等满窗口
            return last;
        }
    }
}

/// 重启 `.1` 的 `dog_task` 之后，等本体回到「可以发 `5000`」的状态
///
/// 两种结果都算就绪，返回那个 `loc_state.status`：
///
/// - `0 Idle` / `1 Standby`：定位节点活着、手上没图 → 调用方去载图；
/// - `100 Locating`：**定位一直没丢** —— `robot-launch restart dog_task` 在 `.1`，不碰 `.234`
///   的定位节点，图还在内存里、位姿还是收敛的 → 不用白载一份 6.5~8.8 GB。这一条要**连续
///   保持满 `settle`** 才算，免得把重启前的旧帧当成结果。
///
/// ⚠️ 以前只认 `0/1`，于是「定位没丢」这种（更常见的）情况必然白等 90 s 超时，还把一次
/// 成功的恢复写成「自动重启算法服务也失败」（2026-12-04 17:42 `TK-1204-31`：紧接着平台
/// 自动重发又触发一次全量重载，把 `.234` 顶到 OOM）。
///
/// `120/121`（本体自己在载图）继续等它出结论；其余状态也继续等，直到 `timeout`。
pub async fn wait_body_ready_after_restart(
    client: &ZhProClient,
    timeout: Duration,
    settle: Duration,
) -> Result<i64, String> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = 255_i64;
    let mut ready_since: Option<std::time::Instant> = None;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = super::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等本体回到可发任务的状态超时（{}s），当前状态：{}（status={last}）",
                timeout.as_secs(),
                describe_loc_status(last)
            ));
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => {
                if env.head.msg_type != T_TASK_STATUS {
                    continue;
                }
                let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
                    continue;
                };
                if !gate.accept(&frame).accepted {
                    continue;
                }
                last = frame.loc_status;
                if loc_status_idle(last) {
                    return Ok(last);
                }
                if !loc_status_ready(last) {
                    // 120/121（本体自己在载图）或 122/203/210：都不是「可以发 5000」的结论
                    ready_since = None;
                    continue;
                }
                let since = *ready_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= settle {
                    return Ok(last);
                }
            }
            Ok(Err(_)) => return Err("推送通道关闭，无法确认本体状态".to_string()),
            Err(_) => continue,
        }
    }
}

/// 等定位收敛到 `100 Locating`。
///
/// - 超时 → 返回超时错误（附最后一次状态的可读描述）
/// - SLAM 明确失败（`203 Error` / `210 Fail`）→ 立即返回，不再干等
pub async fn wait_localized(client: &ZhProClient, timeout: Duration) -> Result<i64, String> {
    wait_localized_inner(client, timeout, None).await
}

/// 「刚发完 `4030`，多久之内收到的 `100` 不能当真」。
///
/// 现场实测（2026-12-04 11:37:09，`TK-1203-29`）：`4030` 在 11:37:09.200 发出、
/// 11:37:09.246 收到 `4031`，但 `5009` 还会再推 1~2 帧**上一轮的** `100`
/// （11:37:09.600 就是），本体直到 11:37:11 才把状态改成 `0 → 120`（开始载图）。
/// 直接认那一帧 = 「以为收敛了」：立刻发 `5000` 却被回 `13897 capability busy`，
/// 随后真正的载图才把定位上下文重置，只能等看门狗再发一次 `4030`（那次花了 19s）。
pub const LOCATE_SETTLE_GRACE: Duration = Duration::from_secs(5);

/// 载图后「哪一帧 `100` 才算真的收敛」的判据。
///
/// 规则：看到过非 `100`（载图 / 重定位过程）之后的 `100` 立刻算数；从头到尾一直是
/// `100`（本体认为同图重载不用重算，状态根本没变）则要连续保持满 `grace` 才算——
/// 两种都会收敛，前者零额外等待，后者只多等 `grace`。
#[derive(Debug)]
pub(crate) struct LocateSettle {
    grace: Duration,
    /// 见过非 `100`（= 本体真的在载图 / 重定位）
    saw_pending: bool,
    /// 本轮连续 `100` 的起点
    ready_since: Option<std::time::Instant>,
}

impl LocateSettle {
    pub(crate) fn new(grace: Duration) -> Self {
        Self {
            grace,
            saw_pending: false,
            ready_since: None,
        }
    }

    /// 喂一帧状态，返回「这次收敛能不能当真」
    pub(crate) fn accept(&mut self, status: i64) -> bool {
        if !loc_status_ready(status) {
            self.saw_pending = true;
            self.ready_since = None;
            return false;
        }
        if self.saw_pending {
            return true;
        }
        let since = *self.ready_since.get_or_insert_with(std::time::Instant::now);
        since.elapsed() >= self.grace
    }
}

/// [`wait_localized`] 的「载图之后」版本：`4030` 刚发出去时本体可能还在上报上一轮的 `100`，
/// 那一帧不能当成收敛（见 [`LOCATE_SETTLE_GRACE`]）。
pub async fn wait_localized_after_load(
    client: &ZhProClient,
    timeout: Duration,
) -> Result<i64, String> {
    wait_localized_inner(
        client,
        timeout,
        Some(LocateSettle::new(LOCATE_SETTLE_GRACE)),
    )
    .await
}

async fn wait_localized_inner(
    client: &ZhProClient,
    timeout: Duration,
    mut settle: Option<LocateSettle>,
) -> Result<i64, String> {
    let mut rx = client.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = 255_i64;
    // 同 boot_id 内丢弃重复 / 更旧快照（文档 §2.6.10 第 2 条）
    let mut gate = super::status::SeqGate::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等待定位收敛超时（{}s），当前状态：{}（status={last}）",
                timeout.as_secs(),
                describe_loc_status(last)
            ));
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) => {
                if env.head.msg_type != T_TASK_STATUS {
                    continue;
                }
                let Some(frame) = super::status::StatusFrame::parse(&env.data) else {
                    continue;
                };
                if !gate.accept(&frame).accepted {
                    continue;
                }
                last = frame.loc_status;
                // `settle` 对非 `100` 只记账（见过载图过程），对 `100` 才判「能不能当真」
                let settled = settle.as_mut().is_none_or(|settle| settle.accept(last));
                if settled && loc_status_ready(last) {
                    return Ok(last);
                }
                if loc_status_ready(last) {
                    // 4030 之后的第一帧「100」可能还是上一轮的：继续看后面的帧
                    debug!(
                        "定位报 {last} 但还没见过载图过程（刚发完 4030，可能是上一轮的旧状态），\
                         继续等（宽限 {}s）",
                        LOCATE_SETTLE_GRACE.as_secs()
                    );
                }
                if loc_status_fatal(last) {
                    return Err(format!(
                        "SLAM 定位失败：{}（status={last}）",
                        describe_loc_status(last)
                    ));
                }
            }
            Ok(Err(_)) => return Err("推送通道关闭，无法确认定位状态".to_string()),
            // 本帧间隔内没有新状态：回循环顶部检查 deadline
            Err(_) => continue,
        }
    }
}

/// [`wait_localized`] 报的是否「SLAM 明确失败」（`203` / `210`）。
///
/// 与 `wait_localized` 里的错误文案同源，供调用方决定「要不要自动重试一次」：
/// 定位没收敛（超时 / `122`）值得重试，SLAM 自己宣告失败就不要再白等一轮。
pub fn is_fatal_locate_error(error: &str) -> bool {
    error.contains("SLAM 定位失败")
}

/// 载图 + 定位（4030），并等定位收敛。
///
/// `initial_pose` 为 `None` 时下发零四元数，由 SLAM 读取上一份位姿文件做完整重定位，
/// 适合「设备还在原位、只是没载图」；设备被搬动过时由平台显式给初始位姿。
///
/// 两个约束（都踩过）：
/// 1. `4030` 在 4000~5999 非白名单区间内，**必须先拿 RoamerX 控制权**，否则 gateway
///    直接不转发（以前表现为「等待 4031 响应超时」，本体那边却什么都没做）；
/// 2. `4031` 只是受理回执，真正的判据是 `5009 loc_state` 收敛到 100，因此回执慢/丢
///    不得判失败。
pub async fn relocalize(
    client: &ZhProClient,
    map_path: &str,
    initial_pose: Option<Pose>,
    timeout: Duration,
) -> Result<i64, String> {
    client.ensure_control().await?;
    match load_map(client, map_path, initial_pose).await? {
        Some(_) => info!("4030 已受理（4031 回执），等待定位收敛 map={map_path}"),
        None => warn!(
            "4030 未在 {}s 内收到 4031 回执，继续等 5009 定位状态 map={map_path}",
            LOCATE_ACK_WAIT.as_secs()
        ),
    }
    // ⚠️ 必须用 `wait_localized_after_load`：刚发完 4030 时本体往往还会再推一两帧
    // **上一轮的** `100`（现场实测 400ms 就有一帧），认了它就等于「以为收敛了」，
    // 接下来 5000 撞 13897、还得等看门狗再发一次 4030。详见 [`LOCATE_SETTLE_GRACE`]。
    wait_localized_after_load(client, timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let status = wait_body_ready_after_restart(
            &client,
            Duration::from_secs(5),
            Duration::from_millis(300),
        )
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
        let status = wait_body_ready_after_restart(
            &client,
            Duration::from_secs(5),
            Duration::from_millis(300),
        )
        .await
        .expect("loc=0 也是「起来了」，应直接返回");
        assert!(super::loc_status_idle(status), "应当是 0/1：{status}");
    }
}
