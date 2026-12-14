-- 控制源抢占的宽限窗口（2026-12 现场：任务跑完返回起点后，本体还会报一段时间
-- `ctrl_source = 3`——它自己还没释放导航能力——控制台立刻弹「控制权不在平台」，
-- 看着像刚被人用遥控器抢走）。
--
-- `ctrl_source_since`：当前这个 `ctrl_source` 值从什么时候开始连续（只在变化时改写）。
-- 用途：日志 / 事件里说清「3 从什么时候开始」，离开 3 时算出「持续了多久」——
-- 现场攒几轮就能判断这段是任务收尾还是真抢占（宽限窗口本身按「任务结束时间」起算，
-- 见 `CTRL_PREEMPT_RELEASE_GRACE_SECS`）。
--
-- `ctrl_preempt`：服务端判定「确实像外部抢占」的结论（1 = 弹提示 / 落 `AL-CTRL-*`），
-- 心跳每帧重算。`ctrl_source` 始终是原始读数（遥控 / 任务下发的门禁仍按它拦），
-- 前端弹窗只用这个结论，否则任务刚收尾的那几十秒会一直闪「控制权被占用」。
ALTER TABLE devices ADD COLUMN ctrl_source_since TEXT;
ALTER TABLE devices ADD COLUMN ctrl_preempt INTEGER NOT NULL DEFAULT 0;
