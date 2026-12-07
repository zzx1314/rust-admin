-- @migration-name: create_shell_exec

-- 远程终端（shell agent）执行台账：谁、在什么时候、对哪台设备、跑了什么命令、
-- 退出码与输出（截断后保留），用于事后追查。
--
-- 为什么单独一张表而不是复用 `dog_command_audit`：
-- `dog_command_audit.action` 是「指令名」（同步地图 / 召回充电…），一条指令对应
-- 一次设备动作；远程终端是**任意 shell**，还带输出与退出码，混进去会让「指令
-- 审计」页面多出一堆无法归类的行，也没地方放输出。
--
-- 输出只保留尾部若干字节（服务端截断，见 `shell::store`），完整的实时输出在
-- 内存里（`shell::hub`），页面滚屏用；命令结束后页面从这张表回放。
CREATE TABLE IF NOT EXISTS dog_shell_exec (
    id INTEGER PRIMARY KEY,
    exec_id TEXT NOT NULL,
    device_code TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    username TEXT NOT NULL,
    command TEXT NOT NULL,
    cwd TEXT,
    status TEXT NOT NULL,
    exit_code INTEGER,
    output_text TEXT,
    output_bytes INTEGER NOT NULL DEFAULT 0,
    truncated INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER,
    error TEXT,
    create_time TEXT NOT NULL,
    update_time TEXT,
    is_deleted INTEGER NOT NULL DEFAULT 0
);

-- 正式机 sqlite3 是 3.7（不认 partial index），所以这里是普通唯一索引。
CREATE UNIQUE INDEX IF NOT EXISTS uk_dog_shell_exec_id ON dog_shell_exec(exec_id);
CREATE INDEX IF NOT EXISTS idx_dog_shell_exec_device ON dog_shell_exec(device_code, id);
