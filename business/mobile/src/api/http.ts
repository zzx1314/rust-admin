import axios, { AxiosError } from "axios";
import { apiBaseUrl, validateApiBase } from "@/utils/runtime";
import { tokenExpired } from "@/utils/format";

const TOKEN_KEY = "robodog_mobile_token";
const USER_KEY = "robodog_mobile_user";

export const tokenStorage = {
  get: () => localStorage.getItem(TOKEN_KEY),
  set: (token: string) => localStorage.setItem(TOKEN_KEY, token),
  clear: () => {
    localStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(USER_KEY);
  }
};

export interface RequestOptions {
  /** 失败时不弹 toast（后台轮询用） */
  silent?: boolean;
  timeout?: number;
}

type ToastKind = "error" | "success" | "info" | "warn";
type ToastHandler = (message: string, kind: ToastKind) => void;

let toastHandler: ToastHandler = (message, kind) => {
  if (kind === "error") console.error("[api]", message);
};

/** 由 App.vue 注册全局 toast（移动端不引 Element Plus） */
export function setToastHandler(handler: ToastHandler) {
  toastHandler = handler;
}

export function showToast(message: string, kind: ToastKind = "info") {
  toastHandler(message, kind);
}

let sessionExpiredHandler: (() => void) | null = null;

export function onSessionExpired(handler: () => void) {
  sessionExpiredHandler = handler;
}

function handleUnauthorized() {
  tokenStorage.clear();
  if (sessionExpiredHandler) {
    sessionExpiredHandler();
    return;
  }
  window.location.hash = "#/login";
}

function isLoginRequest(config: { url?: string } | undefined) {
  return (config?.url ?? "").replace(/\/+$/, "").endsWith("/auth/login");
}

const TOAST_DEDUPE_MS = 4000;
const recentToasts = new Map<string, number>();

function notifyError(message: string) {
  const now = Date.now();
  for (const [key, at] of recentToasts) {
    if (now - at > TOAST_DEDUPE_MS) recentToasts.delete(key);
  }
  if (recentToasts.has(message)) return;
  recentToasts.set(message, now);
  showToast(message, "error");
}

const service = axios.create({
  // baseURL 在请求拦截器里按运行时配置动态注入（支持登录页改服务器地址）
  timeout: 20000
});

service.interceptors.request.use(config => {
  const base = apiBaseUrl();
  const baseError = validateApiBase(base);
  if (baseError) {
    notifyError(baseError);
    return Promise.reject(new Error(baseError));
  }
  config.baseURL = base;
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
        return body.data as never;
      }
      if (!(response.config as RequestOptions & { silent?: boolean }).silent) {
        notifyError(body.msg || "请求失败");
      }
      return Promise.reject(new Error(body.msg || "请求失败"));
    }
    return response.data;
  },
  async (error: AxiosError) => {
    const config = error.config as (RequestOptions & { url?: string }) | undefined;
    if (error.response?.status === 401 && !isLoginRequest(config)) {
      handleUnauthorized();
      return Promise.reject(error);
    }
    let body = error.response?.data;
    if (body instanceof Blob) {
      try {
        body = JSON.parse(await body.text());
      } catch {
        body = undefined;
      }
    }
    const serverMsg =
      body && typeof body === "object" ? (body as { msg?: string }).msg : undefined;
    const message =
      serverMsg ||
      (error.response?.status && error.response.status >= 500
        ? "业务服务不可用：请确认服务地址与网络"
        : "") ||
      (error.code === "ECONNABORTED" ? "请求超时，请检查网络" : "") ||
      error.message ||
      "网络异常，请稍后重试";
    if (!config?.silent) notifyError(message);
    return Promise.reject(error);
  }
);

export function get<T>(url: string, params?: object, options?: RequestOptions) {
  return service.get<unknown, T>(url, { params, ...options });
}

export function post<T>(url: string, data?: object, options?: RequestOptions) {
  return service.post<unknown, T>(url, data, options);
}

export function put<T>(url: string, data?: object, options?: RequestOptions) {
  return service.put<unknown, T>(url, data, options);
}

export function del<T>(url: string, options?: RequestOptions) {
  return service.delete<unknown, T>(url, options);
}

/** 会话是否已失效（路由守卫 / store 初始化用） */
export function currentToken(): string | null {
  const token = tokenStorage.get();
  if (!token || tokenExpired(token)) {
    tokenStorage.clear();
    return null;
  }
  return token;
}

export const userStorage = {
  get: () => {
    try {
      const raw = localStorage.getItem(USER_KEY);
      return raw ? (JSON.parse(raw) as { id: number; username: string; displayName: string | null; role: string; isAdmin: boolean }) : null;
    } catch {
      return null;
    }
  },
  set: (user: unknown) => localStorage.setItem(USER_KEY, JSON.stringify(user))
};
