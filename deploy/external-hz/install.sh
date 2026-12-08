#!/usr/bin/env bash
#
# 在目标服务器（CentOS 7 · root@39.107.55.13）上安装 /opt/hz/rust-admin。
#
# 由 build.sh 打进发布包，随包上传后在包目录里以 root 执行：
#   cd /tmp/ra-deploy && ./install.sh
#
# 幂等：可重复执行用于升级。会保留 data/ 下的数据库与已生成的密钥，
# 只替换二进制、前端产物、migrations 与配置文件（旧配置先备份）。
#
# **按需安装**：发布包里的 `MANIFEST` 列出本次发的是哪几个组件
# （zentai-server / zentai-web / robodog-server / robodog-web / mediamtx），
# 这里只安装这些组件、只重启受影响的 systemd 服务 —— 改个控制台前端不会再把
# mediamtx 和另一个后端一起重启（视频流 / 设备 WS 不白断）。
# 没有 MANIFEST（老发布包 / 手工组包）= 全量安装，行为与以前一致。
set -Eeuo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BASE=/opt/hz/rust-admin
ZENTAI=$BASE/zentai
ROBODOG=$BASE/robodog
# 平台侧视频 SFU（板端 RTSP 推上来 → 浏览器 WHEP 拉下去），见 mediamtx/README 段
MEDIAMTX=$BASE/mediamtx
STAMP="$(date +%Y%m%d%H%M%S)"

info() { printf '\033[36m[install]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[install]\033[0m %s\n' "$*"; }

[[ $EUID -eq 0 ]] || { echo "请用 root 执行" >&2; exit 1; }

random_hex() { od -An -tx1 -N32 /dev/urandom | tr -d ' \n'; }

# ---------------------------------------------------------------- 发布清单
COMPONENTS=""
REV=""
HAS_MANIFEST=false
if [[ -f "$HERE/MANIFEST" ]]; then
  HAS_MANIFEST=true
  COMPONENTS="$(sed -n 's/^components=//p' "$HERE/MANIFEST" | head -1)"
  REV="$(sed -n 's/^rev=//p' "$HERE/MANIFEST" | head -1)"
fi
if ! $HAS_MANIFEST; then
  warn "发布包里没有 MANIFEST：按**全量**安装（老包行为）"
  COMPONENTS="zentai-server,zentai-web,robodog-server,robodog-web,mediamtx"
fi
if [[ -n "$COMPONENTS" ]]; then
  info "本次组件：$COMPONENTS${REV:+（rev ${REV}）}"
else
  info "本次组件：无（只更新安装脚本 / 配置样例，不装二进制、不重启服务）"
fi

has() { [[ ",$COMPONENTS," == *",$1,"* ]]; }
NEED_ZENTAI=false
NEED_ROBODOG=false
NEED_MEDIAMTX=false
{ has zentai-server || has zentai-web; } && NEED_ZENTAI=true
{ has robodog-server || has robodog-web; } && NEED_ROBODOG=true
has mediamtx && NEED_MEDIAMTX=true

# ---------------------------------------------------------------- 目录与用户
info "准备目录 $BASE"
mkdir -p "$ZENTAI"/{config,migrations,web,data/device_uploads} "$ROBODOG"/{migrations,web,data/map_ingest} "$MEDIAMTX"

# ---------------------------------------------------------------- 停旧服务
# 只停要替换文件的服务：运行中的可执行文件不能直接覆盖（ETXTBSY），
# 但没改动的服务不必跟着断（mediamtx 一停，现场所有视频流都要重连）。
#
# ⚠️ 业务平台一重启，**所有设备的 WS 全部要重连**（客户端有能力原地重连并补报进度，
# 但断线那一段的 AI / 录像 / 播报 作业可能跑丢）。任务执行中发版要先打个招呼：
# 2026-12-08 `TK-1208-35` 就是发控制台前端时把正在跑的巡检踢成「异常」的。
if $NEED_ROBODOG && command -v sqlite3 >/dev/null 2>&1; then
  RUNNING="$(sqlite3 "$ROBODOG/data/robodog.db" \
      "select count(*) from tasks where task_status='执行中'" 2>/dev/null || echo 0)"
  if [[ "${RUNNING:-0}" != "0" ]]; then
    warn "有 ${RUNNING} 条任务正在执行：本次重启会踢掉全部设备连接（作业可能中断，跑完再发更稳）"
  fi
fi
if $NEED_ZENTAI; then systemctl stop rust-admin-zentai 2>/dev/null || true; fi
if $NEED_ROBODOG; then systemctl stop rust-admin-robodog 2>/dev/null || true; fi
if $NEED_MEDIAMTX; then systemctl stop mediamtx 2>/dev/null || true; fi

# ---------------------------------------------------------------- 二进制
if has zentai-server && [[ -f "$HERE/zentai/x-rust" ]]; then
  info "安装二进制：zentai/x-rust"
  install -m 0755 "$HERE/zentai/x-rust" "$ZENTAI/x-rust"
fi
if has robodog-server && [[ -f "$HERE/robodog/robodog-ops-server" ]]; then
  info "安装二进制：robodog/robodog-ops-server"
  install -m 0755 "$HERE/robodog/robodog-ops-server" "$ROBODOG/robodog-ops-server"
fi
# mediamtx：平台侧 WebRTC 出口。二进制只有一个，配置由下面按口令渲染（带 *.bak 备份）
if has mediamtx && [[ -f "$HERE/mediamtx/mediamtx" ]]; then
  info "安装二进制：mediamtx"
  install -m 0755 "$HERE/mediamtx/mediamtx" "$MEDIAMTX/mediamtx"
fi

# ---------------------------------------------------------------- 前端与迁移
if has zentai-web && [[ -d "$HERE/zentai/web" ]]; then
  info "同步中台前端产物"
  rsync -a --delete "$HERE/zentai/web/" "$ZENTAI/web/"
fi
if has robodog-web && [[ -d "$HERE/robodog/web" ]]; then
  info "同步业务平台控制台产物"
  rsync -a --delete "$HERE/robodog/web/" "$ROBODOG/web/"
fi
if has zentai-server && [[ -d "$HERE/zentai/migrations" ]]; then
  info "同步中台 migrations（启动时自动迁移）"
  rsync -a "$HERE/zentai/migrations/" "$ZENTAI/migrations/"
fi
if has robodog-server && [[ -d "$HERE/robodog/migrations" ]]; then
  info "同步业务平台 migrations（启动时自动迁移）"
  rsync -a "$HERE/robodog/migrations/" "$ROBODOG/migrations/"
fi

# ---------------------------------------------------------------- 配置
CONFIGS=()
if has zentai-server; then CONFIGS+=("$HERE/config/zentai.config.toml:$ZENTAI/config/config.toml"); fi
if has robodog-server; then CONFIGS+=("$HERE/config/robodog.server.toml:$ROBODOG/server.toml"); fi
for pair in "${CONFIGS[@]+"${CONFIGS[@]}"}"; do
  src="${pair%%:*}"; target="${pair#*:}"
  [[ -f "$src" ]] || continue
  if [[ -f "$target" ]]; then
    cp -a "$target" "$target.bak.$STAMP"
    warn "已备份旧配置：$target.bak.$STAMP"
  fi
  install -m 0644 "$src" "$target"
done
# 现场机器人要用的客户端配置片段（外网地址已填好）：与包同行，不重启服务
if [[ -f "$HERE/config/client.toml.example" ]]; then
  install -m 0644 "$HERE/config/client.toml.example" "$BASE/client.toml.example"
fi

# ---------------------------------------------------------------- mediamtx 配置
# 推流口令只放这里（600），模板里是占位符：进 git 的配置文件不含任何密钥。
# 公网地址：这台机器是 EIP + NAT，网卡上只有内网 IP，必须显式告诉 mediamtx，
# 否则它把 172.29.x.x 当候选地址发给浏览器 → ICE 永远连不上（黑屏）。
MEDIAMTX_ENV=$BASE/mediamtx.env
PUBLISH_PASS=""
if [[ -f "$MEDIAMTX_ENV" ]]; then
  PUBLISH_PASS="$(sed -n 's/^MEDIAMTX_PUBLISH_PASS=//p' "$MEDIAMTX_ENV" | head -1)"
fi
if [[ -z "$PUBLISH_PASS" ]]; then
  PUBLISH_PASS="$(random_hex)"
  umask 077
  printf 'MEDIAMTX_PUBLISH_PASS=%s\n' "$PUBLISH_PASS" > "$MEDIAMTX_ENV"
  chmod 0600 "$MEDIAMTX_ENV"
else
  warn "沿用已有推流口令：$MEDIAMTX_ENV"
fi
PUBLIC_HOST="${MEDIAMTX_PUBLIC_HOST:-39.107.55.13}"
if has mediamtx && [[ -f "$HERE/mediamtx/mediamtx.yml" ]]; then
  if [[ -f "$MEDIAMTX/mediamtx.yml" ]]; then
    cp -a "$MEDIAMTX/mediamtx.yml" "$MEDIAMTX/mediamtx.yml.bak.$STAMP"
  fi
  sed -e "s|__PUBLISH_PASS__|$PUBLISH_PASS|g" \
      -e "s|__PUBLIC_HOST__|$PUBLIC_HOST|g" \
      "$HERE/mediamtx/mediamtx.yml" > "$MEDIAMTX/mediamtx.yml"
  chmod 0640 "$MEDIAMTX/mediamtx.yml"
fi

# ---------------------------------------------------------------- HTTPS 证书（自签）
# 浏览器只在安全上下文（https / localhost / 手动加白的源）里开放麦克风与 AudioWorklet，
# 网页对讲必须 https；443 被厂商 OTA 的 nginx 占着，所以业务平台另起 3443（见 server.toml）。
# 证书**带 IP SAN**（Chrome 早就不看 CN），并把自己作成 CA：导入到操作系统的
# 「受信任的根证书颁发机构」后浏览器不再报警（证书放在 $BASE/tls/server.crt）。
TLS_DIR=$BASE/tls
mkdir -p "$TLS_DIR"
if [[ ! -s "$TLS_DIR/server.crt" || ! -s "$TLS_DIR/server.key" ]]; then
  info "生成自签证书（CN=$PUBLIC_HOST，含 IP SAN，10 年）"
  cat > "$TLS_DIR/openssl.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = v3
prompt = no

[dn]
O = RoboDog
CN = $PUBLIC_HOST

[v3]
subjectAltName = IP:$PUBLIC_HOST, IP:127.0.0.1, DNS:localhost
basicConstraints = critical, CA:TRUE
keyUsage = critical, digitalSignature, keyEncipherment, keyCertSign
extendedKeyUsage = serverAuth
EOF
  ( umask 077; openssl req -x509 -newkey rsa:2048 -sha256 -days 3650 -nodes \
      -config "$TLS_DIR/openssl.cnf" \
      -keyout "$TLS_DIR/server.key" -out "$TLS_DIR/server.crt" >/dev/null 2>&1 )
fi
chmod 0644 "$TLS_DIR/server.crt"
chmod 0600 "$TLS_DIR/server.key"

# ---------------------------------------------------------------- 密钥
# 服务令牌两边必须一致；已存在就沿用，避免升级后两边不匹配。
TOKEN=""
if [[ -f "$BASE/robodog.env" ]]; then
  TOKEN="$(sed -n 's/^ROBODOG_SERVICE_TOKEN=//p' "$BASE/robodog.env" | head -1)"
fi
[[ -n "$TOKEN" ]] || TOKEN="$(random_hex)"

write_env() {
  local file="$1"; shift
  if [[ -f "$file" ]]; then
    warn "保留已有密钥文件：$file"
    return
  fi
  umask 077
  : > "$file"
  for line in "$@"; do printf '%s\n' "$line" >> "$file"; done
  chmod 0600 "$file"
}

write_env "$BASE/zentai.env" \
  "APP_JWT_SECRET=$(random_hex)" \
  "APP_DOG__BUSINESS_API_TOKEN=$TOKEN" \
  "APP_CONFIG_FILE=$ZENTAI/config/config.toml" \
  "RUST_LOG=info,x_rust=info,tower_http=warn"

write_env "$BASE/robodog.env" \
  "ROBODOG_JWT_SECRET=$(random_hex)" \
  "ROBODOG_SERVICE_TOKEN=$TOKEN" \
  "ROBODOG_SERVER_CONFIG=$ROBODOG/server.toml" \
  "# 平台侧 mediamtx 的 WHEP 信令地址（/api/backpack/whep/* 反向代理到这里）" \
  "ROBODOG_MEDIAMTX_URL=http://127.0.0.1:8889" \
  "# 企业微信群机器人告警推送：取消注释并填 webhook 地址后重启本服务" \
  "# （地址即凭据，只放这里，不要写进 server.toml）" \
  "# ROBODOG_WECOM_WEBHOOK=https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=xxx" \
  "RUST_LOG=info,robodog_ops_server=info,tower_http=warn"

# 老部署升级：robodog.env 已存在时 write_env 不会重写，这里把新键补进去
ensure_env() {
  local file="$1" key="$2" value="$3"
  grep -q "^${key}=" "$file" 2>/dev/null && return 0
  printf '%s=%s\n' "$key" "$value" >> "$file"
}
ensure_env "$BASE/robodog.env" ROBODOG_MEDIAMTX_URL "http://127.0.0.1:8889"

# ---------------------------------------------------------------- systemd
# 没改动的服务也要 reload 一次（unit 文件可能随包更新），但只 restart 本次动过的
UNITS=()
if has zentai-server && [[ -f "$HERE/systemd/rust-admin-zentai.service" ]]; then
  UNITS+=("rust-admin-zentai.service"); install -m 0644 "$HERE/systemd/rust-admin-zentai.service" /etc/systemd/system/
fi
if has robodog-server && [[ -f "$HERE/systemd/rust-admin-robodog.service" ]]; then
  UNITS+=("rust-admin-robodog.service"); install -m 0644 "$HERE/systemd/rust-admin-robodog.service" /etc/systemd/system/
fi
if has mediamtx && [[ -f "$HERE/systemd/mediamtx.service" ]]; then
  UNITS+=("mediamtx.service"); install -m 0644 "$HERE/systemd/mediamtx.service" /etc/systemd/system/
fi
if [[ ${#UNITS[@]} -gt 0 ]]; then
  info "安装 systemd 服务：${UNITS[*]}"
  systemctl daemon-reload
  systemctl enable "${UNITS[@]}" >/dev/null
else
  info "systemd unit 未变更"
fi

# ---------------------------------------------------------------- 启动
STARTED=()
if $NEED_MEDIAMTX; then
  systemctl restart mediamtx.service; STARTED+=(mediamtx)
fi
if $NEED_ZENTAI; then
  systemctl restart rust-admin-zentai.service; STARTED+=(rust-admin-zentai)
fi
if $NEED_ROBODOG; then
  systemctl restart rust-admin-robodog.service; STARTED+=(rust-admin-robodog)
fi
if [[ ${#STARTED[@]} -eq 0 ]]; then
  info "本次没有需要重启的服务"
fi

# 记下本次上线的 commit：下次 build.sh --since 用它算「只发哪些组件」
if [[ -n "$REV" ]]; then
  printf '%s\n' "$REV" > "$BASE/DEPLOY_REV"
fi

sleep 3
info "服务状态"
for unit in mediamtx rust-admin-zentai rust-admin-robodog; do
  printf '  %-22s %s\n' "$unit" "$(systemctl is-active "$unit.service" 2>/dev/null || true)"
done

info "本机自检"
check_http() {
  local url="$1" label="$2"
  local code
  code="$(curl -sk -o /dev/null -w '%{http_code}' --max-time 5 "$url" || true)"
  printf '  %s → HTTP %s\n' "$label" "${code:-无响应}"
}
if $NEED_ZENTAI; then check_http "http://127.0.0.1:3007/" ":3007 /"; fi
if $NEED_ROBODOG; then
  check_http "http://127.0.0.1:3008/" ":3008 /"
  curl -s --max-time 5 http://127.0.0.1:3008/api/health || true
  echo
  # HTTPS（自签）：本机不看证书，只看端口能不能握手、页面能不能出来
  code="$(curl -sk -o /dev/null -w '%{http_code}' --max-time 5 "https://127.0.0.1:3443/" || true)"
  printf '  https://127.0.0.1:3443 / → HTTP %s\n' "${code:-无响应}"
  if [[ "${code}" != "200" ]]; then
    warn "HTTPS 没起来：journalctl -u rust-admin-robodog | grep -i tls / HTTPS（证书路径见 server.toml）"
  fi
fi
if $NEED_MEDIAMTX; then
  # mediamtx 控制 API 只绑回环：能列出 path 就说明 SFU 起来了
  paths="$(curl -s --max-time 5 http://127.0.0.1:9997/v3/paths/list || true)"
  if [[ -n "$paths" ]]; then
    printf '  mediamtx :9997/v3/paths/list → %s…\n' "${paths:0:120}"
  else
    printf '  mediamtx :9997/v3/paths/list → 无响应（看 journalctl -u mediamtx）\n'
  fi
fi
if ! $NEED_ZENTAI && ! $NEED_ROBODOG && ! $NEED_MEDIAMTX; then
  info "本次只更新了安装脚本 / 配置样例，服务未重启"
fi

info "完成。中台 http://<本机IP>:3007 ，业务平台/设备网关 :3008"
info "业务平台 HTTPS（自签，操作员用这个：网页对讲/麦克风需要安全上下文）：https://$PUBLIC_HOST:3443"
info "  首次打开浏览器会提示「不安全」→ 继续前往即可；想不再提示：把 $BASE/tls/server.crt 导入到"
info "  Windows「受信任的根证书颁发机构」/ macOS 钥匙串（设「始终信任」）/ Android「安装 CA 证书」"
warn "阿里云安全组需要额外放通：TCP 3443（业务平台 HTTPS，浏览器网页对讲必需）"
info "WebRTC 出口（mediamtx）：板端推 rtsp://<本机IP>:8554/bp_<stream>，浏览器 WHEP 走 /api/backpack/whep/<stream>"
warn "阿里云安全组需要放通：TCP 8554（板端推流）、UDP 8189（WebRTC 媒体）、可选 TCP 8189（ICE-TCP 回退）"
info "板端推流口令在 $BASE/mediamtx-publish-url.txt（顺手改掉现场 .246 的 relay.env 后重启 backpack-relay）"
