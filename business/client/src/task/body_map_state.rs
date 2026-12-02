//! 「本体此刻载的是哪张图」的本地留痕。
//!
//! 5009 里**没有**地图字段（协议 §2.6 只有 `robot.task_state` / `robot.loc_state`），所以
//! 「本体载的是不是这条路线绑的图」只存在我们自己的内存里（`RobotState::active_map`）。
//! 客户端一重启（升级 / systemd 拉起 / 网络断了重连）这份记忆就没了，派单守卫只能判
//! 「不知道」→ 无条件走一次 `4030` 载图重定位：现场 10~30s（走廊 / 特征重复的路段 90s+），
//! 而设备很可能一动都没动过。这就是「升级完点了开始执行、狗半天才动」的主要来源。
//!
//! 所以把 `(本体 boot_id, 地图)` 落一个小 JSON，重启后**三个条件同时成立**才认：
//!
//! 1. `boot_id` 与落盘时一致（算法节点没重启过 —— 载的图还是它载的那张）；
//! 2. `loc_state.status` 已经收敛到 `100`（定位真的可用，不是「记着载过」而已）；
//! 3. 这张图还在本体的 4013 列表里（不知道列表时不算违反）。
//!
//! 边界（都是「认错了会怎样」的兜底）：
//! - **boot_id 对不上**（本体重启 / `dog_task` 重启 / 换了图）→ 不认，老老实实重定位；
//! - **定位没收敛** → 不认；
//! - **写盘失败**（板子只读 / 目录建不出来）→ 只记日志，功能退化成「重启后重定位一次」；
//! - **认错了**（客户端停机期间有人用遥控器换了图）→ 后果只是「没在派单前提前拦下来」：
//!   巡检 `5000 kind=4` 起步时本体自己还会 `load_localization_map` + `capture_origin_pose`，
//!   5009 上能看到 `patrol.localizing`，不会再出现「在错图上跑完整条航线才报错」。
//!
//! 落盘位置：`ROBODOG_STATE_FILE` 显式指定 > `/var/lib/robodog/state.json`（板子上的
//! systemd 单元以 root 跑，目录会自动建）> 系统临时目录（开发机 / 模拟器）。

use serde::Deserialize;
use serde::Serialize;
use std::path::Path;
use std::path::PathBuf;
use tracing::debug;
use tracing::warn;

/// 落盘内容。只留「恢复判断需要的最小集」：多一个字段就多一种对不上的可能。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ActiveMapRecord {
    /// 本体算法节点（ALG）的 `boot_id`：变了就说明载图状态不可考
    pub(crate) boot_id: String,
    /// 最后确认载入的地图（业务地图 ID 或本体目录名，`map_matches` 两种都认）
    pub(crate) map: String,
    /// 最近一次「我们希望本体载的那张图」：派单 / 重定位都会写（失败也写）。
    ///
    /// 与 `map` 的区别是「想让它载」vs「确认已经载进去了」：看门狗发现定位不健康时
    /// 就是拿它去自动重新载图（现场不会有人等，正是启动自检 / 空闲时自愈的输入）。
    #[serde(default)]
    pub(crate) target: String,
}

/// 默认落盘路径：优先能用 root 写的固定位置，退到系统临时目录。
///
/// 显式 `ROBODOG_STATE_FILE` 永远优先（现场可以指到 `/opt/robodog` 之类）；
/// 两个都不可用时返回 `None` = 不做留痕（行为与加这个功能之前一致）。
pub(crate) fn default_path() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("ROBODOG_STATE_FILE") {
        let raw = raw.trim();
        if !raw.is_empty() {
            return Some(PathBuf::from(raw));
        }
    }
    let preferred = PathBuf::from("/var/lib/robodog/state.json");
    if writable_target(&preferred) {
        return Some(preferred);
    }
    let fallback = std::env::temp_dir().join("robodog-state.json");
    writable_target(&fallback).then_some(fallback)
}

/// 父目录能不能建 / 能不能写（不真的写文件，免得留下垃圾）
fn writable_target(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    // 目录存在即可：真正的写盘错误在 [`save`] 里只记日志
    parent.is_dir()
}

/// 读落盘记录：文件不存在 / 内容坏掉都返回 `None`（不刷 WARN，老现场本来就没有）
pub(crate) fn load(path: &Path) -> Option<ActiveMapRecord> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<ActiveMapRecord>(&text) {
        // `map` 空但 `target` 有值也算有效：那是「想让它载这张、但还没确认载进去」
        Ok(record) if !record.map.trim().is_empty() || !record.target.trim().is_empty() => {
            Some(record)
        }
        Ok(_) => None,
        Err(error) => {
            debug!(
                "本体载图留痕解析失败（{}）：{error}，当作没有记录",
                path.display()
            );
            None
        }
    }
}

/// 写落盘记录：失败只记日志（板子只读 / 磁盘满都不该影响派单）
///
/// 失败只 WARN 一次：这条链路每条任务前都会走一次，刷屏没有信息量。
///
/// `map` = 最后**确认载入**的图（可能为空：还没确认过），`target` = **想让它载**的图。
pub(crate) fn save(path: &Path, boot_id: Option<&str>, map: &str, target: &str) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let map = map.trim();
    let target = target.trim();
    if map.is_empty() && target.is_empty() {
        return;
    }
    let record = ActiveMapRecord {
        // 还没有 5009（刚启动就下发地图）时留空：空字符串永远对不上真实 boot_id，
        // 等价于「不认这份记录」，比写一个猜的值安全。
        boot_id: boot_id.unwrap_or_default().to_string(),
        map: map.to_string(),
        target: target.to_string(),
    };
    let Ok(text) = serde_json::to_string(&record) else {
        return;
    };
    let failed = path
        .parent()
        .map(|parent| std::fs::create_dir_all(parent).is_err())
        .unwrap_or(false)
        || std::fs::write(path, text).is_err();
    if failed && !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        warn!(
            "本体载图留痕写盘失败（{}）：目录不可写或磁盘已满（重启后会多做一次全量重定位）",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("robodog-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir.join(name)
    }

    #[test]
    fn record_round_trips() {
        let path = temp_path("round-trip.json");
        save(&path, Some("boot-1"), "MAP-ZJ-01@v2.1", "MAP-ZJ-01@v2.1");
        let record = load(&path).expect("应该读得回来");
        assert_eq!(record.boot_id, "boot-1");
        assert_eq!(record.map, "MAP-ZJ-01@v2.1");
        assert_eq!(record.target, "MAP-ZJ-01@v2.1");
        let _ = std::fs::remove_file(&path);
    }

    /// 只记「想让它载的那张」（还没确认载进去，比如派单时重定位失败了）也是有效记录：
    /// 启动自检 / 看门狗就是靠它去自动载图
    #[test]
    fn target_only_record_is_valid() {
        let path = temp_path("target-only.json");
        save(&path, Some("boot-1"), "", "MAP-ZJ-01@v2.1");
        let record = load(&path).expect("只有 target 也算有效");
        assert_eq!(record.map, "");
        assert_eq!(record.target, "MAP-ZJ-01@v2.1");
        let _ = std::fs::remove_file(&path);
    }

    /// 两个都空（刚装上、还没派过单）不写文件，读的时候也就是「没有记录」
    #[test]
    fn nothing_known_writes_nothing() {
        let path = temp_path("empty.json");
        let _ = std::fs::remove_file(&path);
        save(&path, None, "", "  ");
        assert!(!path.exists(), "没东西可记就别落盘");
        assert!(load(&path).is_none());
    }

    /// 坏文件 / 空地图名一律当「没有记录」：宁可重定位一次，也不要拿脏值去跳过守卫
    #[test]
    fn broken_or_empty_record_is_ignored() {
        let path = temp_path("broken.json");
        std::fs::write(&path, "not json").expect("写坏文件");
        assert!(load(&path).is_none());

        let path = temp_path("empty-map.json");
        std::fs::write(&path, r#"{"boot_id":"b","map":"  ","target":""}"#).expect("写空地图名");
        assert!(load(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// 没有 boot_id 时写出来的记录永远对不上（等价「不认」），不会误判成「载的就是这张图」
    #[test]
    fn record_without_boot_id_never_matches() {
        let path = temp_path("no-boot.json");
        save(&path, None, "MAP-ZJ-01@v2.1", "MAP-ZJ-01@v2.1");
        let record = load(&path).expect("文件本身是有效的");
        assert!(record.boot_id.is_empty());
        assert_ne!(record.boot_id, "boot-1");
        let _ = std::fs::remove_file(&path);
    }
}
