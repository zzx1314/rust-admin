-- 排班支持关联多个巡检计划（原来 `shifts.task_id` / `task_name` 是单值）。
--
-- `shift_tasks` 是排班 ↔ 计划的多对多关系：`shifts.task_id / task_name`
-- 仍保留为「第一个关联计划」的冗余快照（兼容旧接口 / 旧数据 / 告警派单兜底），
-- 新的增删改查与告警匹配以 `shift_tasks` 为准（告警命中任意一个关联计划都算同一计划）。
-- 计划删除时关系行随外键级联删除；排班删除也级联清掉关系行。
CREATE TABLE IF NOT EXISTS shift_tasks (
    shift_id INTEGER NOT NULL REFERENCES shifts(id) ON DELETE CASCADE,
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    -- 计划名快照（列表展示 / 计划改名或删除后仍能看出当时关联过什么）
    task_name TEXT,
    PRIMARY KEY (shift_id, task_id)
);

CREATE INDEX IF NOT EXISTS idx_shift_tasks_task ON shift_tasks(task_id);

-- 把历史单计划排班迁进关系表（幂等：重复执行不会多插）
INSERT OR IGNORE INTO shift_tasks (shift_id, task_id, task_name)
SELECT id, task_id, task_name FROM shifts WHERE task_id IS NOT NULL;
