-- @migration-name: add_map_markers

-- 地图标注点位：垃圾桶 / 消防栓 / 灭火器 / 其他，**只给平台看**，用于在图上提示
-- 「这里有什么」，不参与导航、也不进地图包。
--
-- 为什么不写进 `map_edit/edit_info.json`（那里有 `forbidden_areas`）：
-- 那个文件会被设备客户端合并进本体，随「下发到狗体」写到机器人上；标注是纯平台
-- 提示信息，本体既不认识也不需要，写进去等于多一份要被遥控器保存冲掉、还会吓到
-- 现场的数据。所以标注单独一张表，**`map_hash` / 地图包一个字节都不动**。
--
-- 坐标系与禁止区域一致：`x` / `y` 是**栅格像素坐标**（左上角原点，y 向下），
-- 前端按 `resolution` / `origin` 换米制。`marker_type` 只认
-- `trash`（垃圾桶）/ `hydrant`（消防栓）/ `extinguisher`（灭火器）/ `other`（其他），
-- 由服务层校验；`marker_name` 是可选备注名（「其他」时建议填）。
CREATE TABLE IF NOT EXISTS dog_map_marker (
    id INTEGER PRIMARY KEY,
    map_id INTEGER NOT NULL,
    marker_type TEXT NOT NULL,
    marker_name TEXT,
    x REAL NOT NULL,
    y REAL NOT NULL,
    remarks TEXT,
    user_id INTEGER,
    create_time TEXT NOT NULL,
    update_time TEXT,
    is_deleted INTEGER NOT NULL DEFAULT 0
);

-- 列表查询永远带 map_id + is_deleted，走一条普通索引
CREATE INDEX IF NOT EXISTS idx_dog_map_marker_map ON dog_map_marker(map_id, is_deleted);
