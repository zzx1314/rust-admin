-- 计划「验收」任务：点击验收时生成一条新的任务，只执行触发告警的航点 / 航段。
--
-- 关联方式：
--   * `verify_source_task_id`：验收任务对应的原巡检计划（点「执行」时按原计划
--     的关联告警检查待验收工单，全部处理完的自动标「已完成」）；
--   * `verify_points`：只保留哪些航点的到点动作（0 基，逗号分隔，对应
--     `routeData.points` 下标）；
--   * `verify_legs`：只保留哪些航段的段任务（0 基，起点航点下标；最后一个航点
--     下标表示 `returnLeg` 返航段）。
-- 普通任务这三列保持 NULL（不下发过滤）。

ALTER TABLE tasks ADD COLUMN verify_source_task_id INTEGER REFERENCES tasks(id) ON DELETE SET NULL;
ALTER TABLE tasks ADD COLUMN verify_points TEXT;
ALTER TABLE tasks ADD COLUMN verify_legs TEXT;

CREATE INDEX IF NOT EXISTS idx_tasks_verify_source ON tasks(verify_source_task_id);
