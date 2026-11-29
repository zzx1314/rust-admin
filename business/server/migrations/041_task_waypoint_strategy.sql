-- 航点「异常策略」（`routeData.points[].onFail`）的自动重派记账。
--
-- 策略本身挂在路线的航点上（`跳过继续` / `重试 N 次` / `终止任务`，解析见
-- `src/waypoint.rs`），这里只记「这一轮跑到哪、这个点已经重试了几次」：
--
-- `waypoint_round_start`：**本轮**下发的起点航点（0 基）。每次 task_dispatch 由
--   `push_task_dispatch` 写成「载荷里的 startIndex」（= `resume_index`，没有就是 0）。
--   两个用途：
--   ① 「跳过继续」要能前进：下一次异常的目标点取 `max(resume_index, round_start)`，
--      否则同一轮的第二条「异常」上报把 resume 算回被跳过的点时会原地打转；
--   ② 换了一轮（人工下发 / 上次重派）就重新开始计数。
--
-- `waypoint_retry_point` / `waypoint_retry_count`：当前在哪个点上重试了几次。
--   同一个点累加，目标点变了就归零；「跳过继续」不消耗重试次数。
--   人工下发 / 拖回待执行 / 任务完成时清零（与 `locate_retry_count` 同一口径）。
ALTER TABLE tasks ADD COLUMN waypoint_round_start INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN waypoint_retry_point INTEGER;
ALTER TABLE tasks ADD COLUMN waypoint_retry_count INTEGER NOT NULL DEFAULT 0;
