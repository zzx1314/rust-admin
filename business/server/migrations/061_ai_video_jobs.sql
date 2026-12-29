-- AI 识别数量核对的带框标记视频：异步回传任务 + 观看页状态（2026-12-28）
--
-- 视频太长时不再往企业微信推文件（普通文件上限 20MB），而是先回一条「观看链接」：
-- 设备客户端异步回传 mp4（`POST /api/recordings/ingest`，meta.uploadId = 这里的
-- upload_id），回传期间链接页显示「回传中 + 预计剩余时间」，完成后自动切到播放器。
-- `recording_id` 指到 `task_recordings.id`（scope = ai_mark）。
CREATE TABLE IF NOT EXISTS ai_video_jobs (
    upload_id TEXT PRIMARY KEY,
    task_code TEXT NOT NULL,
    plan_id TEXT,
    point_index INTEGER NOT NULL DEFAULT -1,
    action_index INTEGER NOT NULL DEFAULT 0,
    scope TEXT NOT NULL DEFAULT 'leg',
    kind TEXT NOT NULL DEFAULT 'alert',
    device_code TEXT NOT NULL DEFAULT '',
    point_name TEXT,
    expected_bytes INTEGER NOT NULL DEFAULT 0,
    duration_sec REAL NOT NULL DEFAULT 0,
    recording_id INTEGER,
    status TEXT NOT NULL DEFAULT 'uploading',
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_ai_video_jobs_recording ON ai_video_jobs(recording_id);
