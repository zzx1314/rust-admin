//! 建图：5000 `kind=1` 下发、4035 遥测、4001 保存结果。

use crate::zhpro::client::ZhProClient;
use crate::zhpro::protocol::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{info, warn};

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
