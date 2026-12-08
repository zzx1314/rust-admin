//! `5009` 任务状态帧：目标任务的阶段 / 航点下标 / 终态。
//!
//! 一帧要走三件事：
//! 1. **记账**：定位状态每帧写、其余只写通过去重门禁的帧（[`record_snapshot`]）；
//! 2. **留痕**：定位状态与任务快照都只在变化时打一行（`note_*`）；
//! 3. **翻译**：交给 [`handle_status_frame`] 出业务进度、动作收口与终态清理。

use crate::zhpro::mapping::describe_loc_status;
use crate::zhpro::status::StatusFrame;
use std::sync::Arc;

use super::Pump;
use super::status_frame::handle_status_frame;
use super::status_frame::record_snapshot;
use crate::zhpro::protocol::*;
use tracing::debug;
use tracing::info;
use tracing::warn;

impl Pump {
    pub(super) async fn on_task_status(&mut self, env: &Envelope) {
        let Some(frame) = StatusFrame::parse(&env.data) else {
            return;
        };
        {
            let mut guard = self.state.lock().await;
            // 定位状态走 `set_loc_status`：离开「就绪」会把手上那帧 1401 位姿一起作废
            // （「返回起点」不能用载图 / 重定位期间推的 (0,0) 旧值，见 `state.rs::apply_pose`）
            guard.set_loc_status(frame.loc_status);
            guard.loc_fresh = frame.loc_fresh;
        }
        // 同一 boot_id 内按 snapshot_seq 丢弃重复帧，revision 变化才意味着任务内容变化
        let Some(accepted) = self.monitor.lock().await.accept(&frame) else {
            return;
        };
        // 快照时刻 + 「本体此刻是否空闲」+ 载图留痕的恢复：只写**通过去重门禁**
        // 的帧，乱序 / 重复的旧帧不能把状态写回去（见 `record_snapshot`）。
        if let Some(map) = record_snapshot(&self.state, accepted.frame).await {
            // 客户端重启后第一次拿到 5009：本体没重启、定位也收敛了，
            // 上次载的就是这张图 —— 派单时不必再做一次 10~30s 的全量重定位
            info!(
                "载图留痕命中：沿用上次载入的地图 {map}（boot_id 未变、定位已 100），\
                 本次派单不再触发全量重定位"
            );
        }
        if accepted.boot_changed {
            // 算法节点重启（boot_id 变了）：上一轮的 5009 快照全部作废，
            // 本地任务视图也要清空，否则界面/台账会拿着不存在的任务继续跑。
            // 业务任务上下文（active / runner）不在这里清：终态由 runner 自己
            // 的上报或看门狗收尾，清了反而永远报不上去。
            warn!(
                "5009 boot_id 变化（算法节点重启，boot={}），清空本地任务快照",
                accepted.frame.boot_id
            );
            self.state.lock().await.current_task = None;
            self.last_task_log = None;
            // 算法节点重启后定位是全新的一轮，「旧值 → 新值」没有参考意义
            self.last_loc_status = None;
        }
        self.note_loc_status(accepted.frame);
        if accepted.frame.reason != "heartbeat" {
            debug!(
                "5009 帧: reason={} revision={} task_state={} loc={}",
                accepted.frame.reason,
                accepted.frame.revision,
                accepted.frame.robot_task_state,
                accepted.frame.loc_status
            );
        }
        self.note_task_snapshot(accepted.frame);

        let frame = accepted.frame.clone();
        // 下面这一段只碰运行期句柄：拆成字段绑定，`progress_reporter` 要 `&mut`，
        // 与其它只读句柄是**不同字段**，可以同时借。
        let Pump {
            client,
            out_tx,
            state,
            active,
            monitor,
            progress_reporter,
            ai,
            lights,
            recorder,
            speaker,
            photographer,
            thermal,
            ..
        } = self;
        let cleanup = handle_status_frame(
            &frame,
            out_tx,
            state,
            active,
            monitor,
            progress_reporter,
            ai,
            lights,
            recorder,
            speaker,
            photographer,
            thermal,
        )
        .await;
        // 终态后本体没释放导航能力：后台补 5002 + 等 idle。
        // 必须 spawn —— 它最长 15s，不能堵住 5009/1315 的处理链路。
        if let Some(cleanup) = cleanup {
            let client = Arc::clone(client);
            tokio::spawn(async move {
                crate::zhpro::route::release_nav_capability(
                    &client,
                    &cleanup.task_id,
                    &cleanup.task_state,
                )
                .await;
            });
        }
    }

    /// 定位状态时间线：只在变化时打一条。
    ///
    /// 现场最难查的一类问题是「下发后定位准过一次 → 一两秒后又飘走 → 半分钟才
    /// 重新收敛」，根因可能在客户端（多发了 `1302 cmd=62` / `4030`）、也可能在
    /// 本体（`patrol.localizing` 自己重定位）。以前 `journalctl` 里看不到定位
    /// 状态什么时候变的、那时本体在跑哪一步，只能靠 `ROBODOG_FRAME_DUMP` 抓全帧
    /// 再用 jq 翻。有了这一行，默认日志就能对着「已切导航模式 / 4030 / 定位已就绪 /
    /// 5000 载荷」几条直接排出先后顺序（见 `business/client/README.md`
    /// 「巡检起步前的定位守卫」）。
    fn note_loc_status(&mut self, frame: &StatusFrame) {
        if self.last_loc_status == Some(frame.loc_status) {
            return;
        }
        // 带上本体此刻的阶段：`patrol.localizing` 说明这次掉定位是**任务起步**
        // 里本体自己重定位，`-` 说明当时根本没有任务（那就是我们发的
        // 4030 / 切模式把它重置了）。
        let stage = frame
            .current
            .as_ref()
            .or(frame.pending.as_ref())
            .map(|task| task.stage.as_str())
            .filter(|stage| !stage.is_empty())
            .unwrap_or("-");
        let before = self
            .last_loc_status
            .map(|status| format!("{status}({})", describe_loc_status(status)))
            .unwrap_or_else(|| "未知".to_string());
        info!(
            "定位状态 {before} → {}({})：fresh={} 本体阶段={stage} task_state={}",
            frame.loc_status,
            describe_loc_status(frame.loc_status),
            frame.loc_fresh,
            frame.robot_task_state
        );
        self.last_loc_status = Some(frame.loc_status);
    }

    /// 把 current/pending/最近终态的关键字段留痕（只在变化时打一条）
    ///
    /// 5001 code=0 但任务不执行时，只有 stage/error/stop_reason 能说明卡在哪一步。
    fn note_task_snapshot(&mut self, frame: &StatusFrame) {
        let snapshot = frame
            .current
            .as_ref()
            .map(|task| (task, "current"))
            .or_else(|| frame.pending.as_ref().map(|task| (task, "pending")))
            .or_else(|| frame.terminals.first().map(|task| (task, "terminal")));
        let Some((task, source)) = snapshot else {
            self.last_task_log = None;
            return;
        };
        let key = format!(
            "{}|{}|{}|{}|{:?}|{:?}",
            task.task_id,
            task.lifecycle,
            task.stage,
            task.task_type,
            task.error_message,
            task.stop_reason
        );
        if self.last_task_log.as_deref() == Some(key.as_str()) {
            return;
        }
        // 本体的 5009 响应：只在 lifecycle/stage/error 变化时打一条，
        // 所以放在 info —— 默认 `journalctl` 就能看到「本体回什么」。
        // （原始帧本身是 500ms 一条，只在 debug/trace 或帧落盘里出现）
        info!(
            "5009 任务({source}): id={} name={} type={} lifecycle={} stage={} \
             progress={:?} point={:?}/{:?} error={:?} stop={:?} \
             task_state={} loc={}",
            task.task_id,
            task.name,
            task.task_type,
            task.lifecycle,
            task.stage,
            task.progress,
            task.detail_index,
            task.detail_total,
            task.error_message,
            task.stop_reason,
            frame.robot_task_state,
            frame.loc_status
        );
        self.last_task_log = Some(key);
    }
}
