//! 航点「停留时长」与「航点录像时长」的一致性。
//!
//! 客户端 `hold_at_point` 的停留口径是 `max(dwell, recordSeconds)`：航点录像配了
//! 300 s、停留只配 10 s 时，狗会实际停满 300 s（录完才走）。编辑器里两个数字对不上
//! 时，现场看到的是「AI 窗口 18 s 就结束了，狗一直卡在那儿」——保存时先把矛盾拦下来，
//! 让用户当场改：把停留时长调到 ≥ 录像时长，或把录像时长调小到 ≤ 停留时长。
//!
//! 只校验**航点动作**里的录像；航段录像不影响停留（起步开、到达下一个航点停）。

use serde_json::Value;

/// 与客户端 `record.rs` 同一套边界（航点录像 3~300 s）。
pub const MIN_POINT_RECORD_SECS: u64 = 3;
pub const MAX_POINT_RECORD_SECS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldConflict {
    /// 0 基航点下标（展示时写 P{index+1}）
    pub index: usize,
    pub name: String,
    pub dwell: u64,
    pub record: u64,
}

impl HoldConflict {
    fn label(&self) -> String {
        let name = if self.name.trim().is_empty() {
            "未命名"
        } else {
            self.name.trim()
        };
        format!("P{}「{name}」", self.index + 1)
    }
}

/// 路线里所有「停留时长 < 航点录像时长」的航点。
pub fn hold_conflicts(data: &Value) -> Vec<HoldConflict> {
    let Some(points) = data.get("points").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut conflicts = Vec::new();
    for (index, point) in points.iter().enumerate() {
        let dwell = point
            .get("dwell")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0) as u64;
        let name = point
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let record = point
            .get("actions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(action_record_seconds)
            .max()
            .unwrap_or(0);
        if record > dwell {
            conflicts.push(HoldConflict {
                index,
                name,
                dwell,
                record,
            });
        }
    }
    conflicts
}

/// 保存路线前的守卫：有矛盾就返回可直接展示给用户的 400 文案。
pub fn ensure_holds_valid(data: &Value) -> Result<(), String> {
    let conflicts = hold_conflicts(data);
    if conflicts.is_empty() {
        return Ok(());
    }
    let list = conflicts
        .iter()
        .map(|item| {
            format!(
                "{}停留 {}s < 录像 {}s",
                item.label(),
                item.dwell,
                item.record
            )
        })
        .collect::<Vec<_>>()
        .join("；");
    Err(format!(
        "航点停留时长小于航点录像时长：{list}。客户端实际停留按两者较长的算；\
         请把停留时长调到 ≥ 录像时长，或把录像时长调小到 ≤ 停留时长"
    ))
}

/// 航点动作里的录像时长：`recordSeconds` 优先，老数据从 `param` 文本里读
/// （与客户端 `actions::record` 的 `point_seconds` 同一口径，3~300 s）。
fn action_record_seconds(action: &Value) -> Option<u64> {
    let kind = action.get("type").and_then(Value::as_str).unwrap_or("");
    if !(kind.contains("录像") || kind.contains("摄像")) {
        return None;
    }
    let explicit = action
        .get("recordSeconds")
        .and_then(Value::as_u64)
        .filter(|value| *value > 0);
    let parsed = action
        .get("param")
        .and_then(Value::as_str)
        .and_then(seconds_from_param);
    explicit
        .or(parsed)
        .map(|seconds| seconds.clamp(MIN_POINT_RECORD_SECS, MAX_POINT_RECORD_SECS))
}

/// 从执行参数文本里抠秒数：「1080P / 25fps / 15s」→ 15；「航点录像 · 300 秒」→ 300。
fn seconds_from_param(param: &str) -> Option<u64> {
    let chars: Vec<char> = param.chars().collect();
    let mut current = String::new();
    for (index, ch) in chars.iter().enumerate() {
        if ch.is_ascii_digit() {
            current.push(*ch);
            continue;
        }
        if current.is_empty() {
            continue;
        }
        let next = chars.get(index + 1).copied();
        let unit_follows =
            ch.is_whitespace() || *ch == 's' || *ch == 'S' || *ch == '秒' || next == Some('s');
        if unit_follows && let Ok(value) = current.parse::<u64>() {
            return Some(value);
        }
        current.clear();
    }
    current.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn point(name: &str, dwell: i64, action: Value) -> Value {
        json!({"name": name, "x": 1.0, "y": 2.0, "dwell": dwell, "actions": [action]})
    }

    #[test]
    fn record_longer_than_dwell_is_reported_with_the_point_name() {
        let data = json!({
            "points": [
                point("新航点 1", 10, json!({"type": "录像采集", "recordSeconds": 300})),
                point("新航点 2", 300, json!({"type": "录像采集", "recordSeconds": 300})),
                point("新航点 3", 60, json!({"type": "可见光拍照"}))
            ]
        });
        let conflicts = hold_conflicts(&data);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].index, 0);
        assert_eq!(conflicts[0].name, "新航点 1");
        assert_eq!(conflicts[0].dwell, 10);
        assert_eq!(conflicts[0].record, 300);
        let message = ensure_holds_valid(&data).unwrap_err();
        assert!(
            message.contains("P1「新航点 1」停留 10s < 录像 300s"),
            "{message}"
        );
        assert!(message.contains("≥ 录像时长"), "{message}");
    }

    #[test]
    fn leg_only_recording_does_not_constrain_point_dwell() {
        let data = json!({
            "points": [point("P1", 0, json!({"type": "语音播报"})), point("P2", 0, json!({"type": "语音播报"}))],
            "legs": [{"speed": 1.0, "actions": [{"type": "录像采集", "recordSegmentSeconds": 300}]}]
        });
        assert!(hold_conflicts(&data).is_empty());
        assert!(ensure_holds_valid(&data).is_ok());
    }

    #[test]
    fn legacy_param_seconds_are_checked_like_the_client() {
        let data = json!({
            "points": [
                point("P1", 5, json!({"type": "录像", "param": "1080P / 25fps / 15s"})),
                point("P2", 15, json!({"type": "录像", "param": "航点录像 · 15 秒 · 正前"}))
            ]
        });
        let conflicts = hold_conflicts(&data);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].index, 0);
        assert_eq!(conflicts[0].record, 15);
    }
}
