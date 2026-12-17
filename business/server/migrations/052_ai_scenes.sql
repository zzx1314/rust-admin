-- 平台 AI 模型库（场景目录）+ 设备模型目录快照。
--
-- 背景：路线模板是园区 / 平台级资产，不属于某只狗；而模型目录（`rknn/models/<scene>/`）
-- 是每只狗自己板端的事实。以前路线编辑器直接读某只狗的 `/api/detect/tasks`，多狗时
-- 编辑依赖设备在线、校验还可能拿错狗的目录。
--
-- 现在：
--   device_ai_catalogs —— 每台狗最近一次上报的板端模型目录（`/api/detect/tasks` 原样），
--                          客户端 60s 刷一次随心跳 `aiCatalog` 带上来（`ai_point.tasks` 也存）；
--   ai_scenes          —— 平台模型库：把所有上报过的场景合并起来（payload 是板端场景 JSON
--                          原样 + `task` = 场景 id），路线编辑器只读这里，不依赖任何狗在线。
-- 某台狗缺某个场景只用于可用性提示 / 执行期兜底（`missing_scene` 跳过 + 写任务时间线）。
CREATE TABLE IF NOT EXISTS ai_scenes (
    scene TEXT PRIMARY KEY,
    payload TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS device_ai_catalogs (
    device_code TEXT PRIMARY KEY,
    tasks TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL
);
