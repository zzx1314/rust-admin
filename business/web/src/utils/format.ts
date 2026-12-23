import type { RouteData, RouteLeg, RoutePoint } from "@/api/types";

export const STATUS_TONES: Record<string, string> = {
  运行中: "ok",
  正常: "ok",
  在线待命: "ok",
  已完成: "ok",
  已处理: "ok",
  执行任务: "info",
  执行中: "info",
  已暂停: "warn",
  充电中: "warn",
  处理中: "warn",
  待验收: "warn",
  部分维护: "warn",
  警告: "warn",
  维护中: "warn",
  重要: "warn",
  异常: "danger",
  故障: "danger",
  未处理: "danger",
  严重: "danger",
  告警: "danger",
  待执行: "neutral",
  待绑定: "warn",
  离线: "neutral",
  提示: "neutral",
  常规: "neutral",
  草稿: "neutral",
  已发布: "ok",
  // 班次设置里的启用状态
  启用中: "ok",
  已停用: "neutral"
};

export function statusTone(status?: string | null): string {
  return (status && STATUS_TONES[status]) || "neutral";
}

export function batteryTone(value: number): string {
  if (value >= 80) return "ok";
  if (value >= 40) return "";
  if (value >= 20) return "warn";
  return "danger";
}

/**
 * 定位状态（智航 5009 `loc_state.status`）→ 展示文案与色标。
 *
 * 100 已收敛，可以直接接任务；120/121 正在载图/重定位（等待即可）；
 * 122/203/210 不在地图上，需要人工接管或下发「重新定位」。
 */
export function locStatusMeta(status?: number | null): { label: string; tone: string } {
  switch (status ?? 255) {
    case 100:
      return { label: "定位正常", tone: "ok" };
    case 1:
      return { label: "就绪", tone: "info" };
    case 0:
      return { label: "未载图", tone: "neutral" };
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
      return { label: "未上报", tone: "neutral" };
  }
}

/**
 * 控制源（智航 1315 `ctrl_source`）→ 展示文案与色标。
 *
 * 0 未知 / 1 APP / 2 SDK / 3 其他。
 * `3` 的语义是「其他控制源」：物理遥控器、第三方 App，以及**本体内部残留任务**
 * 占住导航能力时固件也会报 3（现场后者更常见，通常伴随 13897 capability busy）。
 * 所以文案不写死「遥控器」，避免运维去关一个本来就关着的遥控器。
 */
export function ctrlSourceMeta(source?: number | null): { label: string; tone: string } {
  switch (source ?? 0) {
    case 1:
      return { label: "APP 控制", tone: "info" };
    case 2:
      return { label: "SDK 控制", tone: "ok" };
    case 3:
      return { label: "其他控制源", tone: "danger" };
    default:
      return { label: "未知", tone: "neutral" };
  }
}

/** 运动状态（1315 `motion_status`）→ 中文；卧倒时摇杆前后左右都不会动 */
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

/** 卧倒/锁定状态下摇杆无效，需要先站立或解除锁定 */
export function canGait(status?: string | null): boolean {
  return status !== "lie_down" && status !== "locked";
}

/** 定位是否健康（可以接任务）；无法起步时页面给出重定位入口 */
export function isLocReady(status?: number | null): boolean {
  return status === 100;
}

/**
 * 智航 Pro 执行阶段（`tasks.robot_stage`）→ 中文。
 *
 * 文案与设备客户端 `task_progress` 的 message 保持一致（见 client/src/main.rs），
 * 这样执行中页面显示的阶段和事件流里的描述对得上；未知阶段原样返回。
 */
const STAGE_LABELS: Record<string, string> = {
  "mapping.preparing": "建图准备中",
  "mapping.running": "建图中",
  "mapping.saving": "地图保存中",
  "mapping.saved": "地图已保存",
  "navigation.localizing": "定位中",
  "navigation.navigating": "前往航点",
  "navigation.goal_arrived": "已到达航点",
  "navigation.succeeded": "已到达航点",
  "navigation.settling": "到达后收尾中",
  "patrol.navigating": "前往航点",
  "patrol.point_arrived": "已到达航点",
  "patrol.waiting": "航点停留",
  "patrol.photographing": "拍照采集",
  "patrol.point_completed": "航点作业完成",
  "patrol.returning": "返航中",
  "patrol.returning_to_charge": "返回充电点",
  "return_to_charge.navigating": "返回充电点",
  "patrol.recharging": "充电中",
  "return_to_charge.recharging": "充电中",
  "recharge.charging": "充电中"
};

export function robotStageLabel(stage?: string | null): string {
  if (!stage) return "—";
  return STAGE_LABELS[stage] ?? stage;
}

/**
 * 「狗停在航点上做作业」的阶段（与后端 `ai_patrol::is_point_stage`、客户端
 * `actions::ai_patrol::is_point_stage` 同一份白名单）。
 *
 * 任务详情靠它判断「此刻是不是停在某个航点」——只有停在点上才谈得上停留倒计时。
 */
export const POINT_STAGES = [
  "patrol.point_arrived",
  "patrol.waiting",
  "patrol.photographing",
  "patrol.point_completed",
  "navigation.goal_arrived",
  "navigation.settling",
  "navigation.succeeded"
] as const;

export function isPointStage(stage?: string | null): boolean {
  return !!stage && (POINT_STAGES as readonly string[]).includes(stage);
}

/** 点阶段在事件流里可能出现的文本：客户端的中文 message + 原始阶段名 */
const POINT_STAGE_MESSAGES = new Set<string>([
  ...POINT_STAGES,
  ...POINT_STAGES.map(stage => STAGE_LABELS[stage]).filter(
    (label): label is string => !!label
  )
]);

/**
 * 任务事件流里的 `description` 是不是「停在航点上」。
 *
 * 进度事件的描述是**客户端给的 message**（「已到达航点」/「航点停留」…，与
 * `robotStageLabel` 同一份文案），老客户端 / 未知阶段则可能是原始阶段名，两者都认。
 *
 * 用途：事件流按时间倒序，当前这次停留的到达时刻就是这一串点阶段事件里**最早那条**
 * 的 `createdAt`（平台只在阶段 / 进度变化时写事件）。它比「前端第一次看到这个阶段」准：
 * 详情打开时狗可能已经站了十几秒。
 */
export function isPointStageMessage(text?: string | null): boolean {
  return !!text && POINT_STAGE_MESSAGES.has(text);
}

/**
 * 明确表示「不在航点停留阶段」的进度描述（行进 / 定位 / 返航 / 建图…）。
 *
 * 停留期间客户端 5s 定时摘要会写一条「已完成 N/M 个航点」——那不是阶段变化；
 * 只有这类**行进阶段**的描述才说明「上一次停留已经结束」，扫描到达事件时到此为止。
 * 暂停 / 恢复（「任务已暂停」/「起步恢复中（本机自动）」）不算离开航点：
 * 暂停期间还停在同一个点上，恢复后同一次停留继续。
 */
const LEFT_POINT_STAGE_MESSAGES = new Set<string>([
  ...Object.entries(STAGE_LABELS)
    .filter(([stage]) => !isPointStage(stage))
    .flatMap(([stage, label]) => [stage, label]),
  "返回起步点",
  "已返回起步点"
]);

export function isLeftPointStageMessage(text?: string | null): boolean {
  return !!text && LEFT_POINT_STAGE_MESSAGES.has(text);
}

/**
 * 一次航点停留要等多久（秒）：`max(停留时长, 录像时长)`。
 *
 * 与客户端 `hold_at_point` 同一口径的**下界**：板端单模型、一个点配了多个「AI 识别」
 * 动作时会按动作数把停留拉长（`node_hold_secs`），平台算不出来。所以倒计时走完只代表
 * 「配置的停留已满」，狗还要把 AI 识别 / 拍照 / 录像收尾，页面显示「作业收尾中」而不是
 * 「已离开」。
 */
export function pointHoldSeconds(point: RoutePoint): number {
  const dwell = Math.max(0, Number(point.dwell) || 0);
  return Math.max(dwell, pointRecordSeconds(point));
}

/** 与客户端 `actions::record` 同口径：老数据没 `recordSeconds` 时从 `param` 文本里抠秒数 */
function secondsFromParamText(param?: string | null): number | null {
  const text = String(param ?? "");
  const withUnit = text.match(/(\d+)\s*(?:s|S|秒)/);
  if (withUnit) return Number(withUnit[1]);
  const bare = text.match(/(\d+)\s*$/);
  return bare ? Number(bare[1]) : null;
}

/**
 * 这个**航点动作**要录多久（秒）：`recordSeconds` 优先，老数据从 `param` 读，夹到 3~300。
 *
 * 只算航点上的录像（航段录像不影响停留）；和客户端 `Waypoint::record_seconds` /
 * 平台保存校验 `domain::route_hold` 同一口径。
 */
export function pointRecordSeconds(point: Pick<RoutePoint, "actions">): number {
  return (point.actions ?? []).reduce((longest, action) => {
    const kind = String(action.type ?? "");
    if (!kind.includes("录像") && !kind.includes("摄像")) return longest;
    const explicit = Number(action.recordSeconds);
    const raw = Number.isFinite(explicit) && explicit > 0
      ? explicit
      : secondsFromParamText(action.param);
    if (!raw || raw <= 0) return longest;
    const seconds = Math.min(300, Math.max(3, Math.round(raw)));
    return Math.max(longest, seconds);
  }, 0);
}

export interface PointHoldConflict {
  index: number;
  name: string;
  dwell: number;
  record: number;
}

/** 停留时长 < 航点录像时长的航点：保存前拦截并告诉用户改哪个数字 */
export function pointHoldConflicts(data: RouteData): PointHoldConflict[] {
  const conflicts: PointHoldConflict[] = [];
  (data.points ?? []).forEach((point, index) => {
    const dwell = Math.max(0, Number(point.dwell) || 0);
    const record = pointRecordSeconds(point);
    if (record > dwell) {
      conflicts.push({ index, name: point.name || "", dwell, record });
    }
  });
  return conflicts;
}

export function pointHoldConflictMessage(conflicts: PointHoldConflict[]): string {
  const list = conflicts
    .map(item => `P${item.index + 1}「${item.name.trim() || "未命名"}」停留 ${item.dwell}s < 录像 ${item.record}s`)
    .join("；");
  return `航点停留时长小于航点录像时长：${list}。客户端实际停留按两者较长的算；请把停留时长调到 ≥ 录像时长，或把录像时长调小到 ≤ 停留时长`;
}

export function timeOnly(value?: string | null): string {
  if (!value) return "—";
  return value.length >= 16 ? value.slice(11, 16) : value;
}

export function dateTime(value?: string | null): string {
  return value || "—";
}

export function formatDuration(seconds: number): string {
  const minutes = Math.ceil(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ${String(minutes % 60).padStart(2, "0")}m`;
}

/** 累计里程展示：不足 1 km 用米（后端按 0.001 km 精度存），避免 6m 被 `toFixed(1) km` 抹成 0.0 */
export function formatOdometer(km: number): string {
  if (!Number.isFinite(km) || km <= 0) return "0 m";
  if (km < 1) return `${Math.round(km * 1000)} m`;
  return `${km.toFixed(2)} km`;
}

export function parseRouteData(raw?: string | null): RouteData {
  if (!raw) {
    return {
      schemaVersion: 3,
      coordFrame: "map",
      loop: "闭环",
      points: [],
      legs: [],
      returnLeg: null
    };
  }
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
    return {
      schemaVersion: 3,
      coordFrame: "map",
      loop: "闭环",
      points: [],
      legs: [],
      returnLeg: null
    };
  }
}

export function cloneRouteData(data: RouteData): RouteData {
  return JSON.parse(JSON.stringify(data)) as RouteData;
}

/**
 * 从 a 看向 b 的偏航角（度）：0° = 地图 +X，逆时针为正，归一化到 [0, 360)。
 *
 * 与本体一致（`heading` → `Pose::new(x, y, heading.to_radians())`），保留 1 位小数；
 * 服务端 `geo::bearing_degrees` 是同一份口径（下发前还会再算一次）。
 */
export function bearingDegrees(from: { x: number; y: number }, to: { x: number; y: number }): number {
  const deg = (Math.atan2(to.y - from.y, to.x - from.x) * 180) / Math.PI;
  return Math.round(((deg % 360) + 360) % 360 * 10) / 10;
}

/** 任意角度 → 航点偏航角口径（[0, 360)，1 位小数；四舍五入到 360 归 0） */
export function normalizeHeadingDegrees(value: number): number {
  const deg = ((value % 360) + 360) % 360;
  const rounded = Math.round(deg * 10) / 10;
  return rounded >= 360 ? 0 : rounded;
}

/** 航点是否「自动朝向」（缺省 / `manual` = 手动，历史路线行为不变） */
export function isAutoHeading(point: RoutePoint): boolean {
  return point.headingMode === "auto";
}

/**
 * 航点 `index` 在自动模式下应使用的偏航角（度）；算不出来（点重合 / 只有一个点）返回 `null`。
 *
 * 规则与 `business/server/src/domain/geo.rs::auto_heading` 完全一致：
 * - 有下一个航点 → 面向下一个航点（顺着航线往前走）；
 * - 闭环的最后一个点 → 面向首点（返航起点）；
 * - 开放路线（往返 / 单向）的最后一个点 → 没有「下一个」，保持进站方向（上一段）。
 */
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

/**
 * 这个航点实际生效的到点朝向（度）：自动按几何算，算不出来 / 手动用存下来的值。
 *
 * 画布箭头、执行时序、属性面板都走它，避免「刚拖完点、还没保存」时界面显示旧角度。
 */
export function headingOf(data: RouteData, index: number): number {
  const point = data.points[index];
  if (!point) return 0;
  if (isAutoHeading(point)) {
    return autoHeadingOf(data, index) ?? point.heading ?? 0;
  }
  return point.heading ?? 0;
}

/**
 * 把 `headingMode = auto` 的航点按几何重算写回 `heading`（保存前调用）。
 *
 * 服务端保存 / 顺序优化 / 下发时都会算一遍（`geo::apply_auto_headings`），这里是让
 * 前端草稿与落库值保持一致：保存后切到别的路线再回来，看到的还是同一组角度。
 */
export function resolveAutoHeadings(data: RouteData): void {
  data.points.forEach((point, index) => {
    if (!isAutoHeading(point)) return;
    const heading = autoHeadingOf(data, index);
    if (heading == null) return;
    if (point.heading !== heading) point.heading = heading;
  });
}

export interface RouteMetrics {
  pointCount: number;
  distanceM: number;
  durationS: number;
  actionCount: number;
  batteryPct: number;
}

export function computeRouteMetrics(data: RouteData, speed: number): RouteMetrics {
  // 航点已是地图坐标系下的米（见 utils/coords.ts），直接平面求和；
  // 旧口径的「像素 × 1.2」与地图分辨率无关，会让里程跟着画布缩放走。
  let meters = 0;
  for (let index = 0; index < data.points.length - 1; index += 1) {
    const current = data.points[index];
    const next = data.points[index + 1];
    meters += Math.hypot(next.x - current.x, next.y - current.y);
  }
  if (data.loop === "闭环" && data.points.length > 2) {
    const first = data.points[0];
    const last = data.points[data.points.length - 1];
    meters += Math.hypot(last.x - first.x, last.y - first.y);
  }
  const dwell = data.points.reduce((sum, point) => sum + Number(point.dwell || 0), 0);
  let actions = data.points.reduce(
    (sum, point) => sum + (point.actions?.length || 0),
    0
  );
  actions += data.legs.reduce((sum, leg) => sum + (leg.actions?.length || 0), 0);
  actions += data.returnLeg?.actions?.length || 0;
  const moveSeconds = meters / (speed > 0.1 ? speed : 1.2);
  return {
    pointCount: data.points.length,
    distanceM: Math.round(meters * 10) / 10,
    durationS: Math.ceil(moveSeconds + dwell + actions * 3),
    actionCount: actions,
    batteryPct: Math.min(100, Math.round((meters / 1000) * 8 + actions * 0.4))
  };
}

export function newRouteData(loop = "闭环"): RouteData {
  return {
    schemaVersion: 3,
    coordFrame: "map",
    loop,
    points: [],
    legs: [],
    returnLeg:
      loop === "闭环"
        ? { speed: 1.5, actions: [] }
        : null
  };
}

export function newPoint(index: number, x: number, y: number): RoutePoint {
  return {
    name: `新航点 ${index}`,
    x,
    y,
    // 默认停留 60 s：现场主用「到点作业」（AI 识别 / 拍照 / 录像 / 播报），
    // 5 s 常常不够看满一轮，跑完才发现每点都没识别出结果。
    dwell: 60,
    // 到点机身偏航角（度）：0° = 地图 +X；下发成本体路径点 orientation 的 yaw。
    // 默认「自动」= 到点后转向下一个航点，`heading` 里只是占位值，保存 / 下发时按
    // 几何重算（拖动航点、增删点都会跟着变）；要盯着某一侧设备看的点改成 `manual`。
    heading: 0,
    headingMode: "auto",
    // 异常策略：新航点默认「终止任务」= 现状行为（本体没到这个点就报异常）。
    // 要无人值守跑完，改成「跳过继续」或「重试 N 次」——策略由**平台**执行
    // （按断点重新下发），见 `utils/failPolicy.ts`。
    onFail: "终止任务",
    // 编排期跳过：默认 false（正常下发）。勾选后任务下发时剔除这个航点。
    skip: false,
    // 新航点**不带默认动作**（以前这里预置「可见光拍照」、`newLeg` 预置「录像采集」，
    // 结果每点一下地图就多拍一张照、每加一段就多录一段，现场既费带宽又费磁盘）。
    // 要采集由操作员在右侧「添加航点动作 / 添加行进任务」里自己加。
    actions: []
  };
}

export function newLeg(speed: number): RouteLeg {
  return {
    speed,
    // 同上：新航段默认静默通行（空动作），不预置录像
    actions: []
  };
}

/**
 * 在 `legs[legIndex]`（即 P(legIndex+1) → P(legIndex+2)）中间插入一个**途经航点**。
 *
 * 三条口径（编辑器入口见 `views/routes/index.vue::insertPointAt`）：
 *
 * - **原航段的段任务留在前半段**：动作挂在「起点航点」上，插进来的点只是让这一段变短。
 *   复制到两半会变成两段 AI 窗口 / 两份录像 / 播报重头再念一遍、数量核对各判一次
 *   （段级语义见 `business/docs/official-app-parity.md` §5.7）。
 * - **新段继承原段的速度**，不是路线默认速度 —— 否则 S3 配的 0.6 m/s 会被悄悄改回 1.2。
 * - 新点是**途经点**：`dwell = 0`（默认 60 s 会让本体在这里白停 + 转头）。
 *
 * 返回新航点下标；这条航段在 `points` 里不存在时返回 `null`（调用方负责回滚撤销快照）。
 */
export function insertPointInLeg(
  data: RouteData,
  legIndex: number,
  x: number,
  y: number,
  fallbackSpeed = 1.2
): number | null {
  if (!data.points[legIndex] || !data.points[legIndex + 1]) return null;
  const index = legIndex + 1;
  const point = newPoint(index + 1, x, y);
  point.dwell = 0;
  // 名字不能和已有的撞：`newPoint` 按「插入位置」取名，插在中间时会和后面那个点重名
  // （2026-12-04 现场 `RT-030` 三个点叫「新航点 2 / 新航点 3 / 新航点 3」）。
  // 告警 / 时间线现在会带 `P{n}`，但点名也保持唯一，现场才对得上。
  const names = new Set(data.points.map(item => item.name));
  if (names.has(point.name)) {
    let serial = data.points.length + 1;
    while (names.has(`新航点 ${serial}`)) serial += 1;
    point.name = `新航点 ${serial}`;
  }
  // 历史路线可能只存了前几段：先补齐到 [legIndex] 再插，否则 splice 会跳到末尾、
  // 「S3 的段任务」会错挂到别的段上
  while (data.legs.length <= legIndex) {
    data.legs.push(newLeg(Number(fallbackSpeed) || 1.2));
  }
  const speed = Number(data.legs[legIndex]?.speed ?? fallbackSpeed) || fallbackSpeed;
  data.points.splice(index, 0, point);
  data.legs.splice(index, 0, newLeg(speed));
  return index;
}

export function downloadCsv(filename: string, rows: Array<Array<unknown>>): void {
  const content = rows
    .map(row =>
      row
        .map(value => `"${String(value ?? "").replaceAll('"', '""')}"`)
        .join(",")
    )
    .join("\n");
  const blob = new Blob([`\uFEFF${content}`], { type: "text/csv;charset=utf-8" });
  const link = document.createElement("a");
  link.href = URL.createObjectURL(blob);
  link.download = filename;
  link.style.display = "none";
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(link.href);
}

export function initials(name?: string | null): string {
  if (!name) return "管";
  return name.slice(0, 1);
}

/**
 * 联网信号（0-100，板端 WiFi 的 `nmcli` SIGNAL / 4G 的 CSQ 折算）→ 优/良/中/差。
 *
 * 值来自**背包板子自己**：设备客户端读板端 `/api/network`（WiFi 优先，没连 WiFi
 * 退回 4G）后随心跳上报（本体 1315 里没有 rssi/csq 指标）。`<= 0` 表示没连网 /
 * 老客户端未上报，页面显示 `—`（不伪造）。
 */
export function signalMeta(signal?: number | null): { label: string; tone: string } {
  const value = signal ?? 0;
  if (value >= 80) return { label: "优", tone: "ok" };
  if (value >= 60) return { label: "良", tone: "info" };
  if (value >= 40) return { label: "中", tone: "warn" };
  return { label: "差", tone: "danger" };
}

/** 信号来源 → 页面短标签：wifi → WiFi，cellular → 4G */
export function signalSourceLabel(source?: string | null): string {
  if (source === "wifi") return "WiFi";
  if (source === "cellular") return "4G";
  return "";
}
