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
├── index.html
├── vite.config.ts                 # dev 5180，/api 代理 127.0.0.1:3100
├── src/
│   ├── main.ts / App.vue          # 全局 Toast / Confirm / 会话失效跳登录
│   ├── router/index.ts            # /dashboard /tasks /devices /alerts /routes /login
│   ├── stores/auth.ts             # 令牌 + 用户信息 + 滑动续期
│   ├── api/                       # http 封装（动态 API 基址）与业务接口（同 web 口径）
│   ├── utils/                     # runtime（API 地址）/ coords（地图坐标换算）/ 格式化 / 常量 / 确认弹窗
│   ├── components/                # MobileShell（导航 + TabBar）/ SheetModal / ToastHost / ConfirmHost / StatusTag / IconSprite
│   ├── styles/mobile.css          # 设计令牌 + 组件样式（方案 A 主色 #0369a1）
│   └── views/
│       ├── LoginView.vue          # 登录（含「服务器地址」配置，Tauri 打包必需）
│       ├── DashboardView.vue      # 第 1 页：总览驾驶舱（KPI / 园区态势 / 环图 / 告警 / 趋势 / 事件流）
│       ├── RoutesView.vue         # 第 2 页：巡检任务规划（地图画布 / 工具条 / 属性面板 / 校验发布）
│       ├── DevicesView.vue        # 第 3 页：设备管理（统计 / 搜索 / 卡片 / 详情与远控 / 批量指令）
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
pnpm android:build        # 产出 apk / aab

# iOS（仅 macOS）
pnpm ios:init
pnpm ios:dev
pnpm ios:build
```

### 服务器地址（重要）

Tauri webview 的源不是业务平台，相对路径 `/api` 不可用。API 基址按以下优先级解析
（`src/utils/runtime.ts`）：

1. `window.__ROBODOG_RUNTIME__.apiBase`（现场入口注入）
2. 登录页「服务器地址」保存到 localStorage 的地址
3. 构建期环境变量 `VITE_API_BASE`
4. Tauri 内回退 `http://127.0.0.1:3100/api`；浏览器内回退同源 `/api`

生产打包示例：`VITE_API_BASE=https://39.107.55.13:3443/api pnpm build`，或在登录页
手动填写服务器地址。Android 9+ 默认禁止明文 HTTP，调试内网 HTTP 时在
`tauri.conf.json` / `AndroidManifest.xml` 里按需开 `usesCleartextTraffic`，正式环境用 HTTPS。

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
