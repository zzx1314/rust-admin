-- 连续失败熔断 + 事件留痕「谁做的」+ 自动重派的可见性。
--
-- 现场背景（2026-11-30 `TK-1129-23 广汇工业园test4`）：一条计划在本体定位持续失效的
-- 情况下，20 分钟里被「异常 → 执行中」拉了十几次。两个来源叠在一起：
--
--   ① 平台的异常自愈（航点异常策略 / 计划级定位重试）每次重派都会把状态写成「执行中」；
--   ② 控制台把卡片拖回「待执行」（= 清零重试预算）再点「开始执行」。
--
-- 结果就是事件流里只能看到状态在跳，看不出是谁/什么机制干的，也拦不住。
--
-- `fail_streak` / `fail_streak_started_at`：**连续失败次数**与这一串失败的第一条时间。
--   只在「执行中 → 异常」这一跳 +1；超过熔断窗口（默认 30 分钟）重新从 1 计数；
--   任务「已完成」清 0。自动重派在 `fail_streak >= ROBODOG_AUTO_RETRY_BREAKER`
--   （默认 5）时直接停手（人工「开始执行 / 从断点继续」不受限制）。
--   为什么不按下发次数算：人工拖回待执行会清预算，按次数算的熔断在现场等于没有。
--
-- `auto_retry_count` / `auto_retry_at`：**本轮**平台已经自动重派过几次 / 最近一次时间。
--   任务完成或人工下发时清零；卡片上据此显示「本轮自动重试 N 次」，
--   不用点进详情翻事件流才知道狗为什么又跑起来了。
--
-- `task_events.actor`：谁做的（登录账号 / `系统` / `中台`）。以前只有事件没有操作人，
--   「谁把它拖回待执行的」只能靠服务端日志里有没有自动重发那几行反推。
ALTER TABLE tasks ADD COLUMN fail_streak INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN fail_streak_started_at TEXT;
ALTER TABLE tasks ADD COLUMN auto_retry_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN auto_retry_at TEXT;
ALTER TABLE task_events ADD COLUMN actor TEXT;
