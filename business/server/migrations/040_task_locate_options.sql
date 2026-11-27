-- 计划级定位容错：长直道 / 特征重复路段（走廊、广场）SLAM 定位容易漂移或丢失，
-- 以前只有客户端硬编码的「2 次 × 60s」起步前重定位，跑动中丢了只能人工点
-- 「从断点继续」。这里把两个旋钮放到计划上：
--
-- `locate_retries`：定位类失败后，服务端**自动从断点重新派单**的次数。
--   一次「重试」= 一条完整的 task_dispatch（客户端会重新载图定位 + 从断点继续），
--   所以它同时覆盖两种现场：
--   ① 在该路段**起步**时定位不收敛 / 定位连接超时（没有断点 → 从起点重跑）；
--   ② 巡检**途中**定位失效（有断点 → 从最后一个到达的航点继续）。
--   默认 1 = 存量计划也自愈一次（与「定位容错」的现场预期一致）；
--   真不想重试的计划在页面上改成 0。
--
-- `locate_timeout_secs`：客户端**单次**载图重定位等收敛的上限（原来硬编码 60s）。
--   走廊里完整重定位经常要 60~120s，超时太短会把「慢」当成「失败」。
--
-- `locate_retry_count`：本轮已经自动重试过几次（人工下发 / 任务完成时清零），
--   与 `locate_retries` 一起构成重试预算，避免失效路段上无限重派。
ALTER TABLE tasks ADD COLUMN locate_retries INTEGER NOT NULL DEFAULT 1;
ALTER TABLE tasks ADD COLUMN locate_timeout_secs INTEGER NOT NULL DEFAULT 60;
ALTER TABLE tasks ADD COLUMN locate_retry_count INTEGER NOT NULL DEFAULT 0;
