//! 本体故障码（`4021`）的本地留痕：航线执行引擎靠它判「卡住」还是「跑得慢」。

use super::ZhProClient;
use std::time::{Duration, Instant};

impl ZhProClient {
    /// `4021` 故障码保留窗口：现场一条故障每 5s 重推一次（`report.rs` 有去重，
    /// 这里要留原样），10 分钟足够覆盖「卡在最后一个点」那几百秒。
    const FAULT_LOG_WINDOW: Duration = Duration::from_secs(600);
    /// 故障日志条数上限：4021 是周期性重推，不封顶会一直涨
    const FAULT_LOG_LIMIT: usize = 256;

    /// 记一条本体故障码（`4021` 的 `code`）。
    ///
    /// 航线执行引擎靠它区分「跑得慢」与「规划器根本进不去」，见
    /// `route.rs::final_point_stall_reason`（只剩最后一个点）与
    /// `route.rs::waypoint_stall_reason`（中途点，含 `13378 离障碍物太近`）。
    /// 只留码值，不留全文：
    /// 平台侧的告警/工单由 `report.rs` 负责，这里纯粹是本地判定用。
    pub async fn note_fault(&self, code: i64) {
        let now = Instant::now();
        let mut guard = self.recent_faults.lock().await;
        guard.push((code, now));
        guard.retain(|(_, at)| now.duration_since(*at) <= Self::FAULT_LOG_WINDOW);
        if guard.len() > Self::FAULT_LOG_LIMIT {
            let excess = guard.len() - Self::FAULT_LOG_LIMIT;
            guard.drain(..excess);
        }
    }

    /// `window` 内收到过的故障码（按到达顺序）
    pub async fn recent_fault_codes(&self, window: Duration) -> Vec<i64> {
        let now = Instant::now();
        let guard = self.recent_faults.lock().await;
        guard
            .iter()
            .filter(|(_, at)| now.duration_since(*at) <= window)
            .map(|(code, _)| *code)
            .collect()
    }
}
