-- 设备当前朝向（度，地图系：0° = 地图 +X、逆时针为正，[0,360)，1 位小数）。
--
-- 设备客户端随心跳 `heading` 上报（取自 1401 位姿 orientation 的 yaw，只在定位就绪
-- 且过了稳定窗的可信位姿才带值）。路线编辑器「实时打点」据此同时给新航点设「到点朝向」。
-- NULL = 老客户端 / 还没收到可信位姿。
ALTER TABLE devices ADD COLUMN heading REAL;
