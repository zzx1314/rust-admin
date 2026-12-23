import { del, download, get, getBlob, post, put, upload } from "./http";
import type { BackpackCloudInfo, BackpackTask } from "./backpack";
import type { RequestOptions } from "./http";
import type {
  AccountOption,
  Alert,
  BackendMap,
  BodyPath,
  DashboardSummary,
  Device,
  DeviceCommandResult,
  LoginResponse,
  MapRaster,
  MapMarker,
  NotificationRecord,
  NotifyTestResult,
  NotifyWebhookStatus,
  Paged,
  MapRefs,
  MapVersion,
  Park,
  TeleopAxes,
  Route,
  RouteValidation,
  Setting,
  Task,
  TaskAlert,
  TaskAlertSummary,
  TaskVerifyResult,
  Shift,
  ShiftCopyResult,
  ShiftSlot,
  ShiftStats,
  Staff,
  StaffImportResult,
  TaskEvent,
  TaskPhoto,
  TaskRecording,
  UserInfo,
  WorkOrder,
  WorkOrderDetail,
  WorkOrderStats,
  Zone
} from "./types";

export const authApi = {
  login: (username: string, password: string) =>
    post<LoginResponse>("/auth/login", { username, password }),
  me: () => get<UserInfo>("/auth/me"),
  /**
   * 滑动续期：当前令牌仍有效时换一枚新的（`stores/auth.ts::renew` 在快到期时调）。
   *
   * 业务平台的 JWT 是绝对过期的（默认 24h），没有这一步的话操作员每天必被踢一次。
   */
  refresh: () => post<LoginResponse>("/auth/refresh")
};

/** 平台 AI 模型库（各设备上报的板端模型目录汇总）：路线编辑器只读它，不连狗 */
export interface AiSceneLibraryDevice {
  deviceCode: string;
  scenes: string[];
  updatedAt: string;
}
export interface AiSceneLibrary {
  /** 板端场景 JSON（`task` / `name` / `labels` / `conf` …），与板端 `/api/detect/tasks` 同形 */
  scenes: BackpackTask[];
  /** 每台上报过目录的设备及其可用场景（只做可用性排查，不参与编辑拦截） */
  devices: AiSceneLibraryDevice[];
  /** 云端推理配置（最新上报的板端目录里的 `cloud`：默认 / 可选模型清单 / 是否可用） */
  cloud?: BackpackCloudInfo | null;
}
export const aiApi = {
  scenes: () => get<AiSceneLibrary>("/ai/scenes")
};

/** AI 自定义标签 + 说明（平台共享记忆，跨操作员 / 跨电脑） */
export interface AiLabelMemoryItem {
  label: string;
  note: string;
  lastUsedAt?: string;
  updatedAt?: string;
}
export const aiLabelMemoryApi = {
  list: (options?: RequestOptions) =>
    get<AiLabelMemoryItem[]>("/ai-label-memory", undefined, options),
  touchLabel: (label: string, options?: RequestOptions) =>
    post<AiLabelMemoryItem[]>("/ai-label-memory/labels", { label }, options),
  saveNotes: (notes: Record<string, string>, options?: RequestOptions) =>
    post<AiLabelMemoryItem[]>("/ai-label-memory/notes", { notes }, options),
  deleteLabel: (label: string, options?: RequestOptions) =>
    del<AiLabelMemoryItem[]>(
      `/ai-label-memory/labels?label=${encodeURIComponent(label)}`,
      options
    )
};

export const parkApi = {
  list: (params?: object) => get<Park[]>("/parks", params),
  get: (id: number) => get<Park>(`/parks/${id}`),
  create: (data: object) => post<Park>("/parks", data),
  update: (id: number, data: object) => put<Park>(`/parks/${id}`, data),
  remove: (id: number) => del<boolean>(`/parks/${id}`)
};

export const mapApi = {
  list: (params?: object, options?: RequestOptions) =>
    get<MapVersion[]>("/map-versions", params, options),
  byPark: (parkId: number) => get<MapVersion[]>(`/parks/${parkId}/maps`),
  get: (id: string) => get<MapVersion>(`/map-versions/${encodeURIComponent(id)}`),
  raster: (id: string, options?: RequestOptions) =>
    get<MapRaster>(`/map-versions/${encodeURIComponent(id)}/raster`, undefined, options),
  /** 中台「标注」点位（只读透传，不落业务库） */
  markers: (id: string) =>
    get<MapMarker[]>(`/map-versions/${encodeURIComponent(id)}/markers`),
  refs: (id: string) =>
    get<MapRefs>(`/map-versions/${encodeURIComponent(id)}/refs`),
  publish: (id: string) =>
    post<MapVersion>(`/map-versions/${encodeURIComponent(id)}/publish`),
  // backend / import-backend：中台 `dog_map` 的读接口与导入接口。
  // 控制台（`views/parks`）已不再列「backend 地图库」——地图基线只从业务库已发布的
  // 设备地图里选；接口保留给脚本 / 排查用（导入仍要求中台「已发布」）。
  backendMaps: (params?: object) =>
    get<BackendMap[]>("/map-versions/backend", params),
  importBackend: (backendMapId: number, parkId?: number, bind = true) =>
    post<MapVersion>("/map-versions/import-backend", {
      backendMapId,
      parkId,
      bind
    })
};

export const zoneApi = {
  list: (params?: object) => get<Zone[]>("/zones", params),
  create: (data: object) => post<Zone>("/zones", data),
  update: (id: number, data: object) => put<Zone>(`/zones/${id}`, data),
  remove: (id: number) => del<boolean>(`/zones/${id}`)
};

export const deviceApi = {
  list: (params?: object, options?: RequestOptions) =>
    get<Device[]>("/devices", params, options),
  stats: (options?: RequestOptions) =>
    get<{
      total: number;
      online: number;
      unbound: number;
      counts: Record<string, number>;
    }>("/devices/stats", undefined, options),
  get: (id: number) => get<Device>(`/devices/${id}`),
  /**
   * 本体自己规划的路径（`1405` 局部 / `1407` 全局）+ 执行期位姿。
   *
   * `taskCode` 必须传当前任务：后端按任务号认领，对不上就返回空
   * （避免把上一轮巡检的路径画在新任务的地图上）。
   */
  bodyPath: (id: number, taskCode?: string, options?: RequestOptions) =>
    get<BodyPath>(`/devices/${id}/path`, taskCode ? { taskCode } : undefined, options),
  create: (data: object) => post<Device>("/devices", data),
  update: (id: number, data: object) => put<Device>(`/devices/${id}`, data),
  remove: (id: number) => del<boolean>(`/devices/${id}`),
  /** 手动把设备绑定到园区（可同时指定区域） */
  bind: (id: number, parkId: number, zoneId?: number | null) =>
    post<Device>(`/devices/${id}/bind`, { parkId, zoneId }),
  /** 解除园区绑定，设备回到「待绑定」 */
  unbind: (id: number) => del<Device>(`/devices/${id}/bind`),
  refresh: () => post<number>("/devices/refresh"),
  command: (id: number, command: string) =>
    post<{
      deviceId: string;
      command: string;
      dispatchedAt: string;
      wsDelivered: boolean;
      teleopHolder: string | null;
    }>(`/devices/${id}/command`, { command }),

  /**
   * 重新定位（载图 + 定位，4030）。
   *
   * 不传位姿 = 用上次位姿文件做完整重定位（设备没被搬动时的常规恢复）；
   * 传 `x/y/heading`（度）= 以该位姿为初值，设备被搬动后用它纠偏。
   * 不传 `mapId` 时依次回退：设备上报的当前地图 → 园区地图基线。
   */
  locate: (
    id: number,
    payload: { mapId?: string | null; x?: number; y?: number; heading?: number } = {}
  ) =>
    post<{
      deviceId: string;
      command: string;
      dispatchedAt: string;
      wsDelivered: boolean;
    }>(`/devices/${id}/locate`, payload),

  // ── 远程接管 ────────────────────────────────────────────
  /** 必须接管后才能下发摇杆与动作；`force` 用于遥控器断电但本体仍报 ctrl_source=3 */
  takeOver: (id: number, force = false) =>
    post<{
      deviceId: string;
      holder: string;
      expiresInSec: number;
      wsDelivered: boolean;
      forced: boolean;
      ctrlSource: number;
      /** 强制接管时本体正在移动 → 平台已先补发急停（锁定，摇杆前需解除） */
      stoppedFirst: boolean;
      /** 1204 的真实结果；`null` = 设备没回报（老客户端 / 超时） */
      bodyControl: {
        ok: boolean;
        message: string;
        owner?: number | null;
        status?: number | null;
      } | null;
      bodyControlError: string | null;
    }>(`/devices/${id}/teleop/take`, { force }),
  release: (id: number) =>
    post<{ deviceId: string; released: boolean; wsDelivered: boolean }>(
      `/devices/${id}/teleop/release`
    ),
  /** 保活，刷新接管超时 */
  ping: (id: number, options?: RequestOptions) =>
    post<{ deviceId: string; expiresInSec: number }>(
      `/devices/${id}/teleop/ping`,
      undefined,
      options
    ),
  teleop: (id: number, axes: TeleopAxes) =>
    post<{ deviceId: string; stopped: boolean; wsDelivered: boolean }>(
      `/devices/${id}/teleop`,
      axes
    ),
  /** 设备事件流（最近 30 条）：客户端门禁拒绝只在这里能看到 */
  events: (id: number) => get<TaskEvent[]>(`/devices/${id}/events`),
  action: (id: number, action: string) =>
    post<{
      deviceId: string;
      action: string;
      label: string;
      wsDelivered: boolean;
      /** 急停 / 解除急停：服务端会把 1315 `estop.software` 回读结果校验一遍 */
      verify?: { field: string; expect: boolean; timeoutSec: number };
    }>(`/devices/${id}/action`, { action }),

};

export const taskApi = {
  list: (params?: object, options?: RequestOptions) => get<Task[]>("/tasks", params, options),
  stats: (options?: RequestOptions) =>
    get<{ total: number; counts: Record<string, number>; doneRate: number }>(
      "/tasks/stats",
      undefined,
      options
    ),
  /**
   * 单条任务。比列表多一个 `routeSnapshot`（下发时冻结的路线坐标，迁移 048）：
   * 列表不分页、带不动这条数据，监控 / 详情弹窗打开时单独取一次。
   */
  get: (id: number, options?: RequestOptions) =>
    get<Task>(`/tasks/${id}`, undefined, options),
  events: (id: number, options?: RequestOptions) =>
    get<TaskEvent[]>(`/tasks/${id}/events`, undefined, options),
  /** 计划页告警汇总（按计划聚合，一次拉全） */
  alertSummary: (options?: RequestOptions) =>
    get<TaskAlertSummary[]>("/tasks/alert-summary", undefined, options),
  /** 计划关联的告警（带来源工单） */
  alerts: (id: number, options?: RequestOptions) =>
    get<TaskAlert[]>(`/tasks/${id}/alerts`, undefined, options),
  /**
   * 计划「验收」：检查关联告警工单是否都已处理，已处理完的自动标记「已完成」。
   */
  verifyAlerts: (id: number) =>
    post<TaskVerifyResult>(`/tasks/${id}/verify`),
  create: (data: object) => post<Task>("/tasks", data),
  update: (id: number, data: object) => put<Task>(`/tasks/${id}`, data),
  remove: (id: number) => del<boolean>(`/tasks/${id}`),
  updateStatus: (id: number, taskStatus: string, progress?: number) =>
    put<Task>(`/tasks/${id}/status`, { taskStatus, progress }),
  /**
   * 真正下发任务（含航点 / 地图）；设备离线时接口直接报错。
   *
   * `resume: true` = 断点续跑：服务端用 `tasks.resumeIndex`（中断时记下的航点）拼
   * `startIndex` 下发，客户端只把断点之后的航点写进本体路径（之前的点不再执行）。
   * 不带参数 = 从起点重跑（同时清掉断点）。
   */
  dispatch: (
    id: number,
    options?: { resume?: boolean; startIndex?: number }
  ) => post<Task>(`/tasks/${id}/dispatch`, options ?? {}),
  /**
   * 发布计划：之后才会到点自动执行（草稿不参与自动调度）。
   * 服务端会先校验时间窗 / 路线坐标，跑不起来的计划发布时就会报错。
   */
  publish: (id: number) => post<Task>(`/tasks/${id}/publish`),
  /** 撤回成草稿：停止自动下发（执行中 / 已暂停的要先暂停并取消） */
  unpublish: (id: number) => post<Task>(`/tasks/${id}/unpublish`),
  /**
   * 「呼叫」（人工喊话）：设备客户端转板端 `/api/speak/call`，狗用聆思 TTS 喊出来。
   *
   * `text` 只认中文汉字 + 中文标点 + 数字（板端固件限制，中文 ≤30 字）；
   * `loopSeconds > 0` 时循环播这么久，要停就调 `callStop`。
   * 设备客户端不在线时接口直接报错（不会留下一条假的「已下发」）。
   */
  call: (id: number, text: string, loopSeconds = 0) =>
    post<DeviceCommandResult>(`/tasks/${id}/call`, {
      text,
      loop: loopSeconds > 0,
      seconds: loopSeconds
    }),
  /** 停止呼叫（循环播报收尾；板端单通道，航点循环播报也会一起停） */
  callStop: (id: number) => post<DeviceCommandResult>(`/tasks/${id}/call/stop`)
};

/** 巡检录像：任务详情里回看「录像采集」（航点 / 航段） */
export const recordingApi = {
  list: (taskId: number, options?: RequestOptions) =>
    get<TaskRecording[]>(`/tasks/${taskId}/recordings`, undefined, options),
  /**
   * 换一个**只对这一条**有效、10 分钟过期的播放令牌。
   *
   * `<video src>` 带不上 `Authorization`，所以播放地址是
   * `${apiBaseUrl()}/recordings/${id}/file?pt=<token>`，让浏览器自己按 Range 拉流——
   * 不再把 37~64MB 先整段取成 Blob（弱网下几分钟、还会撞 120s 超时）。
   */
  play: (id: number) => get<{ token: string; expiresAt: number }>(`/recordings/${id}/play`),
  remove: (id: number) => del<boolean>(`/recordings/${id}`)
};

/** 航点照片：任务详情里看「可见光拍照」拍到的图 */
export const photoApi = {
  list: (taskId: number, options?: RequestOptions) =>
    get<TaskPhoto[]>(`/tasks/${taskId}/photos`, undefined, options),
  /**
   * 取照片字节（带 Bearer，所以不能直接给 `<img src>` 用）。
   * 调用方拿到 Blob 后 `URL.createObjectURL` 显示 / 下载，用完记得 revoke。
   */
  blob: (id: number) => getBlob(`/photos/${id}/file`),
  remove: (id: number) => del<boolean>(`/photos/${id}`)
};

export const routeApi = {
  list: (params?: object) => get<Route[]>("/routes", params),
  get: (id: number) => get<Route>(`/routes/${id}`),
  create: (data: object) => post<Route>("/routes", data),
  update: (id: number, data: object) => put<Route>(`/routes/${id}`, data),
  remove: (id: number) => del<boolean>(`/routes/${id}`),
  validate: (id: number) => post<RouteValidation>(`/routes/${id}/validate`),
  publish: (id: number) => post<Route>(`/routes/${id}/publish`),
  optimize: (id: number) => post<Route>(`/routes/${id}/optimize`)
};

export const alertApi = {
  /**
   * 告警列表：**服务端分页**（`page` / `pageSize`，`pageSize` 上限 200）。
   * 告警表只增不减，不要再无条件全量拉取 —— 铃铛只取前几条，告警中心分页翻。
   */
  list: (params?: object) => get<Paged<Alert>>("/alerts", params),
  stats: (options?: RequestOptions) =>
    get<{ total: number; counts: Record<string, number>; pending: number }>(
      "/alerts/stats",
      undefined,
      options
    ),
  get: (id: number) => get<Alert>(`/alerts/${id}`),
  create: (data: object) => post<Alert>("/alerts", data),
  update: (id: number, data: object) => put<Alert>(`/alerts/${id}`, data),
  remove: (id: number) => del<boolean>(`/alerts/${id}`),
  handle: (id: number) => post<Alert>(`/alerts/${id}/handle`),
  handleAll: () => post<number>("/alerts/handle-all"),
  /** 告警证据图原图（平台留档）：带 Bearer 取 Blob 后挂 `<img>` */
  evidenceBlob: (id: number) => getBlob(`/alerts/evidence/${id}/file`, { silent: true })
};

export const settingApi = {
  list: () => get<Setting[]>("/settings"),
  save: (items: Array<{ settingKey: string; settingValue: string | null }>) =>
    put<Setting[]>("/settings", items)
};

export const notifyApi = {
  /** 推送记录：现场排查「告警到底推没推出去」 */
  records: (params?: object) => get<NotificationRecord[]>("/notifications", params),
  /** 同步发一条测试消息，返回企业微信的 errcode/errmsg 原文 */
  test: () => post<NotifyTestResult>("/notifications/test"),
  /** 当前 webhook 状态（来源 + 掩码地址）；`reveal` = 管理员取一次原文 */
  webhook: (reveal = false) =>
    get<NotifyWebhookStatus>("/notifications/webhook", reveal ? { reveal: true } : undefined),
  /** 保存 webhook 地址（立即生效，不用重启服务）；传空串 = 清除并回退环境变量 */
  saveWebhook: (webhook: string) =>
    put<NotifyWebhookStatus>("/notifications/webhook", { webhook })
};

export const dashboardApi = {
  summary: (options?: RequestOptions) =>
    get<DashboardSummary>("/dashboard/summary", undefined, options)
};

/** 责任人库：排班与工单共用的处理人 */
/** 责任人「关联平台账号」下拉（只读账号元数据） */
export const accountApi = {
  list: () => get<AccountOption[]>("/accounts")
};

export const staffApi = {
  list: (params?: object) => get<Staff[]>("/staff", params),
  create: (data: object) => post<Staff>("/staff", data),
  update: (id: number, data: object) => put<Staff>(`/staff/${id}`, data),
  remove: (id: number) => del<boolean>(`/staff/${id}`),
  /** 下载 Excel 导入模板（.xlsx，含「填写说明」页） */
  downloadTemplate: () => download("/staff/import-template", "责任人导入模板.xlsx"),
  /** 上传填好的模板：逐行处理，返回新增 / 跳过 / 失败明细 */
  importExcel: (file: File) => {
    const form = new FormData();
    form.append("file", file);
    return upload<StaffImportResult>("/staff/import", form, 60000);
  }
};

/** 排班（计划层）：日期 + 班次 + 责任人 + 关联巡检计划 */
export const shiftApi = {
  list: (params?: object) => get<Shift[]>("/shifts", params),
  stats: (params?: object) => get<ShiftStats>("/shifts/stats", params),
  get: (id: number) => get<Shift>(`/shifts/${id}`),
  create: (data: object) => post<Shift>("/shifts", data),
  update: (id: number, data: object) => put<Shift>(`/shifts/${id}`, data),
  remove: (id: number) => del<boolean>(`/shifts/${id}`),
  /** 单条复制：周视图把卡片拖到目标日期 / 班次（other 天不用再填表单） */
  duplicate: (id: number, data: { shiftDate: string; slot?: string }) =>
    post<Shift>(`/shifts/${id}/duplicate`, data),
  /** 整段复制（上一周 / 上个月 → 目标区间） */
  copy: (data: object) => post<ShiftCopyResult>("/shifts/copy", data)
};

/** 班次设置：早 / 中 / 夜可改，也可自定义更多班次（名称 + 时段 + 顺序 + 停用） */
export const shiftSlotApi = {
  list: () => get<ShiftSlot[]>("/shift-slots"),
  create: (data: object) => post<ShiftSlot>("/shift-slots", data),
  update: (id: number, data: object) => put<ShiftSlot>(`/shift-slots/${id}`, data),
  remove: (id: number) => del<boolean>(`/shift-slots/${id}`)
};

/** 工单（执行层）：派发 → 接单 → 处理 → 待验收 → 关闭 */
export const workOrderApi = {
  /**
   * 工单列表：**服务端分页**（`page` / `pageSize`，`pageSize` 上限 200）。
   * 工单表随告警自动派单一路只增不减，不要再无条件全量拉取 —— 列表页分页翻、
   * 看板每列只拉最近一页，列头数字 / 顶部统计走 `stats()`。
   */
  list: (params?: object) => get<Paged<WorkOrder>>("/workorders", params),
  stats: (params?: object, options?: RequestOptions) =>
    get<WorkOrderStats>("/workorders/stats", params, options),
  get: (id: number) => get<WorkOrderDetail>(`/workorders/${id}`),
  create: (data: object) => post<WorkOrderDetail>("/workorders", data),
  update: (id: number, data: object) => put<WorkOrderDetail>(`/workorders/${id}`, data),
  updateStatus: (id: number, data: { status: string; note?: string; actor?: string; progress?: number }) =>
    put<WorkOrderDetail>(`/workorders/${id}/status`, data),
  addLog: (id: number, content: string, actor?: string) =>
    post<WorkOrderDetail>(`/workorders/${id}/logs`, { content, actor }),
  remove: (id: number) => del<boolean>(`/workorders/${id}`)
};
