-- 板端背包服务（`backpack-agent`）健康快照：客户端 30s 探一次 `GET /api/temp`，
-- 随心跳 `backpackOk` / `backpackError` 上报。
--
-- 背景：计划的航点 / 航段动作（AI 识别 / 拍照 / 录像 / 语音播报 / 红外测温 / 灯光）
-- 全由设备客户端在板端调 `127.0.0.1:8000` 的背包 Agent；Agent 挂了 / 没起来时
-- 平台照样把任务推下去，巡检能走但那些动作一个都执行不了，现场只看到「任务跑了、
-- 什么都没拍/没识别」。现在下发前按计划是否包含这些动作做门禁：
-- 设备报过「背包服务异常」且快照新鲜 → 人工下发 400 + 原因（任务保持待执行），
-- 自动下发 / 补发只留原因，等背包服务恢复后自动接上。
--
-- `backpack_ok`：1 正常 / 0 异常；NULL = 老客户端 / 还没上报过（当「不知道」，不拦）。
-- `backpack_error`：异常时的原因（连接被拒 / HTTP 5xx …），正常时清空。
-- `backpack_at`：这条快照的收到时间；超过 `dispatch::BACKPACK_FRESH_SECS`（5 分钟）
-- 当「不知道」处理，不拿旧快照拦任务。
ALTER TABLE devices ADD COLUMN backpack_ok INTEGER;
ALTER TABLE devices ADD COLUMN backpack_error TEXT;
ALTER TABLE devices ADD COLUMN backpack_at TEXT;
