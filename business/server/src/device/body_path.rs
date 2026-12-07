//! 本体自己规划的路径（`1405 kLocalPath` / `1407 kGlobalPath`）与执行期位姿的进程内缓存。
//!
//! 数据从设备客户端的 `path` / `body_pose` 两条 WS 消息进来（客户端见
//! `client/src/task/body_path.rs`），任务监控地图据此画「本体打算怎么走」那条线。
//!
//! **不落库**，理由和 `media_config` / `wait_states` 一样：
//! - 这是 1Hz 的瞬态数据（一条路径能上千个点），落进 SQLite 只会把库写胖，
//!   而且对账 / 回放都不需要它——真正要留的是航点进度（`tasks.last_waypoint_index`）；
//! - 丢了只影响「这一次少画一条线」：下一次「规划更新」推过来就补上了。
//!
//! 三条口径（现场最容易踩错的三个地方）：
//! 1. **按任务号认领**：记录里存 `taskCode`，查询时任务号对不上就返回空 ——
//!    否则上一轮巡检的路径会画在新一轮的地图上，看着像「狗要绕到上一轮的地方去」；
//! 2. **会过期**：一条路径超过 [`STALE_MS`] 没更新就不再返回（本体 1Hz 推，
//!    断了就是没数据了），不能让一条冻结的线永远挂在页面上。⚠️ 1405/1407 其实是
//!    **「规划更新时」推送**的事件，形状不变的规划可能几十秒都不来新帧，所以客户端
//!    按 `PATH_KEEPALIVE_MS`（20 s）保活重发一次（`client/src/task/body_path.rs`）；
//!    这里的 60 s 只应该在本体 / 客户端真的静默时触发，改两端时别把这两个数凑反。
//! 3. **`frame` 原样带出**：局部路径在 nav2 里常在 `odom` 系，那种帧不能叠在
//!    栅格地图上（会整体偏掉），由前端按 `frame` 决定画不画，服务端不做假设。

use chrono::Local;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use tracing::debug;

/// 一条路径超过这么久没更新就不再返回（毫秒）
pub const STALE_MS: i64 = 60_000;
/// 记录最多堆这么久：设备离线 / 任务结束后没人读，防止内存里越攒越多
const KEEP_MS: i64 = 10 * 60_000;

/// 一条被缓存下来的路径
#[derive(Debug, Clone, Default)]
struct Tracked {
    frame: String,
    points: Vec<[f64; 2]>,
    at_ms: i64,
}

/// 执行期位姿（`1401`，任务执行时客户端按 1Hz 转发）
#[derive(Debug, Clone, Copy)]
struct Pose {
    x: f64,
    y: f64,
    yaw: f64,
    at_ms: i64,
}

/// 一台设备的路径 / 位姿记录
#[derive(Debug, Clone, Default)]
struct Record {
    task_code: Option<String>,
    nav_task_id: Option<String>,
    global: Tracked,
    local: Tracked,
    pose: Option<Pose>,
    updated_ms: i64,
}

/// 返回给前端的一条路径快照（空记录也是一个合法的空对象，前端不用判 null）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyPathView {
    pub device_id: String,
    /// 这条路径属于哪个业务任务（`TK-…`）；为空 = 本体还没上报
    pub task_code: Option<String>,
    /// 本体当前那条导航任务号（排查用：同一业务任务可能分几段下发）
    pub nav_task_id: Option<String>,
    /// 全局规划路径（整段、绕开静态障碍）
    pub global: BodyPathTrack,
    /// 局部规划路径（未来一两秒），排障用
    pub local: BodyPathTrack,
    /// 执行期位姿：比心跳（默认 10s）新得多，用来画移动中的狗
    pub pose: Option<BodyPoseView>,
}

/// 一条路径：**坐标系跟着自己走**（全局一般在 `map`，局部在 nav2 里常是 `odom`，
/// 两条可能是不同的帧，所以不能合成一个顶层 `frame`）
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyPathTrack {
    /// `map`（能叠在栅格地图上）/ `odom`（不能，会整体偏掉）/ 为空 = 没有数据
    pub frame: Option<String>,
    /// 路径点，地图米制 `[[x, y], …]`
    pub points: Vec<[f64; 2]>,
    /// 这条路径最后一次更新（本地时间，页面显示「多久前」）
    pub at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyPoseView {
    pub x: f64,
    pub y: f64,
    /// 偏航角（弧度，地图米制）
    pub yaw: f64,
    pub at: Option<String>,
}

impl BodyPathView {
    fn empty(device_id: &str) -> Self {
        Self {
            device_id: device_id.to_string(),
            task_code: None,
            nav_task_id: None,
            global: BodyPathTrack::default(),
            local: BodyPathTrack::default(),
            pose: None,
        }
    }
}

/// 进程内路径缓存（`AppState` → `Caches` 上的一个字段）
#[derive(Debug, Default)]
pub struct BodyPathCache(Mutex<HashMap<String, Record>>);

impl BodyPathCache {
    /// 设备客户端上报了一条路径（`path` 消息：已按 1Hz 节流、去重、降采样）
    pub fn on_path(&self, device_id: &str, payload: &Value) {
        let Some(kind) = text(payload, "kind") else {
            debug!("path 消息缺少 kind，忽略");
            return;
        };
        let Some(task_code) = text(payload, "taskCode") else {
            return;
        };
        let points = points_of(payload);
        if points.is_empty() {
            return;
        }
        let frame = text(payload, "frame").unwrap_or_else(|| "map".to_string());
        let now = now_ms();
        let Ok(mut map) = self.0.lock() else {
            return;
        };
        let record = map.entry(device_id.to_string()).or_default();
        record.switch_task(&task_code);
        record.task_code = Some(task_code);
        record.nav_task_id = text(payload, "navTaskId");
        record.updated_ms = now;
        let track = match kind.as_str() {
            "global" => &mut record.global,
            "local" => &mut record.local,
            other => {
                debug!("未知的路径类型 {other}，忽略");
                return;
            }
        };
        track.frame = frame;
        track.points = points;
        track.at_ms = now;
        evict(&mut map);
    }

    /// 设备客户端上报了一帧执行期位姿（`body_pose` 消息）
    pub fn on_pose(&self, device_id: &str, payload: &Value) {
        let Some(task_code) = text(payload, "taskCode") else {
            return;
        };
        let (Some(x), Some(y)) = (number(payload, "x"), number(payload, "y")) else {
            return;
        };
        let yaw = number(payload, "yaw").unwrap_or(0.0);
        let now = now_ms();
        let Ok(mut map) = self.0.lock() else {
            return;
        };
        let record = map.entry(device_id.to_string()).or_default();
        record.switch_task(&task_code);
        record.task_code = Some(task_code);
        record.pose = Some(Pose {
            x,
            y,
            yaw,
            at_ms: now,
        });
        record.updated_ms = now;
        evict(&mut map);
    }

    /// 取快照：`task_code` 给了就必须对上（前端按当前任务查，防止画到上一轮的路径）
    pub fn snapshot(&self, device_id: &str, task_code: Option<&str>) -> BodyPathView {
        let now = now_ms();
        let Ok(map) = self.0.lock() else {
            return BodyPathView::empty(device_id);
        };
        let Some(record) = map.get(device_id) else {
            return BodyPathView::empty(device_id);
        };
        if let Some(wanted) = task_code.map(str::trim).filter(|code| !code.is_empty())
            && record.task_code.as_deref() != Some(wanted)
        {
            return BodyPathView::empty(device_id);
        }
        let global = fresh(&record.global, now);
        let local = fresh(&record.local, now);
        let pose = record
            .pose
            .filter(|pose| now - pose.at_ms <= STALE_MS)
            .map(|pose| BodyPoseView {
                x: pose.x,
                y: pose.y,
                yaw: pose.yaw,
                at: Some(stamp(pose.at_ms)),
            });
        BodyPathView {
            device_id: device_id.to_string(),
            task_code: record.task_code.clone(),
            nav_task_id: record.nav_task_id.clone(),
            global,
            local,
            pose,
        }
    }

    /// 清掉一台设备的记录（任务终态 / 设备离线）
    pub fn clear(&self, device_id: &str) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(device_id);
        }
    }

    /// 缓存里的设备数（测试用）
    pub fn tracked_devices(&self) -> usize {
        self.0.lock().map(|map| map.len()).unwrap_or(0)
    }
}

impl Record {
    /// 换了一条业务任务：上一轮的路径不再适用（旧任务号匹配不上，但没必要留着）
    fn switch_task(&mut self, task_code: &str) {
        if self.task_code.as_deref() == Some(task_code) {
            return;
        }
        self.global = Tracked::default();
        self.local = Tracked::default();
        self.pose = None;
        self.nav_task_id = None;
    }
}

/// 过期的那条路径不再返回（位姿同理，见 [`BodyPathCache::snapshot`]）
fn fresh(track: &Tracked, now: i64) -> BodyPathTrack {
    if track.at_ms > 0 && now - track.at_ms <= STALE_MS {
        BodyPathTrack {
            frame: (!track.frame.is_empty()).then(|| track.frame.clone()),
            points: track.points.clone(),
            at: Some(stamp(track.at_ms)),
        }
    } else {
        BodyPathTrack::default()
    }
}

/// 顺手回收很久没动过的记录（每次写入做一次，成对 O(n) 可接受，n = 在线设备数）
fn evict(map: &mut HashMap<String, Record>) {
    let now = now_ms();
    map.retain(|_, record| now - record.updated_ms <= KEEP_MS);
}

fn points_of(payload: &Value) -> Vec<[f64; 2]> {
    let Some(list) = payload.get("points").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|point| {
            let pair = point.as_array()?;
            let x = pair.first()?.as_f64().filter(|x| x.is_finite())?;
            let y = pair.get(1)?.as_f64().filter(|y| y.is_finite())?;
            Some([x, y])
        })
        .collect()
}

fn text(payload: &Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn number(payload: &Value, key: &str) -> Option<f64> {
    payload
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

/// 毫秒时间戳 → 本地时间字符串（与库里 `created_at` 同一格式，前端直接显示）
fn stamp(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|at| at.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn path_payload(task: &str, kind: &str, points: Value) -> Value {
        json!({
            "taskCode": task,
            "navTaskId": "nav-1",
            "kind": kind,
            "frame": "map",
            "points": points,
        })
    }

    #[test]
    fn path_and_pose_land_on_the_same_record() {
        let cache = BodyPathCache::default();
        cache.on_pose(
            "RD-1",
            &json!({"taskCode": "TK-1", "x": 1.0, "y": 2.0, "yaw": 0.5}),
        );
        cache.on_path(
            "RD-1",
            &path_payload("TK-1", "global", json!([[0.0, 0.0], [5.0, 5.0]])),
        );
        let view = cache.snapshot("RD-1", Some("TK-1"));
        assert_eq!(view.task_code.as_deref(), Some("TK-1"));
        assert_eq!(view.global.frame.as_deref(), Some("map"));
        assert_eq!(view.global.points, vec![[0.0, 0.0], [5.0, 5.0]]);
        assert!(view.global.at.is_some());
        let pose = view.pose.expect("位姿要在");
        assert_eq!((pose.x, pose.y), (1.0, 2.0));
    }

    #[test]
    fn a_path_from_the_previous_task_is_not_served() {
        let cache = BodyPathCache::default();
        cache.on_path(
            "RD-1",
            &path_payload("TK-old", "global", json!([[0.0, 0.0], [1.0, 1.0]])),
        );
        let view = cache.snapshot("RD-1", Some("TK-new"));
        assert!(
            view.global.points.is_empty(),
            "任务号对不上不能画: {view:?}"
        );
        // 不指定任务号（排查 / 运维手查）仍能拿到
        assert!(!cache.snapshot("RD-1", None).global.points.is_empty());
    }

    #[test]
    fn a_new_task_drops_the_previous_path() {
        let cache = BodyPathCache::default();
        cache.on_path(
            "RD-1",
            &path_payload("TK-1", "global", json!([[0.0, 0.0], [1.0, 1.0]])),
        );
        cache.on_pose(
            "RD-1",
            &json!({"taskCode": "TK-2", "x": 9.0, "y": 9.0, "yaw": 0.0}),
        );
        let view = cache.snapshot("RD-1", Some("TK-2"));
        assert!(view.global.points.is_empty(), "换任务后旧路径必须清掉");
        assert_eq!(view.task_code.as_deref(), Some("TK-2"));
    }

    #[test]
    fn a_frozen_path_expires() {
        let cache = BodyPathCache::default();
        cache.on_path(
            "RD-1",
            &path_payload("TK-1", "global", json!([[0.0, 0.0], [1.0, 1.0]])),
        );
        // 手工把时间戳往前挪，模拟「本体不再推路径」
        {
            let mut map = cache.0.lock().expect("锁没中毒");
            let record = map.get_mut("RD-1").expect("记录在");
            record.global.at_ms -= STALE_MS + 1_000;
            record.updated_ms -= STALE_MS + 1_000;
        }
        assert!(
            cache
                .snapshot("RD-1", Some("TK-1"))
                .global
                .points
                .is_empty()
        );
    }

    #[test]
    fn local_and_global_keep_their_own_frames() {
        let cache = BodyPathCache::default();
        cache.on_path("RD-1", &path_payload("TK-1", "global", json!([[0.0, 0.0]])));
        cache.on_path(
            "RD-1",
            &json!({
                "taskCode": "TK-1",
                "kind": "local",
                "frame": "odom",
                "points": [[0.1, 0.2], [0.3, 0.4]],
            }),
        );
        let view = cache.snapshot("RD-1", Some("TK-1"));
        assert_eq!(view.local.points, vec![[0.1, 0.2], [0.3, 0.4]]);
        // 坐标系跟着每条路径自己走：局部在 odom（前端据此不叠到栅格地图上），
        // 全局仍在 map（可以画）
        assert_eq!(view.local.frame.as_deref(), Some("odom"));
        assert_eq!(view.global.frame.as_deref(), Some("map"));
    }

    #[test]
    fn clear_removes_the_device() {
        let cache = BodyPathCache::default();
        cache.on_path("RD-1", &path_payload("TK-1", "global", json!([[0.0, 0.0]])));
        assert_eq!(cache.tracked_devices(), 1);
        cache.clear("RD-1");
        assert_eq!(cache.tracked_devices(), 0);
        assert!(
            cache
                .snapshot("RD-1", Some("TK-1"))
                .global
                .points
                .is_empty()
        );
    }

    #[test]
    fn non_map_points_are_dropped() {
        let cache = BodyPathCache::default();
        cache.on_path(
            "RD-1",
            &path_payload("TK-1", "global", json!([[0.0, 0.0], ["x", 1], [1.0]])),
        );
        assert_eq!(
            cache.snapshot("RD-1", Some("TK-1")).global.points,
            vec![[0.0, 0.0]]
        );
    }
}
