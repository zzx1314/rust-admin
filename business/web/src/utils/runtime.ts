/**
 * 运行时配置（浏览器同源 / 现场入口 / Tauri 桌面端）。
 *
 * 控制台有三种打开方式，前端代码不需要因此分叉：
 *
 * 1. **云端直连**（默认）：页面由业务服务自己托管（`http://39.107.55.13:3100`），
 *    REST/SSE 走同源 `/api`。
 * 2. **现场入口**（`deploy/site-console`）：同一份 `dist` 托管在内网机器上，
 *    页面 origin 是内网地址，后端仍在云端。这时由 `/runtime-config.js` 注入
 *    `apiBase`（云端 `/api`）与 `videoWsBase`（云端 ws）。
 * 3. **桌面端**（`src-tauri/`，Tauri 2）：页面由 Tauri 壳加载（`tauri://localhost`
 *    或 `http://tauri.localhost`），同源 `/api` 不落到业务后端，所以默认连生产
 *    HTTPS 地址 `https://39.107.55.13:3443/api`；登录页可改「服务器地址」
 *    （localStorage，仅接受 HTTPS）；`pnpm tauri:dev` 走 Vite 代理 `/api`。
 *
 * 为什么需要第 2 种：Chrome 的 Local Network Access 禁止**公网页面**访问
 * **内网地址**（`corsError=InsecureLocalNetwork`），所以云端页面无法直连背包的
 * `:8000` / `:8889`。把页面本身放到内网，问题消失，且视频仍是端到端 WebRTC。
 */
interface RuntimeConfig {
  /** REST/SSE 基址，例如 `http://39.107.55.13:3100/api` */
  apiBase?: string;
  /** 设备视频 WebSocket 基址，例如 `ws://39.107.55.13:3100` */
  videoWsBase?: string;
}

declare global {
  interface Window {
    __ROBODOG_RUNTIME__?: RuntimeConfig;
    /** Tauri 2 注入的运行时标记（桌面壳里存在） */
    __TAURI_INTERNALS__?: unknown;
  }
}

const API_BASE_KEY = "robodog_api_base";

/** 桌面端默认连接的生产业务平台（HTTPS，公网 3443；3008 已关闭） */
export const PRODUCTION_API_BASE = "https://39.107.55.13:3443/api";

/** 开发代理基址（仅 dev 可用：Vite 把 /api 代理到 127.0.0.1:3100） */
const DEV_PROXY_BASE = "/api";

const runtime: RuntimeConfig =
  typeof window === "undefined" ? {} : window.__ROBODOG_RUNTIME__ ?? {};

export function isTauri(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

/** 是否 Vite 开发服务器（浏览器 dev / Tauri dev） */
function isDevServer(): boolean {
  return Boolean(import.meta.env.DEV);
}

function normalizeBase(value: string): string {
  return value.trim().replace(/\/+$/, "");
}

function isLocalHost(hostname: string): boolean {
  return (
    hostname === "localhost" ||
    hostname === "127.0.0.1" ||
    hostname === "::1" ||
    hostname === "[::1]"
  );
}

/**
 * 校验 API 基址是否可用于当前构建。
 *
 * - 生产：只允许 `https://`；相对路径 `/api` 仅浏览器同源入口允许（Tauri 生产壳不允许）。
 * - 开发：额外允许 `http://localhost` / `http://127.0.0.1` 以及相对路径 `/api`（Vite 代理）。
 *
 * 返回 `null` 表示通过，否则返回给用户看的原因。
 */
export function validateApiBase(value: string): string | null {
  const base = normalizeBase(value);
  if (!base) return "请填写服务器地址";
  if (base.startsWith("/")) {
    if (isDevServer()) return null;
    if (isTauri()) return "请填写完整的 https:// 地址（例如 https://39.107.55.13:3443/api）";
    const securePage = typeof location !== "undefined" && location.protocol === "https:";
    return securePage ? null : "生产环境必须使用 HTTPS 地址";
  }
  let url: URL;
  try {
    url = new URL(base);
  } catch {
    return "服务器地址格式不正确（示例：https://39.107.55.13:3443/api）";
  }
  if (url.protocol === "https:") return null;
  if (url.protocol === "http:") {
    if (isDevServer() && isLocalHost(url.hostname)) return null;
    return "生产环境仅允许 HTTPS，禁止使用 http:// 地址";
  }
  return "服务器地址必须以 https:// 开头";
}

export function storedApiBase(): string {
  try {
    const raw = localStorage.getItem(API_BASE_KEY);
    if (!raw) return "";
    if (validateApiBase(raw) !== null) {
      // 旧版本可能存过 http:// 地址：生产环境直接丢弃
      localStorage.removeItem(API_BASE_KEY);
      return "";
    }
    return normalizeBase(raw);
  } catch {
    return "";
  }
}

/**
 * 保存登录页填写的服务器地址（仅桌面端使用）。
 * 返回 `null` 表示保存成功；否则返回校验失败原因（不会写入 localStorage）。
 */
export function setStoredApiBase(value: string): string | null {
  const base = normalizeBase(value);
  const error = validateApiBase(base);
  if (error) return error;
  try {
    // 与生产默认地址一致时不冗余存 localStorage，后续默认配置变更可自动跟随
    if (base === PRODUCTION_API_BASE && !isDevServer()) localStorage.removeItem(API_BASE_KEY);
    else localStorage.setItem(API_BASE_KEY, base);
  } catch {
    /* 隐私模式忽略 */
  }
  return null;
}

export function apiBaseUrl(): string {
  // 现场入口注入优先（浏览器 / 桌面端都生效）
  if (runtime.apiBase) return normalizeBase(runtime.apiBase);

  if (isTauri()) {
    const stored = storedApiBase();
    if (stored) return stored;
    // Tauri dev：webview 加载 Vite devUrl（http://localhost:5273），/api 仍走 Vite 代理
    if (isDevServer()) return DEV_PROXY_BASE;
    return PRODUCTION_API_BASE;
  }

  // 浏览器：默认同源 /api
  return DEV_PROXY_BASE;
}

/** 中继控制面所在源：`/api/backpack/video/ws`（在场心跳；媒体走 WebRTC，由 `apiBaseUrl()` 出） */
export function wsOrigin(): string {
  if (runtime.videoWsBase) return normalizeBase(runtime.videoWsBase);
  const base = apiBaseUrl();
  if (!base.startsWith("/")) {
    try {
      const url = new URL(base);
      return `${url.protocol === "https:" ? "wss" : "ws"}://${url.host}`;
    } catch {
      /* 解析不出来退回归属页面 origin */
    }
  }
  const scheme = typeof location !== "undefined" && location.protocol === "https:" ? "wss" : "ws";
  return `${scheme}://${location.host}`;
}

/** 是否运行在「现场入口」模式下（用于界面提示与排障） */
export function isSiteEntry(): boolean {
  return !!runtime.apiBase;
}

/** 页面自身是否在内网/本机打开（决定能否直连背包这类内网地址） */
export function isPrivateOrigin(): boolean {
  // 桌面端本身就跑在操作员电脑上，可直连同网段背包（板端直连视频 / REST）
  if (isTauri()) return true;
  const host = location.hostname;
  return (
    host === "localhost" ||
    host === "127.0.0.1" ||
    host === "::1" ||
    /^10\./.test(host) ||
    /^192\.168\./.test(host) ||
    /^172\.(1[6-9]|2\d|3[01])\./.test(host) ||
    /\.local$/i.test(host)
  );
}
