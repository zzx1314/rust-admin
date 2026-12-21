#!/usr/bin/env bash
# 把业务平台自签证书加入当前系统信任库（Tauri 桌面端连 https://39.107.55.13:3443 需要）。
#
# 证书与 Android 壳注入的私有信任锚是同一份（business/mobile/android/robodog-ca.pem）：
# 生产业务平台 3443 是自签证书；桌面 WebView（WebKitGTK / WebView2 / WKWebView）
# 没有「继续访问」按钮，不信任就会表现为登录时「无法连接业务服务」。
# 平台重新生成 `tls/server.crt` 后需要重新执行本脚本并重启桌面端。
set -euo pipefail
cd "$(dirname "$0")/.."

CA_SRC="certs/robodog-platform-ca.pem"
if [ ! -f "$CA_SRC" ]; then
  echo "[trust-ca] 未找到平台证书 $CA_SRC" >&2
  exit 1
fi

OS="$(uname -s)"
if [ "$OS" = "Linux" ]; then
  if command -v update-ca-certificates >/dev/null 2>&1; then
    DEST="/usr/local/share/ca-certificates/robodog-platform-ca.crt"
    sudo install -m 0644 "$CA_SRC" "$DEST"
    sudo update-ca-certificates
    echo "[trust-ca] 已写入 $DEST 并刷新系统 CA（Debian / Ubuntu 系）"
  elif command -v update-ca-trust >/dev/null 2>&1; then
    DEST="/etc/pki/ca-trust/source/anchors/robodog-platform-ca.pem"
    sudo install -m 0644 "$CA_SRC" "$DEST"
    sudo update-ca-trust extract
    echo "[trust-ca] 已写入 $DEST 并刷新系统 CA（Fedora / RHEL 系）"
  elif command -v trust >/dev/null 2>&1; then
    trust anchor --store "$CA_SRC"
    echo "[trust-ca] 已通过 p11-kit `trust anchor` 写入信任库"
  else
    echo "[trust-ca] 未找到 update-ca-certificates / update-ca-trust / trust，请手动把 $CA_SRC 加入系统 CA 信任库" >&2
    exit 1
  fi
  echo "[trust-ca] 完成后重启桌面端（Linux WebKitGTK 使用系统 CA）"
elif [ "$OS" = "Darwin" ]; then
  security add-trusted-cert -r trustRoot -k "$HOME/Library/Keychains/login.keychain-db" "$CA_SRC"
  echo "[trust-ca] 已加入 macOS 登录钥匙串信任，重启桌面端生效"
else
  echo "Windows 请在 PowerShell 执行（当前用户信任库即可）：" >&2
  echo "  certutil -user -addstore Root certs\\robodog-platform-ca.pem" >&2
  exit 1
fi
