-- 路线快照的轻量「版本号」（2026-12-15）：
--
-- 任务列表要能在「又下发了一轮（心跳补发 / 自动重派 / 从断点继续）」时通知前端
-- 重取 `tasks.route_snapshot`，但列表不能带整份 `routeData`（不分页，几十 KB × N 条）。
-- 所以加一列单调递增的版本号：`freeze_route_snapshot` 每次真正写下快照就 +1，
-- `/tasks` 列表返回它（`routeSnapshotVersion`），前端只在版本变了才去拉 `/tasks/{id}`。
--
-- 以前前端打开详情 / 监控时只取一次快照，之后 5s 轮询只看列表（不含快照）：
-- 弹窗开着期间路线被改 + 又下发了一轮，页面还是旧坐标、狗已按新坐标执行。
--
-- 存量行有快照的记为 1（前端打开时记下这一版，下一次下发变成 2 触发重取）。
ALTER TABLE tasks ADD COLUMN route_snapshot_version INTEGER NOT NULL DEFAULT 0;
UPDATE tasks SET route_snapshot_version = 1 WHERE route_snapshot IS NOT NULL;
