//! runner 跑起来之后的两条后台链路：
//!
//! - [`bind_watcher`]：把 runner 拿到的本体任务号补进 `active`（5009 的跟随前提）；
//! - [`spawn`]：真正跑这条任务，并在收尾时上报终态、关掉 AI / 灯光 / 播报 / 录像 / 拍照 /
//!   测温、摘下槽位与上下文。

use crate::maps::clear_local_runner;
use crate::maps::is_current_runner;
use crate::task::report::report_abnormal;
use crate::task::report::report_progress;
use crate::task::state::bind_nav_task;
use crate::task::state::clear_active_task_if;
use crate::zhpro::route::RouteRunner;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;
use tracing::warn;

use super::super::Deps;

/// 把 runner 拿到的本体任务号补进 `active`：5009 的跟随（航点 AI / 航点灯光 /
/// 阶段与终态上报）都要求先有 `nav_task_id`，而巡检的 5000 是 runner 自己发的
/// （见 [`bind_nav_task`]）。**不能**再靠 5009 的 `current_task` 猜——那可能是上一轮
/// 还没交还的任务。200ms 一轮，跑到就退出。
pub(super) fn bind_watcher(deps: &Deps<'_>, runner: &Arc<RouteRunner>, code: &str) {
    let watcher_runner = runner.clone();
    let slot = deps.local_runner.clone();
    let active = deps.active.clone();
    let code = code.to_string();
    tokio::spawn(async move {
        for _ in 0..300 {
            // 任务已经收尾（runner 被摘掉）或已被新一轮替换：不再等。
            // 同一个 taskCode 会被反复下发（现场反复点「开始执行」），只比
            // taskCode 会把上一轮的任务号绑到新一轮上。
            if !is_current_runner(&slot, &watcher_runner).await {
                return;
            }
            if let Some(id) = watcher_runner.current_nav_task().await {
                if bind_nav_task(&active, &code, &id).await {
                    info!("任务 {code} 绑定本体任务号 {id}：5009 的航点 AI / 航点灯光从此生效");
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        warn!("任务 {code} 60s 内没有拿到本体任务号：5009 不会跟随这条任务");
    });
}

pub(super) fn spawn(deps: &Deps<'_>, runner: Arc<RouteRunner>, code: String, total_points: i64) {
    let out = deps.out_tx.clone();
    let state = deps.state.clone();
    let active = deps.active.clone();
    let runner_slot = deps.local_runner.clone();
    let ai = deps.ai.clone();
    let lights = deps.lights.clone();
    let recorder = deps.recorder.clone();
    let speaker = deps.speaker.clone();
    let photographer = deps.photographer.clone();
    let thermal = deps.thermal.clone();
    tokio::spawn(async move {
        let outcome = runner.run().await;
        // 已被同一 taskCode 的新一轮顶替：这一轮的结论、以及按 taskCode 共享的
        // AI / 灯光 / 播报 / 拍照状态**全部归新一轮**，这里一个都不能动。
        // 以前照常上报，于是平台先收到「任务已取消」→ 任务翻成异常，
        // 新一轮的进度上报再被「终态不可回退」全部丢掉。
        if runner.is_superseded() {
            info!(
                "任务 {code}：本轮已被新一轮下发顶替，不再上报终态（结果：{:?}）",
                outcome.as_ref().map(|o| o.success)
            );
            clear_local_runner(&runner_slot, &runner).await;
            return;
        }
        let (status, message, progress) = match outcome {
            Ok(o) if o.success => (
                "已完成",
                format!(
                    "{}（{}/{} 航点）",
                    o.message, o.completed_points, o.total_points
                ),
                100,
            ),
            Ok(o) => (
                "异常",
                // `skipped` 是「本轮按跳过继续跳掉的航点数」：没有跳过就别拼一个「（0）」
                // （低电中断的文案后面跟个「（0）」会被读成「从 0 继续」或「0 个航点」）。
                if o.skipped > 0 {
                    format!("{}（跳过 {} 个航点）", o.message, o.skipped)
                } else {
                    o.message
                },
                crate::task::report::abnormal_progress(o.completed_points, o.total_points),
            ),
            Err(e) => {
                // runner 提前返回 Err（断链 / 计划缺失等）时也按已完成的点数报进度，
                // 不能写死 100%（否则最后没到的航点在地图上被画成已完成）。
                let (done, total) = runner.progress().await;
                (
                    "异常",
                    format!("执行失败: {e}"),
                    crate::task::report::abnormal_progress(done, total),
                )
            }
        };
        // 本轮**失败的那个航点**（0 基路线下标）：导航模式一段多个目标时，
        // `waypointIndex` 只是「最近到过」的点，平台光靠它会套错 `onFail`
        // （2026-12-09 `TK-1209-36`：到过 P3、卡在 P4，本该跳过 P4）。
        let failed_index = if status == "异常" {
            runner.failed_index().await
        } else {
            None
        };
        // 定位类失败：只发一条带 `failureKind` 的异常上报，平台据此按计划级
        // 「定位重试」预算自动从断点重派（见服务端
        // `gateway::tasks::is_localization_failure`）。老平台忽略这个字段。
        if status == "异常" {
            let failure_kind =
                crate::zhpro::route::is_localization_failure(&message).then_some("localization");
            report_abnormal(
                &out,
                &code,
                message,
                progress,
                Some(total_points),
                failure_kind,
                failed_index,
            )
            .await;
        } else {
            report_progress(
                &out,
                &code,
                status,
                100,
                Some(message),
                None,
                None,
                Some(total_points),
            )
            .await;
        }
        // 本地跑的路子同样要在任务收尾时清掉整个计划的板端存证
        // 先关识别窗口（导航模式最后一段的终态不算业务终态，pump 不会替我们关）
        ai.stop("本地任务结束").await;
        ai.finish_plan(&code, "本地任务结束").await;
        // 本地跑不一定会走到 5009 的「离开航点」，这里直接收灯
        lights.finish_task(&code, "本地任务结束").await;
        // 语音播报同理：循环播报不能跟着狗回家
        speaker.finish_task(&code, "本地任务结束").await;
        // 录像：停掉航点 / 航段 / 全两路 ffmpeg。巡检靠 5009 终态帧收口，
        // 但导航模式（`5000 kind=2`）的路线段终态不算业务终态（段尾还要停住
        // 做作业），这单最后一段不会触发 pump 的终态清理 —— 必须在这里收。
        recorder.finish_task(&code, "本地任务结束").await;
        // 照片：停拍 + 回传（本地跑不一定会走到 5009 的终态帧）
        photographer.finish_task(&code, "本地任务结束").await;
        // 红外测温：本轮状态收掉（没有积压要回传，只防迟到的到点帧再测）
        thermal.finish_task(&code, "本地任务结束").await;
        // 收尾必须把槽位里的 runner 摘掉：业务侧的下发地图 / 继续任务等
        // 门禁都看这个槽位，残留的 runner 会让设备在任务早已结束（甚至
        // 取消）之后仍报「设备正在执行任务」（2026-11-19 现场事故）。
        let still_current = clear_local_runner(&runner_slot, &runner).await;
        // 同理，`active` 也只能摘「自己这一份」：上一轮 runner 的收尾是异步的，
        // 跑到这里时平台可能已经下发了新任务；无条件 `*active = None` 会把新
        // 任务的上下文清掉（5009 不再跟随、进度定时器停报、AI/灯光全失效），
        // 平台看到的是「已下发但没有进度」，狗其实已经在跑。
        //
        // 只比 `taskCode` 还不够：同一个任务会被反复下发（2026-11-27
        // `TK-1127-22` 在 17:12 / 17:15 / 17:23 各下发一次），旧 runner 的收尾
        // 会把新一轮的上下文一起清掉——只有当槽位里**还是自己这一份**时才允许清。
        if still_current {
            clear_active_task_if(&active, &state, &code).await;
        } else {
            info!("任务 {code}：槽位已换成新一轮 runner，本次收尾不动 active 上下文");
        }
    });
}
