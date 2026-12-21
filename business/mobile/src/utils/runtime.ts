/**
 * 运行时配置：业务平台 API 基址（生产默认强制 HTTPS）。
 *
 * 生产环境：`https://39.107.55.13:3443/api`（见 deploy/external-hz/config/robodog.server.toml
 * `public_url`；公网 3008 已关闭，只留 https 3443）。
 *
 * 解析优先级：
 * 1. `window.__ROBODOG_RUNTIME__.apiBase`（现场入口注入）
 * 2. 登录页填写的「服务器地址」（localStorage，仅接受 HTTPS；dev 下允许本机 http）
 * 3. 构建期 `VITE_API_BASE`（`.env.production` / `.env.development`）
 * 4. 兜底：浏览器 dev 用同源 `/api`（Vite 代理 127.0.0.1:3100）；
 *    其余（Tauri 打包 / 浏览器生产）用生产 HTTPS 地址
 *
 * 生产构建里任何 `http://` 基址都会被拒绝并回退到生产地址，避免明文或混合内容请求。
 */
const API_BASE_KEY = "robodog_mobile_api_base";

/** 生产业务平台 API（HTTPS，公网 3443） */
export const PRODUCTION_API_BASE = "https://39.107.55.13:3443/api";

/** 开发代理基址（仅 dev 可用：Vite 把 /api 代理到 127.0.0.1:3100） */
const DEV_PROXY_BASE = "/api";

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

export function isDev(): boolean {
  return Boolean(import.meta.env.DEV);
}

function normalizeBase(value: string): string {
  return value.trim().replace(/\/+$/, "");
}

function isLocalHost(hostname: string): boolean {
  return hostname === "localhost" || hostname === "127.0.0.1" || hostname === "::1" || hostname === "[::1]";
}

/**
 * 校验 API 基址是否可用于当前构建。
 *
 * - 生产：只允许 `https://`；相对路径 `/api` 仅当页面本身是 https 时允许（同源代理）。
 * - 开发：额外允许 `http://localhost` / `http://127.0.0.1` 以及相对路径 `/api`（Vite 代理）。
 *
 * 返回 `null` 表示通过，否则返回给用户看的原因。
 */
export function validateApiBase(value: string): string | null {
  const base = normalizeBase(value);
  if (!base) return "请填写服务器地址";
  if (base.startsWith("/")) {
    if (isDev()) return null;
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
    if (isDev() && isLocalHost(url.hostname)) return null;
    return "生产环境仅允许 HTTPS，禁止使用 http:// 地址";
  }
  return "服务器地址必须以 https:// 开头";
}

export function isSecureBase(base: string): boolean {
  return validateApiBase(base) === null;
}

export function storedApiBase(): string {
  try {
    const raw = localStorage.getItem(API_BASE_KEY);
    if (!raw) return "";
    if (!isSecureBase(raw)) {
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
 * 保存登录页填写的服务器地址。
 * 返回 `null` 表示保存成功；否则返回校验失败原因（不会写入 localStorage）。
 */
export function setStoredApiBase(value: string): string | null {
  const base = normalizeBase(value);
  const error = validateApiBase(base);
  if (error) return error;
  try {
    // 与生产默认地址一致时不冗余存 localStorage，后续默认配置变更可自动跟随
    if (base === PRODUCTION_API_BASE && !isDev()) localStorage.removeItem(API_BASE_KEY);
    else localStorage.setItem(API_BASE_KEY, base);
  } catch {
    /* 隐私模式忽略 */
  }
  return null;
}

export function apiBaseUrl(): string {
  const injected = typeof window !== "undefined" ? window.__ROBODOG_RUNTIME__?.apiBase : "";
  if (injected && isSecureBase(injected)) return normalizeBase(injected);

  const stored = storedApiBase();
  if (stored) return stored;

  const buildTime = import.meta.env.VITE_API_BASE;
  if (buildTime) {
    const base = normalizeBase(buildTime);
    if (isSecureBase(base)) return base;
    // 构建期配了非法的 http 地址：生产直接忽略并回退生产 HTTPS
    if (!isDev()) console.warn("[runtime] 已忽略非 HTTPS 的 VITE_API_BASE:", buildTime);
  }

  if (isDev() && !isTauri()) return DEV_PROXY_BASE;
  if (isDev() && isTauri()) {
    // Tauri dev 的 webview 加载的是 Vite devUrl（http://localhost:5180），/api 走 Vite 代理
    return DEV_PROXY_BASE;
  }
  return PRODUCTION_API_BASE;
}

/** WebSocket 源（与 `apiBaseUrl()` 同主机，http → ws、https → wss） */
export function wsOrigin(): string {
  const base = apiBaseUrl();
  if (base.startsWith("/")) {
    const scheme = typeof location !== "undefined" && location.protocol === "https:" ? "wss" : "ws";
    return `${scheme}://${location.host}`;
  }
  try {
    const url = new URL(base);
    return `${url.protocol === "https:" ? "wss" : "ws"}://${url.host}`;
  } catch {
    const scheme = typeof location !== "undefined" && location.protocol === "https:" ? "wss" : "ws";
    return `${scheme}://${location.host}`;
  }
}

/** 页面自身是否在内网/本机打开（决定能否直连背包这类内网地址） */
export function isPrivateOrigin(): boolean {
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
