//! 上一轮遗留的本体任务必须先收尾。
//!
//! 本体对「已有一个未结束任务」回 `13897 resource conflict (capability busy)`，而任务
//! 被暂停（`5004`）后不会自动结束 —— 平台直接重新下发时第一个 `5000` 必然被拒。

use crate::zhpro::client::ZhProClient;
use crate::zhpro::route::Control;
use crate::zhpro::route::wait_body_idle;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;
use tracing::warn;

use super::super::Deps;
use super::super::TaskMeta;

pub(super) async fn previous_runner(
    deps: &Deps<'_>,
    client: &Arc<ZhProClient>,
    meta: &TaskMeta<'_>,
) {
    let code = meta.code;
    let Some(previous) = deps.local_runner.lock().await.take() else {
        return;
    };
    // 先标「被顶替」再取消：上一轮的收尾会异步跑完，那时它**不能**再上报
    // 「任务已取消」—— 否则会把平台刚下发的这一轮翻成异常，
    // 新一轮的「执行中」上报又被终态不可回退的守卫丢掉
    // （2026-11-27 `TK-1127-22`：17:12:30 旧 runner 报「任务已取消」，
    // 平台 17:12~17:16 一条进度都没有）。
    previous.mark_superseded();
    let had_robot_task = previous.current_nav_task().await.is_some();
    match previous.control(Control::Cancel).await {
        Ok(()) => {
            if had_robot_task {
                info!("任务 {code}：已 5002 取消上一轮本体导航任务，等本体释放导航能力");
                // 以前是硬睡 2s：本体其实几百毫秒就回 idle 了，白等 1.5s。
                // 改成「等到本体 task_state=idle，最多 2s」——上限不变，
                // 快了就立刻走（5000 会被 13897 拒的原因就是能力没释放）。
                const RELEASE_WAIT: Duration = Duration::from_secs(2);
                let wait = std::time::Instant::now();
                if wait_body_idle(client, RELEASE_WAIT).await {
                    info!(
                        "任务 {code}：本体已释放导航能力（{}ms）",
                        wait.elapsed().as_millis()
                    );
                } else {
                    warn!(
                        "任务 {code}：{}s 内没等到本体回 idle，仍然继续下发",
                        RELEASE_WAIT.as_secs()
                    );
                }
            }
        }
        Err(e) => warn!("取消上一轮本体导航任务失败: {e}"),
    }
}
