#!/usr/bin/env bash
#
# 现场安装「中台远程终端」代理（一次性）。
#
# 在目标机器上以 root 执行（包里有 aarch64 静态二进制 + unit + 配置样例）：
#
#   SHELL_AGENT_TOKEN=<中台 APP_DOG__SHELL_TOKEN> \
#   SHELL_AGENT_DEVICE_CODE=<中台台账里的设备编号> \
#     ./install.sh
#
# 可选环境变量：
#   SHELL_AGENT_WS_URL   默认 ws://39.107.55.13:3007（中台根地址，路径自动补）
#   SHELL_AGENT_CA_FILE  中台用自签 https 时的证书路径（一般不用，现场是 http）
#
# 幂等：重复执行只会更新二进制并重启服务；已存在的 /etc/robodog/shell-agent.env
# 不会被覆盖（令牌换了就手工改那个文件再 restart）。
#
# ⛔ 本服务与设备客户端 **互相独立**：装完/重启它不会影响巡检，
#    `systemctl restart robodog-device-client` 也不会把它断开。
#    （unit 名以现场为准：`systemctl list-units --type=service | grep -Ei "robodog|backpack"`）

set -Eeuo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_SRC="$HERE/robodog-shell-agent"
UNIT_SRC="$HERE/shell-agent.service"
ENV_SRC="$HERE/shell-agent.env.example"
ENV_FILE=/etc/robodog/shell-agent.env
BIN_DST=/opt/robodog/shell-agent
UNIT_DST=/etc/systemd/system/robodog-shell-agent.service
WS_URL="${SHELL_AGENT_WS_URL:-ws://39.107.55.13:3007}"

info() { printf '\033[36m[shell-agent]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[shell-agent]\033[0m %s\n' "$*"; }
die() { printf '\033[31m[shell-agent]\033[0m %s\n' "$*" >&2; exit 1; }

[[ "$(id -u)" == "0" ]] || die "请用 root 执行（终端代理要用 root 读 systemd / 内核日志）"
[[ -x "$BIN_SRC" ]] || die "找不到二进制：$BIN_SRC（把整个发布包解压后再执行 ./install.sh）"
[[ -f "$UNIT_SRC" ]] || die "找不到 unit：$UNIT_SRC"

if [[ ! -f "$ENV_FILE" ]]; then
  [[ -n "${SHELL_AGENT_TOKEN:-}" ]] || die "缺少 SHELL_AGENT_TOKEN（值在中台服务器：grep APP_DOG__SHELL_TOKEN /opt/hz/rust-admin/zentai.env）"
  [[ -n "${SHELL_AGENT_DEVICE_CODE:-}" ]] || die "缺少 SHELL_AGENT_DEVICE_CODE（中台设备管理页里的设备编号，例如 TK-1202-28）"

  info "写入 $ENV_FILE"
  install -d -m 0755 /etc/robodog
  umask 077
  {
    printf 'SHELL_AGENT_ENABLED=1\n'
    printf 'SHELL_AGENT_WS_URL=%s\n' "$WS_URL"
    printf 'SHELL_AGENT_TOKEN=%s\n' "$SHELL_AGENT_TOKEN"
    printf 'SHELL_AGENT_DEVICE_CODE=%s\n' "$SHELL_AGENT_DEVICE_CODE"
    printf 'SHELL_AGENT_CWD=/\n'
    [[ -n "${SHELL_AGENT_CA_FILE:-}" ]] && printf 'SHELL_AGENT_CA_FILE=%s\n' "$SHELL_AGENT_CA_FILE"
  } > "$ENV_FILE"
  chmod 0600 "$ENV_FILE"
else
  warn "已存在 $ENV_FILE，保留不覆盖（改配置后 systemctl restart robodog-shell-agent）"
fi

info "安装二进制：$BIN_DST"
install -d -m 0755 /opt/robodog
install -m 0755 "$BIN_SRC" "$BIN_DST"

info "安装 systemd unit：$UNIT_DST"
install -m 0644 "$UNIT_SRC" "$UNIT_DST"
systemctl daemon-reload
systemctl enable robodog-shell-agent >/dev/null 2>&1 || true
systemctl restart robodog-shell-agent

sleep 2
info "服务状态：$(systemctl is-active robodog-shell-agent)"
journalctl -u robodog-shell-agent -n 8 --no-pager 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' || true

cat <<'EOF'

自检：
  /opt/robodog/shell-agent --print-config     # 四项必填都要非空（令牌打码）
  journalctl -u robodog-shell-agent -f        # 看到「已连上中台」即通
中台设备页「更多 → 远程终端」的徽标变成「代理在线」后，本机就不再需要 ssh 了。

注意：
  · 升级本代理时不要在同一条命令里重启它自己 —— 连接会被掐断。用
      setsid nohup sh -c 'sleep 1; install -m755 新二进制 /opt/robodog/shell-agent; systemctl restart robodog-shell-agent' &
    再另发一条命令看 systemctl is-active。
  · 设备编号必须先在**中台台账**里（业务平台同步过来的 dog_device.device_id），
    否则握手被拒，日志写「设备编号不在中台台账」。
EOF
