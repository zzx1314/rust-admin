#!/usr/bin/env bash
#
# 打包「中台 + 业务平台」正式环境发布产物。
#
# 目标机是 CentOS 7（glibc 2.17），本机直接 `cargo build` 出来的二进制会因缺少
# 新版 glibc 符号而跑不起来（`GLIBC_2.34 not found`）。所以这里编的是
# **x86_64-unknown-linux-musl 静态二进制**：不依赖目标机 glibc / libssl，
# 拷过去就能跑。用的是本机工具链（musl-gcc），比 Docker 快得多，也没有镜像层开销。
#
# 依赖（一次装好）：
#   sudo apt install musl-tools            # 提供 musl-gcc
#   rustup target add x86_64-unknown-linux-musl
#
# 耗时：首次编全部依赖约 1 分钟出头（22 核），之后只编改动的 crate，几十秒。
# 两个 crate 并行编译，互不共享 target 目录（共享会被 cargo 的目录锁串行化）。
#
# 按需发布（只打包 / 只重启改了的那几个组件）：
#   ./build.sh --since <服务器上跑的 commit>   # 只编这个 commit 之后改过的组件
#   ./build.sh --only robodog-web              # 手工指定组件（逗号分隔）
#   ./build.sh --all                           # 全量（不知道基线时的保底）
#   ./build.sh --plan                          # 只看会构建什么，不动手
#
# 组件（`install.sh` 按 MANIFEST 里的清单决定装哪些、重启哪些）：
#   zentai-server   中台二进制 + migrations + config.toml + systemd unit
#   zentai-web      中台前端 frontend/dist
#   robodog-server  业务平台二进制 + migrations + server.toml + systemd unit
#   robodog-web     业务平台控制台 business/web/dist
#   mediamtx        平台侧 WebRTC SFU（二进制 + yml + systemd unit）
#
# 用法：
#   ./build.sh                 # 全量（前端 + 两个二进制）→ /tmp/rust-admin-out
#   ./build.sh --skip-web      # 只编二进制（dist 已是最新时）
#   OUT_DIR=~/dist ./build.sh  # 自定义产物目录
set -Eeuo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# 产物放仓库外：避免几十 MB 二进制被提交进 git
OUT="${OUT_DIR:-/tmp/rust-admin-out}"

SKIP_WEB=false
FORCE_ALL=false
PLAN=false
ONLY=""
SINCE=""

usage() {
  sed -n '2,40p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-web) SKIP_WEB=true ;;
    --all) FORCE_ALL=true ;;
    --plan) PLAN=true ;;
    --only) ONLY="${2:-}"; shift ;;
    --only=*) ONLY="${1#*=}" ;;
    --since) SINCE="${2:-}"; shift ;;
    --since=*) SINCE="${1#*=}" ;;
    -h|--help) usage; exit 0 ;;
    *) echo "未知参数：$1（--help 看用法）" >&2; exit 2 ;;
  esac
  shift
done

info() { printf '\033[36m[build]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[build]\033[0m %s\n' "$*"; }
now() { date +%s; }

# ---------------------------------------------------------------- 组件与变更检测
ALL_COMPONENTS=(zentai-server zentai-web robodog-server robodog-web mediamtx)

# 一个改动过的路径属于哪个组件（空 = 与发布无关；meta = 只影响安装脚本，不重启服务）
component_of() {
  case "$1" in
    backend/src/*|backend/migrations/*|backend/Cargo.toml|backend/Cargo.lock|backend/build.rs|backend/config/*)
      echo zentai-server ;;
    frontend/*) echo zentai-web ;;
    business/server/*) echo robodog-server ;;
    business/web/*) echo robodog-web ;;
    deploy/external-hz/mediamtx/*) echo mediamtx ;;
    deploy/external-hz/config/zentai.config.toml) echo zentai-server ;;
    deploy/external-hz/config/robodog.server.toml) echo robodog-server ;;
    deploy/external-hz/systemd/rust-admin-zentai.service) echo zentai-server ;;
    deploy/external-hz/systemd/rust-admin-robodog.service) echo robodog-server ;;
    deploy/external-hz/systemd/mediamtx.service) echo mediamtx ;;
    # 安装/构建脚本、客户端配置样例、文档：只进发布包，不重启任何服务
    deploy/external-hz/*) echo meta ;;
    # 现场板子 / 设备客户端：不在这一套发布里（背包 .246 现场单独发）
    business/client/*|business/shell-agent/*|business/backpack_dashboard/*|deploy/backpack*/*|deploy/shell-agent*)
      echo ignored ;;
    *) echo "" ;;
  esac
}

pick_components() {
  local names=() name
  # 手工指定优先
  if [[ -n "$ONLY" ]]; then
    IFS=',' read -r -a names <<< "$ONLY"
    for name in "${names[@]}"; do
      name="${name// /}"
      [[ -z "$name" ]] && continue
      [[ " ${ALL_COMPONENTS[*]} " == *" $name "* ]] || {
        echo "未知组件：$name（可选：${ALL_COMPONENTS[*]}）" >&2; exit 2; }
      TARGETS+=("$name")
    done
    return
  fi

  # 不知道基线（首次发布 / 服务器上没有 DEPLOY_REV）→ 全量
  if ! git -C "$ROOT" rev-parse --verify --quiet "${SINCE}^{commit}" >/dev/null; then
    if [[ -n "$SINCE" ]]; then
      warn "--since ${SINCE} 不是本仓库里的提交，退化为全量发布"
    else
      info "不知道服务器上跑的版本（没传 --since）→ 全量发布"
    fi
    TARGETS=("${ALL_COMPONENTS[@]}")
    return
  fi

  # `git diff <rev>` 覆盖「已提交 + 工作区未提交」两类改动，再补上未跟踪文件
  local paths
  paths="$(
    {
      git -C "$ROOT" diff --name-only "$SINCE" || true
      git -C "$ROOT" ls-files --others --exclude-standard || true
    } | sort -u
  )"
  info "对比基线 $SINCE 的改动：$(printf '%s\n' "$paths" | grep -c . || true) 个文件"

  local component
  while IFS= read -r path; do
    [[ -z "$path" ]] && continue
    component="$(component_of "$path")"
    case "$component" in
      "") ;;
      ignored) IGNORED_PATHS+=("$path") ;;
      meta) META_CHANGED=true ;;
      *)
        [[ " ${TARGETS[*]} " == *" $component "* ]] || TARGETS+=("$component")
        ;;
    esac
  done <<< "$paths"
}

TARGETS=()
IGNORED_PATHS=()
META_CHANGED=false

if $FORCE_ALL; then
  TARGETS=("${ALL_COMPONENTS[@]}")
else
  pick_components
fi

# --skip-web：不重新构建前端，但**仍然打包现有 dist**（组件不剔除，否则网页改动会漏发）
has() { local joined="${TARGETS[*]:-}"; [[ " $joined " == *" $1 "* ]]; }
if $SKIP_WEB && ! $PLAN; then
  warn "--skip-web：前端不重新构建，直接打包现有 dist（没构建过会报错）"
fi

if [[ ${#TARGETS[@]} -eq 0 && "$META_CHANGED" == false ]]; then
  if [[ ${#IGNORED_PATHS[@]} -gt 0 ]]; then
    info "改动的文件都属于「不在这一套发布里」的目录（板端 / 设备客户端），无需发布："
    printf '       %s\n' "${IGNORED_PATHS[@]}"
  else
    info "没有需要发布的改动（基线一致），跳过构建。要强制全量：--all"
  fi
  exit 0
fi

if [[ ${#TARGETS[@]} -gt 0 ]]; then
  info "本次发布组件：${TARGETS[*]}"
else
  info "本次只更新安装脚本 / 配置样例（不装二进制、不重启服务）"
fi
if "$META_CHANGED" && [[ ${#TARGETS[@]} -gt 0 ]]; then
  info "（安装脚本 / 客户端配置样例也一起上传）"
fi

if $PLAN; then
  if $SKIP_WEB; then
    info "--skip-web：不重新构建前端，沿用现有 dist"
  else
    if has zentai-web; then info "  · 构建中台前端 frontend/dist"; fi
    if has robodog-web; then info "  · 构建业务平台控制台 business/web/dist"; fi
  fi
  if has zentai-server; then info "  · 编译 zentai-server（x-rust, musl）"; fi
  if has robodog-server; then info "  · 编译 robodog-server（robodog-ops-server, musl）"; fi
  if has mediamtx; then info "  · 打包 mediamtx（SFU 二进制 + yml）"; fi
  info "  → ${OUT}（--plan：只预览，未构建）"
  exit 0
fi

# ---------------------------------------------------------------- 环境检查
TARGET=x86_64-unknown-linux-musl
# musl 目标需要 C 工具链：sqlite（bundled）、ring 等要在编译期编 C 代码
export CC_x86_64_unknown_linux_musl="${CC_x86_64_unknown_linux_musl:-musl-gcc}"
export AR_x86_64_unknown_linux_musl="${AR_x86_64_unknown_linux_musl:-ar}"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:-musl-gcc}"

if has zentai-server || has robodog-server; then
  if ! command -v musl-gcc >/dev/null 2>&1; then
    echo "缺少 musl-gcc：sudo apt install musl-tools" >&2
    exit 1
  fi
  if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
    echo "缺少 $TARGET target：rustup target add $TARGET" >&2
    exit 1
  fi
fi

T0="$(now)"

# ---------------------------------------------------------------- 前端产物
if has zentai-web; then
  if $SKIP_WEB; then
    if [[ ! -d "$ROOT/frontend/dist" ]]; then
      echo "--skip-web 但 frontend/dist 不存在：先去 frontend 里 pnpm build" >&2; exit 1
    fi
    info "沿用现有中台前端 frontend/dist"
  else
    info "构建中台前端 frontend/dist"
    ( cd "$ROOT/frontend" && pnpm build )
  fi
fi
if has robodog-web; then
  if $SKIP_WEB; then
    if [[ ! -d "$ROOT/business/web/dist" ]]; then
      echo "--skip-web 但 business/web/dist 不存在：先去 business/web 里 pnpm build" >&2; exit 1
    fi
    info "沿用现有业务平台控制台 business/web/dist"
  else
    info "构建业务平台控制台 business/web/dist"
    ( cd "$ROOT/business/web" && pnpm build )
  fi
fi

rm -rf "$OUT"
mkdir -p "$OUT/config" "$OUT/systemd"
if has zentai-server; then mkdir -p "$OUT/zentai/migrations"; fi
if has zentai-web; then mkdir -p "$OUT/zentai/web"; fi
if has robodog-server; then mkdir -p "$OUT/robodog/migrations"; fi
if has robodog-web; then mkdir -p "$OUT/robodog/web"; fi
if has mediamtx; then mkdir -p "$OUT/mediamtx"; fi

# ------------------------------------------------------------ 编译静态二进制
build_musl() {
  local crate_dir="$1" bin="$2" dest="$3" log="$4"
  cargo build --release --locked --target "$TARGET" --manifest-path "$ROOT/$crate_dir/Cargo.toml" > "$log" 2>&1
  # strip 去掉符号表：25MB → 18MB，上传快一半
  strip --strip-all "$ROOT/$crate_dir/target/$TARGET/release/$bin"
  cp "$ROOT/$crate_dir/target/$TARGET/release/$bin" "$dest/"
}

T1="$(now)"
PIDS=()
if has zentai-server || has robodog-server; then
  COMPILED=()
  if has zentai-server; then COMPILED+=(zentai); fi
  if has robodog-server; then COMPILED+=(robodog); fi
  info "编译 musl 静态二进制（$TARGET）：${COMPILED[*]}"
fi
if has zentai-server; then
  build_musl backend x-rust "$OUT/zentai" /tmp/build-zentai.log &
  PIDS+=($!)
fi
if has robodog-server; then
  build_musl business/server robodog-ops-server "$OUT/robodog" /tmp/build-robodog.log &
  PIDS+=($!)
fi
status=0
for pid in "${PIDS[@]+"${PIDS[@]}"}"; do
  wait "$pid" || status=1
done
if [[ "$status" -ne 0 ]]; then
  echo "编译失败：中台日志 /tmp/build-zentai.log，业务平台日志 /tmp/build-robodog.log" >&2
  tail -20 /tmp/build-zentai.log /tmp/build-robodog.log 2>/dev/null >&2
  exit 1
fi

# 静态链接自检：漏了 --target 或 musl 工具链不生效时，产物会带 glibc 依赖
for binary in "$OUT"/zentai/x-rust "$OUT"/robodog/robodog-ops-server; do
  [[ -f "$binary" ]] || continue
  # `file` 对 musl 静态 PIE 输出 "static-pie linked"，对普通静态输出
  # "statically linked"；带 glibc 依赖的会显示 "dynamically linked"。
  if ! file "$binary" | grep -qE "statically linked|static-pie linked"; then
    echo "$binary 不是静态链接产物，目标机（glibc 2.17）会跑不起来" >&2
    exit 1
  fi
done
if [[ ${#PIDS[@]} -gt 0 ]]; then info "二进制编译完成，用时 $(( $(now) - T1 ))s"; fi

# ---------------------------------------------------------------- 装配产物
info "装配发布包"
if has zentai-web; then cp -r "$ROOT/frontend/dist/." "$OUT/zentai/web/"; fi
if has robodog-web; then cp -r "$ROOT/business/web/dist/." "$OUT/robodog/web/"; fi
# 两个服务启动时都会从工作目录读取 migrations/ 执行数据库迁移
if has zentai-server; then
  cp -r "$ROOT/backend/migrations/." "$OUT/zentai/migrations/"
  cp "$HERE/config/zentai.config.toml" "$OUT/config/"
  cp "$HERE/systemd/rust-admin-zentai.service" "$OUT/systemd/"
fi
if has robodog-server; then
  cp -r "$ROOT/business/server/migrations/." "$OUT/robodog/migrations/"
  cp "$HERE/config/robodog.server.toml" "$OUT/config/"
  cp "$HERE/systemd/rust-admin-robodog.service" "$OUT/systemd/"
fi
if has mediamtx; then
  cp "$HERE/systemd/mediamtx.service" "$OUT/systemd/"
fi
# 客户端配置样例与安装脚本：跟包走，不占空间也不重启服务
cp "$HERE/config/client.toml.example" "$OUT/config/"
cp "$HERE/install.sh" "$OUT/"
chmod +x "$OUT/install.sh"

# ---------------------------------------------------------------- mediamtx
# 平台侧视频 SFU（板端 RTSP 推上来 → 浏览器 WHEP 拉下去）。官方 release 是静态 Go
# 二进制，glibc 2.17 上直接能跑；和 Rust 产物一样打进发布包，目标机不用联网。
#
# 下载走本机代理（有 https_proxy 就用），并缓存到 /tmp：重复发布不重复拉 28MB。
if has mediamtx; then
  MEDIAMTX_VERSION="${MEDIAMTX_VERSION:-v1.21.4}"
  fetch_mediamtx() {
    local cache="/tmp/mediamtx-${MEDIAMTX_VERSION}-linux-amd64"
    if [[ ! -x "$cache" ]]; then
      local url="https://github.com/bluenviron/mediamtx/releases/download/${MEDIAMTX_VERSION}/mediamtx_${MEDIAMTX_VERSION}_linux_amd64.tar.gz"
      local tgz="/tmp/mediamtx-${MEDIAMTX_VERSION}.tgz"
      info "下载 mediamtx $MEDIAMTX_VERSION"
      [[ -f "$tgz" ]] || curl -fSL --retry 3 --max-time 300 -o "$tgz" "$url"
      local unpack=/tmp/mediamtx-unpack
      rm -rf "$unpack" && mkdir -p "$unpack"
      tar xzf "$tgz" -C "$unpack" mediamtx
      mv "$unpack/mediamtx" "$cache"
      chmod +x "$cache"
    fi
    install -m 0755 "$cache" "$OUT/mediamtx/mediamtx"
  }
  fetch_mediamtx
  cp "$HERE/mediamtx/mediamtx.yml" "$OUT/mediamtx/mediamtx.yml"
fi

# ---------------------------------------------------------------- 发布清单
# install.sh 读它决定装哪些、重启哪些；**没有这个文件 = 全量**（老包也能用）。
# `components=` 为空但文件存在 = 本次只更新安装脚本 / 配置样例，什么都不装。
REV="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
DIRTY=false
git -C "$ROOT" diff --quiet HEAD 2>/dev/null || DIRTY=true
{
  echo "# 组件清单：install.sh 只安装 / 重启这里列出的组件"
  echo "components=$(IFS=','; echo "${TARGETS[*]:-}")"
  echo "rev=$REV"
  echo "dirty=$DIRTY"
  echo "built_at=$(date '+%Y-%m-%d %H:%M:%S')"
  echo "baseline=${SINCE:-all}"
} > "$OUT/MANIFEST"

info "产物就绪：$OUT（总用时 $(( $(now) - T0 ))s）"
du -sh "$OUT"/* 2>/dev/null | sed 's/^/       /'
MANIFEST_COMPONENTS="$(sed -n 's/^components=//p' "$OUT/MANIFEST")"
if [[ -n "$MANIFEST_COMPONENTS" ]]; then
  info "清单：$MANIFEST_COMPONENTS"
else
  info "清单：空（本次只更新安装脚本 / 配置样例）"
fi
info "下一步：tar czf /tmp/rust-admin-deploy.tgz -C $OUT . && scp /tmp/rust-admin-deploy.tgz root@39.107.55.13:/tmp/"
