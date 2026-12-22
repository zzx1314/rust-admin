import axios from "axios";
import { ElMessage } from "element-plus";
import { apiBaseUrl, isTauri } from "@/utils/runtime";

const TOKEN_KEY = "robodog_token";

export const tokenStorage = {
  get: () => localStorage.getItem(TOKEN_KEY),
  set: (token: string) => localStorage.setItem(TOKEN_KEY, token),
  clear: () => {
    localStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem("robodog_user");
  }
};

/** JWT 的 `exp`（秒）；不是合法 JWT 时返回 `null` */
function tokenExp(token: string): number | null {
  const payload = token.split(".")[1];
  if (!payload) return null;
  try {
    const base64 = payload.replace(/-/g, "+").replace(/_/g, "/");
    const padded = base64.padEnd(Math.ceil(base64.length / 4) * 4, "=");
    const claims = JSON.parse(atob(padded)) as { exp?: unknown };
    return typeof claims.exp === "number" ? claims.exp : null;
  } catch {
    return null;
  }
}

/** 令牌过期时刻（毫秒）；解析不出来返回 `null`。滑动续期要按它判断「快到期了」 */
export function tokenExpiresAt(token: string | null | undefined): number | null {
  if (!token) return null;
  const exp = tokenExp(token);
  return exp === null ? null : exp * 1000;
}

/**
 * 本地判断令牌是否已过期（不再向服务端问一次）。
 *
 * 路由守卫只看「有没有令牌」，过期令牌照样能进控制台：页面挂载后
 * `auth/me`、`dashboard/summary` 一起回 401，用户看到的是「刚进控制台就被踢回
 * 登录页，还弹一句『请先登录』」——他明明就站在登录页上。所以在 store 初始化时就把过期
 * 令牌丢掉，直接当作「未登录」。解析不出来也当过期：宁可让用户重登一次。
 */
export function tokenExpired(token: string | null | undefined): boolean {
  if (!token) return true;
  const expiresAt = tokenExpiresAt(token);
  if (expiresAt === null) return true;
  return expiresAt <= Date.now();
}

/** 是否已经站在登录页上（含「现场入口」模式下的子路径） */
function onLoginPage() {
  return window.location.pathname.replace(/\/+$/, "") === "/login";
}

/** 是否是登录接口本身（它的 401 是「密码错」，不走登出 / 换页那一套） */
function isLoginRequest(config: { url?: string } | undefined) {
  return (config?.url ?? "").replace(/\/+$/, "").endsWith("/auth/login");
}

/** 同一批并行请求一起 401 时只跳转一次 */
let lastUnauthorizedAt = 0;

/** 跳登录页前留个记号：登录页挂载时提示一次「登录已过期」（硬跳转会清掉内存里的 ElMessage） */
export const SESSION_EXPIRED_KEY = "robodog_session_expired";

/**
 * 会话被判失效时的收尾回调（由 `stores/auth` 注册）。
 *
 * 以前只清了 localStorage，pinia 里的 `token` 还是旧值：那一刻页面"自认为已登录"，
 * 直到硬跳转生效；如果跳转被拦（已在登录页 / 3s 去重），就会出现「已经过期但 UI 还在
 * 正常用」的幽灵会话。这里让 store 自己把内存里的令牌一起清掉。
 */
let sessionExpiredHandler: (() => void) | null = null;

export function onSessionExpired(handler: () => void) {
  sessionExpiredHandler = handler;
}

function handleUnauthorized() {
  tokenStorage.clear();
  sessionExpiredHandler?.();
  // 已经在登录页上：用户本来就要重新登录，不要再弹「请先登录」
  if (onLoginPage()) return;
  const now = Date.now();
  if (now - lastUnauthorizedAt < 3000) return;
  lastUnauthorizedAt = now;
  sessionStorage.setItem(SESSION_EXPIRED_KEY, "1");
  window.location.href = "/login";
}

/**
 * 单条请求的附加选项。
 *
 * `silent`：失败时**不弹** `ElMessage`。给后台轮询用 —— 任务 / 设备 / 驾驶舱
 * 都是 5~15s 一轮，断网、切 Wi-Fi、笔记本睡眠唤醒、反向代理重启时这些请求会
 * 一起失败，以前每一条都弹一次「网络异常，请稍后重试」，一分钟能刷几十个 toast，
 * 把真正要看的操作结果全埋了。这类请求由页面自己留痕（如任务页的 `liveError`）。
 */
export interface RequestOptions {
  silent?: boolean;
  /** 单条请求的超时（毫秒），覆盖默认 20s */
  timeout?: number;
}

declare module "axios" {
  interface AxiosRequestConfig {
    silent?: boolean;
  }
}

/** 同一句错误在这么短时间内只弹一次（一次操作并行发 3 个请求时不该弹 3 条） */
const TOAST_DEDUPE_MS = 5000;
const recentToasts = new Map<string, number>();

function showError(message: string) {
  const now = Date.now();
  for (const [key, at] of recentToasts) {
    if (now - at > TOAST_DEDUPE_MS) recentToasts.delete(key);
  }
  if (recentToasts.has(message)) return;
  recentToasts.set(message, now);
  ElMessage.error(message);
}

const service = axios.create({
  // 默认同源 /api；「现场入口」模式下由 /runtime-config.js 覆盖成云端地址
  baseURL: apiBaseUrl(),
  timeout: 20000
});

service.interceptors.request.use(config => {
  // 桌面端可在登录页改服务器地址：每次请求按当前配置取基址（改完立即生效）
  config.baseURL = apiBaseUrl();
  const token = tokenStorage.get();
  if (token) {
    config.headers.Authorization = `Bearer ${token}`;
  }
  return config;
});

service.interceptors.response.use(
  response => {
    const body = response.data as { code?: number; msg?: string; data?: unknown };
    if (body && typeof body.code === "number") {
      if (body.code === 10200) {
        return body.data;
      }
      if (!response.config.silent) showError(body.msg || "请求失败");
      return Promise.reject(new Error(body.msg || "请求失败"));
    }
    return response.data;
  },
  async error => {
    // 登录接口的 401 是「账号或密码错误」，要把后端说的原因照原样给用户看；
    // 其它接口的 401 是「令牌没了 / 过期了」，统一一句「登录已过期，请重新登录」——
    // 不能把服务端的「请先登录」原样弹出来：用户可能就站在登录页上。
    if (error.response?.status === 401 && !isLoginRequest(error.config)) {
      handleUnauthorized();
      return Promise.reject(error);
    }
    // 5xx 且响应体不是我们的 JSON（没有 msg）时，基本都是「后端没起来 / 端口不通」：
    // 用 vite 代理时上游连不上会退化成 500，axios 只能给出
    // "Request failed with status code 500"，看不出是哪个组件挂了。
    let body = error.response?.data;
    // `responseType: "blob"` 的请求（模板下载）出错时，后端 JSON 会被包成 Blob，
    // 这里读回文本，否则用户只看到「请求失败」而看不到原因
    if (body instanceof Blob) {
      try {
        body = JSON.parse(await body.text());
      } catch {
        body = undefined;
      }
    }
    const serverMsg =
      body && typeof body === "object" ? (body as { msg?: string }).msg : undefined;
    // WebView2 证书不受信时 axios 只给出 "Network Error"（带空格）
    const networkError = /failed to fetch|network\s*error|load failed|net::err/i.test(
      error.message || ""
    );
    const message =
      serverMsg ||
      (error.response?.status >= 500
        ? "业务服务不可用：请确认后端已启动并能访问（默认 127.0.0.1:3100）"
        : "") ||
      (isTauri() && networkError
        ? "无法连接业务服务：请确认服务器地址正确，且平台自签证书已加入系统信任（见 business/README.md「桌面端」）"
        : "") ||
      error.message ||
      "网络异常，请稍后重试";
    if (!error.config?.silent) showError(message);
    return Promise.reject(error);
  }
);

export function get<T>(url: string, params?: object, options?: RequestOptions) {
  return service.get<unknown, T>(url, { params, ...options });
}

/** 下载文件（导入模板 / 导出包）：后端直接回二进制，这里触发浏览器保存 */
export function download(url: string, filename: string) {
  return service
    .get<unknown, Blob>(url, { responseType: "blob", timeout: 60000 })
    .then(blob => {
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = filename;
      link.style.display = "none";
      // 挂到文档再点：WebKitGTK（Tauri 桌面端）对游离节点的合成点击不一定触发下载
      document.body.appendChild(link);
      link.click();
      link.remove();
      URL.revokeObjectURL(link.href);
    });
}

/**
 * 取二进制内容（录像播放）：返回 `Blob`，调用方自己 `createObjectURL`。
 *
 * 录像接口要 Bearer 鉴权，`<video src="/api/recordings/1/file">` 带不上头，
 * 所以前端先取成 Blob 再挂给播放器。航段录像按 5 分钟切片，单段几 MB～几十 MB，
 * 超时放宽到 2 分钟（弱网下多等一会儿，别报「请求失败」）。
 */
export function getBlob(url: string, options?: RequestOptions) {
  return service.get<unknown, Blob>(url, {
    responseType: "blob",
    timeout: 120000,
    ...options
  });
}

/** 上传文件（multipart）：boundary 由 axios 自己生成，调用方不要手写 Content-Type */
export function upload<T>(url: string, form: FormData, timeoutMs?: number) {
  return service.post<unknown, T>(url, form, timeoutMs ? { timeout: timeoutMs } : undefined);
}

export function post<T>(url: string, data?: object, options?: RequestOptions) {
  // `timeout` 只给少数慢接口用（如背包 AI 启动：板端加载模型 + 画框自检，
  // 默认 20s 会被 axios 提前掐断，页面显示成「请求失败」）
  return service.post<unknown, T>(url, data, options);
}

export function put<T>(url: string, data?: object) {
  return service.put<unknown, T>(url, data);
}

export function del<T>(url: string, options?: RequestOptions) {
  return service.delete<unknown, T>(url, options);
}
