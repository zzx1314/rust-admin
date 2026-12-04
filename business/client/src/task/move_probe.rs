//! 「本体空闲时在动」的采样留痕：判 `manual_drive_at` 到底是**人真的在开狗**，
//! 还是 1315 `speed` 的一帧噪声。
//!
//! 为什么需要（2026-12-04 现场）：任务结束后几乎每次人工下发都打
//! 「本体 Ns 前被人工遥控过」。2026-12-03 的修法是一次 `1302 cmd=62` + `4030` 全量重定位
//! （10~40s，且每载一次就是 6.5~8.8 GB 地图；11:38 那次直接把 `robot_localization`
//! 顶到 OOM）。现在留痕只值一发 `1302 cmd=62`——定位已就绪且同图时**不再重载地图**
//! （切完看一眼 `5009`，真被重置了才退回去载图）。但现场不一定每次都有人开狗：判据只是
//! 「一帧 `speed ≥ 0.05 m/s` / `yaw ≥ 0.15 rad/s` / 里程涨 ≥ 5cm」，**单帧抖动也会留痕，
//! 而且不过期**。
//!
//! 所以先把证据收起来（**不改判据**）：每次留痕记一行（journal INFO + JSONL），
//! 真正能分辨噪声与真开狗的是这几个字段：
//!
//! - `frames`：连续第几帧在动。1315 是 1 Hz，真开狗至少 2~3 帧，噪声通常只有 1 帧；
//! - `trigger`：是 `speed` 还是 `mile_data` 触发的（`.246` 的 `mile_data` 恒 0，
//!   只有 `speed` 会触发）；
//! - `speed` / `mile` / `mileDelta`：原始读数，用来判阈值是否定得太低；
//! - `idleS`：本体空闲了多久才「动」的（刚终态就动多半是收尾残余 / 噪声）；
//! - `motion` / `ctrl` / `mode` / `loc` / `map`：当时的本体状态。
//!
//! 落盘位置：与 [`crate::task::body_map_state`] 同一目录（`ROBODOG_STATE_FILE` 的目录 >
//! `/var/lib/robodog` > 系统临时目录）下的 `move-probe.jsonl`，超过 [`MAX_BYTES`]
//! 轮转成 `move-probe.jsonl.1`。写不进去只记 debug：这条链路绝不影响任务。
//!
//! 采集够了再决定要不要收紧判据（例如连续 ≥2 帧才算、任务终态后 N 秒内不算）——
//! 不要反过来先改判据：现场「人开完狗、下一次任务底盘不动」是 2026-12-03 踩过的坑
//! （见 `task::state::RobotState::manual_drive_at`）。

use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use tracing::debug;
use tracing::info;
use tracing::warn;

/// 轮转阈值：一行约 250 B，256 KB ≈ 1000 次留痕，够现场跑很多天
const MAX_BYTES: u64 = 256 * 1024;

/// 一次「本体空闲时在动」的采样
pub(crate) struct MoveSample<'a> {
    /// 连续第几帧在动（1 = 只看到这一帧）
    pub(crate) frames: u32,
    /// 触发源：`speed` / `mile`
    pub(crate) trigger: &'static str,
    /// 本体空闲了多久
    pub(crate) idle_for: Option<std::time::Duration>,
    /// 1315 `speed{x,y,yaw}`（m/s / rad/s），没有该字段时为 `None`
    pub(crate) speed: Option<[f64; 3]>,
    /// 1315 `mile_data` 与这一帧的增量
    pub(crate) mile: Option<(f64, f64)>,
    pub(crate) motion: Option<&'a str>,
    pub(crate) ctrl_source: Option<i64>,
    pub(crate) mode: Option<&'a str>,
    pub(crate) loc_status: i64,
    pub(crate) active_map: Option<&'a str>,
}

impl MoveSample<'_> {
    /// 一行 JSON（落盘用）
    fn to_json(&self) -> String {
        json!({
            "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            "frames": self.frames,
            "trigger": self.trigger,
            "idleS": self.idle_for.map(|value| value.as_secs_f64()),
            "speed": self.speed.map(|[x, y, yaw]| json!({ "x": x, "y": y, "yaw": yaw })),
            "mile": self.mile.map(|(mile, _)| mile),
            "mileDelta": self.mile.map(|(_, delta)| delta),
            "motion": self.motion,
            "ctrl": self.ctrl_source,
            "mode": self.mode,
            "loc": self.loc_status,
            "map": self.active_map,
        })
        .to_string()
    }

    /// 日志里的一行人话（不含 JSON 细节，扫 journal 时好看）
    pub(crate) fn summary(&self) -> String {
        let speed = match self.speed {
            Some([x, y, yaw]) => format!("speed={x:.3}/{y:.3}/{yaw:.3}"),
            None => "speed=-".to_string(),
        };
        let mile = match self.mile {
            Some((mile, delta)) => format!("mile={mile:.2}({:+.3})", delta),
            None => "mile=-".to_string(),
        };
        let idle = self
            .idle_for
            .map(|value| format!("空闲 {}s", value.as_secs()))
            .unwrap_or_else(|| "空闲 -".to_string());
        format!(
            "第 {} 帧/{}，{speed}，{mile}，{idle}，motion={} ctrl={:?} mode={:?} loc={} map={}",
            self.frames,
            self.trigger,
            self.motion.unwrap_or("-"),
            self.ctrl_source,
            self.mode,
            self.loc_status,
            self.active_map.unwrap_or("-"),
        )
    }

    /// 记一行：journal（INFO）+ JSONL（尽量落盘）
    pub(crate) fn record(&self) {
        let line = self.to_json();
        // journal 只打「第一帧 / 每 10 帧」：真开一趟 1 Hz 会有几百帧，全打只是噪点；
        // 每一帧都在 JSONL 里（`move-probe.jsonl`），要看连续读数去那里。
        if self.frames == 1 || self.frames.is_multiple_of(10) {
            info!("本体空闲时在动 → 记人工驾驶留痕（{}）", self.summary());
        }
        if self.frames == 1 {
            // 单帧最可疑：1315 是 1 Hz，真开狗几乎不会只出现一帧
            warn!(
                "人工驾驶留痕只有 1 帧（可能是 1315 `speed` 噪声）：下一次派单仍会按「遥控过」\
                 先切导航模式（定位已就绪、同图时不重载地图）；采样见 move-probe.jsonl"
            );
        }
        append(&line);
    }
}

/// 追加一行到 `move-probe.jsonl`（与 `body_map_state` 同目录）
fn append(line: &str) {
    let Some(dir) = state_dir() else {
        return;
    };
    let path = dir.join("move-probe.jsonl");
    // 超过阈值就轮转一次：板子上的存储只增不减，宁可直接覆盖上一份
    if std::fs::metadata(&path)
        .map(|meta| meta.len() >= MAX_BYTES)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&path, dir.join("move-probe.jsonl.1"));
    }
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(error) = result {
        debug!(
            "人工驾驶采样落盘失败（{}）：{error}（只影响排查，任务照常）",
            path.display()
        );
    }
}

/// 采样文件的目录：跟「载图留痕」同一处（`ROBODOG_STATE_FILE` 的目录）
fn state_dir() -> Option<PathBuf> {
    let state = crate::task::body_map_state::default_path()?;
    let dir = state.parent()?.to_path_buf();
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(frames: u32, idle_s: u64) -> MoveSample<'static> {
        MoveSample {
            frames,
            trigger: "speed",
            idle_for: Some(std::time::Duration::from_secs(idle_s)),
            speed: Some([0.061, 0.0, 0.0]),
            mile: Some((0.0, 0.0)),
            motion: Some("walk"),
            ctrl_source: Some(1),
            mode: Some("remote"),
            loc_status: 100,
            active_map: Some("2026_11_27_09_54_17"),
        }
    }

    /// 落盘的是结构化 JSON：`frames` / `trigger` / 原始读数都要在（现场据此判噪声）
    #[test]
    fn json_line_keeps_the_fields_that_tell_noise_from_a_real_drive() {
        let line = sample(3, 51).to_json();
        let value: serde_json::Value = serde_json::from_str(&line).expect("必须是合法 JSON");
        assert_eq!(value["frames"], json!(3));
        assert_eq!(value["trigger"], json!("speed"));
        assert_eq!(value["idleS"], json!(51.0));
        assert_eq!(value["speed"]["x"], json!(0.061));
        assert_eq!(value["motion"], json!("walk"));
        assert_eq!(value["ctrl"], json!(1));
        assert_eq!(value["mode"], json!("remote"));
        assert_eq!(value["loc"], json!(100));
        assert_eq!(value["map"], json!("2026_11_27_09_54_17"));
    }

    #[test]
    fn summary_is_readable_without_the_json() {
        let text = sample(1, 3).summary();
        assert!(text.contains("第 1 帧/speed"), "{text}");
        assert!(text.contains("motion=walk"), "{text}");
        assert!(text.contains("空闲 3s"), "{text}");
    }
}
