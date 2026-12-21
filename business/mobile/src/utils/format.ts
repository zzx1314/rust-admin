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

/** 定位状态（智航 5009 `loc_state.status`）→ 展示文案与色标 */
export function locStatusMeta(status?: number | null): { label: string; tone: string } {
  switch (status ?? 255) {
    case 100:
      return { label: "定位正常", tone: "ok" };
    case 1:
      return { label: "就绪", tone: "info" };
    case 0:
      return { label: "未载图", tone: "muted" };
    case 120:
      return { label: "载图中", tone: "warn" };
    case 121:
      return { label: "重定位中", tone: "warn" };
    case 122:
      return { label: "定位丢失", tone: "danger" };
    case 203:
      return { label: "定位异常", tone: "danger" };
    case 210:
      return { label: "定位失败", tone: "danger" };
    default:
      return { label: "未上报", tone: "muted" };
  }
}

/** 控制源（智航 1315 `ctrl_source`）→ 展示文案与色标（3 ≠ 一定是遥控器） */
export function ctrlSourceMeta(source?: number | null): { label: string; tone: string } {
  switch (source ?? 0) {
    case 1:
      return { label: "APP 控制", tone: "info" };
    case 2:
      return { label: "SDK 控制", tone: "ok" };
    case 3:
      return { label: "其他控制源", tone: "danger" };
    default:
      return { label: "未知", tone: "muted" };
  }
}

const MOTION_LABELS: Record<string, string> = {
  unknown: "未知",
  stand_up: "站立中",
  balance_stand: "平衡站立",
  walk: "行走",
  crawl: "匍匐",
  crawl_walk: "匍匐行走",
  lie_down: "卧倒",
  locked: "锁定",
  climb: "爬高台",
  stair: "登阶",
  slim: "侧身",
  gait: "步态",
  dsb: "DSB",
  pos_control: "位控姿态",
  sk_walk: "同膝行走"
};

export function motionStatusLabel(status?: string | null): string {
  if (!status) return "未上报";
  return MOTION_LABELS[status] ?? status;
}

/** 卧倒 / 锁定状态下摇杆无效，需要先站立或解除锁定 */
export function canGait(status?: string | null): boolean {
  return status !== "lie_down" && status !== "locked";
}

/** 定位是否健康（可以接任务） */
export function isLocReady(status?: number | null): boolean {
  return status === 100;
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
