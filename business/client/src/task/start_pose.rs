//! 「整条任务最初从哪起步」的本地留痕（导航模式「返回起点」用）。
//!
//! 现场问题（2026-12）：任务在一个航点上失败 / 按「跳过继续」跳过以后，平台会在 20s 后
//! **重新下发**同一 `taskCode`（载荷带 `startIndex`，从断点继续）。新的一轮 runner 起步时
//! 读到的 `RobotState::standstill_pose()` 是**狗此刻站着的位置**——也就是那条异常航点 /
//! 重派起点。把这个位姿当成「返回起点」的目标，跑完整条路线后狗会回到**异常点**，而不是
//! 任务最开始出发的停车位。
//!
//! 所以这里把「本轮第一次从起点（`startIndex = 0`）出发时的位姿」按 `taskCode` 记下来，
//! 断点续跑时（`startIndex > 0`）优先沿用它：
//!
//! - **新一轮（`startIndex = 0`）写**：重新下发 / 第二天再跑都算新一轮，覆盖旧记录；
//! - **续跑（`startIndex > 0`）读**：自动重派 / 人工「从断点继续」都走这条；
//! - 读不到（老客户端没留过、换了客户端进程且没写盘、换了地图）→ 退回当前位姿，
//!   行为与加这个功能之前一致（宁可回得不理想，也不能因为读不到而不返程）。
//!
//! 与 `body_map_state` 一样是**尽力而为**：写盘失败只记日志，进程内的缓存仍然生效
//! （自动重派就在同一个进程里，20s 后就要用）。落盘位置跟着 `body_map_state` 的
//! `ROBODOG_STATE_FILE` / `/var/lib/robodog/` 目录，文件名 `task-start-poses.json`。

use crate::zhpro::protocol::Pose;
use serde::Deserialize;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

/// 最多留多少条任务记录：一场巡检几十条计划，留最近一批足够；
/// 超过就丢最久没写的，避免这个文件无限长大。
const MAX_RECORDS: usize = 32;

/// 一条「任务最初起步位姿」。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct StartPoseRecord {
    /// 任务编号（与平台 `taskCode` 一致）：同名任务重新下发 = 同一份计划
    task_code: String,
    /// 本体地图目录名（`FlightPlan::robot_map_dir`）：位姿是**地图系**的，
    /// 换了图这份坐标就没有意义，读的时候要能对得上。
    map: String,
    /// 第一次从起点出发时站的位置（地图系，含偏航）
    pose: Pose,
    /// 写入时间（Unix 秒）：只用于「超过上限时丢最旧的」
    saved_at: i64,
}

fn cache() -> &'static Mutex<Vec<StartPoseRecord>> {
    static CACHE: OnceLock<Mutex<Vec<StartPoseRecord>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(load_disk()))
}

/// 落盘路径：与 `body_map_state` 共用一个目录，换一个文件名。
fn path() -> Option<PathBuf> {
    crate::task::body_map_state::default_path()
        .map(|state| state.with_file_name("task-start-poses.json"))
}

fn load_disk() -> Vec<StartPoseRecord> {
    let Some(path) = path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_disk(records: &[StartPoseRecord]) {
    let Some(path) = path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if let Ok(text) = serde_json::to_string(records) {
        // 失败只记日志：板子只读 / 磁盘满都不该影响任务
        if let Err(error) = std::fs::write(&path, text) {
            tracing::warn!("任务起步位姿留痕写盘失败（{}）：{error}", path.display());
        }
    }
}

/// 记下「这条任务本轮从起点出发时站的位置」。
///
/// 只应由 `startIndex = 0` 的那一轮调用：断点续跑那一轮手里的位姿是**异常点**，
/// 记下去就正好是现场反馈的那个错（返回起点回到异常点）。
pub(crate) fn remember(task_code: &str, map: &str, pose: Pose) {
    let task_code = task_code.trim();
    if task_code.is_empty() {
        return;
    }
    let record = StartPoseRecord {
        task_code: task_code.to_string(),
        map: map.trim().to_string(),
        pose,
        saved_at: chrono::Local::now().timestamp(),
    };
    let mut guard = cache().lock().unwrap_or_else(|error| error.into_inner());
    upsert(&mut guard, record);
    save_disk(&guard);
}

/// 取「这条任务最初起步的位置」：只认同一张地图。
///
/// `map` 为空（老计划 / 拿不到本体目录名）时不做地图校验——宁可沿用旧位姿，
/// 也不要因为一个空字段就把它当成「换了图」而退回异常点。
pub(crate) fn recall(task_code: &str, map: &str) -> Option<Pose> {
    let task_code = task_code.trim();
    if task_code.is_empty() {
        return None;
    }
    let guard = cache().lock().unwrap_or_else(|error| error.into_inner());
    find(&guard, task_code, map.trim()).map(|record| record.pose)
}

/// 覆盖同名任务的旧记录，并裁到 [`MAX_RECORDS`] 条（纯函数，便于回归）。
fn upsert(records: &mut Vec<StartPoseRecord>, record: StartPoseRecord) {
    records.retain(|existing| existing.task_code != record.task_code);
    records.push(record);
    if records.len() > MAX_RECORDS {
        let overflow = records.len() - MAX_RECORDS;
        records.drain(0..overflow);
    }
}

/// 按任务号 + 地图找最近的一条（纯函数，便于回归）。
fn find<'a>(
    records: &'a [StartPoseRecord],
    task_code: &str,
    map: &str,
) -> Option<&'a StartPoseRecord> {
    records.iter().rev().find(|record| {
        record.task_code == task_code
            && (map.is_empty() || record.map.is_empty() || record.map == map)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(code: &str, map: &str, x: f64, saved_at: i64) -> StartPoseRecord {
        StartPoseRecord {
            task_code: code.to_string(),
            map: map.to_string(),
            pose: Pose::new(x, 0.0, 0.0),
            saved_at,
        }
    }

    #[test]
    fn a_new_round_overwrites_the_previous_start() {
        let mut records = vec![record("TK-1", "map-a", 1.0, 1)];
        upsert(&mut records, record("TK-1", "map-a", 9.0, 2));
        assert_eq!(records.len(), 1, "同一个任务只留一条");
        assert!((records[0].pose.position.x - 9.0).abs() < 1e-9);
    }

    #[test]
    fn recall_requires_the_same_map_unless_it_is_unknown() {
        let records = vec![record("TK-1", "map-a", 3.0, 1)];
        assert!(find(&records, "TK-1", "map-a").is_some());
        assert!(
            find(&records, "TK-1", "map-b").is_none(),
            "换了图坐标就没意义"
        );
        assert!(find(&records, "TK-1", "").is_some(), "不知道图时不卡");
        // 记录里没有图（老版本写的）：也不卡
        let legacy = vec![record("TK-1", "", 3.0, 1)];
        assert!(find(&legacy, "TK-1", "map-a").is_some());
    }

    #[test]
    fn the_oldest_records_are_dropped_past_the_limit() {
        let mut records = Vec::new();
        for index in 0..(MAX_RECORDS + 3) {
            upsert(
                &mut records,
                record(&format!("TK-{index}"), "map-a", 0.0, index as i64),
            );
        }
        assert_eq!(records.len(), MAX_RECORDS);
        assert!(
            find(&records, "TK-0", "map-a").is_none(),
            "最旧的记录应该被裁掉"
        );
        assert!(find(&records, &format!("TK-{}", MAX_RECORDS + 2), "map-a").is_some());
    }
}
