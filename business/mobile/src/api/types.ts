/**
 * 与 `business/web/src/api/types.ts` 同源的移动端子集（字段名 / 语义保持一致）。
 */

export interface UserInfo {
  id: number;
  username: string;
  displayName: string | null;
  role: string;
  zentaiUserId: number | null;
  zentaiUsername: string | null;
  isAdmin: boolean;
}

export interface LoginResponse {
  token: string;
  user: UserInfo;
}

export interface Park {
  id: number;
  parkCode: string;
  parkName: string;
  parkDescription: string | null;
  parkAddress: string | null;
  area: number;
  ownerName: string | null;
  parkType: string | null;
  status: string;
  color: string;
  mapVersionId: string | null;
  mapVersionIds: string[];
  mapStatus: string;
  createdAt: string;
  updatedAt: string;
  zoneCount: number;
  deviceCount: number;
  taskCount: number;
  doneCount: number;
}

export interface Zone {
  id: number;
  parkId: number;
  parkName: string | null;
  zoneName: string;
  zoneType: string | null;
  frequency: string | null;
  status: string;
  deviceCount: number;
  createdAt: string;
  updatedAt: string;
}

export interface Device {
  id: number;
  deviceId: string;
  model: string | null;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  status: string;
  battery: number;
  signal: number;
  signalSource: "wifi" | "cellular" | null;
  temperature: number;
  runtimeMinutes: number;
  odometer: number;
  position: string | null;
  currentTaskName: string | null;
  lastHeartbeat: string | null;
  firmware: string | null;
  deviceIp: string | null;
  teleopHolder: string | null;
  teleopAt: string | null;
  bodyOnline: boolean;
  runMode: "robot" | "sim" | null;
  charging: boolean;
  robotMode: string | null;
  locStatus: number;
  activeMapId: string | null;
  /** 设备管理里人工选定的园区地图；为空 = 跟随园区默认地图基线 */
  mapVersionId: string | null;
  ctrlSource: number;
  ctrlOwner: number | null;
  ctrlPreempt: boolean;
  teleopForce: boolean;
  motionStatus: string | null;
  estopSoftware: boolean | null;
  sdkNodeAvailable: boolean | null;
  createdAt: string;
  updatedAt: string;
}

export interface DeviceCommandResult {
  deviceId: string;
  command: string;
  dispatchedAt: string;
  wsDelivered: boolean;
  teleopHolder?: string | null;
  forced?: boolean;
}

/** 遥控摇杆三轴，取值 -1 ~ 1 */
export interface TeleopAxes {
  forward: number;
  strafe: number;
  turn: number;
  speed?: number;
}

export interface TeleopTakeResult {
  deviceId: string;
  holder: string;
  expiresInSec: number;
  wsDelivered: boolean;
  forced: boolean;
  ctrlSource: number;
  stoppedFirst: boolean;
  bodyControl: {
    ok: boolean;
    message: string;
    owner?: number | null;
    status?: number | null;
  } | null;
  bodyControlError: string | null;
}

export interface Alert {
  id: number;
  alertCode: string;
  level: string;
  content: string;
  deviceId: number | null;
  deviceCode: string | null;
  parkId: number | null;
  parkName: string | null;
  status: string;
  occurredAt: string;
  handledAt: string | null;
  createdAt: string;
  staffId: number | null;
  assignee: string | null;
  workOrderId: number | null;
  workOrderCode: string | null;
  assigneeNote: string | null;
}

export interface Paged<T> {
  items: T[];
  total: number;
  page: number;
  pageSize: number;
}

export interface TaskEvent {
  id: number;
  eventType: string;
  title: string;
  description: string | null;
  actor: string | null;
  deviceCode: string | null;
  taskCode: string | null;
  createdAt: string;
}

export interface Task {
  id: number;
  taskCode: string;
  taskName: string;
  taskType: string | null;
  executeMode: string | null;
  endTask: string | null;
  level: string | null;
  deviceId: number | null;
  deviceCode: string | null;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  routeId: number | null;
  routeCode: string | null;
  routeName: string | null;
  planStart: string | null;
  planEnd: string | null;
  scheduleDays: string | null;
  lastDispatchedOn: string | null;
  publishStatus: string;
  publishedAt: string | null;
  taskStatus: string;
  progress: number;
  lastWaypointIndex?: number | null;
  resumeIndex?: number | null;
  dispatchPolicy: string | null;
  description: string | null;
  failStreak: number;
  failStreakStartedAt: string | null;
  autoRetryCount: number;
  autoRetryAt: string | null;
  skippedWaypoints: number;
  skippedWaypointIndexes: number[];
  locateRetries?: number;
  locateRetryCount?: number;
  routeSnapshot?: RouteSnapshot | null;
  routeSnapshotVersion?: number;
  createdAt: string;
  updatedAt: string;
}

export interface RoutePointAction {
  type: string;
  param?: string;
  trigger?: string;
  threshold?: string;
  retry?: number;
  scene?: string;
  labels?: string[];
  checkType?: "exist" | "count";
  expectCount?: number | null;
  /** 存在性任务的告警条件：`present` 检出告警 / `missing` 未检出告警 */
  alertOn?: "present" | "missing";
  /** 未触发告警时也通知企业微信（不落告警、不建工单） */
  notifyWhenOk?: boolean;
  /** @deprecated 老字段，等价于 `alertOn: "missing"` */
  alertWhenMissing?: boolean;
  /** @deprecated 老字段，等价于 `notifyWhenOk`（仅数量任务） */
  notifyWhenCountOk?: boolean;
  speakText?: string;
  speakSeconds?: number;
  photoCamera?: string;
  photoFrames?: number;
  thermalThreshold?: number;
  thermalRegion?: number | null;
  recordSeconds?: number;
  recordSegmentSeconds?: number;
  recordCameras?: string[];
  lightFill?: boolean;
  lightLed?: boolean;
  aiEngine?: "local" | "cloud" | "hybrid";
  aiCloudModel?: string;
  /** AI 识别（云端 / 混合）：自定义标签说明 {标签: 补充说明} */
  aiLabelNotes?: Record<string, string>;
  aiCameras?: string[];
  aiCamera?: string;
  /** 航段 AI 识别近距离判定方位（bottom / top / left / right，默认 bottom） */
  aiLegNearZone?: "bottom" | "top" | "left" | "right";
  /** 航段 AI 识别近距离范围（占画面该轴比例，默认 1/3，5%~95%） */
  aiLegNearFraction?: number;
  /** 航段 AI 识别目标占比过滤开关（默认关；开启后只保留占比在 [min, max] 内的目标） */
  aiLegBoxRatioEnabled?: boolean;
  /** 航段 AI 识别目标占比过滤下限（占整帧面积比例，默认 0.02，0~0.95） */
  aiLegMinBoxRatio?: number;
  /** 航段 AI 识别目标占比过滤上限（占整帧面积比例，默认 1，5%~100%） */
  aiLegMaxBoxRatio?: number;
  aiLegAlertInterval?: number;
  [key: string]: unknown;
}

export interface AiSceneLabel {
  id?: number;
  /** 模型类别名（英文，传给后端） */
  name: string;
  /** 中文展示名 */
  zh?: string;
  color?: string | null;
  ignored?: boolean;
}

export interface AiScene {
  task: string;
  name?: string;
  desc?: string;
  labels?: AiSceneLabel[];
  conf?: number;
  [key: string]: unknown;
}

export interface AiCloudInfo {
  provider?: string;
  engine?: string;
  model?: string;
  models?: string[];
  label?: string;
  available?: boolean;
  error?: string;
  hybrid_high_conf?: number;
}

export interface AiSceneLibrary {
  scenes: AiScene[];
  devices?: { deviceCode: string; scenes: string[]; updatedAt?: string }[];
  cloud?: AiCloudInfo | null;
}

export interface RoutePoint {
  name: string;
  x: number;
  y: number;
  dwell: number;
  heading: number;
  headingMode?: "auto" | "manual";
  onFail?: string;
  /** 是否跳过这个航点（true = 下发时剔除，不下发） */
  skip?: boolean;
  actions: RoutePointAction[];
}

export interface RouteLeg {
  speed: number;
  actions: RoutePointAction[];
}

export interface RouteData {
  schemaVersion: number;
  coordFrame?: "map";
  loop: string;
  points: RoutePoint[];
  legs: RouteLeg[];
  returnLeg: RouteLeg | null;
}

export interface RouteSnapshot {
  routeId?: number | null;
  routeCode?: string | null;
  routeName?: string | null;
  mapVersionId?: string | null;
  routeData?: unknown;
  frozenAt?: string;
}

export interface Route {
  id: number;
  routeCode: string;
  routeName: string;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  status: string;
  version: string;
  loopMode: string;
  defaultSpeed: number;
  routeDescription: string | null;
  routeData: string | null;
  pointCount: number;
  distanceM: number;
  durationS: number;
  batteryPct: number;
  publishedAt: string | null;
  mapVersionId: string | null;
  mapStatus: string | null;
  createdAt: string;
  updatedAt: string;
  usedTaskCount: number;
}

export interface RouteValidationItem {
  ok: boolean;
  title: string;
  description: string;
}

export interface RouteValidation {
  routeId: number;
  routeCode: string;
  routeName: string;
  passed: number;
  total: number;
  metrics: {
    pointCount: number;
    distanceM: number;
    durationS: number;
    actionCount: number;
    batteryPct: number;
    dwellS: number;
  };
  items: RouteValidationItem[];
}

export interface MapVersion {
  id: string;
  parkId: number | null;
  parkName: string | null;
  deviceCode: string | null;
  mapName: string;
  version: string;
  frameId: string | null;
  crs: string | null;
  origin: string | null;
  resolution: string | null;
  floors: string | null;
  status: string;
  mapWidth: number | null;
  mapHeight: number | null;
  filePath: string | null;
  ownerUsername: string | null;
  routeCount: number;
  taskCount: number;
}

export interface MapRaster {
  mapId: string;
  image: string;
  resolution: string | null;
  origin: string | null;
  width: number;
  height: number;
}

export interface DashboardSummary {
  kpis: {
    onlineDevices: { value: number; total: number; foot: string };
    todayTasks: { value: number; completed: number; rate: number; foot: string };
    parks: { value: number; zones: number; area: number; foot: string };
    pendingAlerts: { value: number; total: number; foot: string };
  };
  deviceStatus: Array<{ name: string; value: number; color: string }>;
  alerts: Alert[];
  trend: { days: string[]; plan: number[]; done: number[] };
  timeline: TaskEvent[];
  parks: Park[];
  mapDevices: Device[];
  totals: { devices: number; zones: number; tasks: number; alerts: number };
}

export interface Staff {
  id: number;
  staffCode: string;
  name: string;
  role: string | null;
  team: string | null;
  phone: string | null;
  color: string;
  status: string;
}

export interface WorkOrderDetail {
  id: number;
  orderCode: string;
  title: string;
  status: string;
  [key: string]: unknown;
}

export interface WorkOrderStats {
  total: number;
  counts: Record<string, number>;
}
