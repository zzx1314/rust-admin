import type { RouteData, RoutePoint, RoutePointAction } from "@/api/types";

export const DEVICE_STATUSES = ["在线待命", "执行任务", "充电中", "待绑定", "离线", "故障"];
export const PARK_TYPES = ["生产制造", "仓储物流", "研发办公", "综合园区"];
export const ZONE_TYPES = ["生产区", "仓储区", "周界", "办公区", "公共区", "地下", "作业区"];
export const PARK_STATUSES = ["运行中", "部分维护", "停用"];
export const TASK_STATUSES = ["待执行", "执行中", "已暂停", "已完成", "异常"];
export const PUBLISH_STATUSES = ["草稿", "已发布"] as const;

export interface ActionMeta {
  label: string;
  icon: string;
  tone: "blue" | "orange" | "purple" | "teal" | "gray";
  param: string;
  threshold?: string;
  /** 能挂在哪儿（同桌面端：点 / 段 / 两边都能配）；缺省当作 both */
  kind?: "point" | "leg" | "both";
}

/** 动作库（航点 / 航段共用；与桌面端常量口径一致，取移动端常用的 7 类） */
export const ACTION_LIB: Record<string, ActionMeta> = {
  可见光拍照: {
    label: "可见光拍照",
    icon: "camera",
    tone: "blue",
    param: "背包相机 · 到点单帧",
    kind: "point"
  },
  红外测温: {
    label: "红外测温",
    icon: "thermo",
    tone: "orange",
    param: "全屏最高温 · 到点测温",
    threshold: "最高温 ≥ 65℃ 告警",
    kind: "point"
  },
  "AI 识别": {
    label: "AI 识别",
    icon: "scan",
    tone: "purple",
    param: "烟火 / 人员 / 仪表读数",
    threshold: "置信度 > 0.85",
    kind: "both"
  },
  二维码扫码: {
    label: "二维码扫码",
    icon: "scan",
    tone: "teal",
    param: "设备资产标签",
    kind: "point"
  },
  语音播报: {
    label: "语音播报",
    icon: "sound",
    tone: "gray",
    param: "安全提示语音",
    kind: "both"
  },
  录像采集: {
    label: "录像采集",
    icon: "video",
    tone: "blue",
    param: "点 15s / 段 300s",
    kind: "both"
  },
  补光: {
    label: "补光",
    icon: "charge",
    tone: "orange",
    param: "开补光灯 / LED 灯带",
    kind: "both"
  }
};

export function parseRouteData(raw?: string | null): RouteData {
  if (!raw) return newRouteData();
  try {
    const parsed = JSON.parse(raw) as RouteData;
    return {
      schemaVersion: parsed.schemaVersion ?? 2,
      coordFrame: parsed.coordFrame,
      loop: parsed.loop ?? "闭环",
      points: Array.isArray(parsed.points) ? parsed.points : [],
      legs: Array.isArray(parsed.legs) ? parsed.legs : [],
      returnLeg: parsed.returnLeg ?? null
    };
  } catch {
    return newRouteData();
  }
}

export function newRouteData(loop = "闭环"): RouteData {
  return {
    schemaVersion: 3,
    coordFrame: "map",
    loop,
    points: [],
    legs: [],
    returnLeg: loop === "闭环" ? { speed: 1.2, actions: [] } : null
  };
}

export function cloneRouteData(data: RouteData): RouteData {
  return JSON.parse(JSON.stringify(data)) as RouteData;
}

function bearingDegrees(from: { x: number; y: number }, to: { x: number; y: number }): number {
  const deg = (Math.atan2(to.y - from.y, to.x - from.x) * 180) / Math.PI;
  return Math.round((((deg % 360) + 360) % 360) * 10) / 10;
}

export function isAutoHeading(point: RoutePoint): boolean {
  return point.headingMode === "auto";
}

export function autoHeadingOf(data: RouteData, index: number): number | null {
  const points = data.points;
  const current = points[index];
  if (!current) return null;
  const closed = data.loop === "闭环";
  // 标记跳过的航点不下发，不参与朝向计算
  const activeAt = (from: number, step: 1 | -1): number => {
    for (let i = from; i >= 0 && i < points.length; i += step) {
      if (!points[i].skip) return i;
    }
    return -1;
  };
  const next = activeAt(index + 1, 1);
  const prev = activeAt(index - 1, -1);
  const first = activeAt(0, 1);
  let from: RoutePoint | null = null;
  let to: RoutePoint | null = null;
  if (next >= 0) {
    from = current;
    to = points[next];
  } else if (closed && first >= 0 && first !== index) {
    from = current;
    to = points[first];
  } else if (prev >= 0) {
    from = points[prev];
    to = current;
  }
  if (!from || !to) return null;
  if (Math.hypot(to.x - from.x, to.y - from.y) < 0.05) return null;
  return bearingDegrees(from, to);
}

export function headingOf(data: RouteData, index: number): number {
  const point = data.points[index];
  if (!point) return 0;
  if (isAutoHeading(point)) return autoHeadingOf(data, index) ?? point.heading ?? 0;
  return point.heading ?? 0;
}

export function resolveAutoHeadings(data: RouteData): void {
  data.points.forEach((point, index) => {
    if (!isAutoHeading(point)) return;
    const heading = autoHeadingOf(data, index);
    if (heading != null) point.heading = heading;
  });
}

/**
 * 补齐 `legs` / `returnLeg` 与 `points` 一一对应（编辑时删点 / 加点后保持长度一致）。
 * 每条 leg 对应「从这一航点走向下一航点」的行进段。
 */
export function normalizeLegs(data: RouteData, defaultSpeed = 1.2): void {
  while (data.legs.length < data.points.length) {
    data.legs.push({ speed: defaultSpeed, actions: [] });
  }
  if (data.legs.length > data.points.length) {
    data.legs.length = data.points.length;
  }
  if (data.loop === "闭环") {
    if (!data.returnLeg) data.returnLeg = { speed: defaultSpeed, actions: [] };
  } else {
    data.returnLeg = null;
  }
}

export interface RouteMetrics {
  pointCount: number;
  legCount: number;
  distanceM: number;
  durationS: number;
  actionCount: number;
  batteryPct: number;
}

export function computeRouteMetrics(data: RouteData, speed = 1.2): RouteMetrics {
  let meters = 0;
  for (let index = 0; index < data.points.length - 1; index += 1) {
    const a = data.points[index];
    const b = data.points[index + 1];
    meters += Math.hypot(b.x - a.x, b.y - a.y);
  }
  if (data.loop === "闭环" && data.points.length > 2) {
    const first = data.points[0];
    const last = data.points[data.points.length - 1];
    meters += Math.hypot(last.x - first.x, last.y - first.y);
  }
  const dwell = data.points.reduce((sum, point) => sum + Number(point.dwell || 0), 0);
  let actions = data.points.reduce((sum, p) => sum + (p.actions?.length || 0), 0);
  actions += data.legs.reduce((sum, leg) => sum + (leg.actions?.length || 0), 0);
  actions += data.returnLeg?.actions?.length || 0;
  const moveSeconds = meters / (speed > 0.1 ? speed : 1.2);
  const legCount = Math.max(0, data.points.length - 1) + (data.loop === "闭环" && data.points.length > 2 ? 1 : 0);
  return {
    pointCount: data.points.length,
    legCount,
    distanceM: Math.round(meters * 10) / 10,
    durationS: Math.ceil(moveSeconds + dwell + actions * 3),
    actionCount: actions,
    batteryPct: Math.min(100, Math.round((meters / 1000) * 8 + actions * 0.4))
  };
}
