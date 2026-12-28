# robodog-shell-agent — 中台远程终端代理

一个**独立**的小进程：出站连中台，收命令、在本机执行、把输出实时回传。

```text
   /opt/robodog/shell-agent（独立 systemd unit）
        ──dial(出站 ws)──▶ 中台 GET /api/dogDevice/shell/ws
        ◀── exec / cancel ───────────────┘
        ──── output / result / pong ─────▶
```

## 为什么不做进设备客户端

设备客户端（`business/client`）是巡检主链路：升级、重启、崩溃都会重连，
而这些恰恰是**需要用远程终端排查**的时刻。所以它是一个完全独立的二进制 +
独立的 unit，`systemctl restart robodog-device-client` 不会影响它，它挂了也不影响巡检。
（unit 名以现场为准：`systemctl list-units --type=service | grep -Ei "robodog|backpack"`，
现场有的板子叫 `robodog-client.service`，本仓库示例机是 `robodog-device-client.service`。）

中台侧实现见 `backend/src/business/dog/device/shell/`（连接注册表、审计台账、
WS 端点与设备页接口）。

## 构建

与设备客户端同一套交叉编译（部署目标是 aarch64）：

```bash
cd business/shell-agent
cargo build --release --target aarch64-unknown-linux-musl
# 产物：target/aarch64-unknown-linux-musl/release/robodog-shell-agent
```

x86_64 现场机器把 target 换成 `x86_64-unknown-linux-musl`。

## 安装（现场机器，需要 root）

一键（推荐，包里带 `install.sh`）：

```bash
tar xzf robodog-shell-agent-aarch64-*.tgz -C /tmp/shell-agent
SHELL_AGENT_TOKEN=<中台 APP_DOG__SHELL_TOKEN> \
SHELL_AGENT_DEVICE_CODE=<中台台账设备编号> \
  /tmp/shell-agent/install.sh
```

手工等价步骤：

```bash
# 1) 二进制
install -m 0755 robodog-shell-agent /opt/robodog/shell-agent

# 2) 配置（令牌与中台 APP_DOG__SHELL_TOKEN 一致）
install -d -m 0755 /etc/robodog
install -m 0600 /dev/null /etc/robodog/shell-agent.env
#   编辑 /etc/robodog/shell-agent.env（参考 deploy/shell-agent/shell-agent.env.example）
#   SHELL_AGENT_ENABLED=1 / WS_URL / TOKEN / DEVICE_CODE 四项必填

# 3) systemd
install -m 0644 deploy/shell-agent/shell-agent.service /etc/systemd/system/robodog-shell-agent.service
systemctl daemon-reload
systemctl enable --now robodog-shell-agent

# 4) 自检
/opt/robodog/shell-agent --print-config    # 令牌打码，确认四项都非空
journalctl -u robodog-shell-agent -n 30 --no-pager
```

日志里看到 `已连上中台`（同时中台日志里有「终端代理已接入中台」）就算通。
设备页「更多 → 远程终端」的徽标应变成「代理在线」。

## 中台侧开关

```bash
# 必填：不配就是「未启用」，WS 端点直接 400，设备页显示未启用
export APP_DOG__SHELL_TOKEN="$(openssl rand -hex 32)"
# 可选（默认值如下）
export APP_DOG__SHELL_ADMIN_ONLY=true      # false = 设备分管用户也能用
export APP_DOG__SHELL_TIMEOUT_SECS=3600    # 单条命令超时上限
export APP_DOG__SHELL_MAX_OUTPUT_BYTES=262144
```

设备编号必须先在**中台台账**里（业务平台同步过来的 `dog_device.device_id`），
否则握手会被拒绝：日志写「设备编号不在中台台账」。

## 发布包（升级客户端 / 自己）

通道不传字节（`exec` 是命令 + 文本输出），所以安装包放中台，设备用**签名链接**自己拉：

```bash
# 中台机器上（目录默认 <upload_dir>/releases，生产是
# /opt/hz/rust-admin/zentai/data/device_uploads/releases/）
scp robodog-device-client-aarch64-20261207 /opt/hz/rust-admin/zentai/data/device_uploads/releases/

# 设备页「更多 → 发布包」→ 选包 →「下载」（只校验）或「升级」（目标按包名识别）
# 等价接口（不传 action = 按包名推断升级目标；包名需含 client）：
#   POST /api/dogDevice/{id}/releases/dispatch {"name":"…"}
```

设备端执行的是：`curl -C - <签名 URL>`（没有 curl 自动退回 `wget -c`）→
`sha256sum -c -` → `install` → `systemctl restart`；**校验不过不会安装**。
`robodog-shell-agent-...` 包名含 `shell-agent`，设备页点「升级」按包名走
`install-agent`（`setsid nohup` detach 自升级，当前连接会断开几秒）。
签名链接 15 分钟有效，过期就在设备页再点一次。

背包 Agent（`backpack_dashboard`）也能发：把 `backend/`（含 `agent.py`，可选顶层
`frontend/`）打成 tgz 放进同一个目录，**包名含 `backpack`**（如
`backpack-dashboard-backend.tgz`），设备页点「升级」就行（后端按包名推断
`install-backpack-agent`）。它会先备份 `/opt/xjpt/backpack_dashboard/backend`、只覆盖
代码（保留 `cell_keys.json` / `*.jsonl` / `detect_jobs/`），重启后验
`systemctl is-active backpack-agent` + `/api/temp`。`rknn/` 模型 300M 不走这条链路，
换模型单独发。

## 行为约定

| 项 | 说明 |
| --- | --- |
| 连接地址 | `SHELL_AGENT_WS_URL` 写**中台根地址**（`ws://39.107.55.13:3007`）即可，路径自动补 `/api/dogDevice/shell/ws`；带路径的完整 URL 原样使用（反代子路径 / 手连） |
| 执行方式 | `/bin/sh -lc "<命令>"`，工作目录 `SHELL_AGENT_CWD` 或命令自带 `cwd` |
| 进程组 | 子进程自成一组，取消 / 超时 `SIGKILL` **整组**（连 `ping`、`tail -f` 一起） |
| stdin | 接 `/dev/null`（`cat` / `read` 不会挂住） |
| 超时 | 服务端按 `[dog] shell_timeout_secs` 夹紧，代理再按 `SHELL_AGENT_MAX_TIMEOUT` 夹一次 |
| 输出上限 | 超过 `maxBytes` 只计数、标 `truncated`，不再转发（`yes` / `tail -f` 不会打爆 4G） |
| 断链 | 中台连接一断，本机所有在跑的命令立即结束（没人要输出了） |
| 并发 | 同一设备最多 3 条（服务端强制），再多返回「已有 N 条命令在执行」 |
| 审计 | 每条命令落中台 `dog_shell_exec`：操作人 / 设备 / 命令 / 退出码 / 输出（截断） |
| 不提供 | 交互式 PTY（`vim` / `top` 请用 ssh）、stdin 流、多用户会话 |

## 安全边界

- **默认不启用**：没有 `SHELL_AGENT_ENABLED=1` 拒绝启动；中台没有令牌直接拒绝连接；
- 令牌只走 `x-service-token` 头，明文 `ws://` 与现有中台入口（`:3007`）一致；
  走 `wss://` 时可用 `SHELL_AGENT_CA_FILE` **钉死**自签证书（不做「跳过校验」）；
- 中台默认只允许**管理员**使用（`[dog] shell_admin_only`），设备可见性沿用
  `dog_user_device` 数据权限；
- 所有命令都留痕（`dog_shell_exec`，30 天），执行历史在设备页可见。
