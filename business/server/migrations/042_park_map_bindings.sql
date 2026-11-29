-- 园区「绑定多张地图」（一个园区可以挂 N 张，其中一张是默认基线）。
--
-- 背景（2026-11-29 现场）：园区页只有一个「地图基线绑定」下拉，选中第二张就把第一张换掉，
-- 而现场一个园区（广汇二期-完整）有多个区域 / 多张图，需要同时挂在园区下。
--
-- 为什么不直接改 `parks.map_version_id`：它是**默认基线**，被两处依赖——
--   ① 路线没显式指定地图时 `resolve_route_map` 用它兜底；
--   ② 园区徽章 `parks.map_status` 跟着它走。
-- 所以保留这一列当「默认图」，多绑定放进这张关系表，升级对现有园区 / 路线零影响。
--
-- `is_default` 与 `parks.map_version_id` 指向同一张图（写入时同步维护）；
-- `sort_order` 给页面排序用（默认图恒为 0，其余按绑定顺序）。
--
-- 地图归属（`map_versions.park_id`）**不因此变成多值**：它仍只记「采集 / 主归属园区」，
-- 一张图可以被多个园区绑定（共用），见 `handlers/parks.rs::ensure_map_usable`。
CREATE TABLE IF NOT EXISTS park_map_bindings (
    park_id INTEGER NOT NULL,
    map_version_id TEXT NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    PRIMARY KEY (park_id, map_version_id)
);

CREATE INDEX IF NOT EXISTS idx_park_map_bindings_map
    ON park_map_bindings(map_version_id);

-- 存量回填：现有「园区基线」就是它的第一张绑定（也是默认图）
INSERT OR IGNORE INTO park_map_bindings (park_id, map_version_id, is_default, sort_order, created_at)
SELECT id, map_version_id, 1, 0,
       strftime('%Y-%m-%d %H:%M:%S', 'now', 'localtime')
FROM parks
WHERE map_version_id IS NOT NULL AND TRIM(map_version_id) <> '';
