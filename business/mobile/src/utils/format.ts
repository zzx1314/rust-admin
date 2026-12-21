export function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/** `YYYY-MM-DD HH:mm:ss` / ISO → 原样或短格式展示 */
export function dateTime(value?: string | null): string {
  if (!value) return "—";
  return value.replace("T", " ").slice(0, 19);
}

/** 列表里的短时间：今天显示 HH:mm，昨天显示「昨天 HH:mm」，更早显示 MM-DD HH:mm */
export function shortTime(value?: string | null): string {
  if (!value) return "—";
  const parsed = new Date(value.includes("T") ? value : value.replace(" ", "T"));
  if (Number.isNaN(parsed.getTime())) return value;
  const now = new Date();
  const sameDay =
    parsed.getFullYear() === now.getFullYear() &&
    parsed.getMonth() === now.getMonth() &&
    parsed.getDate() === now.getDate();
  const time = `${pad2(parsed.getHours())}:${pad2(parsed.getMinutes())}`;
  if (sameDay) return time;
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  const isYesterday =
    parsed.getFullYear() === yesterday.getFullYear() &&
    parsed.getMonth() === yesterday.getMonth() &&
    parsed.getDate() === yesterday.getDate();
  if (isYesterday) return `昨天 ${time}`;
  return `${pad2(parsed.getMonth() + 1)}-${pad2(parsed.getDate())} ${time}`;
}

export function timeOnly(value?: string | null): string {
  if (!value) return "—";
  const parsed = new Date(value.includes("T") ? value : value.replace(" ", "T"));
  if (Number.isNaN(parsed.getTime())) return value;
  return `${pad2(parsed.getHours())}:${pad2(parsed.getMinutes())}`;
}

export function formatDuration(seconds: number): string {
  const minutes = Math.max(0, Math.round(seconds / 60));
  if (minutes < 60) return `${minutes} min`;
  return `${Math.floor(minutes / 60)}h ${pad2(minutes % 60)}m`;
}

export function formatDistance(meters: number): string {
  if (!Number.isFinite(meters) || meters <= 0) return "0 m";
  if (meters < 1000) return `${Math.round(meters)} m`;
  return `${(meters / 1000).toFixed(2)} km`;
}

/** 设备信号强度（0~100）→ 文字 + 语义 */
export function signalMeta(signal: number): { label: string; tone: "ok" | "warn" | "danger" | "muted" } {
  if (!signal || signal <= 0) return { label: "未上报", tone: "muted" };
  if (signal >= 70) return { label: `${signal}% 良好`, tone: "ok" };
  if (signal >= 40) return { label: `${signal}% 一般`, tone: "warn" };
  return { label: `${signal}% 较弱`, tone: "danger" };
}

export function batteryTone(battery: number): "ok" | "warn" | "danger" {
  if (battery <= 20) return "danger";
  if (battery <= 45) return "warn";
  return "ok";
}

/** 设备状态 → 浅底深字语义色 */
export function deviceStatusTone(status: string): "ok" | "warn" | "danger" | "info" | "muted" {
  switch (status) {
    case "在线待命":
      return "ok";
    case "执行任务":
      return "info";
    case "充电中":
      return "warn";
    case "故障":
      return "danger";
    case "离线":
    case "待绑定":
    default:
      return "muted";
  }
}

export function taskStatusTone(status: string): "ok" | "warn" | "danger" | "info" | "muted" {
  switch (status) {
    case "待执行":
      return "info";
    case "执行中":
      return "ok";
    case "已暂停":
      return "warn";
    case "异常":
      return "danger";
    case "已完成":
      return "muted";
    default:
      return "muted";
  }
}

export function alertLevelTone(level: string): "danger" | "warn" | "info" | "muted" {
  if (level === "严重" || level === "紧急") return "danger";
  if (level === "警告") return "warn";
  if (level === "提示" || level === "信息") return "info";
  return "muted";
}

export function alertStatusTone(status: string): "danger" | "warn" | "ok" | "muted" {
  if (status === "未处理") return "danger";
  if (status === "处理中") return "warn";
  if (status === "已处理") return "ok";
  return "muted";
}

/** B 端固定 header 的 JWT `exp` 解析（秒 → 毫秒） */
export function tokenExpiresAt(token: string | null | undefined): number | null {
  if (!token) return null;
  const payload = token.split(".")[1];
  if (!payload) return null;
  try {
    const base64 = payload.replace(/-/g, "+").replace(/_/g, "/");
    const padded = base64.padEnd(Math.ceil(base64.length / 4) * 4, "=");
    const claims = JSON.parse(atob(padded)) as { exp?: unknown };
    return typeof claims.exp === "number" ? claims.exp * 1000 : null;
  } catch {
    return null;
  }
}

export function tokenExpired(token: string | null | undefined): boolean {
  if (!token) return true;
  const expiresAt = tokenExpiresAt(token);
  return expiresAt === null || expiresAt <= Date.now();
}
