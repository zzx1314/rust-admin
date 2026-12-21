import { del, get, post, put } from "./http";
import type { RequestOptions } from "./http";
import type {
  AiSceneLibrary,
  Alert,
  DashboardSummary,
  Device,
  DeviceCommandResult,
  LoginResponse,
  MapRaster,
  MapVersion,
  Paged,
  Park,
  Route,
  RouteValidation,
  Staff,
  Task,
  TaskEvent,
  TeleopAxes,
  TeleopTakeResult,
  UserInfo,
  WorkOrderDetail,
  WorkOrderStats,
  Zone
} from "./types";

export const authApi = {
  login: (username: string, password: string) =>
    post<LoginResponse>("/auth/login", { username, password }),
  me: () => get<UserInfo>("/auth/me"),
  refresh: () => post<LoginResponse>("/auth/refresh")
};

export const parkApi = {
  list: (params?: object) => get<Park[]>("/parks", params),
  get: (id: number) => get<Park>(`/parks/${id}`),
  create: (data: object) => post<Park>("/parks", data),
  update: (id: number, data: object) => put<Park>(`/parks/${id}`, data),
  remove: (id: number) => del<boolean>(`/parks/${id}`)
};

export const zoneApi = {
  list: (params?: object) => get<Zone[]>("/zones", params),
  get: (id: number) => get<Zone>(`/zones/${id}`),
  create: (data: object) => post<Zone>("/zones", data),
  update: (id: number, data: object) => put<Zone>(`/zones/${id}`, data),
  remove: (id: number) => del<boolean>(`/zones/${id}`)
};

export const mapApi = {
  list: (params?: object, options?: RequestOptions) =>
    get<MapVersion[]>("/map-versions", params, options),
  byPark: (parkId: number) => get<MapVersion[]>(`/parks/${parkId}/maps`),
  raster: (id: string, options?: RequestOptions) =>
    get<MapRaster>(`/map-versions/${encodeURIComponent(id)}/raster`, undefined, options)
};

export const deviceApi = {
  list: (params?: object, options?: RequestOptions) =>
    get<Device[]>("/devices", params, options),
  stats: (options?: RequestOptions) =>
    get<{ total: number; online: number; unbound: number; counts: Record<string, number> }>(
      "/devices/stats",
      undefined,
      options
    ),
  get: (id: number, options?: RequestOptions) =>
    get<Device>(`/devices/${id}`, undefined, options),
  create: (data: object) => post<Device>("/devices", data),
  update: (id: number, data: object) => put<Device>(`/devices/${id}`, data),
  remove: (id: number) => del<boolean>(`/devices/${id}`),
  bind: (id: number, parkId: number, zoneId?: number | null) =>
    post<Device>(`/devices/${id}/bind`, { parkId, zoneId }),
  unbind: (id: number) => del<Device>(`/devices/${id}/bind`),
  refresh: () => post<number>("/devices/refresh"),
  command: (id: number, command: string) =>
    post<DeviceCommandResult>(`/devices/${id}/command`, { command }),
  locate: (
    id: number,
    payload: { mapId?: string | null; x?: number; y?: number; heading?: number } = {}
  ) =>
    post<{ deviceId: string; command: string; dispatchedAt: string; wsDelivered: boolean }>(
      `/devices/${id}/locate`,
      payload
    ),
  events: (id: number) => get<TaskEvent[]>(`/devices/${id}/events`),
  action: (id: number, action: string) =>
    post<{
      deviceId: string;
      action: string;
      label: string;
      wsDelivered: boolean;
      verify?: { field: string; expect: boolean; timeoutSec: number };
    }>(`/devices/${id}/action`, { action }),
  /** 必须接管后才能下发摇杆与动作；`force` 用于遥控器断电但本体仍报 ctrl_source=3 */
  takeOver: (id: number, force = false) =>
    post<TeleopTakeResult>(`/devices/${id}/teleop/take`, { force }),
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
  teleop: (id: number, axes: TeleopAxes, options?: RequestOptions) =>
    post<{ deviceId: string; stopped: boolean; wsDelivered: boolean }>(
      `/devices/${id}/teleop`,
      axes as unknown as object,
      options
    )
};

export const taskApi = {
  list: (params?: object, options?: RequestOptions) =>
    get<Task[]>("/tasks", params, options),
  stats: (options?: RequestOptions) =>
    get<{ total: number; counts: Record<string, number>; doneRate: number }>(
      "/tasks/stats",
      undefined,
      options
    ),
  get: (id: number, options?: RequestOptions) => get<Task>(`/tasks/${id}`, undefined, options),
  events: (id: number, options?: RequestOptions) =>
    get<TaskEvent[]>(`/tasks/${id}/events`, undefined, options),
  create: (data: object) => post<Task>("/tasks", data),
  update: (id: number, data: object) => put<Task>(`/tasks/${id}`, data),
  remove: (id: number) => del<boolean>(`/tasks/${id}`),
  updateStatus: (id: number, taskStatus: string, progress?: number) =>
    put<Task>(`/tasks/${id}/status`, { taskStatus, progress }),
  dispatch: (id: number, options?: { resume?: boolean; startIndex?: number }) =>
    post<Task>(`/tasks/${id}/dispatch`, options ?? {}),
  publish: (id: number) => post<Task>(`/tasks/${id}/publish`),
  unpublish: (id: number) => post<Task>(`/tasks/${id}/unpublish`)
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
  list: (params?: object) => get<Paged<Alert>>("/alerts", params),
  stats: (options?: RequestOptions) =>
    get<{ total: number; counts: Record<string, number>; pending: number }>(
      "/alerts/stats",
      undefined,
      options
    ),
  get: (id: number) => get<Alert>(`/alerts/${id}`),
  update: (id: number, data: object) => put<Alert>(`/alerts/${id}`, data),
  handle: (id: number) => post<Alert>(`/alerts/${id}/handle`),
  handleAll: () => post<number>("/alerts/handle-all")
};

export const staffApi = {
  list: (params?: object) => get<Staff[]>("/staff", params)
};

export const workOrderApi = {
  list: (params?: object) => get<Paged<WorkOrderDetail>>("/workorders", params),
  stats: (params?: object, options?: RequestOptions) =>
    get<WorkOrderStats>("/workorders/stats", params, options),
  get: (id: number) => get<WorkOrderDetail>(`/workorders/${id}`),
  create: (data: object) => post<WorkOrderDetail>("/workorders", data),
  updateStatus: (id: number, data: { status: string; note?: string; actor?: string }) =>
    put<WorkOrderDetail>(`/workorders/${id}/status`, data)
};

export const dashboardApi = {
  summary: (options?: RequestOptions) =>
    get<DashboardSummary>("/dashboard/summary", undefined, options)
};

export const aiApi = {
  /** 平台 AI 模型库（场景 + 类别 + 云端模型清单），配「AI 识别」动作时按需读取 */
  scenes: () => get<AiSceneLibrary>("/ai/scenes")
};
