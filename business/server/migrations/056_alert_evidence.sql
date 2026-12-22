-- 告警证据图平台侧留档：板端命中的画框 JPG 原先只作为企业微信 `msgtype=image`
-- 发一次就随 `ai_cleanup` 从板端删掉，告警正文里只剩一串板端路径，工单详情点不开。
-- 现在服务端收到图片字节时就落一份到 `<alert_evidence_dir>/<alert_id>/`，并记一行
-- 元数据；前端按 `GET /api/alerts/evidence/{id}/file` 取 Blob 显示缩略图 / 大图。
--
-- `file_path` 是相对 `alert_evidence_dir` 的路径，接口不回绝对目录；`source_path`
-- 只是板端原始路径（展示 / 排查用，服务端从不拿它当文件路径打开）。
CREATE TABLE IF NOT EXISTS alert_evidence (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    alert_id INTEGER NOT NULL REFERENCES alerts(id) ON DELETE CASCADE,
    label TEXT,
    source_path TEXT,
    file_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    mime TEXT NOT NULL DEFAULT 'image/jpeg',
    file_size INTEGER NOT NULL DEFAULT 0,
    sha256 TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_alert_evidence_alert ON alert_evidence(alert_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_alert_evidence_alert_sha
    ON alert_evidence(alert_id, sha256);
