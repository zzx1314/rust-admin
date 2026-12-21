#!/usr/bin/env bash
# 为 Android 壳注入平台自签证书信任（生产业务平台 https://39.107.55.13:3443 为自签证书）。
#
# Android 7+（targetSdk ≥ 24）的 WebView 默认不信任用户安装的 CA，所以把平台证书作为
# App 私有信任锚写进 network_security_config（仅信任系统 CA + 该证书，并禁止明文 HTTP）。
# `src-tauri/gen/android` 由 `tauri android init` 生成且不入库，init 之后需要重新执行本脚本。
set -euo pipefail
cd "$(dirname "$0")/.."

MANIFEST="src-tauri/gen/android/app/src/main/AndroidManifest.xml"
CA_SRC="android/robodog-ca.pem"
RES_DIR="src-tauri/gen/android/app/src/main/res"

if [ ! -f "$MANIFEST" ]; then
  echo "[patch-android-tls] 未找到 $MANIFEST，请先执行 pnpm android:init" >&2
  exit 1
fi
if [ ! -f "$CA_SRC" ]; then
  echo "[patch-android-tls] 未找到平台证书 $CA_SRC" >&2
  exit 1
fi

mkdir -p "$RES_DIR/raw" "$RES_DIR/xml"
cp "$CA_SRC" "$RES_DIR/raw/robodog_ca.pem"

cat > "$RES_DIR/xml/network_security_config.xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<network-security-config>
    <!-- 生产业务平台 3443 为自签证书：只信任系统 CA + 平台证书本身，禁止明文 HTTP -->
    <base-config cleartextTrafficPermitted="false">
        <trust-anchors>
            <certificates src="system" />
            <certificates src="@raw/robodog_ca" />
        </trust-anchors>
    </base-config>
</network-security-config>
XML

python3 - "$MANIFEST" <<'PY'
import sys
path = sys.argv[1]
text = open(path, encoding="utf-8").read()
changed = False

if 'android:networkSecurityConfig=' not in text:
    marker = '<application'
    idx = text.find(marker)
    if idx < 0:
        raise SystemExit("AndroidManifest.xml 缺少 <application>")
    insert_at = idx + len(marker)
    text = text[:insert_at] + '\n        android:networkSecurityConfig="@xml/network_security_config"' + text[insert_at:]
    changed = True
    print("[patch-android-tls] AndroidManifest.xml 已注入 networkSecurityConfig")
else:
    print("[patch-android-tls] AndroidManifest.xml 已包含 networkSecurityConfig，跳过")

# WebView 软键盘：ColorOS / 部分 OEM 上 adjustUnspecified 会把 IME 窗口压成 0 高度（点输入框不弹键盘）
if 'android:windowSoftInputMode=' not in text:
    idx = text.find('<activity')
    if idx < 0:
        raise SystemExit("AndroidManifest.xml 缺少 <activity>")
    insert_at = idx + len('<activity')
    text = text[:insert_at] + '\n            android:windowSoftInputMode="adjustResize"' + text[insert_at:]
    changed = True
    print("[patch-android-tls] AndroidManifest.xml 已注入 windowSoftInputMode=adjustResize")
else:
    print("[patch-android-tls] AndroidManifest.xml 已包含 windowSoftInputMode，跳过")

if changed:
    open(path, "w", encoding="utf-8").write(text)
PY

echo "[patch-android-tls] 已写入 res/raw/robodog_ca.pem 与 res/xml/network_security_config.xml"
