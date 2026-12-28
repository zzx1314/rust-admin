//! 数量核对「带框标记视频」→ 企业微信**普通文件**消息（`msgtype=file`）回归。
//!
//! 背景：企业微信群机器人**没有 `video` 消息类型**（官方只有 text/markdown/
//! markdown_v2/image/news/file/voice/template_card），所以板端收口后渲染的
//! 带框标记视频（mp4）只能 `upload_media?type=file` → `msgtype=file` 当普通文件
//! 补发到群里；单文件 ≤ 20MB。
//!
//! 这些用例钉住：
//! 1. 客户端上报的 mp4 base64 → `NoticeFile`（校验文件头 / 体积），入队 `file_only` Notice；
//! 2. `ai_video`（kind=alert）按去重键归到本窗口那条数量告警；
//! 3. `ai_video`（kind=ok）是数量一致回执，不落告警、级别 Info 绕开 min_level；
//! 4. 开关 `wecom_alert_video = false` → 不补发文件；
//! 5. 不是 MP4 / 体积超限 → 校验层拒绝，不影响告警本身。

mod common;

use common::*;

use robodog_ops_server::alert::notify::{self, Notice};
use robodog_ops_server::app::AppState;
use robodog_ops_server::domain::gateway_types::AiVideoPayload;
use tokio::sync::mpsc;

/// 最小 MP4 头（12 字节：`ftyp` box 在 bytes[4..8]）。
const MP4_BASE64: &str = "AAAAGGZ0eXBtcDQy";

async fn build_state() -> (AppState, mpsc::Receiver<Notice>, TempDb) {
    test_state_with_notices("alert-video").await
}

/// 一条 `执行中` 任务所属的设备（数字主键 + 设备编号）。
async fn device_in_task(state: &AppState) -> (i64, String) {
    let (id, code): (i64, Option<String>) = sqlx::query_as(
        "SELECT t.device_id, d.device_id
           FROM tasks t
           LEFT JOIN devices d ON d.id = t.device_id
          WHERE t.task_status = '执行中' AND t.device_id IS NOT NULL
          ORDER BY t.id ASC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .expect("播种数据里应至少有一条执行中的任务");
    (id, code.expect("设备应有 device_id"))
}

async fn insert_count_alert(state: &AppState, code: &str, dedup_key: &str) -> String {
    let (device, _) = device_in_task(state).await;
    sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, status, occurred_at,
            created_at, dedup_key)
         VALUES (?1, '警告', ?2, ?3, '未处理', '2026-12-25 17:25:25', '2026-12-25 17:25:25', ?4)",
    )
    .bind(code)
    .bind("AI 识别数量核对不一致：任务「A区上午例行巡检」航段「航段 1→2」检查 3 个，实际检出 2 个")
    .bind(device)
    .bind(dedup_key)
    .execute(&state.db)
    .await
    .expect("插入告警失败");
    code.to_string()
}

fn video_payload(kind: &str, window_id: &str, task_code: &str, dedup_point: i64) -> AiVideoPayload {
    AiVideoPayload {
        window_id: window_id.to_string(),
        action_index: Some(0),
        task_code: task_code.to_string(),
        plan_id: task_code.to_string(),
        point_index: Some(dedup_point),
        scope: "leg".to_string(),
        kind: kind.to_string(),
        evidence: "/opt/xjpt/backpack_dashboard/backend/detect_jobs/TK-1/leg0-ai-dogcam.mp4"
            .to_string(),
        evidence_video: Some(MP4_BASE64.to_string()),
    }
}

/// 合法 MP4 → `NoticeFile`；非 MP4 / 空 / 坏 base64 被拒
#[test]
fn video_file_validates_mp4_header() {
    let file = notify::video_file(MP4_BASE64, "AI标记_TK-1_P1.mp4").expect("最小 MP4 应通过");
    assert_eq!(file.file_name, "AI标记_TK-1_P1.mp4");
    assert_eq!(file.bytes.len(), 12);
    assert!(
        notify::video_file("aGVsbG8=", "x.mp4").is_err(),
        "hello 不是 MP4"
    );
    assert!(notify::video_file("", "x.mp4").is_err());
    assert!(notify::video_file("@@@", "x.mp4").is_err());
    // 空白 / 换行要能吃掉（现场 base64 命令默认 76 列换行）
    assert!(notify::video_file("AAAAGGZ0\neXBtcDQy\n", "x.mp4").is_ok());
}

/// `ai_video`（kind=alert）→ 入队一条 `file_only` Notice（带 mp4 字节），
/// 且按 `ai_dedup_key` 同一口径归到那条数量告警。
#[tokio::test]
async fn client_video_alert_queues_a_file_message() {
    let (state, mut rx, _temp) = build_state().await;
    let (_, device_code) = device_in_task(&state).await;
    let key = format!("ai:{device_code}:TK-1:0:leg:count");
    let code = insert_count_alert(&state, "AL-VID-1", &key).await;

    let payload = video_payload("alert", "AIW-1", "TK-1", 0);
    state
        .ai_patrol
        .on_client_video(&state, &device_code, &payload)
        .await;

    let notice = rx.try_recv().expect("标记视频应入队");
    assert!(notice.file_only, "视频是晚到的附件，不能重发卡片");
    assert_eq!(notice.dedupe_key, format!("alert-video:{code}"));
    assert!(!notice.bypass_min_level, "沿用告警本身的级别门禁");
    let file = notice.file.expect("应带 mp4 文件");
    assert_eq!(file.file_name, "AI标记_TK-1_P1.mp4");
    assert_eq!(file.bytes.len(), 12);
    assert!(notice.image.is_none());
}

/// 数量一致回执的标记视频（kind=ok）：不落告警，级别 Info 且绕开 min_level
#[tokio::test]
async fn client_video_ok_is_info_and_bypasses_min_level() {
    let (state, mut rx, _temp) = build_state().await;
    let (_, device_code) = device_in_task(&state).await;

    let payload = video_payload("ok", "AIW-2", "TK-2", 0);
    state
        .ai_patrol
        .on_client_video(&state, &device_code, &payload)
        .await;

    let notice = rx.try_recv().expect("一致回执的标记视频应入队");
    assert!(notice.file_only);
    assert!(notice.bypass_min_level, "巡检回执不能被全局 min_level 静默");
    assert_eq!(notice.level, notify::Level::Info);
    assert!(notice.file.is_some());
    assert!(
        notice.dedupe_key.starts_with("count-video:"),
        "{}",
        notice.dedupe_key
    );
}

/// 关掉开关就不再补发文件（告警/回执照旧）
#[tokio::test]
async fn video_can_be_switched_off() {
    let (state, mut rx, _temp) = build_state().await;
    sqlx::query(
        "UPDATE settings SET setting_value = 'false' WHERE setting_key = 'wecom_alert_video'",
    )
    .execute(&state.db)
    .await
    .expect("关掉视频开关失败");
    let (_, device_code) = device_in_task(&state).await;
    let key = format!("ai:{device_code}:TK-3:0:leg:count");
    insert_count_alert(&state, "AL-VID-3", &key).await;

    let payload = video_payload("alert", "AIW-3", "TK-3", 0);
    state
        .ai_patrol
        .on_client_video(&state, &device_code, &payload)
        .await;
    assert!(rx.try_recv().is_err(), "开关关掉后不该入队文件消息");
}

/// 不是 MP4 的上报：校验层拒绝、不入队（告警卡片早已发出，不受影响）
#[tokio::test]
async fn invalid_video_is_dropped() {
    let (state, mut rx, _temp) = build_state().await;
    let (_, device_code) = device_in_task(&state).await;
    let key = format!("ai:{device_code}:TK-4:0:leg:count");
    insert_count_alert(&state, "AL-VID-4", &key).await;

    let mut payload = video_payload("alert", "AIW-4", "TK-4", 0);
    payload.evidence_video = Some("aGVsbG8=".to_string());
    state
        .ai_patrol
        .on_client_video(&state, &device_code, &payload)
        .await;
    assert!(rx.try_recv().is_err(), "坏视频不能入队");
}
