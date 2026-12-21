#!/usr/bin/env bash
# 在 Linux 上交叉编译 Windows 安装包（NSIS .exe）。
# 详细前置环境与踩坑见 business/README.md「打 Windows 安装包（Linux 交叉编译）」。
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${TARGET:-x86_64-pc-windows-gnu}"
BUNDLE="${BUNDLE:-nsis}"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "[build-windows] 缺少 $1：$2" >&2
    exit 1
  }
}

need pnpm "请安装 Node 18+ / pnpm 9+"
need cargo "请安装 Rust 工具链"
need rustup "请安装 rustup"
if ! rustup target list --installed | grep -qx "$TARGET"; then
  echo "[build-windows] 未安装 Rust 目标 $TARGET，请先执行：rustup target add $TARGET" >&2
  exit 1
fi
if [ "$TARGET" = "x86_64-pc-windows-gnu" ]; then
  need x86_64-w64-mingw32-gcc "请安装 mingw-w64（Ubuntu: sudo apt install gcc-mingw-w64-x86-64）"
fi
need makensis "请安装 NSIS（Ubuntu: sudo apt install nsis）"

if [ ! -d node_modules ]; then
  pnpm install
fi

# beforeBuildCommand 会自动跑 `pnpm build`（vue-tsc + vite build）
pnpm tauri build --target "$TARGET" --bundles "$BUNDLE" --no-sign

OUT="src-tauri/target/$TARGET/release/bundle/$BUNDLE"
echo
echo "[build-windows] 产物目录：$(pwd)/$OUT"
ls -lh "$OUT"
