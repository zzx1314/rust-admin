-- AI 识别自定义标签 + 说明（云端 / 混合引擎）的平台共享记忆。
--
-- 以前这两样只记在操作员浏览器的 localStorage 里（`robodog_ai_custom_labels` /
-- `robodog_ai_label_notes`）：换电脑 / 清缓存就丢，A 写的说明 B 也看不到。
-- 现在落业务库，全平台登录用户共享：
--   - `label` 忽略大小写唯一（保留第一次 / 最近一次的写法）；
--   - `last_used_seq` 决定自定义标签候选列表的顺序（最近使用在前；单调递增，
--     同一秒内连续操作也能分出先后，`last_used_at` 只作时间展示）；
--   - `note` 是该标签最近一次保存的说明（默认带出到其它航点，用户在某个航点改了只影响
--     那个航点自己的动作，不回写别的航点）；
--   - `note_updated_at` 单独记说明保存时间，`updated_by` 记最近改动人。
CREATE TABLE IF NOT EXISTS ai_label_memory (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    label TEXT NOT NULL COLLATE NOCASE UNIQUE,
    note TEXT NOT NULL DEFAULT '',
    last_used_seq INTEGER NOT NULL DEFAULT 0,
    last_used_at TEXT NOT NULL,
    note_updated_at TEXT,
    created_by INTEGER,
    updated_by INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ai_label_memory_last_used
    ON ai_label_memory (last_used_seq DESC, id DESC);
