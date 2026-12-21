-- 计划 ↔ 告警 ↔ 工单的「验收」闭环（2026-12 需求）。
--
-- 1. `alerts.task_id`：告警发生在哪条巡检计划期间，直接挂到计划上。
--    以前只能从 `dedup_key` 的 `ai:<设备>:<任务>:...` 反推，页面拿不到「这个计划
--    有几个告警 / 几条工单」。新建告警时按设备当前执行中（或已暂停）的任务写入；
--    删除计划时外键置空（历史告警保留）。
-- 2. 工单验收阶段沿用「待验收」：业务人员点「已处理」进入待验收，
--    计划页面「验收」/ 执行前检查通过后 → 已完成。
--    旧数据（若出现过 `待核实`）统一回 `待验收`。

ALTER TABLE alerts ADD COLUMN task_id INTEGER REFERENCES tasks(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_alerts_task ON alerts(task_id);

-- AI 告警旧数据从结构化去重键回填：`ai:<deviceCode>:<taskCode>:<point>:<what>`
UPDATE alerts
   SET task_id = (
       SELECT t.id
         FROM tasks t
         JOIN devices d ON d.id = alerts.device_id
        WHERE alerts.dedup_key LIKE 'ai:' || d.device_id || ':' || t.task_code || ':%'
        LIMIT 1
   )
 WHERE task_id IS NULL
   AND dedup_key LIKE 'ai:%';

-- 工单验收阶段统一回「待验收」（保留已有关联告警 / 轨迹不变）
UPDATE work_orders SET status = '待验收' WHERE status = '待核实';
