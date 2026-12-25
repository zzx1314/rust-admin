//! 航点红外测温上报（设备事件 `event_type = "thermal"`）。
//!
//! 客户端在到达带「红外测温」动作的航点时调板端 Agent 读热成像模组，然后：
//!
//! - **超阈值**（`data.over = true`）→ 落一条 `alerts`（去重键
//!   `thermal:<设备>:<任务号>:<航点下标>`）+ 走统一出口推企业微信；
//! - **正常 / 测温失败** → 只在任务时间线留一行，不告警、不建单、不推群
//!   （模组没上电不该把运维半夜叫起来；「读数正常」也不是处置事项）。
//!
//! 阈值来自路线动作的 `thermalThreshold`（℃），由客户端下发、板端夹到允许范围后
//! 原样回传；这里只信 `over` 与读数本身，不重算阈值（板端用的量程 / 补偿与平台一致）。

// 同一模块拆出来的几块共用一个词汇表（`AppState` / `DeviceEventPayload` / `now` …），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 航点测温上报 → 任务时间线（总是）+ 告警（仅超阈值）。
pub(crate) async fn handle_thermal_report(
    state: &crate::app::AppState,
    device_id: &str,
    payload: &DeviceEventPayload,
) {
    let data = payload.data.as_ref();
    let text = |key: &str| {
        data.and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let task_code = text("taskCode").unwrap_or_default().to_string();
    let point_name = text("pointName").unwrap_or("航点").to_string();
    let point_index = data
        .and_then(|value| value.get("pointIndex"))
        .and_then(Value::as_i64);
    let region = text("regionName").unwrap_or("全屏最高温").to_string();
    let ok = data
        .and_then(|value| value.get("ok"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let over = ok
        && data
            .and_then(|value| value.get("over"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let temperature = data
        .and_then(|value| value.get("temperature"))
        .and_then(Value::as_f64);
    let threshold = data
        .and_then(|value| value.get("threshold"))
        .and_then(Value::as_f64);
    let timestamp = now();

    // 位置标识带 **1 基 P 编号**（与路线编辑器一致）：航点名是操作员自己填的，
    // 删点 / 插点后不会重编号（现场 `TK-1203-29` 三个点叫「新航点 2 / 新航点 3 /
    // 新航点 3」），只写名字时告警会被读成错的航点。没有下标（老客户端）就只写名字。
    let place = match point_index {
        Some(index) => format!("航点 P{}「{point_name}」", index.max(0) + 1),
        None => format!("航点「{point_name}」"),
    };

    // 任务时间线：正常读数 / 超阈值 / 测温失败都留一行，现场能对出「哪一轮哪一点量了多少」。
    let (title, description) = match (ok, temperature) {
        (true, Some(temperature)) => {
            let threshold = threshold.unwrap_or_default();
            (
                format!("红外测温 · {place}"),
                format!(
                    "{region} {temperature:.1}℃（告警阈值 {threshold:.1}℃），{}",
                    if over {
                        "超阈值，已告警"
                    } else {
                        "正常"
                    }
                ),
            )
        }
        _ => (
            format!("红外测温失败 · {place}"),
            format!("未读到温度：{}", payload.message.trim()),
        ),
    };
    if let Err(error) = sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('thermal', ?1, ?2,
             (SELECT id FROM devices WHERE device_id = ?3),
             (SELECT id FROM tasks WHERE task_code = ?4), ?5)",
    )
    .bind(&title)
    .bind(&description)
    .bind(device_id)
    .bind(&task_code)
    .bind(&timestamp)
    .execute(&state.db)
    .await
    {
        warn!("写入测温任务事件失败（{device_id}）: {error}");
    }

    if !over {
        return;
    }
    let Some(temperature) = temperature else {
        // 板端说超阈值却没带读数：只留时间线，不伪造一个温度去告警
        warn!("设备 {device_id} 上报测温超阈值但没有温度读数，跳过告警");
        return;
    };
    let threshold = threshold.unwrap_or_default();
    // 同一台设备 + 同一条任务 + 同一个航点 = 同一处过热（自动工单按它去重，
    // 不拿带温度的标题比相等——每轮读数都会变）
    let dedup_key = format!(
        "thermal:{device_id}:{task_code}:{}",
        point_index
            .map(|index| index.to_string())
            .unwrap_or_default()
    );
    let alert_code = format!(
        "AL-THERM-{device_id}-{}",
        chrono::Local::now().format("%Y%m%d%H%M%S%3f")
    );
    let content = format!(
        "设备 {device_id} {place}红外测温 {temperature:.1}℃，\
         超过告警阈值 {threshold:.1}℃（{region}）：请尽快核查"
    );
    if let Err(error) = sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status,
            occurred_at, created_at, dedup_key, task_id)
         VALUES (?1, '严重', ?2,
            (SELECT id FROM devices WHERE device_id = ?3),
            (SELECT park_id FROM devices WHERE device_id = ?3),
            '未处理', ?4, ?4, ?5,
            (SELECT id FROM tasks WHERE task_code = ?6))",
    )
    .bind(&alert_code)
    .bind(&content)
    .bind(device_id)
    .bind(&timestamp)
    .bind(&dedup_key)
    .bind(&task_code)
    .execute(&state.db)
    .await
    {
        warn!("写入测温告警失败（{device_id}）: {error}");
        return;
    }
    crate::alert::notify::alert_created(&state.notify(), &alert_code).await;
}
