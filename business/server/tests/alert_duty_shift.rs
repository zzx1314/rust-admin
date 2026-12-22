//! 告警自动派单按「告警发生时刻的在岗排班」选人。
//!
//! 现场排班是早 / 中 / 夜三班都挂在同一条计划上（同园区、同区域），
//! 如果只靠业务匹配打分三项同分，就变成「谁 id 大派给谁」。正确口径：
//! 先用告警 `occurred_at` 的时刻过滤 `time_range`（左闭右开），
//! 再在覆盖该时刻的排班里打分取最高；该时刻没有任何排班在岗才走园区负责人兜底。
//!
//! 回归：`alert_flow::tests::on_duty_shift_is_picked_when_three_shifts_share_the_plan`
//! 与 `alert_flow::tests::duty_window_is_half_open_and_handles_midnight`（纯函数）。

mod common;

use common::*;
use robodog_ops_server::alert::alert_flow;
use robodog_ops_server::app::AppState;
use robodog_ops_server::core::db::{now, today};

/// 建一个责任人并返回 id。
async fn insert_staff(state: &AppState, code: &str, name: &str) -> i64 {
    sqlx::query(
        "INSERT INTO staff (staff_code, name, role, team, phone, color, status, created_at,
            updated_at)
         VALUES (?1, ?2, '运维工程师', '轮班测试组', '13800009999', '#0284c7', '在岗', ?3, ?3)",
    )
    .bind(code)
    .bind(name)
    .bind(now())
    .execute(&state.db)
    .await
    .expect("插入责任人失败");
    sqlx::query_scalar("SELECT id FROM staff WHERE name = ?1")
        .bind(name)
        .fetch_one(&state.db)
        .await
        .expect("查责任人失败")
}

/// 插入一条当天排班并返回 id。
#[allow(clippy::too_many_arguments)]
async fn insert_shift(
    state: &AppState,
    code: &str,
    date: &str,
    slot: &str,
    time_range: &str,
    staff_id: i64,
    name: &str,
    park_id: i64,
    zone_id: i64,
    task_id: i64,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO shifts (shift_code, shift_date, slot, time_range, staff_id, owner_name,
            park_id, zone_id, task_id, task_name, status, created_at, updated_at, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '轮班测试计划', '已发布', ?10, ?10, 1)",
    )
    .bind(code)
    .bind(date)
    .bind(slot)
    .bind(time_range)
    .bind(staff_id)
    .bind(name)
    .bind(park_id)
    .bind(zone_id)
    .bind(task_id)
    .bind(now())
    .execute(&state.db)
    .await
    .expect("插入排班失败");
    let shift_id = result.last_insert_rowid();
    sqlx::query(
        "INSERT OR IGNORE INTO shift_tasks (shift_id, task_id, task_name)
         VALUES (?1, ?2, '轮班测试计划')",
    )
    .bind(shift_id)
    .bind(task_id)
    .execute(&state.db)
    .await
    .expect("插入排班关联计划失败");
    shift_id
}

/// 插入一条告警（直接落库，调用方自己调 `on_alert`）。
async fn insert_alert(
    state: &AppState,
    code: &str,
    device_pk: i64,
    park_id: i64,
    occurred_at: &str,
    dedup: &str,
) {
    sqlx::query(
        "INSERT INTO alerts (alert_code, level, content, device_id, park_id, status, occurred_at,
            created_at, dedup_key)
         VALUES (?1, '警告', ?2, ?3, ?4, '未处理', ?5, ?5, ?6)",
    )
    .bind(code)
    .bind(format!("轮班派单测试 {code}"))
    .bind(device_pk)
    .bind(park_id)
    .bind(occurred_at)
    .bind(dedup)
    .execute(&state.db)
    .await
    .expect("插入告警失败");
}

#[tokio::test]
async fn dispatch_follows_the_duty_shift_at_alert_time() {
    let (state, _temp) = test_state().await;
    let date = today();

    // 一台正在执行计划的设备（走 `in_task_execution` 的口径），绑到园区 1 / 区域 1
    let (task_id, device_pk): (i64, i64) = sqlx::query_as(
        "SELECT id, device_id FROM tasks
          WHERE task_status = '执行中' AND device_id IS NOT NULL
          ORDER BY id ASC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .expect("播种数据里应有一条执行中的任务");
    sqlx::query("UPDATE devices SET park_id = 1, zone_id = 1 WHERE id = ?1")
        .bind(device_pk)
        .execute(&state.db)
        .await
        .expect("绑定设备园区失败");

    // 隔离播种的当天排班，只留本用例的三班
    sqlx::query("DELETE FROM shifts WHERE shift_date = ?1")
        .bind(&date)
        .execute(&state.db)
        .await
        .expect("清当天排班失败");

    let early_staff = insert_staff(&state, "EMP-E", "早班员").await;
    let middle_staff = insert_staff(&state, "EMP-M", "中班员").await;
    let night_staff = insert_staff(&state, "EMP-N", "夜班员").await;

    let early_shift_id = insert_shift(
        &state,
        "SH-E",
        &date,
        "早班",
        "08:00 - 16:00",
        early_staff,
        "早班员",
        1,
        1,
        task_id,
    )
    .await;
    // 早班故意只留 `shift_tasks` 关系、清掉旧的单值列：验证多计划关系表能独立命中计划
    sqlx::query("UPDATE shifts SET task_id = NULL, task_name = NULL WHERE id = ?1")
        .bind(early_shift_id)
        .execute(&state.db)
        .await
        .expect("清早班旧单值列失败");
    insert_shift(
        &state,
        "SH-M",
        &date,
        "中班",
        "16:00 - 00:00",
        middle_staff,
        "中班员",
        1,
        1,
        task_id,
    )
    .await;
    insert_shift(
        &state,
        "SH-N",
        &date,
        "夜班",
        "00:00 - 08:00",
        night_staff,
        "夜班员",
        1,
        1,
        task_id,
    )
    .await;

    // 三个班同计划 / 同区域 / 同园区 / 都已发布：只有时段能区分派给谁
    for (code, clock, expected_staff, expected_name, expected_slot) in [
        (
            "AL-DUTY-E",
            format!("{date} 09:30:00"),
            early_staff,
            "早班员",
            "早班",
        ),
        (
            "AL-DUTY-M",
            format!("{date} 16:00:00"),
            middle_staff,
            "中班员",
            "中班",
        ),
        (
            "AL-DUTY-N",
            format!("{date} 02:15:00"),
            night_staff,
            "夜班员",
            "夜班",
        ),
    ] {
        insert_alert(
            &state,
            code,
            device_pk,
            1,
            &clock,
            &format!("fault:RD-TEST:{code}"),
        )
        .await;
        let assignment = alert_flow::on_alert(&state.db, code)
            .await
            .expect("应能解析出责任人");
        assert_eq!(
            assignment.staff_id,
            Some(expected_staff),
            "{code}（{clock}）应派给{expected_name}: {}",
            assignment.note
        );
        assert_eq!(assignment.name, expected_name);
        assert!(
            assignment.note.contains(expected_slot),
            "派单依据应写明当班班次: {}",
            assignment.note
        );

        let (order_staff, order_assignee): (Option<i64>, String) = sqlx::query_as(
            "SELECT w.staff_id, w.assignee FROM alerts a
               JOIN work_orders w ON w.id = a.work_order_id
              WHERE a.alert_code = ?1",
        )
        .bind(code)
        .fetch_one(&state.db)
        .await
        .unwrap_or_else(|_| panic!("{code} 应自动建单并回写 work_order_id"));
        assert_eq!(order_staff, Some(expected_staff));
        assert_eq!(order_assignee, expected_name);
    }

    // 三个班的时段都覆盖不到告警时刻（这里故意留 20:00 后的空档）→ 走园区负责人兜底，
    // 而不是硬派给某个已经下班的班次。
    for (code, range) in [
        ("SH-E", "08:00 - 12:00"),
        ("SH-M", "12:00 - 16:00"),
        ("SH-N", "16:00 - 20:00"),
    ] {
        sqlx::query("UPDATE shifts SET time_range = ?1 WHERE shift_code = ?2")
            .bind(range)
            .bind(code)
            .execute(&state.db)
            .await
            .expect("改排班时段失败");
    }
    // 园区 1 的负责人是「陈志远」（播种园区数据里登记）；这里给他建责任人库记录，
    // 验证兜底能把园区负责人对到 `staff_id`
    let staff_owner = insert_staff(&state, "EMP-OWNER", "陈志远").await;
    insert_alert(
        &state,
        "AL-DUTY-GAP",
        device_pk,
        1,
        &format!("{date} 22:00:00"),
        "fault:RD-TEST:gap",
    )
    .await;
    let assignment = alert_flow::on_alert(&state.db, "AL-DUTY-GAP")
        .await
        .expect("兜底也应给出派单结果");
    assert_eq!(
        assignment.staff_id,
        Some(staff_owner),
        "无在岗排班时应派给园区负责人陈志远: {}",
        assignment.note
    );
    assert!(
        assignment.note.contains("园区负责人"),
        "派单依据应说明走了园区负责人兜底: {}",
        assignment.note
    );

    // 跨天：告警发生在前一天的 09:30，应按「前一天」的排班而不是今天的
    let yesterday = (chrono::Local::now() - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    sqlx::query(
        "UPDATE shifts SET shift_date = ?1, time_range = '08:00 - 16:00' WHERE shift_code = 'SH-E'",
    )
    .bind(&yesterday)
    .execute(&state.db)
    .await
    .expect("挪排班日期失败");
    insert_alert(
        &state,
        "AL-DUTY-YESTERDAY",
        device_pk,
        1,
        &format!("{yesterday} 09:30:00"),
        "fault:RD-TEST:yesterday",
    )
    .await;
    let assignment = alert_flow::on_alert(&state.db, "AL-DUTY-YESTERDAY")
        .await
        .expect("应能解析出前一天的责任人");
    assert_eq!(
        assignment.staff_id,
        Some(early_staff),
        "迟到告警应按发生当天的排班找人: {}",
        assignment.note
    );
}
