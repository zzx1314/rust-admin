//! 本体自己规划的路径（`1405 kLocalPath` / `1407 kGlobalPath`）→ 平台的 `path` 消息。
//!
//! 为什么要它：任务监控地图上画的「航点直连线」只是**我们下发的计划**；本体真正打算
//! 怎么走（绕开墙、绕开走廊里的障碍）只有它自己的规划器知道。协议 §2.2.2.4 把两条
//! 路径都推在 bulkdata 通道上（`data.poses[]`，`header.frame_id` 一般是 `map`，与下发
//! `goals[].position` 同一坐标系），平台画上去就能回答现场最常问的那句
//! 「它为什么绕这么大一圈」。
//!
//! 三条约束（都是为了让这条可选数据不拖累任务执行）：
//! - **只在有业务任务执行上下文时上报**：平台按任务号认领路径，没有任务号的路径
//!   谁也画不出来；任务终态后不再发（平台侧也会清）；
//! - **1Hz 节流 + 去重**：本体「规划更新」时会连着推好几帧，长直道上还会每帧重算，
//!   原样转发等于每秒几十 KB 的 4G 流量换一条形状没变的线；
//! - **降采样**：全局路径能到上千个点，单帧压到 [`MAX_POINTS`] 以内（等间隔抽样，
//!   末点必留），画出来看不出差别。
//!
//! 局部路径（1405）只做排障用：它只覆盖狗前面几米、每个控制周期都重画，
//! 常显是一团抖动的毛刺（见 `business/docs/body-planned-path.md`）。

use crate::task::state::ActiveTask;
use serde_json::Value;
use serde_json::json;

/// 同一条路径两次上报的最小间隔（毫秒）
const PATH_MIN_INTERVAL_MS: i64 = 1000;
/// 单帧最多带多少个路径点（超出按等间隔抽样）
const MAX_POINTS: usize = 600;
/// 位姿上报的最小间隔（毫秒）：心跳默认 10s 一次，地图上的狗会一跳一跳
const POSE_MIN_INTERVAL_MS: i64 = 1000;

/// 两条路径：全局（1407）/ 局部（1405）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathKind {
    /// 全局规划：整段目标路线，绕开静态障碍
    Global,
    /// 局部规划：未来一两秒的可执行轨迹
    Local,
}

impl PathKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Local => "local",
        }
    }

    fn slot(self) -> usize {
        match self {
            Self::Global => 0,
            Self::Local => 1,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Sent {
    at_ms: i64,
    sig: u64,
}

/// 路径 / 位姿上报的节流与去重状态（每个客户端进程一份）
#[derive(Debug, Default)]
pub(crate) struct BodyPathReporter {
    /// 两条路径各自的「上次发送」
    last_path: [Option<Sent>; 2],
    last_pose: Option<Sent>,
    /// 上一次上报的任务号：换了任务就清节流痕迹，新任务的第一帧必须发出去
    task_code: Option<String>,
}

impl BodyPathReporter {
    /// 1405/1407 → `path` 载荷；`None` = 这一帧不用发。
    ///
    /// `task` 是当前业务任务上下文：没有就不发（见模块头第一条约束）。
    pub(crate) fn on_path(
        &mut self,
        kind: PathKind,
        data: &Value,
        now: i64,
        task: Option<&ActiveTask>,
    ) -> Option<Value> {
        let task = task.filter(|task| !task.task_code.is_empty())?;
        self.switch_task(&task.task_code);

        let points = parse_poses(data);
        // 空路径 = 规划器还没出结果 / 这一段走完了：不要把平台上的上一帧擦成空，
        // 等它下一次规划更新自然覆盖（任务结束由平台按终态清）
        if points.is_empty() {
            return None;
        }
        let frame = frame_of(data);
        let sig = signature(&frame, &points);
        let slot = kind.slot();
        if let Some(last) = self.last_path[slot] {
            // 形状没变就不发：`poses[]` 每帧重算，内容其实一模一样
            if last.sig == sig {
                return None;
            }
            if now - last.at_ms < PATH_MIN_INTERVAL_MS {
                return None;
            }
        }
        self.last_path[slot] = Some(Sent { at_ms: now, sig });

        Some(json!({
            "taskCode": task.task_code,
            "navTaskId": task.nav_task_id,
            "kind": kind.as_str(),
            "frame": frame,
            "points": points,
        }))
    }

    /// 1401 实时位姿 → `body_pose` 载荷；`None` = 这一帧不用发。
    ///
    /// 心跳（`heartbeat_interval`，默认 10s）里的 `position` 只能画个大概位置，
    /// 任务执行期间单独按 1Hz 补一条，地图上的狗才不是每 10s 瞬移一次。
    pub(crate) fn on_pose(
        &mut self,
        data: &Value,
        now: i64,
        task: Option<&ActiveTask>,
    ) -> Option<Value> {
        let task = task.filter(|task| !task.task_code.is_empty())?;
        self.switch_task(&task.task_code);
        if let Some(last) = self.last_pose
            && now - last.at_ms < POSE_MIN_INTERVAL_MS
        {
            return None;
        }

        let pose = data.get("pose")?;
        let position = pose.get("position")?;
        let x = number(position.get("x"))?;
        let y = number(position.get("y"))?;
        let yaw = pose.get("orientation").map(yaw_of).unwrap_or(0.0);
        self.last_pose = Some(Sent { at_ms: now, sig: 0 });

        Some(json!({
            "taskCode": task.task_code,
            "x": x,
            "y": y,
            "yaw": yaw,
        }))
    }

    fn switch_task(&mut self, task_code: &str) {
        if self.task_code.as_deref() == Some(task_code) {
            return;
        }
        self.task_code = Some(task_code.to_string());
        self.last_path = [None, None];
        self.last_pose = None;
    }
}

/// `data.poses[]` → `[[x, y], …]`（地图米）。
///
/// 元素形状按协议是 `{pose:{position:{x,y,z}}}`；有些固件把 `pose` 这层省了，
/// 两种都认，解析不出来的点直接丢（宁可少画几个点，也不要画到 (0,0)）。
fn parse_poses(data: &Value) -> Vec<[f64; 2]> {
    let Some(list) = data.get("poses").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut points: Vec<[f64; 2]> = list
        .iter()
        .filter_map(|item| {
            let position = item
                .get("pose")
                .and_then(|pose| pose.get("position"))
                .or_else(|| item.get("position"))?;
            let x = number(position.get("x"))?;
            let y = number(position.get("y"))?;
            Some([x, y])
        })
        .collect();
    downsample(&mut points, MAX_POINTS);
    points
}

/// 超长路径按等间隔抽样（末点必留，否则线画不到终点）
fn downsample(points: &mut Vec<[f64; 2]>, max: usize) {
    if points.len() <= max || max < 2 {
        return;
    }
    let step = points.len().div_ceil(max);
    let last = points[points.len() - 1];
    let mut kept = Vec::with_capacity(max);
    let mut index = 0;
    while index < points.len() {
        kept.push(points[index]);
        index += step;
    }
    if kept.last().copied() != Some(last) {
        kept.push(last);
    }
    *points = kept;
}

fn frame_of(data: &Value) -> String {
    data.get("header")
        .and_then(|header| header.get("frame_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|frame| !frame.is_empty())
        .unwrap_or("map")
        .to_string()
}

/// 路径形状指纹（坐标量化到厘米）：用来判断「这一帧和上一帧是不是同一条线」
fn signature(frame: &str, points: &[[f64; 2]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64; // FNV-1a
    let mut eat = |value: u64| {
        hash ^= value;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    };
    for byte in frame.as_bytes() {
        eat(u64::from(*byte));
    }
    eat(points.len() as u64);
    for [x, y] in points {
        eat((x * 100.0).round() as i64 as u64);
        eat((y * 100.0).round() as i64 as u64);
    }
    hash
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

/// 四元数 → 偏航角（弧度）：地图米制下的朝向，前端直接当角度画
fn yaw_of(orientation: &Value) -> f64 {
    let x = number(orientation.get("x")).unwrap_or(0.0);
    let y = number(orientation.get("y")).unwrap_or(0.0);
    let z = number(orientation.get("z")).unwrap_or(0.0);
    let w = number(orientation.get("w")).unwrap_or(1.0);
    (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(code: &str) -> ActiveTask {
        ActiveTask {
            task_code: code.to_string(),
            ..ActiveTask::default()
        }
    }

    fn global_frame(points: &[(f64, f64)]) -> Value {
        json!({
            "header": { "frame_id": "map" },
            "poses": points
                .iter()
                .map(|(x, y)| json!({"pose": {"position": {"x": x, "y": y, "z": 0.0}}}))
                .collect::<Vec<_>>(),
        })
    }

    #[test]
    fn global_path_becomes_a_path_payload() {
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        let frame = global_frame(&[(1.0, 2.0), (3.0, 4.0)]);
        let payload = reporter
            .on_path(PathKind::Global, &frame, 1_000, Some(&active))
            .expect("第一帧要发");
        assert_eq!(payload["taskCode"], "TK-1");
        assert_eq!(payload["kind"], "global");
        assert_eq!(payload["frame"], "map");
        assert_eq!(payload["points"], json!([[1.0, 2.0], [3.0, 4.0]]));
    }

    #[test]
    fn identical_shape_is_not_reported_twice() {
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        let frame = global_frame(&[(1.0, 2.0), (3.0, 4.0)]);
        assert!(
            reporter
                .on_path(PathKind::Global, &frame, 1_000, Some(&active))
                .is_some()
        );
        // 本体「规划更新」会连着推同样的形状：不重复上报
        assert!(
            reporter
                .on_path(PathKind::Global, &frame, 1_400, Some(&active))
                .is_none()
        );
        // 形状变了，但离上一次发送不到 1s：等下一帧（节流）
        let moved = global_frame(&[(1.0, 2.0), (3.0, 5.0)]);
        assert!(
            reporter
                .on_path(PathKind::Global, &moved, 1_600, Some(&active))
                .is_none()
        );
        assert!(
            reporter
                .on_path(PathKind::Global, &moved, 2_200, Some(&active))
                .is_some()
        );
    }

    #[test]
    fn a_new_task_is_reported_even_if_the_shape_matches() {
        let mut reporter = BodyPathReporter::default();
        let frame = global_frame(&[(1.0, 2.0), (3.0, 4.0)]);
        let first = task("TK-1");
        let second = task("TK-2");
        assert!(
            reporter
                .on_path(PathKind::Global, &frame, 1_000, Some(&first))
                .is_some()
        );
        // 换了任务：即使路径形状一样也必须发，否则新任务的地图是空的
        assert!(
            reporter
                .on_path(PathKind::Global, &frame, 1_100, Some(&second))
                .is_some()
        );
    }

    #[test]
    fn local_and_global_do_not_throttle_each_other() {
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        let global = global_frame(&[(1.0, 2.0)]);
        let local = global_frame(&[(1.0, 2.0), (1.5, 2.5)]);
        assert!(
            reporter
                .on_path(PathKind::Global, &global, 1_000, Some(&active))
                .is_some()
        );
        assert!(
            reporter
                .on_path(PathKind::Local, &local, 1_010, Some(&active))
                .is_some()
        );
    }

    #[test]
    fn empty_path_does_not_erase_the_last_one() {
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        assert!(
            reporter
                .on_path(
                    PathKind::Global,
                    &global_frame(&[(1.0, 2.0)]),
                    1_000,
                    Some(&active)
                )
                .is_some()
        );
        let empty = json!({"poses": []});
        assert!(
            reporter
                .on_path(PathKind::Global, &empty, 2_000, Some(&active))
                .is_none()
        );
    }

    #[test]
    fn nothing_is_reported_without_an_active_task() {
        let mut reporter = BodyPathReporter::default();
        let frame = global_frame(&[(1.0, 2.0)]);
        assert!(
            reporter
                .on_path(PathKind::Global, &frame, 1_000, None)
                .is_none()
        );
    }

    #[test]
    fn long_paths_are_downsampled_keeping_the_last_point() {
        let points: Vec<(f64, f64)> = (0..5_000).map(|i| (i as f64 * 0.1, 0.0)).collect();
        let parsed = parse_poses(&global_frame(&points));
        assert!(
            parsed.len() <= MAX_POINTS + 1,
            "点数应压到上限附近: {}",
            parsed.len()
        );
        assert_eq!(parsed[0], [0.0, 0.0]);
        let last = parsed[parsed.len() - 1];
        assert!(
            (last[0] - 499.9).abs() < 1e-6 && last[1] == 0.0,
            "末点必须保留: {last:?}"
        );
    }

    #[test]
    fn pose_is_throttled_to_one_per_second() {
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        let frame = json!({
            "pose": {"position": {"x": 1.5, "y": 2.5, "z": 0.0},
                     "orientation": {"x": 0.0, "y": 0.0, "z": 0.707, "w": 0.707}},
            "twist": {"linear": {"x": 0.0, "y": 0.0, "z": 0.0}},
        });
        let payload = reporter
            .on_pose(&frame, 1_000, Some(&active))
            .expect("第一帧要发");
        assert_eq!(payload["taskCode"], "TK-1");
        assert_eq!(payload["x"], 1.5);
        assert_eq!(payload["y"], 2.5);
        // 90° 附近的四元数 → yaw ≈ π/2
        let yaw = payload["yaw"].as_f64().expect("yaw 应是数字");
        assert!(
            (yaw - std::f64::consts::FRAC_PI_2).abs() < 0.02,
            "yaw={yaw}"
        );
        assert!(reporter.on_pose(&frame, 1_400, Some(&active)).is_none());
        assert!(reporter.on_pose(&frame, 2_200, Some(&active)).is_some());
    }

    #[test]
    fn missing_frame_id_falls_back_to_map() {
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        let frame = json!({"poses": [{"pose": {"position": {"x": 1.0, "y": 2.0}}}]});
        let payload = reporter
            .on_path(PathKind::Global, &frame, 1_000, Some(&active))
            .expect("要发");
        assert_eq!(payload["frame"], "map");
    }

    #[test]
    fn odom_frame_is_forwarded_as_is() {
        // 局部路径在 nav2 里常在 odom 系：照原样带上，平台据此决定画不画
        // （叠在栅格地图上会整体偏掉，见 `business/docs/body-planned-path.md`）
        let mut reporter = BodyPathReporter::default();
        let active = task("TK-1");
        let frame = json!({
            "header": {"frame_id": "odom"},
            "poses": [{"pose": {"position": {"x": 0.2, "y": 0.1}}}],
        });
        let payload = reporter
            .on_path(PathKind::Local, &frame, 1_000, Some(&active))
            .expect("要发");
        assert_eq!(payload["frame"], "odom");
    }
}
