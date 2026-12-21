# RoboDog OPS 移动端（Tauri 2 + Vue 3）

按 [`business/design/mobile/`](../design/mobile/) 的 5 页设计规格（总览驾驶舱 / 计划管理 /
设备管理 / 告警中心 / 巡检任务规划）实现的移动端前端，外层用 **Tauri 2** 打包为
Android / iOS / 桌面壳，同一份代码也可直接作为 H5（企微内置浏览器 / 手机浏览器）运行。

## 技术栈

- Vue 3 + TypeScript + Vite 6 + Vue Router + Pinia + axios
- Tauri 2（Rust 壳最小化，业务全在前端）
- 不引 UI 组件库：按 `00-设计规范.md` 的令牌（逻辑像素 = 750 画板 ÷ 2）手写组件样式，
  复用桌面端 SVG 图标精灵 `IconSprite.vue`（`business/web/src/components/IconSprite.vue`）

## 目录结构

```text
business/mobile/
├── .env.production                # 生产 API：https://39.107.55.13:3443/api
├── .env.development               # 开发代理：/api（Vite → 127.0.0.1:3100）
├── index.html
├── vite.config.ts                 # dev 5180，/api 代理 127.0.0.1:3100
├── src/
│   ├── main.ts / App.vue          # 全局 Toast / Confirm / 会话失效跳登录
│   ├── router/index.ts            # /dashboard /tasks /devices /alerts /routes /login
│   ├── stores/auth.ts             # 令牌 + 用户信息 + 滑动续期
│   ├── api/                       # http 封装（动态 API 基址）与业务接口（同 web 口径）
│   ├── utils/                     # runtime（API 地址）/ coords（地图坐标换算）/ 格式化 / 常量 / 确认弹窗
│   ├── components/                # MobileShell（导航 + TabBar）/ SheetModal / ToastHost / ConfirmHost / StatusTag / IconSprite
│   │                              # + MobileFrontCamera / MobileVideoPlayer（WHEP）/ DeviceTeleop / TeleopJoystick（手动遥控）
│   ├── styles/mobile.css          # 设计令牌 + 组件样式（方案 A 主色 #0369a1）
│   └── views/
│       ├── LoginView.vue          # 登录（含「服务器地址」配置，生产强制 HTTPS）
│       ├── DashboardView.vue      # 第 1 页：总览驾驶舱（KPI / 园区态势 / 环图 / 告警 / 趋势 / 事件流）
│       ├── RoutesView.vue         # 第 2 页：巡检任务规划（地图画布 / 工具条 / 属性面板 / 校验发布）
│       ├── DevicesView.vue        # 第 3 页：设备管理（统计 / 搜索 / 卡片 / 详情含实时视频 / 手动遥控 / 批量指令）
│       ├── AlertsView.vue         # 第 4 页：告警中心（统计 / 级别筛选 / 卡片处置 / 派发工单）
│       └── TasksView.vue          # 第 5 页：计划管理（统计 / 列表优先 + 看板 / 新建计划 / 监控）
└── src-tauri/                     # Tauri 2 壳（Cargo.toml / tauri.conf.json / capabilities / 图标）
```

## 开发与构建

```bash
cd business/mobile
pnpm install

# 浏览器 / H5 预览（/api 代理到业务平台 127.0.0.1:3100）
pnpm dev            # http://localhost:5180
pnpm build          # vue-tsc + vite build → dist/
pnpm typecheck

# Tauri 桌面壳（联调用）
pnpm tauri:dev      # 起 vite + Tauri 窗口
pnpm tauri:build    # 打当前平台安装包

# Rust 壳静态检查
cd src-tauri && cargo check
```

### 移动端（Android / iOS）

移动目标需要本机 SDK（Android Studio + NDK，或 Xcode + CocoaPods），首次初始化会生成
`src-tauri/gen/android`、`src-tauri/gen/apple`（已 gitignore）：

```bash
# Android
pnpm android:init
pnpm android:dev          # 真机 / 模拟器调试
pnpm android:build        # 产出 apk / aab（内部联调）

# iOS（仅 macOS）
pnpm ios:init
pnpm ios:dev
pnpm ios:build
```

### Android 打包与安装（正式流程）

> 手机端打的是 Tauri 2 Android APK，与业务平台服务端 / 前端发布无关（不需要重启业务服务）。
> 下面按「环境准备 → 构建 → 对齐签名 → 安装」列出可复现步骤。

#### 0. 前置环境

- Node 18+ / pnpm 9+，先 `pnpm install`
- **JDK 21**：Gradle / Kotlin 插件当前不兼容 JDK 25（会报
  `A problem occurred configuring project ':buildSrc'. > 25.0.1`）。命令里显式把 `JAVA_HOME`
  指到 JDK 21（本机为 `/home/zhangzexin/.jdks/ms-21.0.7`，换机器按实际路径改）
- Android SDK（`ANDROID_HOME`）：platform 36、build-tools 36.1.0（`zipalign` / `apksigner`）、
  NDK 27.2.12479018（Gradle 可自动选/装）
- Rust 目标：`rustup target add aarch64-linux-android`（要兼容 32 位再装 `armv7-linux-androideabi`）
- 手机开启 USB 调试并连上电脑，`adb devices` 能看到设备

首次初始化（新 clone / 换机器，`src-tauri/gen/android` 不入库）：

```bash
cd business/mobile
pnpm install
pnpm android:init                              # 生成 src-tauri/gen/android
bash scripts/patch-android-tls.sh              # 注入平台自签 CA + 软键盘 adjustResize
pnpm tauri icon design/app-icon/manifest.json  # 生成应用图标到 gen/android res
```

⚠️ `pnpm android:init` 重建 `gen/android` 后，`patch-android-tls.sh` 和 `tauri icon` 必须重跑。

#### 1. 构建 release APK（arm64，推荐）

```bash
cd business/mobile
bash scripts/patch-android-tls.sh    # 确保 TLS / 软键盘补丁在位（幂等）
JAVA_HOME=/home/zhangzexin/.jdks/ms-21.0.7 \
  PATH="/home/zhangzexin/.jdks/ms-21.0.7/bin:$PATH" \
  pnpm tauri android build --apk --target aarch64
```

- `--target aarch64` 只打 `arm64-v8a`：APK 约 6~7 MB，覆盖近几年绝大多数安卓手机；去掉
  `--target` 会打全部 ABI，体积明显变大。
- `beforeBuildCommand` 会自动跑 `pnpm build`（含 `vue-tsc` 类型检查 + Vite 构建），前端改完不用再手动 build。
- 产物是**未签名** APK：
  `src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk`

#### 2. 对齐 + 签名

```bash
cd business/mobile
BT="$ANDROID_HOME/build-tools/36.1.0"
UNSIGNED=src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk
SIGNED=src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-signed.apk

"$BT/zipalign" -p -f 4 "$UNSIGNED" /tmp/robodog-mobile-aligned.apk
"$BT/apksigner" sign \
  --ks ~/.android/debug.keystore --ks-pass pass:android --key-pass pass:android \
  --ks-key-alias androiddebugkey --out "$SIGNED" /tmp/robodog-mobile-aligned.apk
rm -f /tmp/robodog-mobile-aligned.apk
```

> 内部测试 / 现场分发目前用本机 `debug.keystore` 签名。**同一台手机上覆盖升级必须用同一份
> keystore 签名**（否则要卸载重装，本地登录与配置会丢）；正式对外发布请改用独立的 release
> keystore 并妥善保管，不要把 debug 签名包上应用商店。

#### 3. 安装到手机

```bash
adb devices                    # 确认设备在线
adb install -r "$SIGNED"       # 覆盖安装（签名一致时保留本地数据）
adb shell monkey -p cn.huazhi.robodog.mobile -c android.intent.category.LAUNCHER 1
```

**发给其他安卓手机**：直接发送 `app-universal-release-signed.apk`，手机上允许「未知来源应用」
安装即可。当前包信息：

- 包名 `cn.huazhi.robodog.mobile`，`versionCode 1000` / `versionName 0.1.0`
- **仅 `arm64-v8a`**；minSdk 24（Android 7.0+）
- 生产地址内置 `https://39.107.55.13:3443`（只允许 HTTPS + 随包携带平台自签 CA），手机需能访问平台网络

#### 4. 应用图标

- 源文件在 `design/app-icon/`：`app-icon-bg.svg` / `app-icon-fg.svg` 为矢量源，
  `app-icon.png` 为合成图，`manifest.json` 指定 Android 自适应图标的前景 / 背景。
- 更新图标后重新生成：

  ```bash
  pnpm tauri icon design/app-icon/manifest.json
  ```

  会自动更新 `src-tauri/icons/`（桌面 / iOS）以及 `src-tauri/gen/android/app/src/main/res`
  （Android 各 `mipmap-*` 与 `mipmap-anydpi-v26/ic_launcher.xml`）。
- ⚠️ `src-tauri/gen/android` 不入库，且已有 `gen/android` 时 `tauri icon` 只写 gen；换机器 / 新 clone
  前请把 gen 里的 `mipmap-*/ic_launcher*.png` 和 `mipmap-anydpi-v26/ic_launcher.xml` 同步回
  `src-tauri/icons/android/`（并删除旧的 `values/ic_launcher_background.xml`），新环境 `android:init`
  才会带上正确图标。

### 生产环境配置（默认强制 HTTPS）

生产构建默认走业务平台公网 HTTPS 入口 `https://39.107.55.13:3443/api`（`.env.production` 已配置，
见 `deploy/external-hz/config/robodog.server.toml::public_url`；公网 3008 已关闭，只留 3443）。

API 基址解析优先级（`src/utils/runtime.ts`）：

1. `window.__ROBODOG_RUNTIME__.apiBase`（现场入口注入，必须为 HTTPS）
2. 登录页「服务器地址」保存到 localStorage 的地址（生产只接受 `https://`，旧的 http 地址会被自动丢弃）
3. 构建期 `VITE_API_BASE`（`.env.production` / `.env.development`；生产里非 HTTPS 会被忽略并回退生产地址）
4. 兜底：`pnpm dev` / `pnpm tauri:dev` 用 `/api`（Vite 代理 `127.0.0.1:3100`）；
   其余（Tauri 打包 / 浏览器生产）用 `https://39.107.55.13:3443/api`

约束：

- 生产环境只允许 `https://`，请求拦截器（`src/api/http.ts`）与登录页都会校验，`http://` 会被拒绝；
- Tauri 生产 CSP（`src-tauri/tauri.conf.json`）的 `connect-src` / `img-src` 只放行 `https://39.107.55.13:3443`；
- Android 9+ 默认禁止明文 HTTP，开发如需连内网 http 只在 `pnpm dev`（Vite 代理）下使用。
- ⚠️ 业务平台 3443 是**自签证书**（`deploy/external-hz/README.md`）：Android 壳已通过
  `android/robodog-ca.pem` + `scripts/patch-android-tls.sh` 把平台证书作为 App 私有信任锚
  写入 `network_security_config`（同时禁止明文 HTTP），并给 `MainActivity` 注入
  `android:windowSoftInputMode="adjustResize"`（避免 ColorOS 等 OEM 上软键盘被压成 0 高度、
  点输入框不弹键盘）。`pnpm android:dev` / `android:build` 会自动执行该脚本；
  `pnpm android:init` 重建 `gen/android` 后请重新执行 `pnpm android:patch-tls`。
  iOS 需在描述文件中配置 ATS 例外或把 CA 装进设备描述文件。

开发调试：`pnpm dev` 时页面在 `http://localhost:5180`，`/api` 由 Vite 代理到本机业务平台
`127.0.0.1:3100`（`.env.development`），不需要改生产配置。

## 与设计规范的对应

- 色彩：操作主色 `#0369a1`（方案 A，AA 5.93:1），品牌渐变 `#0284c7→#06b6d4` 仅用于
  Logo / 进度条等非文字装饰；状态一律「浅底 + 深字 + 圆点」。
- 字号：画板 750px 值 ÷ 2 落为逻辑像素（主标题 20 / 模块标题 16 / 正文 14 / 次级 13 / 辅助 12）；
  表单控件 ≥16px 防 iOS 聚焦缩放。
- 布局：`100dvh` + `env(safe-area-inset-*)`，不用 `@container`；页面单列、最大宽度 520px 居中。
- 导航：底部 4 Tab 归属「总览 / 任务（计划管理）/ 设备 / 告警」；`/routes` 巡检任务规划是
  二级编辑页，Tab 无选中态，从计划管理或侧边菜单进入。
- 每页覆盖默认 / 加载骨架 / 空 / 错误重试 / 禁用（按钮）/ 极值（列表滚动、截断）状态。

## 行为约定（与桌面端一致）

- 登录后只看到自己管辖的设备与巡检数据；401 统一清会话并跳登录页（保留 `redirect`）。
- 设备列表 10s、驾驶舱 15s、任务列表 15s 自动刷新（页面在后台时暂停）；任务详情 / 监控
  打开期间 5s 刷新任务与事件。
- 路线编辑器坐标一律走 `utils/coords.ts` 的画布 ↔ 地图米换算（与服务端 `domain/coords.rs`
  同一公式），保存带 `expectedUpdatedAt` 乐观锁；校验 / 发布前先自动保存。
- 告警「全部处理」、设备急停 / 批量指令、任务暂停 / 撤回等破坏性操作均有二次确认。
- 设备详情与手动遥控共用背包前置摄像头（`dogcam`）：平台中继走
  `/api/backpack/whep/dogcam/whep`（WHEP）+ `/api/backpack/video/ws` 在场心跳；
  遥控必须先「接管」，摇杆按住连续下发、松手立即发全 0，急停固定在遥控页底部。
