-- 设备管理可为本设备指定「园区下的某一张地图」。
--
-- 与 `active_map_id` 区分：
--   * `map_version_id`：人工在设备编辑里选定的目标地图（NULL = 跟随园区默认基线）；
--   * `active_map_id`：设备心跳上报的当前生效地图（客户端确认载图收敛后才覆写）。
-- 换园区 / 解绑时人工选定值清空，避免把上一个园区的图带到新园区。
ALTER TABLE devices ADD COLUMN map_version_id TEXT;
