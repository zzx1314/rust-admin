/**
 * 运行时配置：业务平台 API 基址。
 *
 * 三种运行形态（前端代码不分叉）：
 * 1. 浏览器 dev / H5：同源 `/api`（Vite 代理到 127.0.0.1:3100），或 `/runtime-config.js` 注入的云端地址；
 * 2. Tauri 打包（桌面 / 移动）：webview 源不是业务服务，需要绝对地址。
 *    优先取构建期 `VITE_API_BASE`，其次登录页里填过的「服务器地址」（localStorage），
 *    最后回退本机 `http://127.0.0.1:3100/api`。
 */
const API_BASE_KEY = "robodog_mobile_api_base";

interface RuntimeConfig {
  apiBase?: string;
}

declare global {
  interface Window {
    __ROBODOG_RUNTIME__?: RuntimeConfig;
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauri(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

export function storedApiBase(): string {
  try {
    return localStorage.getItem(API_BASE_KEY) ?? "";
  } catch {
    return "";
  }
}

export function setStoredApiBase(value: string) {
  const trimmed = value.trim().replace(/\/+$/, "");
  try {
    if (trimmed) localStorage.setItem(API_BASE_KEY, trimmed);
    else localStorage.removeItem(API_BASE_KEY);
  } catch {
    /* 隐私模式忽略 */
  }
}

export function apiBaseUrl(): string {
  const injected = typeof window !== "undefined" ? window.__ROBODOG_RUNTIME__?.apiBase : "";
  const base =
    injected ||
    storedApiBase() ||
    import.meta.env.VITE_API_BASE ||
    (isTauri() ? "http://127.0.0.1:3100/api" : "/api");
  return base.replace(/\/+$/, "");
}
