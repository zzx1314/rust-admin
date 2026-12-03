#!/usr/bin/env bash
#
# 一条命令：本地打包 → 上传 → 在服务器上安装/重启。
#
#   ./push.sh                # 按需发布：只发「上次上线之后改过的组件」
#   ./push.sh --plan         # 只预览会构建 / 重启哪些组件，不动服务器
#   ./push.sh --all          # 全量（中台 + 业务平台 + mediamtx）
#   ./push.sh --skip-web     # 前端没改时的快速发布
#   ./push.sh --only robodog-web,zentai-server   # 手工指定组件
#
# 「只发改过的」怎么算：服务器上 `/opt/hz/rust-admin/DEPLOY_REV` 记着上次上线的
# commit（install.sh 写的），这里 ssh 读回来交给 `build.sh --since`，由它把
# `git diff <rev>` 的改动按目录映射成组件（见 build.sh 头部注释）。
# 读不到（首次发布 / 换了机器）或显式 --all → 全量。
#
# 目标机信息可用环境变量覆盖：DEPLOY_HOST（默认 root@39.107.55.13）
set -Eeuo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY_HOST="${DEPLOY_HOST:-root@39.107.55.13}"
BUNDLE=/tmp/rust-admin-deploy.tgz
REMOTE_BASE="${REMOTE_BASE:-/opt/hz/rust-admin}"
OUT="${OUT_DIR:-/tmp/rust-admin-out}"

info() { printf '\033[36m[push]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[push]\033[0m %s\n' "$*"; }
ssh_quiet() { ssh -o StrictHostKeyChecking=no -o ConnectTimeout=10 "$@" 2>/dev/null; }

# 判断是不是「显式指定了范围」：这些参数下就不再去问服务器基线
EXPLICIT=false
PLAN_ONLY=false
for arg in "$@"; do
  case "$arg" in
    --all|--only|--only=*|--since|--since=*) EXPLICIT=true ;;
    --plan) PLAN_ONLY=true ;;
  esac
done

BUILD_ARGS=("$@")
if [[ "$EXPLICIT" == false ]]; then
  PREV="$(ssh_quiet "$DEPLOY_HOST" "cat $REMOTE_BASE/DEPLOY_REV 2>/dev/null" || true)"
  PREV="$(printf '%s' "$PREV" | tr -d '\r\n ')"
  if [[ -n "$PREV" ]]; then
    info "服务器上次上线版本：$PREV（只发这之后改过的组件）"
    BUILD_ARGS+=(--since "$PREV")
  else
    warn "读不到服务器上的 DEPLOY_REV → 全量发布（之后会记下来，下次就是按需）"
  fi
fi

"$HERE/build.sh" "${BUILD_ARGS[@]+"${BUILD_ARGS[@]}"}"

# --plan：只预览，不上传
if "$PLAN_ONLY"; then
  exit 0
fi

# 什么都没变：build.sh 不会生成 MANIFEST，也就没什么可上传的
if [[ ! -f "$OUT/MANIFEST" ]]; then
  info "没有需要上传的改动，服务器未改动"
  exit 0
fi

info "打包并上传到 $DEPLOY_HOST"
tar czf "$BUNDLE" -C "$OUT" .
scp -q -o StrictHostKeyChecking=no "$BUNDLE" "$DEPLOY_HOST:/tmp/"

info "在服务器上安装"
ssh -o StrictHostKeyChecking=no "$DEPLOY_HOST" '
  set -e
  rm -rf /tmp/ra-deploy && mkdir -p /tmp/ra-deploy
  tar xzf /tmp/rust-admin-deploy.tgz -C /tmp/ra-deploy
  cd /tmp/ra-deploy && bash install.sh
  rm -rf /tmp/ra-deploy /tmp/rust-admin-deploy.tgz
' 2>&1 | grep -vE "WARNING: connection is not using|post-quantum|store now, decrypt later|may need to be upgraded"
