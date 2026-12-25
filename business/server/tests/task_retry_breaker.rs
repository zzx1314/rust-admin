//! 连续失败熔断（`fail_streak`）与「事件留痕操作人」的回归测试。
//!
//! 现场背景（2026-11-30 `TK-1129-23 广汇工业园test4`）：本体定位 / 传感器持续失效时，
//! 一条计划 20 分钟里被「异常 → 执行中」拉了十几次——平台的异常自愈每次重派都会把
//! 状态写回「执行中」，叠加人工「拖回待执行再下发」（顺手清零重试预算），界面上看着
//! 就是平台自己在乱跑，狗在场上白跑到没电。而且事件流里只有状态、没有操作人，
//! 「谁把它拖回待执行的」查不出来。
//!
//! 这里钉住四件事：
//! 1. 连续失败到阈值（默认 5）后**不再自动重派**，只在时间线里留一条「已熔断」；
//! 2. 人工下发不受熔断限制（现场已经确认过原因），并且会清掉「本轮自动重试次数」；
//! 3. 任务「已完成」把连续失败计数清零；
//! 4. 事件流带 `actor`：人工操作是登录账号，自动重试 / 看门狗是 `系统`。
//!
//! `ROBODOG_LOCATE_RETRY_DELAY_SECS=1` 把 20s 的等待压到 1s，避免为了验一条链路干等。

mod common;

use common::*;

use futures_util::SinkExt;
use robodog_ops_server::app::AppState;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const DEVICE_CODE: &str = "RD-004";
const TASK_CODE: &str = "TK-BREAKER-1";
const ROUTE_CODE: &str = "RT-BREAKER-1";
/// 熔断阈值（与 `gateway::tasks::AUTO_RETRY_BREAKER` 的默认值一致）
const BREAKER: i64 = 5;

async fn test_state() -> (AppState, TempDb) {
    let (state, db) = test_state_for_service().await;
    mark_device_dispatchable(&state, DEVICE_CODE).await;
    (state, db)
}

async fn register_device(port: u16) -> DeviceWs {
    common::register_device(port, DEVICE_CODE).await
}

async fn report(ws: &mut DeviceWs, payload: Value) {
    ws.send(Message::Text(
        json!({ "msgType": "task_progress", "payload": payload }).to_string(),
    ))
    .await
    .expect("发送进度帧失败");
    next_msg(ws, "task_progress_ack", Duration::from_secs(5))
        .await
        .expect("进度上报没有 ack");
}

async fn insert_real_map(pool: &sqlx::SqlitePool) -> String {
    let map_id = "TEST-MAP-BREAKER@v1.0";
    sqlx::query(
        "INSERT INTO map_versions (id, park_id, map_name, version, frame_id, crs, origin,
            resolution, status, map_width, map_height, file_path, source, created_at)
         VALUES (?1, 1, 'TEST-MAP-BREAKER', 'v1.0', 'test_map', 'ROS map_server', '-14.85, -13.45, 0.0',
            '0.05 m/px', '已发布', 1088, 940, 'maps/test-model.zip', 'backend', '2026-11-01 00:00:00')",
    )
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap();
    map_id.to_string()
}

async fn insert_route(pool: &sqlx::SqlitePool, map_id: &str) -> i64 {
    // 航点策略一律「终止任务」：本文件验的是**连续失败熔断**，
    // 让航点级「跳过 / 重试」也掺进来会把断言搅混。
    let data = json!({
        "schemaVersion": 3,
        "coordFrame": "map",
        "loop": "往返",
        "points": [
            {"name": "P1", "x": -10.0, "y": -10.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []},
            {"name": "P2", "x": -5.0, "y": -5.0, "dwell": 0, "radius": 0.3, "must": true,
             "heading": 0, "onFail": "终止任务", "actions": []}
        ],
        "legs": [{"mode": "沿道路", "speed": 1.2, "avoid": "标准", "actions": []}],
        "returnLeg": null
    });
    sqlx::query(
        "INSERT INTO routes (route_code, route_name, park_id, status, version, loop_mode,
            default_speed, route_data, point_count, distance_m, duration_s, battery_pct,
            map_version_id, created_at, updated_at, created_by)
         VALUES (?1, '熔断路线', 1, '已发布', 'v1.0', '往返', 1.2, ?2, 2, 14.1,
            12, 0, ?3, '2026-11-01 00:00:00', '2026-11-01 00:00:00', 1)",
    )
    .bind(ROUTE_CODE)
    .bind(data.to_string())
    .bind(map_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn insert_task(pool: &sqlx::SqlitePool, route_id: i64) -> i64 {
    let device_pk: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE device_id = ?1")
        .bind(DEVICE_CODE)
        .fetch_one(pool)
        .await
        .unwrap();
    let stamp = robodog_ops_server::core::db::now();
    // 定位重试预算放大到 10：本文件要验「熔断先于预算用完」，预算是另一条用例的事
    sqlx::query_scalar(
        "INSERT INTO tasks (task_code, task_name, task_type, execute_mode, level, device_id,
            park_id, route_id, plan_start, plan_end, task_status, progress, publish_status,
            locate_retries, locate_timeout_secs, created_at, updated_at)
         VALUES (?1, '连续失败熔断', '定时巡检', '临时下发', '常规', ?2, 1, ?3, '00:00', '23:59',
            '待执行', 0, '已发布', 10, 60, ?4, ?4)
         RETURNING id",
    )
    .bind(TASK_CODE)
    .bind(device_pk)
    .bind(route_id)
    .bind(&stamp)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// `(task_status, fail_streak, auto_retry_count)`
async fn task_row(state: &AppState) -> (String, i64, i64) {
    sqlx::query_as(
        "SELECT task_status, fail_streak, auto_retry_count FROM tasks WHERE task_code = ?1",
    )
    .bind(TASK_CODE)
    .fetch_one(&state.db)
    .await
    .expect("任务应存在")
}

/// 一条「定位失效」的异常上报（`failureKind = localization` → 走计划级定位重试）
async fn report_localization_failure(ws: &mut DeviceWs, progress: i64) {
    report(
        ws,
        json!({
            "taskCode": TASK_CODE, "status": "异常", "progress": progress,
            "pointIndex": 1, "waypointIndex": 0, "stage": "patrol.navigating",
            "message": "定位失效：5009 定位状态 122（定位丢失）",
            "failureKind": "localization",
        }),
    )
    .await;
}

async fn events(state: &AppState, id: i64) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT event_type, title, actor FROM task_events WHERE task_id = ?1 ORDER BY id ASC",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await
    .expect("读事件失败")
}

#[tokio::test]
async fn repeated_failures_stop_auto_redispatch_and_leave_a_trail() {
    unsafe { std::env::set_var("ROBODOG_LOCATE_RETRY_DELAY_SECS", "1") };
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("下发请求失败");
    assert_eq!(response.status().as_u16(), 200, "首次下发应该成功");
    next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("首次下发没有收到 task_dispatch");

    // ① 反复失败：每次自动重派成功后都回到「执行中」，下一条异常又算新的一次失败。
    //    阈值 5 → 前 4 次还能自动重派，第 5 次失败时熔断。
    for attempt in 1..=BREAKER {
        report_localization_failure(&mut ws, 10).await;
        let (status, streak, _) = task_row(&state).await;
        assert_eq!(status, "异常");
        assert_eq!(streak, attempt, "第 {attempt} 次失败要记进连续失败计数");

        if attempt < BREAKER {
            next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
                .await
                .unwrap_or_else(|| panic!("第 {attempt} 次失败后应该自动重派"));
        } else {
            assert!(
                next_msg(&mut ws, "task_dispatch", Duration::from_secs(3))
                    .await
                    .is_none(),
                "连续失败达到 {BREAKER} 次后不能再自动重派"
            );
        }
    }

    // ② 任务保持异常，本轮自动重派次数 = 阈值 - 1（第 5 次失败没有重派）
    let (status, streak, auto_retries) = task_row(&state).await;
    assert_eq!(status, "异常");
    assert_eq!(streak, BREAKER);
    assert_eq!(auto_retries, BREAKER - 1);

    // ③ 时间线里要能看懂：熔断事件带原因，且是平台自己做的（actor = 系统）
    let trail = events(&state, id).await;
    let blocked = trail
        .iter()
        .find(|(kind, title, _)| kind == "auto_retry_blocked" && title.contains("熔断"))
        .unwrap_or_else(|| panic!("缺少「自动重试已熔断」事件：{trail:?}"));
    assert_eq!(
        blocked.2.as_deref(),
        Some("系统"),
        "自动重试 / 熔断是平台行为，事件里要标成系统"
    );
    let auto_retry_actors: Vec<_> = trail
        .iter()
        .filter(|(kind, title, _)| {
            *kind == "dispatch" && title.contains("已下发") && title.contains(TASK_CODE)
        })
        .map(|(_, _, actor)| actor.as_deref())
        .collect();
    assert!(
        auto_retry_actors.contains(&Some("系统")),
        "自动重派的下发事件要标明是系统做的：{auto_retry_actors:?}"
    );
    assert!(
        auto_retry_actors.contains(&Some("admin")),
        "人工首次下发要记在操作人头上：{auto_retry_actors:?}"
    );

    // ④ 人工下发不受熔断限制（现场已经确认过原因），并把「本轮自动重试次数」清零
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("人工下发请求失败");
    assert_eq!(response.status().as_u16(), 200, "人工下发不能被熔断拦住");
    next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("人工下发没有收到 task_dispatch");
    let (status, streak, auto_retries) = task_row(&state).await;
    assert_eq!(status, "执行中");
    assert_eq!(auto_retries, 0, "人工下发后本轮自动重试次数归零");
    assert_eq!(
        streak, BREAKER,
        "连续失败计数是计划健康度，不该被人工重跑抹掉"
    );

    // ⑤ 真的跑完了：连续失败计数清零，之后再有失败重新算
    report(
        &mut ws,
        json!({
            "taskCode": TASK_CODE, "status": "已完成", "progress": 100,
            "pointIndex": 2, "waypointIndex": 1, "stage": "patrol.completed",
            "message": "巡检完成",
        }),
    )
    .await;
    let (status, streak, auto_retries) = task_row(&state).await;
    assert_eq!(status, "已完成");
    assert_eq!(streak, 0, "跑完一轮要把连续失败计数清零");
    assert_eq!(auto_retries, 0);
}

#[tokio::test]
async fn manual_status_change_records_the_operator() {
    // 现场最常被问的一句：「谁把它拖回待执行的」。事件流必须能直接答上来。
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    let response = reqwest::Client::new()
        .put(format!("http://127.0.0.1:{port}/api/tasks/{id}/status"))
        .bearer_auth(&token)
        .json(&json!({"taskStatus": "待执行", "progress": 0}))
        .send()
        .await
        .expect("改状态请求失败");
    assert_eq!(response.status().as_u16(), 200);

    let trail = events(&state, id).await;
    let changed = trail
        .iter()
        .find(|(kind, title, _)| kind == "status" && title.contains("状态变更为"))
        .unwrap_or_else(|| panic!("缺少状态变更事件：{trail:?}"));
    assert_eq!(
        changed.2.as_deref(),
        Some("admin"),
        "人工改状态要记下是哪个账号：{trail:?}"
    );

    // 接口也要把 actor 透出去（详情页直接显示）
    let body: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/api/tasks/{id}/events"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("事件列表请求失败")
        .json()
        .await
        .expect("事件列表不是 JSON");
    let actors: Vec<_> = body["data"]
        .as_array()
        .expect("事件列表应为数组")
        .iter()
        .filter_map(|event| event["actor"].as_str())
        .collect();
    assert!(actors.contains(&"admin"), "事件接口要带 actor 字段：{body}");
}

/// 客户端门禁拒发（「本体正在执行上一轮任务」）不是这条计划的错，**不能吃掉熔断预算**。
///
/// 现场 2026-12-03 `TK-1203-30`：一条**已删计划**的暂停任务挂在本体上占着导航能力，
/// 连点五次「开始执行」都被客户端当场拒掉（一条都没发给本体），平台却按「执行中 → 异常」
/// 记了五次连续失败，时间线上写着「先排查本体定位/导航」，实际跟定位一点关系都没有。
///
/// 这类失败（`waypoint::is_untouchable_failure`）本来就不会触发自动重派，
/// 计数只会让别人的问题把这条计划熔断掉。
#[tokio::test]
async fn busy_rejections_do_not_burn_the_breaker_budget() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    let client = reqwest::Client::new();
    let dispatch = |client: reqwest::Client, token: String| async move {
        client
            .post(format!("http://127.0.0.1:{port}/api/tasks/{id}/dispatch"))
            .bearer_auth(token)
            .send()
            .await
            .expect("下发请求失败")
            .status()
            .as_u16()
    };

    // 连点 BREAKER + 1 次：每次都「下发成功 → 客户端拒收报异常」。
    for attempt in 1..=BREAKER + 1 {
        assert_eq!(dispatch(client.clone(), token.clone()).await, 200);
        next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("第 {attempt} 次下发没有收到 task_dispatch"));

        report(
            &mut ws,
            json!({
                "taskCode": TASK_CODE, "status": "异常", "progress": 0,
                "message": "本体正在执行上一轮任务（5009 显示本体 task_state 非 idle）：\
                            本条未下发给本体。等上一轮结束 / 取消后再重新下发，不要重复点「开始执行」",
            }),
        )
        .await;

        let (status, streak, _) = task_row(&state).await;
        assert_eq!(status, "异常");
        assert_eq!(
            streak, 0,
            "第 {attempt} 次「被客户端拒发」不该计入连续失败（任务根本没下发）"
        );
    }

    // 时间线里不该出现熔断：它要留给「真的在失败」的计划
    let trail = events(&state, id).await;
    assert!(
        !trail
            .iter()
            .any(|(kind, _, _)| kind == "auto_retry_blocked"),
        "被拒发不触发自动重派，也不该写熔断事件：{trail:?}"
    );

    // 对照：换成真的失败（定位失效）就要正常计数。
    // 注意先重新下发一次把它拉回「执行中」——连续失败只在「执行中 → 异常」这一跳计。
    assert_eq!(dispatch(client.clone(), token.clone()).await, 200);
    next_msg(&mut ws, "task_dispatch", Duration::from_secs(5))
        .await
        .expect("对照那次下发没有收到 task_dispatch");
    report_localization_failure(&mut ws, 10).await;
    let (_, streak, _) = task_row(&state).await;
    assert_eq!(streak, 1, "真实失败仍要计入连续失败");
}

/// 删除「执行中 / 已暂停」的计划，必须先通知客户端把本体上那条任务收掉。
///
/// 2026-12-03 现场：`TK-1202-26` 停在 `navigation.paused` 时被删，只删了库、没发取消，
/// 本体上那条任务一直挂着（`task_state=paused`），之后每一条新下发都被客户端门禁拒成
/// 「本体正在执行上一轮任务」——删一条计划把整个设备堵了十几分钟。
#[tokio::test]
async fn deleting_a_paused_task_cancels_it_on_the_body() {
    let (state, _db) = test_state().await;
    let port = spawn_server(state.clone()).await;
    let mut ws = register_device(port).await;
    let token = login_http(port).await;
    let map_id = insert_real_map(&state.db).await;
    let route_id = insert_route(&state.db, &map_id).await;
    let id = insert_task(&state.db, route_id).await;

    let client = reqwest::Client::new();
    // 先置成「已暂停」：这条计划的本体任务正停在 paused 上
    let response = client
        .put(format!("http://127.0.0.1:{port}/api/tasks/{id}/status"))
        .bearer_auth(&token)
        .json(&json!({"taskStatus": "已暂停", "progress": 50}))
        .send()
        .await
        .expect("改状态请求失败");
    assert_eq!(response.status().as_u16(), 200);
    // 暂停本身也会推一条 task_control(pause)，先取走
    let pause = next_msg(&mut ws, "task_control", Duration::from_secs(5))
        .await
        .expect("暂停没有推给设备");
    assert_eq!(pause["payload"]["action"], "pause");

    let response = client
        .delete(format!("http://127.0.0.1:{port}/api/tasks/{id}"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("删除请求失败");
    assert_eq!(response.status().as_u16(), 200);

    let cancel = next_msg(&mut ws, "task_control", Duration::from_secs(5))
        .await
        .expect("删计划时没给本体发取消：本体上的任务会一直挂着，后续下发全被拒");
    assert_eq!(cancel["payload"]["action"], "cancel");
    assert_eq!(cancel["payload"]["taskCode"], TASK_CODE);
    assert_eq!(cancel["payload"]["reason"], "计划被删除");

    // 库里的行确实没了
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE id = ?1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .expect("查任务失败");
    assert_eq!(remaining, 0);
}
