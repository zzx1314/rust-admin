-- 设备运行指标口径修正（2026-12）：
--
-- 1) 今日运行时长：由服务端按心跳间隔累计「本体在线」的实际秒数，按本地自然日重置。
--    旧客户端把 1Hz 的 1315 帧数直接当分钟数上报（快 60 倍、重启清零、不跨天重置），
--    平台以前原样覆写 `runtime_minutes`。现在以 `runtime_seconds` + `runtime_day` 为准，
--    读取时换算成分钟（`DEVICE_SELECT` 里的 `runtime_seconds / 60 AS runtime_minutes`）。
ALTER TABLE devices ADD COLUMN runtime_day TEXT;
ALTER TABLE devices ADD COLUMN runtime_seconds INTEGER NOT NULL DEFAULT 0;

-- 2) 累计里程：`odometer` 统一为「累计公里」。旧客户端直接把 1315 `mile_data`（单位米）
--    当 odometer 上报，平台原样落库、前端再标 km（大 1000 倍，且本体重启就归零）。
--    `odometer_raw` 记上一次设备上报的累计米读数，服务端按增量累加到 `odometer`；
--    存量数据是旧口径的米值，这里统一折算成公里并把米读数留作基准。
ALTER TABLE devices ADD COLUMN odometer_raw REAL;
UPDATE devices SET odometer_raw = odometer WHERE odometer > 0;
UPDATE devices SET odometer = odometer / 1000.0 WHERE odometer > 0;
