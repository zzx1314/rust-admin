-- @migration-name: create_auth_token
-- 登录会话（access / refresh 令牌）持久化表。
--
-- 中台默认把会话存这里（`token_store = "sqlite"`），这样**升级 / 重启服务不掉线**：
-- 以前用进程内存（`token_store = "memory"`）时，重启后上一进程存的令牌全没了，
-- `validate_token` 查不到 → 401 → 前端 refresh 也 401 → 所有人被踢回登录页。
--
-- key 与 Redis / 内存版完全一致：`auth:token:<user_id>` / `auth:refresh:<user_id>`；
-- expires_at 是 unix 秒，NULL 表示永不过期（当前两条链路都带 TTL，这里只为兼容）。
-- 写入时（登录 / 轮换）顺手删过期行，所以不需要额外的清理任务。
CREATE TABLE IF NOT EXISTS auth_token (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    expires_at INTEGER
);

-- 只用于「清理过期行」这一条 DELETE。
CREATE INDEX IF NOT EXISTS idx_auth_token_expires_at ON auth_token (expires_at);
