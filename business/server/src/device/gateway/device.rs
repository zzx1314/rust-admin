//! 设备接入、心跳与设备级状态：注册建档、心跳推导、看门狗、接管/控制权。

// 同一模块拆出来的几块共用一个词汇表（`DeviceConnections` / `ConnectionCtx` / `send_msg` …），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

// ─── 业务处理函数 ──────────────────────────────────────────────

/// 设备注册
///
/// 新设备首次注册时自动建档（无园区，状态「待绑定」）：园区由运营在设备管理里
/// 手动绑定，绑定后心跳状态与待执行任务才会正常推进。
///
/// 客户端能上报的台账字段全部在此落库：`model`（本体 1201 `type`）、
/// `firmware`（客户端配置）、`device_ip`（本次接入的对端 IP）。
pub(crate) async fn handle_register(
    db: &SqlitePool,
    payload: &RegisterPayload,
    peer_ip: Option<&str>,
) -> Result<Device, AppError> {
    let device_id = payload.device_id.trim();
    if device_id.is_empty() {
        return Err(AppError::BadRequest("设备编号不能为空".to_string()));
    }

    let timestamp = now();
    // 空白字符串视同未上报，避免把库里的旧值刷成 ""
    let model = payload
        .model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let firmware = payload
        .firmware
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let existing = match fetch_device_by_code(db, device_id).await {
        Ok(device) => Some(device),
        Err(AppError::NotFound(_)) => None,
        Err(error) => return Err(error),
    };

    let Some(existing) = existing else {
        // 首次注册：自动建档为「待绑定」，等人工绑定园区后再接收任务
        let result = sqlx::query(
            "INSERT INTO devices (device_id, model, park_id, zone_id, status, battery, signal,
                temperature, runtime_minutes, odometer, position, current_task_name,
                last_heartbeat, firmware, device_ip, created_at, updated_at)
             VALUES (?1, ?2, NULL, NULL, '待绑定', 100, 0, 32.0, 0, 0, NULL, '—',
                ?3, ?4, ?5, ?3, ?3)",
        )
        .bind(device_id)
        .bind(model)
        .bind(&timestamp)
        .bind(firmware)
        .bind(peer_ip)
        .execute(db)
        .await?;
        info!(
            "new device auto-provisioned: {} (unbound)",
            result.last_insert_rowid()
        );
        return fetch_device_by_code(db, device_id).await;
    };

    // 已建档设备：未绑定园区时保持「待绑定」，其余状态转为在线待命；
    // 台账字段用 COALESCE，客户端没报的保持原值（园区 / 人工改的型号不被抹掉）
    sqlx::query(
        "UPDATE devices SET status = CASE
                WHEN park_id IS NULL THEN '待绑定'
                WHEN status = '充电中' THEN '充电中'
                ELSE '在线待命' END,
            model = COALESCE(?3, model),
            firmware = COALESCE(?4, firmware),
            device_ip = COALESCE(?5, device_ip),
            last_heartbeat = ?1, updated_at = ?1 WHERE id = ?2",
    )
    .bind(&timestamp)
    .bind(existing.id)
    .bind(model)
    .bind(firmware)
    .bind(peer_ip)
    .execute(db)
    .await?;

    fetch_device_by_code(db, device_id).await
}

/// 归一化信号来源：只认 `wifi` / `cellular`，其余（老客户端 / 写错）存 NULL
///
/// 老客户端只带 `signal` 不带来源，写入时 `signal_source` 会跟着置空 ——
/// 宁可页面不标「WiFi / 4G」，也不要让旧标签配新数值。
fn signal_source_of(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("wifi") => Some("wifi"),
        Some("cellular") => Some("cellular"),
        _ => None,
    }
}

/// 把业务平台的设备行同步到中台台账（失败只记日志）。
pub(crate) async fn sync_device_to_zentai(
    config: &crate::core::config::Config,
    db: &SqlitePool,
    device: &Device,
) {
    if !config.zentai_ready() {
        return;
    }
    let park = match device.park_id {
        Some(park_id) => sqlx::query_as::<_, (String, String)>(
            "SELECT park_code, park_name FROM parks WHERE id = ?1",
        )
        .bind(park_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten(),
        None => None,
    };
    let payload = crate::device::zentai::DeviceUpsert {
        device_id: device.device_id.clone(),
        device_name: None,
        model: device.model.clone(),
        status: Some(device.status.clone()),
        firmware: device.firmware.clone(),
        device_ip: device.device_ip.clone(),
        park_code: park.as_ref().map(|(code, _)| code.clone()),
        park_name: park.as_ref().map(|(_, name)| name.clone()),
        remarks: None,
        user_ids: Vec::new(),
    };
    crate::device::zentai::try_upsert_device(config, &payload).await;
}

/// 心跳推导设备状态。
///
/// - 未绑定园区：保持「待绑定」，设备必须先人工绑园区才会进入任务调度
/// - 「执行任务」：任务进度自己推进状态，心跳不改
/// - 充电：优先用本体 1315 上报的 `charging`（充电桩接入 / 电池电源状态），
///   老客户端没有该字段时才退回「电量 ≤ 10%」的兼容猜测
/// - 停止充电 / 重新上线：从「离线」「充电中」回到「在线待命」，
///   其余状态（故障 / 维护中）不动
pub(crate) fn derive_device_status(
    current: &str,
    park_bound: bool,
    charging: Option<bool>,
    battery: Option<i64>,
    body_online: Option<bool>,
) -> Option<&'static str> {
    use crate::handlers::devices::DEVICE_STATUS_UNBOUND;

    if !park_bound {
        return (current != DEVICE_STATUS_UNBOUND).then_some(DEVICE_STATUS_UNBOUND);
    }
    if current == "执行任务" {
        return None;
    }
    // 本体链路断开但客户端 WS 还在：以前仍显示「在线待命」，运维会以为能遥控。
    // 对齐官方 App 的“设备初始化中/未连接”，这里落到「故障」，本体恢复后回待命。
    if body_online == Some(false) {
        return (current != "故障").then_some("故障");
    }
    if body_online == Some(true) && current == "故障" {
        return Some("在线待命");
    }
    match charging {
        Some(true) => (current != "充电中").then_some("充电中"),
        Some(false) => matches!(current, "离线" | "充电中").then_some("在线待命"),
        None => {
            if matches!(battery, Some(value) if value <= 10) {
                (current != "充电中").then_some("充电中")
            } else {
                (current == "离线").then_some("在线待命")
            }
        }
    }
}

/// 心跳看门狗：超过 `device_timeout_secs` 没心跳的「在线」设备标记为离线。
///
/// WebSocket 静默断开（拉闸、掉 Wi-Fi、拔网线）时服务端收不到 Close 帧，
/// 只靠断连回调会一直停在「在线待命 / 充电中」，任务下发与接管判断都会跟错；
/// 因此在线状态除了断连回调，还必须有心跳超时兵底。
///
/// 每 15s 扫一次，只在「在线 → 离线」那一刻写一次告警，不会刷屏。
pub fn spawn_heartbeat_watchdog(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(tokio::time::Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match sweep_stale_devices(&state).await {
                Ok(0) => {}
                Ok(count) => info!("心跳看门狗：{count} 台设备心跳超时，已标记离线"),
                Err(error) => warn!("心跳看门狗执行失败: {error}"),
            }
        }
    });
}

/// 扫描并处理心跳超时设备，返回本次置为离线的台数。
///
/// 只判定「完整时间戳」的行（`YYYY-MM-DD HH:MM:SS`）：`seed.rs` 的演示设备写的是
/// 相对时间（如 `09:15:02`），它们不代表真机接入，不能被看门狗误判成掉线。
pub async fn sweep_stale_devices(state: &AppState) -> Result<u64, AppError> {
    let timeout = state.config.device_timeout_secs;
    let cutoff = (chrono::Local::now() - chrono::Duration::seconds(timeout))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    let stale: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT id, device_id, park_id FROM devices
         WHERE status <> '离线'
           AND last_heartbeat LIKE '____-__-__ __:__:__'
           AND last_heartbeat < ?1",
    )
    .bind(&cutoff)
    .fetch_all(&state.db)
    .await?;

    if stale.is_empty() {
        return Ok(0);
    }

    let timestamp = now();
    let mut affected = 0_u64;
    for (id, code, park_id) in &stale {
        let result = sqlx::query(
            "UPDATE devices SET status = '离线', body_online = 0,
                teleop_holder = NULL, teleop_at = NULL, teleop_force = 0,
                updated_at = ?1 WHERE id = ?2",
        )
        .bind(&timestamp)
        .bind(id)
        .execute(&state.db)
        .await?;
        let changed = result.rows_affected() > 0;
        affected += result.rows_affected();
        if changed {
            crate::device::zentai::try_sync_device_by_code(&state.config, &state.db, code).await;
        }

        // 一条告警一次：alert_code 带上时间戳，重试时冲突就忽略
        let alert_code = format!("AL-HB-{}-{id}", timestamp.replace(['-', ' ', ':'], ""));
        let content = format!("设备 {code} 心跳超时（>{timeout}s 无上报），已标记离线");
        let _ = sqlx::query(
            "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status,
                occurred_at, created_at, dedup_key, task_id)
             VALUES (?1, '警告', ?2, ?3, ?4, '未处理', ?5, ?5, ?6,
                (SELECT t.id FROM tasks t WHERE t.device_id = ?3
                   AND t.task_status IN ('执行中', '已暂停')
                 ORDER BY (t.task_status = '执行中') DESC, t.updated_at DESC LIMIT 1))",
        )
        .bind(&alert_code)
        .bind(&content)
        .bind(id)
        .bind(park_id)
        .bind(&timestamp)
        // 同一台设备反复掉线 = 同一个问题，别再刷工单
        .bind(format!("hb:{id}"))
        .execute(&state.db)
        .await;
        // 落库后走统一出口；要不要建单 + 推群由 `alert_flow::should_dispatch` 判：
        // 掉线告警**只在设备当时有执行中任务**时才进群（巡检中掉线是最典型的失败场景），
        // 闲置掉线只留在告警中心。
        crate::alert::notify::alert_created(&state.notify(), &alert_code).await;
    }

    Ok(affected)
}
/// 低电量阈值（`settings.battery_threshold`，设置页「平台参数 → 低电量阈值」）。
pub const BATTERY_THRESHOLD_SETTING: &str = "battery_threshold";
/// 设置缺失 / 写坏时的阈值，与 `seed.rs` 的播种值一致。
const DEFAULT_BATTERY_THRESHOLD: i64 = 20;
/// 恢复余量：电量回到「阈值 + 5%」以上才把告警结案。
///
/// 没有余量时，电量在阈值上下抖 1% 就会「报警 → 结案 → 再报警」，
/// 群里一天能刷出十几条，反而没人看。
const BATTERY_RECOVER_MARGIN: i64 = 5;

/// 读取低电量阈值（百分比）。非法值（空 / 非数字 / 越界）退回默认 20。
pub async fn battery_threshold(db: &SqlitePool) -> i64 {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT setting_value FROM settings WHERE setting_key = ?1")
            .bind(BATTERY_THRESHOLD_SETTING)
            .fetch_optional(db)
            .await
            .unwrap_or(None);
    raw.and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| (1..=100).contains(value))
        .unwrap_or(DEFAULT_BATTERY_THRESHOLD)
}

/// 这台设备当前有没有未处理的低电量告警（`AL-BAT-*`）。
async fn open_low_battery_alert(db: &SqlitePool, device_id: &str) -> bool {
    let hit: Option<i64> = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM alerts
              WHERE status = '未处理' AND alert_code LIKE 'AL-BAT-%'
                AND device_id = (SELECT id FROM devices WHERE device_id = ?1)
         )",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await
    .unwrap_or(None);
    hit.unwrap_or(0) != 0
}

/// 心跳电量 → 低电量告警（边沿触发 + 自动结案）。
///
/// 现场诉求：狗电量掉到阈值以下要在**企业微信群**里出现一条，值班的人安排回充。
/// 这与「执行计划期间才推」的口径不同（见 [`crate::alert::alert_flow::should_dispatch`]）：
/// 狗闲置时电量掉光，下一次派单直接就因为电量不足失败了。
///
/// 四条口径：
/// 1. **只在真的低电量时落一条**：已经有一条未处理的 `AL-BAT-*` 就不再新建 ——
///    心跳 10s 一次，不能每帧一条；接入充电桩 / 电量回到阈值 + 余量以上自动结案。
/// 2. **正在充电不算异常**：低电量本来就该在充电，顺手把未处理的告警结掉。
/// 3. **本体掉线 / 模拟模式不判**：那时的电量是上一帧的残留或假数据（调用方先过滤）。
/// 4. **没绑园区不报警**：还在建档的设备没有责任人可派，硬报只会变成群里的
///    「未绑定设备」。
///
/// 额外一条（2026-11-27 现场）：**`battery <= 0` 不是「没电」，是「读不到」**。
/// 本体重连后的第一帧 1315 会带 `power1 = power2 = 0`（BMS 还没出数，`ctrl_source = 0`），
/// 以前会落一条「电量 0%」告警 + 工单 + 企业微信群（`AL-BAT-…181011907`），
/// 10 秒后电量回升又自动结案。真·0% 的狗已经断电，不会还这么报。
pub(crate) async fn check_low_battery(
    state: &crate::app::AppState,
    device_id: &str,
    battery: i64,
    charging: Option<bool>,
    timestamp: &str,
) {
    let db = &state.db;
    // 0 / 负数按读取异常忽略：不清告警、不建告警（坏帧不该改变任何状态）
    if battery <= 0 {
        warn!(
            "设备 {device_id} 上报电量 {battery}%，按读取异常忽略（不落低电量告警）：\
             通常出现在本体重连后的第一帧 1315（BMS 未出数）"
        );
        return;
    }
    let threshold = battery_threshold(db).await;
    let open = open_low_battery_alert(db, device_id).await;

    if charging == Some(true) {
        if open {
            resolve_low_battery_alert(db, device_id, timestamp).await;
        }
        return;
    }
    if open {
        // 留恢复余量：刚过阈值就结案会让群里「报警 / 恢复」来回刷
        if battery > threshold + BATTERY_RECOVER_MARGIN {
            resolve_low_battery_alert(db, device_id, timestamp).await;
        }
        return;
    }
    // 设置页写的是「低于阈值才推」：`20%` 正好等于阈值 20 不报
    // （现场以前一天会刷 4 条 `20%`，全挂在同一张工单上）
    if battery >= threshold {
        return;
    }

    // 园区由运营手动绑定；`park_id IS NULL` 时直接查不到，也就不会报警
    let parked: Option<i64> = sqlx::query_scalar(
        "SELECT park_id FROM devices WHERE device_id = ?1 AND park_id IS NOT NULL",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    if parked.is_none() {
        return;
    }

    // alert_code 唯一：带设备号 + 毫秒时间戳，同一台设备多轮低电量不会互相覆盖
    let alert_code = format!(
        "AL-BAT-{}-{}",
        device_id,
        chrono::Local::now().format("%Y%m%d%H%M%S%3f")
    );
    let content = format!(
        "设备 {device_id} 电量 {battery}%（低电量阈值 {threshold}%）：请尽快安排回充，\
         接入充电桩后告警自动结案"
    );
    let _ = sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status,
            occurred_at, created_at, dedup_key, task_id)
         VALUES (?1, '警告', ?2,
            (SELECT id FROM devices WHERE device_id = ?3),
            (SELECT park_id FROM devices WHERE device_id = ?3),
            '未处理', ?4, ?4, ?5,
            (SELECT t.id FROM tasks t
              WHERE t.device_id = (SELECT id FROM devices WHERE device_id = ?3)
                AND t.task_status IN ('执行中', '已暂停')
              ORDER BY (t.task_status = '执行中') DESC, t.updated_at DESC LIMIT 1))",
    )
    .bind(&alert_code)
    .bind(&content)
    .bind(device_id)
    .bind(timestamp)
    // 同一台设备的低电量 = 同一个问题（源码里已按「未处理就跳过」限流），
    // 工单复用这张键，不会每轮巡检新建一张
    .bind(format!("battery:{device_id}"))
    .execute(db)
    .await;
    // 走统一出口。`alert_flow::should_dispatch` 对 `battery:` 键**不看**
    // 「执行计划期间」：狗闲置时电量掉下去同样要建单 + 推群。
    crate::alert::notify::alert_created(&state.notify(), &alert_code).await;
}

/// 电量恢复 / 接入充电桩：自动把低电量告警结掉，避免告警中心长期挂着已恢复的条目。
pub(crate) async fn resolve_low_battery_alert(db: &SqlitePool, device_id: &str, timestamp: &str) {
    let _ = sqlx::query(
        "UPDATE alerts SET status = '已处理', handled_at = ?1
          WHERE status = '未处理' AND alert_code LIKE 'AL-BAT-%'
            AND device_id = (SELECT id FROM devices WHERE device_id = ?2)",
    )
    .bind(timestamp)
    .bind(device_id)
    .execute(db)
    .await;
}

/// 查询园区编码（用于 register_ack 下发与地图回传归属）
pub(crate) async fn park_code_of(db: &SqlitePool, park_id: Option<i64>) -> Option<String> {
    let park_id = park_id?;
    sqlx::query_scalar("SELECT park_code FROM parks WHERE id = ?1")
        .bind(park_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
}

/// 按设备编号读取设备（含园区 / 区域名称）
///
/// 列清单复用 `handlers::devices::DEVICE_SELECT`，避免与设备接口漂移
/// （历史上漏选列导致注册回执失败）。
pub(crate) async fn fetch_device_by_code(
    db: &SqlitePool,
    device_id: &str,
) -> Result<Device, AppError> {
    let sql = format!(
        "{} WHERE d.device_id = ?1",
        crate::handlers::devices::DEVICE_SELECT
    );
    sqlx::query_as::<_, Device>(&sql)
        .bind(device_id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::NotFound("设备不存在".to_string()))
}

/// 设备绑定园区后，若设备在线则立即补发待执行任务。
pub async fn dispatch_pending_for_device(
    config: &crate::core::config::Config,
    db: &SqlitePool,
    connections: &DeviceConnections,
    device_code: &str,
) -> bool {
    let tx = connections.read().await.get(device_code).cloned();
    match tx {
        Some(tx) => dispatch_pending_tasks(config, db, &tx, device_code)
            .await
            .is_ok(),
        None => false,
    }
}

/// 把园区绑定 / 解绑结果推给在线设备。
///
/// 设备端用 `parkId` 确定建图回传归属：`parkId = null` 表示已解绑。
pub async fn notify_park_binding(
    connections: &DeviceConnections,
    device_code: &str,
    park_id: Option<i64>,
    park_code: Option<&str>,
    park_name: Option<&str>,
) -> bool {
    let tx = connections.read().await.get(device_code).cloned();
    let Some(tx) = tx else {
        return false;
    };
    let msg = WsMessage {
        msg_type: "park_binding".to_string(),
        ts: now(),
        payload: json!({
            "parkId": park_id,
            "parkCode": park_code,
            "parkName": park_name,
        }),
    };
    tx.send(PendingCommand {
        cmd_type: msg.msg_type,
        payload: msg.payload,
    })
    .is_ok()
}
/// 心跳间隔超过这个秒数就当作「中间离线过」：这段不计入今日运行时长。
/// 客户端默认 10s 一次心跳；120s 足够吸收重连 / 网络抖动，又不会把掉线时间算成运行。
const RUNTIME_MAX_HEARTBEAT_GAP_SECS: i64 = 120;
/// 里程增量的合理速度上限（m/s）：超过按读数跳变处理（只重设基准，不加进累计）。
const ODOMETER_MAX_SPEED_MPS: f64 = 5.0;

/// 心跳前读出的累计指标旧值：
/// `(last_heartbeat, runtime_day, runtime_seconds, odometer_km, odometer_raw_m)`
type DeviceStatsRow = (Option<String>, Option<String>, i64, f64, Option<f64>);

fn parse_heartbeat_ts(raw: &str) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M:%S").ok()
}

/// 今日运行时长（秒）的推进：同一自然日内按两次心跳间隔累加，跨天清零。
///
/// - `prev_day` / `prev_seconds` 是库里上一次的 `runtime_day` / `runtime_seconds`；
/// - 本体离线（`body_online == Some(false)`）期间不累加；
/// - 心跳间隔超过 [`RUNTIME_MAX_HEARTBEAT_GAP_SECS`]（中间掉线了）不累加；
/// - 旧客户端上报的 `runtimeMinutes` 是「1315 帧计数」，不可信，直接忽略。
fn next_runtime_tick(
    prev_day: Option<&str>,
    prev_seconds: i64,
    prev_heartbeat: Option<&str>,
    now_local: &chrono::DateTime<chrono::Local>,
    body_online: Option<bool>,
) -> (String, i64) {
    let today = now_local.format("%Y-%m-%d").to_string();
    if prev_day != Some(today.as_str()) {
        return (today, 0);
    }
    let seconds = prev_seconds.max(0);
    let gap = prev_heartbeat
        .and_then(parse_heartbeat_ts)
        .map(|prev| (now_local.naive_local() - prev).num_seconds());
    match gap {
        Some(gap)
            if gap > 0 && gap <= RUNTIME_MAX_HEARTBEAT_GAP_SECS && body_online != Some(false) =>
        {
            (today, seconds + gap)
        }
        _ => (today, seconds),
    }
}

/// 累计里程（公里）的推进：`reported_m` 是设备上报的**累计米读数**
/// （老客户端 = 1315 `mile_data`；新客户端 = 含 `speed` 兜底的客户端累计值）。
///
/// 返回 `(新的累计公里, 新的上次米读数)`。
///
/// - 第一次见到读数只记基准（本体的 `mile_data` 是从算法服务启动起算的，不能整笔加进去）；
/// - 读数上涨且在合理速度内 → 把增量（米 → 公里）加进累计；
/// - 读数回落（本体重启 / 客户端重启）→ 只把基准挪到新读数，累计不回退；
/// - 单次跳变超过合理速度（读数异常）→ 只重设基准，不把跳变计进里程。
fn next_odometer_tick(
    total_km: f64,
    last_raw_m: Option<f64>,
    reported_m: f64,
    elapsed_secs: Option<i64>,
) -> (f64, Option<f64>) {
    let total = if total_km.is_finite() && total_km > 0.0 {
        total_km
    } else {
        0.0
    };
    if !reported_m.is_finite() || reported_m < 0.0 {
        return (total, last_raw_m);
    }
    let Some(last) = last_raw_m.filter(|value| value.is_finite() && *value >= 0.0) else {
        return (total, Some(reported_m));
    };
    if reported_m <= last {
        return (total, Some(reported_m));
    }
    let delta_m = reported_m - last;
    let max_delta_m = ODOMETER_MAX_SPEED_MPS * elapsed_secs.unwrap_or(10).max(1) as f64 + 2.0;
    if delta_m > max_delta_m {
        return (total, Some(reported_m));
    }
    let next_km = ((total + delta_m / 1000.0) * 1000.0).round() / 1000.0;
    (next_km, Some(reported_m))
}

/// 朝向度数归一化到 [0, 360) 并保留 1 位小数（客户端已经归一过，这里防手写 / 老数据越界）
fn normalize_heading_degrees(value: f64) -> f64 {
    let deg = ((value % 360.0) + 360.0) % 360.0;
    let rounded = (deg * 10.0).round() / 10.0;
    if rounded >= 360.0 { 0.0 } else { rounded }
}

/// 心跳处理
///
/// 运行态（电量/信号/温度/里程/任务）每次覆写；台账类字段（型号/固件/状态）
/// 变化时标记 `ledger_changed`，心跳末尾统一再同步一次中台，避免 10s 一次打接口。
pub(crate) async fn handle_heartbeat(
    state: &crate::app::AppState,
    device_id: &str,
    payload: &HeartbeatPayload,
) {
    let db = &state.db;
    let config = &state.config;
    let timestamp = now();
    let now_local = chrono::Local::now();
    let mut ledger_changed = false;

    // 使用带有参数绑定的 SQL 更新
    let timestamp_clone = timestamp.clone();
    let device_id_clone = device_id.to_string();

    // 运行时长 / 累计里程依赖上一次的心跳时刻与读数：先读旧行再覆写。
    // 读不到行（注册还没落库等异常）就跳过推算，只保留原有字段更新。
    let existing: Option<DeviceStatsRow> = sqlx::query_as(
        "SELECT last_heartbeat, runtime_day, runtime_seconds, odometer, odometer_raw
             FROM devices WHERE device_id = ?1",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    let (runtime_day, runtime_seconds, odometer_update) = match existing {
        Some((prev_hb, prev_day, prev_seconds, total_km, raw_m)) => {
            let (day, seconds) = next_runtime_tick(
                prev_day.as_deref(),
                prev_seconds,
                prev_hb.as_deref(),
                &now_local,
                payload.body_online,
            );
            let elapsed = prev_hb
                .as_deref()
                .and_then(parse_heartbeat_ts)
                .map(|prev| (now_local.naive_local() - prev).num_seconds());
            let odometer = payload
                .odometer
                .map(|reported| next_odometer_tick(total_km, raw_m, reported, elapsed));
            (day, seconds, odometer)
        }
        None => (now_local.format("%Y-%m-%d").to_string(), 0, None),
    };
    let runtime_minutes = runtime_seconds / 60;

    // 分别更新各个字段，避免复杂的动态 SQL
    let _ = sqlx::query(
        "UPDATE devices SET last_heartbeat = ?1, updated_at = ?1, runtime_day = ?2,
            runtime_seconds = ?3, runtime_minutes = ?4 WHERE device_id = ?5",
    )
    .bind(&timestamp)
    .bind(&runtime_day)
    .bind(runtime_seconds)
    .bind(runtime_minutes)
    .bind(device_id)
    .execute(db)
    .await;

    if let Some(b) = payload.battery {
        // `battery = 0` 是「读不到」（本体重连后的第一帧 1315，BMS 还没出数），
        // 不是「没电」：不写库、不判低电，库里保留上一次有效值。
        // 真·0% 的狗已经断电，不可能还发心跳；写进去只会让设备页显示 0%。
        if b <= 0 {
            warn!(
                "设备 {device_id_clone} 心跳电量 {b}%，按读取异常忽略（不写库、不判低电）：\
                 通常出现在本体重连后的第一帧 1315"
            );
        } else {
            let _ = sqlx::query(
                "UPDATE devices SET battery = ?1, updated_at = ?2 WHERE device_id = ?3",
            )
            .bind(b)
            .bind(&timestamp_clone)
            .bind(&device_id_clone)
            .execute(db)
            .await;
            // 低电量告警：模拟模式（假电量）与本体掉线（上一帧残留值）都不判，
            // 否则群里会出现「电量 0%」这种设备页自己都显示成「—」的假告警。
            if payload.mode.as_deref() != Some("sim") && payload.body_online != Some(false) {
                check_low_battery(
                    state,
                    &device_id_clone,
                    b,
                    payload.charging,
                    &timestamp_clone,
                )
                .await;
            }
        }
    }
    if let Some(t) = payload.temperature {
        let _ = sqlx::query(
            "UPDATE devices SET temperature = ?1, updated_at = ?2 WHERE device_id = ?3",
        )
        .bind(t)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    if let Some(pos) = &payload.position {
        let _ =
            sqlx::query("UPDATE devices SET position = ?1, updated_at = ?2 WHERE device_id = ?3")
                .bind(pos)
                .bind(&timestamp_clone)
                .bind(&device_id_clone)
                .execute(db)
                .await;
    }
    if let Some(heading) = payload.heading.filter(|value| value.is_finite()) {
        let _ =
            sqlx::query("UPDATE devices SET heading = ?1, updated_at = ?2 WHERE device_id = ?3")
                .bind(normalize_heading_degrees(heading))
                .bind(&timestamp_clone)
                .bind(&device_id_clone)
                .execute(db)
                .await;
    }
    if let Some((total_km, raw_m)) = odometer_update {
        let _ = sqlx::query(
            "UPDATE devices SET odometer = ?1, odometer_raw = ?2, updated_at = ?3
             WHERE device_id = ?4",
        )
        .bind(total_km)
        .bind(raw_m)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    // 心跳里的 `runtimeMinutes` 是旧客户端的 1315 帧计数（不是分钟）：
    // 运行时长统一由上面的 `next_runtime_tick` 按心跳间隔算，这里不再覆写。
    // 联网信号（板端 WiFi SIGNAL / 4G CSQ 折算，0-100）：页面「设备管理」的「信号」列
    //
    // 只认真实上报的值：没连 WiFi 也没拿到 4G IP / 老客户端不带该字段时保持库里原值，
    // 不要退回 0（那会显示成「信号极差」把排查方向带偏）。
    if let Some(signal) = payload.signal {
        let source = signal_source_of(payload.signal_source.as_deref());
        let _ = sqlx::query(
            "UPDATE devices SET signal = ?1, signal_source = ?2, updated_at = ?3
               WHERE device_id = ?4",
        )
        .bind(signal.clamp(0, 100))
        .bind(source)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    // 控制源 / 运动状态：判断「是否已完全接管」的两个硬指标
    if let Some(source) = payload.ctrl_source {
        record_control_source_change(state, device_id, source, &timestamp).await;
    }
    // RoamerX 控制权归属（1205 / 1523 广播里的 `client_id`）：只有客户端知道
    // 「owner 是不是本端」，与 `ctrl_source` 互补。见 `record_external_control_owner`。
    if let Some(owner) = payload.control_owner {
        record_external_control_owner(state, device_id, owner, &timestamp).await;
    }
    if let Some(motion) = payload
        .motion_status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let _ = sqlx::query(
            "UPDATE devices SET motion_status = ?1, updated_at = ?2 WHERE device_id = ?3",
        )
        .bind(motion)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    // 软件急停 / SDK 节点：任务下发与遥控的硬门禁，NULL 表示老客户端未上报
    if let Some(estop) = payload.estop_software {
        let _ = sqlx::query(
            "UPDATE devices SET estop_software = ?1, updated_at = ?2 WHERE device_id = ?3",
        )
        .bind(i64::from(estop))
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;

        // 「解除急停下发后没回读生效」落的 `AL-ESTOP-*` 告警，在急停真的解除后
        // 自动结案，避免告警中心长期挂着已经恢复的条目。
        if !estop {
            let _ = sqlx::query(
                "UPDATE alerts SET status = '已处理', handled_at = ?1
                  WHERE status = '未处理' AND alert_code LIKE 'AL-ESTOP-%'
                    AND device_id = (SELECT id FROM devices WHERE device_id = ?2)",
            )
            .bind(&timestamp_clone)
            .bind(&device_id_clone)
            .execute(db)
            .await;
        }
    }
    if let Some(available) = payload.sdk_node_available {
        let _ = sqlx::query(
            "UPDATE devices SET sdk_node_available = ?1, updated_at = ?2 WHERE device_id = ?3",
        )
        .bind(i64::from(available))
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    // 「当前任务」只认可平台台账里**仍在执行**的那条任务，不能直接信心跳里的名字：
    // 心跳可能是任务收尾前就构造好的（刚报「已完成」把 current_task_name 清成「—」，
    // 紧接着到达的旧心跳又把它写回上一轮任务名），而之后心跳不带任务时又不会清，
    // 设备页就会一直挂着一条已经结束的任务（2026-12-18 现场 0202222672400046）。
    // 以 `tasks` 里的活动任务为准，还能顺手把历史残留的「当前任务」清掉。
    let active_task_name: Option<String> = sqlx::query_scalar(
        "SELECT t.task_name FROM tasks t
           JOIN devices d ON d.id = t.device_id
          WHERE d.device_id = ?1 AND t.task_status IN ('执行中', '已暂停')
          ORDER BY t.id DESC LIMIT 1",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    let _ = sqlx::query(
        "UPDATE devices SET current_task_name = ?1, updated_at = ?2 WHERE device_id = ?3",
    )
    .bind(active_task_name.as_deref().unwrap_or("—"))
    .bind(&timestamp_clone)
    .bind(&device_id_clone)
    .execute(db)
    .await;
    // 定位状态与当前生效地图：设备详情页据此判断「狗在不在地图上」
    if let Some(loc) = payload.loc_status {
        let _ =
            sqlx::query("UPDATE devices SET loc_status = ?1, updated_at = ?2 WHERE device_id = ?3")
                .bind(loc)
                .bind(&timestamp_clone)
                .bind(&device_id_clone)
                .execute(db)
                .await;
    }
    if let Some(map) = payload
        .map_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let _ = sqlx::query(
            "UPDATE devices SET active_map_id = ?1, updated_at = ?2 WHERE device_id = ?3",
        )
        .bind(map)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    // 本体地图目录名快照（客户端 60s 一次读 4013 列表上报）：下发任务前
    // `dispatch::map_block_reason` 拿它判「计划要用的地图在不在狗体上」。
    // 只有带了才覆写（老客户端不带，库里保持 NULL = 不知道，不拦任务），
    // 并记下收到时间，过期快照不再参与判断。
    if let Some(maps) = payload.maps.as_ref() {
        let dirs: Vec<&str> = maps
            .iter()
            .map(|item| item.trim())
            .filter(|item| !item.is_empty())
            .collect();
        let encoded = serde_json::to_string(&dirs).unwrap_or_else(|_| "[]".to_string());
        let _ = sqlx::query(
            "UPDATE devices SET body_maps = ?1, body_maps_at = ?2, updated_at = ?3
               WHERE device_id = ?4",
        )
        .bind(&encoded)
        .bind(&timestamp_clone)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    // 板端 AI 模型目录快照（客户端 60s 一次读 `/api/detect/tasks` 上报）：并入平台
    // AI 模型库，路线编辑器只读平台库、不依赖任何狗在线；执行期仍以这只狗自己的目录为准。
    if let Some(catalog) = payload.ai_catalog.as_ref() {
        crate::handlers::ai_scenes::remember_catalog(db, device_id, catalog).await;
    }
    // 板端背包服务（`backpack-agent`）健康快照（客户端 30s 探一次 `GET /api/temp`
    // 随心跳上报）：下发计划前 `dispatch::backpack_block_reason` 拿它拦「计划含
    // AI / 拍照 / 录像 / 播报 / 测温 / 灯光动作但背包服务挂了」的任务。
    // 只有带了才覆写（老客户端不带 → 库里保持 NULL = 不知道，不拦任务）；正常时清空
    // 上次的异常原因，异常时记下原因并刷新 `backpack_at`。
    if let Some(ok) = payload.backpack_ok {
        let error = if ok {
            None
        } else {
            payload
                .backpack_error
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let _ = sqlx::query(
            "UPDATE devices SET backpack_ok = ?1, backpack_error = ?2, backpack_at = ?3,
                updated_at = ?3 WHERE device_id = ?4",
        )
        .bind(i64::from(ok))
        .bind(error)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;
    }
    if let Some(fw) = payload
        .firmware
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        // 只有真的变了才返回 rows_affected = 1，用于决定是否重同步中台
        ledger_changed |= sqlx::query(
            "UPDATE devices SET firmware = ?1, updated_at = ?2
             WHERE device_id = ?3 AND COALESCE(firmware, '') <> ?1",
        )
        .bind(fw)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await
        .map(|result| result.rows_affected() > 0)
        .unwrap_or(false);
    }
    if let Some(model) = payload
        .model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        ledger_changed |= sqlx::query(
            "UPDATE devices SET model = ?1, updated_at = ?2
             WHERE device_id = ?3 AND COALESCE(model, '') <> ?1",
        )
        .bind(model)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await
        .map(|result| result.rows_affected() > 0)
        .unwrap_or(false);
    }
    if let Some(charging) = payload.charging {
        // 充电状态只信本体 1315 上报（充电桩接入 / 电池电源状态）
        ledger_changed |= sqlx::query(
            "UPDATE devices SET charging = ?1, updated_at = ?2
             WHERE device_id = ?3 AND COALESCE(charging, 0) <> ?1",
        )
        .bind(i64::from(charging))
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await
        .map(|result| result.rows_affected() > 0)
        .unwrap_or(false);
    }

    // 状态推导：未绑定 → 待绑定；执行中保持；充电以本体上报为准
    let current = sqlx::query_as::<_, (String, Option<i64>)>(
        "SELECT status, park_id FROM devices WHERE device_id = ?1",
    )
    .bind(&device_id_clone)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    if let Some((current_status, park_id)) = current
        && let Some(target) = derive_device_status(
            &current_status,
            park_id.is_some(),
            payload.charging,
            payload.battery,
            payload
                .body_online
                .filter(|_| payload.mode.as_deref() != Some("sim")),
        )
    {
        ledger_changed |= sqlx::query(
            "UPDATE devices SET status = ?1, updated_at = ?2
             WHERE device_id = ?3 AND status <> ?1",
        )
        .bind(target)
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await
        .map(|result| result.rows_affected() > 0)
        .unwrap_or(false);
    }

    if let Some(online) = payload.body_online {
        // 本体链路状态：模拟模式 / 本体掉线时置 0，前端据此不再展示电量等假数据
        let _ = sqlx::query(
            "UPDATE devices SET body_online = ?1, updated_at = ?2 WHERE device_id = ?3",
        )
        .bind(i64::from(online))
        .bind(&timestamp_clone)
        .bind(&device_id_clone)
        .execute(db)
        .await;

        // 本体状态不可信（掉线 / 客户端刚重建到本体的链路）时，1315 派生的健康字段
        // 一律置空表示「未知」：以前保留旧值，客户端重连后要等下一帧 1315 / 1207 才
        // 刷新，页面就拿着上一次的 `sdk_node=0` / `estop=1` 继续拦遥控与任务，
        // 现场表现是「本体明明恢复了，页面还说本体 SDK 节点未就绪」。
        // 模拟设备没有本体，不做这层清理（否则联调页面全是未知）。
        if !online && payload.mode.as_deref() != Some("sim") {
            let _ = sqlx::query(
                "UPDATE devices SET sdk_node_available = NULL, estop_software = NULL,
                        motion_status = NULL, ctrl_source = 0, ctrl_owner = NULL,
                        ctrl_source_since = NULL, ctrl_preempt = 0, updated_at = ?1
                  WHERE device_id = ?2",
            )
            .bind(&timestamp_clone)
            .bind(&device_id_clone)
            .execute(db)
            .await;
            // 本体掉线 = 这一轮控制权信息不可信：把两类抢占告警一起结掉，
            // 否则告警中心会一直挂着「控制权被接管」，而设备其实已经离线。
            resolve_control_preempt_alert(db, device_id, &timestamp_clone).await;
            resolve_control_owner_alert(db, device_id, &timestamp_clone).await;
        }
    }
    if let Some(robot_mode) = payload
        .robot_mode
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        // 本体工作模式（1315 mode / MachineStatus）：每次心跳覆写即可，前端只做展示
        let _ =
            sqlx::query("UPDATE devices SET robot_mode = ?1, updated_at = ?2 WHERE device_id = ?3")
                .bind(robot_mode)
                .bind(&timestamp_clone)
                .bind(&device_id_clone)
                .execute(db)
                .await;
    }
    if let Some(mode) = payload
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let _ =
            sqlx::query("UPDATE devices SET run_mode = ?1, updated_at = ?2 WHERE device_id = ?3")
                .bind(mode)
                .bind(&timestamp_clone)
                .bind(&device_id_clone)
                .execute(db)
                .await;
    }

    // 台账字段变了（首登拿到型号 / 固件升级 / 状态迁移）才推中台
    if ledger_changed
        && config.zentai_ready()
        && let Ok(device) = fetch_device_by_code(db, device_id).await
    {
        sync_device_to_zentai(config, db, &device).await;
    }
}

/// 「导航能力被占用」的判据窗口（秒）
///
/// `ctrl_source = 3` 之后本体要开始报 13897 / 13440 才会留下事件，留 5 分钟足够覆盖
/// 一次下发尝试的完整过程，又不至于把半小时前的旧故障算进来。
pub(crate) const CAPABILITY_BUSY_WINDOW_SECS: i64 = 300;

/// 本体近 5 分钟是否回报过「导航能力被占用」的迹象（`13897 capability busy` / `13440`）。
///
/// `ctrl_source = 3` 在协议里是「其他控制源」，现场其实有两种完全不同的原因，
/// 平台文案必须能区分，否则每次下发任务都会误报成「遥控器被接管」：
///
/// 1. 真有物理遥控器 / 第三方 App 压着控制权；
/// 2. 本体里残留了没结束的任务（或算法节点卡住），导航能力被判 busy——
///    固件这时同样把控制源算成「其他」。
///
/// 第 2 种一定伴随 13897 / 13440 的航点失败事件，所以拿它们当判据。
pub(crate) async fn recent_capability_busy(db: &SqlitePool, device_id: &str) -> bool {
    let since = (chrono::Local::now() - chrono::Duration::seconds(CAPABILITY_BUSY_WINDOW_SECS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let busy: Option<i64> = sqlx::query_scalar(
        "SELECT COUNT(*) FROM (
             SELECT 1 FROM task_events
              WHERE device_id = (SELECT id FROM devices WHERE device_id = ?1)
                AND created_at >= ?2
                AND (description LIKE '%13897%'
                     OR description LIKE '%capability busy%'
                     OR description LIKE '%13440%')
              ORDER BY id DESC
              LIMIT 20
         )",
    )
    .bind(device_id)
    .bind(&since)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    busy.unwrap_or(0) > 0
}

/// `ctrl_source = 3` 的解释句（不含各入口自己的下一步建议）。
///
/// 告警、任务下发门禁、遥控门禁共用这一句，保证三处口径一致：
/// 既不武断地喊「遥控器被接管」，也不把真遥控器说成本体自己的问题。
pub(crate) async fn ctrl_preempt_reason(db: &SqlitePool, device_id: &str) -> String {
    if recent_capability_busy(db, device_id).await {
        format!(
            "本体近 {} 分钟回报过 13897 capability busy / 13440 导航指令非法，\
             更可能是本体内残留任务或算法节点占用了导航能力（而不是物理遥控器）",
            CAPABILITY_BUSY_WINDOW_SECS / 60
        )
    } else {
        "可能是物理遥控器、第三方 App 或本体内部任务占着控制权".to_string()
    }
}

/// `ctrl_source = 3` 的**可执行指引**（告警正文 / 设备页提示共用）。
///
/// 以前只写「请重启本体算法服务」，现场没人知道该在哪台机器上动什么：
/// 真正该先做的是 `.1`（RK3588 运控机）上的 `robot-launch restart dog_task`
/// （不动 `motion_control`，腿不掉力），无效再停栈清 `/dev/shm`。
/// 遥控器那一种就没必要重启算法服务——关电源 / 退出第三方 App 就够了。
pub(crate) async fn ctrl_preempt_guidance(db: &SqlitePool, device_id: &str) -> String {
    if recent_capability_busy(db, device_id).await {
        "处置顺序：① 官方 App / 遥控器上取消未结束的任务；② 平台「本体重连」（只重建设备客户端\
         到本体的链路）；③ 到运控机 .1 执行 `robot-launch restart dog_task`（不动 motion_control，\
         腿不掉力，会一并清掉卡死的急停）；④ 仍无效按 deploy/robodog-body.md §4.5 停栈、\
         清 /dev/shm 再起。本体还在走的话先在平台点「急停」再操作"
            .to_string()
    } else {
        "处置：关闭遥控器电源或按「释放控制」，退出第三方 App；确认遥控器已断电后可在设备抽屉\
         点「强制接管」（只跳过这一条门禁，急停 / 离线 / SDK 节点 / 姿态照旧拦）。\
         若遥控器已断电、状态仍是 3，按本体残留任务处理：官方 App 取消任务 → .1 上 \
         `robot-launch restart dog_task`"
            .to_string()
    }
}

/// 任务刚结束后，本体仍报 `ctrl_source = 3` 的宽限窗口（秒）。
///
/// 背景与判定见 `record_control_source_change` 的文档：跑我们自己的导航任务时
/// `ctrl_source` 就是 3（导航能力在本体手里），任务收尾 / 返回起点后它还要过一阵才
/// 释放回 1/2；心跳 10s 一帧，这段时间里落告警、控制台弹「控制权不在平台」，看起来
/// 就像刚被遥控器抢走（2026-12 现场「执行任务返回起点以后，有时候会报控制权等于 3」）。
///
/// ⚠️ **返回起点这一段没有精确读数**（只知「有时候」撞上心跳）：下发起初的 3
/// 实测约 10~20s（`deploy/robodog-body.md` §4.1），先取 60s 留余量。每次离开 3 时
/// 日志都会写 `ctrl_source=3 持续约 Ns 后回到 X`，现场攒几轮就能把这个常量调准。
pub(crate) const CTRL_PREEMPT_RELEASE_GRACE_SECS: i64 = 60;

/// 控制源（1315 `ctrl_source`）：写库 + 只在变化时留痕。
///
/// 心跳是 1Hz，每帧都写事件会把事件流刷爆，所以事件只记「进 3 / 出 3」。但**告警
/// 判定不能只看变化**：本体在跑我们自己的导航任务时 `ctrl_source` 本来就是 3
/// （导航能力在本体手里），任务结束 / 暂停后它仍然报 3——这时真有人拿遥控器接管，
/// 「变成 3 才告警」的边沿判据永远看不到（2026-12 现场「有时候遥控器接管了平台不弹」）。
/// 所以 `source == 3` 时每帧都重新判一次（`has_running_task` + 未处理告警去重）。
///
/// ⚠️ **「3」不等于「抢占」**，两种常态要放过（`ctrl_preempt = 0`）：
/// ① 我们自己的任务在跑（`has_running_task`）；
/// ② 任务刚结束 / 刚返回起点（`CTRL_PREEMPT_RELEASE_GRACE_SECS` 内）——本体还在
///    收尾、没把导航能力交回来，这时弹窗只是每轮任务结束都闪一次。
/// 超过宽限仍是 3（或本来就没有任务在跑）才落 `AL-CTRL-*` 并把 `ctrl_preempt` 置 1，
/// 前端（`OpsLayout.vue` / 设备列表）只按这个结论弹提示。
pub(crate) async fn record_control_source_change(
    state: &crate::app::AppState,
    device_id: &str,
    source: i64,
    timestamp: &str,
) {
    let db = &state.db;
    let previous: Option<i64> =
        sqlx::query_scalar("SELECT ctrl_source FROM devices WHERE device_id = ?1")
            .bind(device_id)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();
    let previous_since: Option<String> =
        sqlx::query_scalar("SELECT ctrl_source_since FROM devices WHERE device_id = ?1")
            .bind(device_id)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();

    let changed = previous != Some(source);
    // 只在值变化时重写起点：每帧都刷等于没有「3 从什么时候开始」这个信息
    let since = if changed {
        timestamp.to_string()
    } else {
        previous_since
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| timestamp.to_string())
    };

    // 结论（`ctrl_preempt`）先算：`ctrl_source` 本身仍是原始读数，
    // 绕障 / 遥控 / 下发门禁照旧按它拦，只有「弹不弹提示 / 落不落告警」看结论。
    // `release` = 该把旧的抢占告警结掉（已经不在 3，或这次 3 被解释成「本体自己的任务」）。
    let mut preempt = false;
    let mut release = false;
    if source != 3 {
        release = true;
    } else if has_running_task(db, device_id).await {
        // 任务在跑：3 是「导航能力在本体手里」，属正常；旧告警也不动
        // （与以前一样，任务期间不碰告警状态）。
        debug!("设备 {device_id} ctrl_source=3 出现在任务执行期间，按正常情况处理");
    } else if let Some(age) = last_task_end_age_secs(db, device_id, timestamp).await
        && age < CTRL_PREEMPT_RELEASE_GRACE_SECS
    {
        // 任务刚结束：本体还在收尾 / 返回起点，还没把导航能力交回来——这是
        // 每轮任务都会遇到的常态，不能当抢占（否则控制台每轮都闪一次）。
        debug!(
            "设备 {device_id} ctrl_source=3 出现在任务结束 {}s 内，\
             等本体释放控制源（宽限 {}s，不按抢占告警）",
            age.max(0),
            CTRL_PREEMPT_RELEASE_GRACE_SECS
        );
        release = true;
    } else {
        preempt = true;
    }

    let _ = sqlx::query(
        "UPDATE devices SET ctrl_source = ?1, ctrl_source_since = ?2, ctrl_preempt = ?3,
                updated_at = ?4
          WHERE device_id = ?5",
    )
    .bind(source)
    .bind(&since)
    .bind(i64::from(preempt))
    .bind(timestamp)
    .bind(device_id)
    .execute(db)
    .await;

    if changed {
        let from = previous.map_or_else(|| "未上报".to_string(), |value| value.to_string());
        info!("设备 {device_id} 控制源变化: ctrl_source {from} → {source}");

        // 只留痕「与遥控器有关」的跳变（进 3 或出 3）：
        // 设备刚上线时 0 → 1 也是变化，但那一帧没有任何可行动信息。
        if source == 3 || previous == Some(3) {
            // 事件流：运维在日志/设备事件里能看到「什么时候被谁拿走」
            let _ = sqlx::query(
                "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
                 VALUES ('device_event', ?1, ?2, (SELECT id FROM devices WHERE device_id = ?3), NULL, ?4)",
            )
            .bind(if source == 3 {
                "控制权被本体内部任务占用"
            } else {
                "控制权已收回"
            })
            .bind(format!(
                "1315 ctrl_source: {from} → {source}\
                 （0 未知 / 1 APP / 2 SDK / 3 其他：遥控器、第三方 App 或本体内部任务）"
            ))
            .bind(device_id)
            .bind(timestamp)
            .execute(db)
            .await;
        }
    }

    if preempt {
        open_control_preempt_alert(state, device_id, timestamp).await;
    } else if release {
        // 已经离开 3 / 这次 3 被解释成「任务在跑」或「任务刚结束的宽限」：
        // 不该再挂着「控制权被抢占」。以前只在这条是「3 → 非 3」时收口，
        // 任务结束后的正常 3 会留一条永不结案的告警（控制台一直弹）。
        resolve_control_preempt_alert(db, device_id, timestamp).await;
    }

    // 离开 3 时把「3 持续了多久」写进日志：现场排查 / 收数据都靠它，
    // 不然只剩一句「控制权已收回」，判断不了这次 3 是收尾还是真抢占。
    if previous == Some(3) && source != 3 {
        let held: Option<i64> =
            sqlx::query_scalar("SELECT CAST((julianday(?1) - julianday(?2)) * 86400 AS INTEGER)")
                .bind(timestamp)
                .bind(&since)
                .fetch_optional(db)
                .await
                .ok()
                .flatten();
        info!(
            "设备 {device_id} ctrl_source=3 持续约 {}s 后回到 {source}",
            held.unwrap_or(0).max(0)
        );
    }
}

/// 这台设备最近一条**已结束**的任务距今多少秒（`None` = 从来没跑过任务）。
///
/// 用来给「任务刚结束、本体还没把控制源交回来」留宽限窗口。
/// 只看终态（已完成 / 已取消 / 异常 / 已暂停）：执行中 / 待执行的不算结束。
async fn last_task_end_age_secs(db: &SqlitePool, device_id: &str, timestamp: &str) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT CAST((julianday(?1) - julianday(t.updated_at)) * 86400 AS INTEGER)
           FROM tasks t JOIN devices d ON d.id = t.device_id
          WHERE d.device_id = ?2
            AND t.task_status IN ('已完成', '已取消', '异常', '已暂停')
          ORDER BY t.updated_at DESC
          LIMIT 1",
    )
    .bind(timestamp)
    .bind(device_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
}

/// RoamerX 控制权归属（`1205` / `1523` 广播的 `client_id`）：写库 + 变化时留痕。
///
/// 与 `ctrl_source` **互补**，两条都要：
/// - 别人走 control 通道拿 `1204`（官方 App / 另一个平台）时，固件可能仍报
///   `ctrl_source=1`（APP），按「进 3」判据完全看不到——这条能看到（owner 的 client_id）；
/// - 物理遥控器是硬件通道，不走 1205，只能靠 `ctrl_source=3`。
///
/// `owner <= 0` = 本端持有 / 无人持有 / 还没收到过通知（客户端总是上报，用来清掉旧值）。
pub(crate) async fn record_external_control_owner(
    state: &crate::app::AppState,
    device_id: &str,
    owner: i64,
    timestamp: &str,
) {
    let db = &state.db;
    let owner = (owner > 0).then_some(owner);
    let previous: Option<i64> =
        sqlx::query_scalar("SELECT ctrl_owner FROM devices WHERE device_id = ?1")
            .bind(device_id)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();

    let _ = sqlx::query("UPDATE devices SET ctrl_owner = ?1, updated_at = ?2 WHERE device_id = ?3")
        .bind(owner)
        .bind(timestamp)
        .bind(device_id)
        .execute(db)
        .await;

    if previous == owner {
        return;
    }
    let Some(owner) = owner else {
        // 控制权回到本端 / 被释放：结掉「其他客户端接管」那条告警
        let _ = sqlx::query(
            "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
             VALUES ('device_event', ?1, ?2, (SELECT id FROM devices WHERE device_id = ?3), NULL, ?4)",
        )
        .bind("控制权已回到平台（RoamerX）")
        .bind(format!(
            "1205/1523 控制权 owner {} → 本端 / 无人持有",
            previous.map_or_else(|| "未上报".to_string(), |value| value.to_string())
        ))
        .bind(device_id)
        .bind(timestamp)
        .execute(db)
        .await;
        resolve_control_owner_alert(db, device_id, timestamp).await;
        return;
    };

    info!("设备 {device_id} RoamerX 控制权被其他客户端接管: client_id={owner}");
    let _ = sqlx::query(
        "INSERT INTO task_events (event_type, title, description, device_id, task_id, created_at)
         VALUES ('device_event', ?1, ?2, (SELECT id FROM devices WHERE device_id = ?3), NULL, ?4)",
    )
    .bind("控制权被其他客户端接管（RoamerX）")
    .bind(format!(
        "1205/1523 控制权 owner {} → {owner}（本端已不是 owner，1304/4030/5000 会被网关丢弃）",
        previous.map_or_else(|| "未上报".to_string(), |value| value.to_string())
    ))
    .bind(device_id)
    .bind(timestamp)
    .execute(db)
    .await;
    open_control_owner_alert(state, device_id, owner, timestamp).await;
}

/// 控制权被其他控制源接管（`ctrl_source = 3`）→ 一条「未处理」告警。
///
/// 同一台设备已经有一条未处理的抢占告警时不重复插入：遥控器时断时续（`3 → 1 → 3`）
/// 在现场很常见，刷屏反而会盖住真正的故障。
pub(crate) async fn open_control_preempt_alert(
    state: &crate::app::AppState,
    device_id: &str,
    timestamp: &str,
) {
    let db = &state.db;
    // 已经是未处理就早退：下面两条查询（近 5 分钟 capability busy / 指引）
    // 会随每帧心跳（10s）重复执行，没必要。
    if control_alert_pending(db, device_id, &format!("ctrl:{device_id}")).await {
        return;
    }
    let reason = ctrl_preempt_reason(db, device_id).await;
    let guidance = ctrl_preempt_guidance(db, device_id).await;
    insert_control_alert(
        state,
        device_id,
        timestamp,
        format!("ctrl:{device_id}"),
        "",
        format!(
            "设备 {device_id} 上报 1315 ctrl_source=3（控制权不在平台）：{reason}。\
             平台摇杆与任务下发已暂停。{guidance}"
        ),
    )
    .await;
}

/// RoamerX 控制权被**其他客户端**拿走（`1205` / `1523`）→ 一条「未处理」告警。
///
/// 与 [`open_control_preempt_alert`] 分开去重键（`ctrl:<设备>:owner`），两条判据
/// 可能同时成立（遥控器 + 官方 App），但不能互相顶掉。
pub(crate) async fn open_control_owner_alert(
    state: &crate::app::AppState,
    device_id: &str,
    owner: i64,
    timestamp: &str,
) {
    insert_control_alert(
        state,
        device_id,
        timestamp,
        format!("ctrl:{device_id}:owner"),
        "owner",
        format!(
            "设备 {device_id} 的 RoamerX 控制权被其他客户端接管（client_id={owner}）：\
             可能是官方 App、物理遥控器或另一个平台。平台摇杆与任务下发会被本体静默丢弃。\
             处置：退出官方 App / 关闭遥控器电源；确认无人控制后可点「强制接管」\
             （客户端会重新发 1204 抢回 owner）；本体里还有残留任务时到运控机 .1 执行 \
             `robot-launch restart dog_task`（不动 motion_control，腿不掉力）"
        ),
    )
    .await;
}

/// 插入一条控制权告警（按去重键限流：同一台设备同一类抢占只留一条未处理）。
async fn insert_control_alert(
    state: &crate::app::AppState,
    device_id: &str,
    timestamp: &str,
    dedup_key: String,
    suffix: &str,
    content: String,
) {
    let db = &state.db;
    if control_alert_pending(db, device_id, &dedup_key).await {
        return;
    }

    // alert_code 唯一：带上设备号 + 毫秒时间戳，避免同一秒内二次抢占互相覆盖
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S%3f");
    let alert_code = if suffix.is_empty() {
        format!("AL-CTRL-{device_id}-{stamp}")
    } else {
        format!("AL-CTRL-{device_id}-{suffix}-{stamp}")
    };
    let _ = sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status,
            occurred_at, created_at, dedup_key, task_id)
         VALUES (?1, '警告', ?2,
            (SELECT id FROM devices WHERE device_id = ?3),
            (SELECT park_id FROM devices WHERE device_id = ?3),
            '未处理', ?4, ?4, ?5,
            (SELECT t.id FROM tasks t
              WHERE t.device_id = (SELECT id FROM devices WHERE device_id = ?3)
                AND t.task_status IN ('执行中', '已暂停')
              ORDER BY (t.task_status = '执行中') DESC, t.updated_at DESC LIMIT 1))",
    )
    .bind(&alert_code)
    .bind(content)
    .bind(device_id)
    .bind(timestamp)
    .bind(Some(dedup_key))
    .execute(db)
    .await;
    // 落库后走统一出口；`alert_flow::should_dispatch` 只在「执行计划期间」才建单 + 推群。
    // 闲置时被抢占只留在告警中心（平台摇杆与任务同样会被门禁拦下，页面上看得见）。
    crate::alert::notify::alert_created(&state.notify(), &alert_code).await;
}

/// 同一台设备、同一个去重键是否已经有一条未处理的抢占告警。
async fn control_alert_pending(db: &SqlitePool, device_id: &str, dedup_key: &str) -> bool {
    let pending: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM alerts
          WHERE status = '未处理' AND alert_code LIKE 'AL-CTRL-%'
            AND dedup_key = ?1
            AND device_id = (SELECT id FROM devices WHERE device_id = ?2)
          LIMIT 1",
    )
    .bind(dedup_key)
    .bind(device_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    pending.is_some()
}

/// 控制权回到 APP / SDK：自动把 `ctrl_source=3` 那条抢占告警结掉，
/// 避免告警中心长期挂着已恢复的条目。
pub(crate) async fn resolve_control_preempt_alert(
    db: &SqlitePool,
    device_id: &str,
    timestamp: &str,
) {
    resolve_control_alert(db, device_id, timestamp, &format!("ctrl:{device_id}")).await;
}

/// RoamerX 控制权回到本端 / 被释放：结掉「其他客户端接管」那条告警。
pub(crate) async fn resolve_control_owner_alert(db: &SqlitePool, device_id: &str, timestamp: &str) {
    resolve_control_alert(db, device_id, timestamp, &format!("ctrl:{device_id}:owner")).await;
}

async fn resolve_control_alert(db: &SqlitePool, device_id: &str, timestamp: &str, dedup_key: &str) {
    let _ = sqlx::query(
        "UPDATE alerts SET status = '已处理', handled_at = ?1
          WHERE status = '未处理' AND alert_code LIKE 'AL-CTRL-%'
            AND device_id = (SELECT id FROM devices WHERE device_id = ?2)
            AND dedup_key = ?3",
    )
    .bind(timestamp)
    .bind(device_id)
    .bind(dedup_key)
    .execute(db)
    .await;
}

#[cfg(test)]
mod runtime_odometer_tests {
    use super::*;
    use chrono::{Local, NaiveDateTime, TimeZone};

    fn local_at(ts: &str) -> chrono::DateTime<Local> {
        let naive = NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S").expect("时间格式");
        Local
            .from_local_datetime(&naive)
            .single()
            .expect("本地时间")
    }

    /// 今日运行时长：同一自然日按心跳间隔累计；跨天 / 掉线间隔 / 本体离线不累计
    #[test]
    fn runtime_minutes_follow_heartbeat_intervals_and_reset_daily() {
        let now = local_at("2026-12-16 10:00:10");
        // 首次心跳（换天）：清零
        assert_eq!(
            next_runtime_tick(
                Some("2026-12-15"),
                3600,
                Some("2026-12-15 23:59:50"),
                &now,
                Some(true)
            ),
            ("2026-12-16".to_string(), 0)
        );
        // 同一天正常 10s 间隔：+10s
        assert_eq!(
            next_runtime_tick(
                Some("2026-12-16"),
                590,
                Some("2026-12-16 10:00:00"),
                &now,
                Some(true)
            ),
            ("2026-12-16".to_string(), 600)
        );
        // 中间掉线（间隔超过 120s）：不把离线时间算进来
        assert_eq!(
            next_runtime_tick(
                Some("2026-12-16"),
                600,
                Some("2026-12-16 09:50:00"),
                &now,
                Some(true)
            ),
            ("2026-12-16".to_string(), 600)
        );
        // 本体离线（bodyOnline=false）：不累计
        assert_eq!(
            next_runtime_tick(
                Some("2026-12-16"),
                600,
                Some("2026-12-16 10:00:00"),
                &now,
                Some(false)
            ),
            ("2026-12-16".to_string(), 600)
        );
        // 没有上一帧心跳（刚建档）：只记日期，不加上未知间隔
        assert_eq!(
            next_runtime_tick(Some("2026-12-16"), 0, None, &now, Some(true)),
            ("2026-12-16".to_string(), 0)
        );
    }

    /// 累计里程：第一次只记基准；之后按增量（米 → 公里）累加；读数回落 / 跳变只重设基准
    #[test]
    fn odometer_accumulates_meter_deltas_and_survives_resets() {
        // 首次只记基准，不把本体从开机起跑的 12345 m 整笔加进去
        assert_eq!(
            next_odometer_tick(0.0, None, 12345.0, Some(10)),
            (0.0, Some(12345.0))
        );
        // 走 10m → +0.01 km
        assert_eq!(
            next_odometer_tick(0.0, Some(12345.0), 12355.0, Some(10)),
            (0.01, Some(12355.0))
        );
        // 读数没变（固件 `mile_data` 恒 0 之类）：不变
        assert_eq!(
            next_odometer_tick(0.01, Some(12355.0), 12355.0, Some(10)),
            (0.01, Some(12355.0))
        );
        // 本体重启，读数掉回 0：只重设基准，累计不回退
        assert_eq!(
            next_odometer_tick(0.01, Some(12355.0), 0.0, Some(10)),
            (0.01, Some(0.0))
        );
        // 重启后走 5m → +0.005 km（保留 1m 精度）
        assert_eq!(
            next_odometer_tick(0.01, Some(0.0), 5.0, Some(10)),
            (0.015, Some(5.0))
        );
        // 读数异常跳变（10s 内涨 5000m）：只重设基准，不加进累计
        assert_eq!(
            next_odometer_tick(0.015, Some(5.0), 5005.0, Some(10)),
            (0.015, Some(5005.0))
        );
        // 坏读数（NaN / 负数）：整条忽略
        assert_eq!(
            next_odometer_tick(0.015, Some(5005.0), f64::NAN, Some(10)),
            (0.015, Some(5005.0))
        );
        assert_eq!(
            next_odometer_tick(0.015, Some(5005.0), -1.0, Some(10)),
            (0.015, Some(5005.0))
        );
    }
}
