import { http } from "@/utils/http";

type Result = { code: number; msg: string; data?: any };
type ResultPage = {
  code: number;
  msg: string;
  data?: { records: Array<any>; total: number };
};

export type DogDeviceUser = {
  id: number;
  username: string;
  realName?: string | null;
};

export type DogDevice = {
  id: number;
  deviceId: string;
  deviceName?: string | null;
  model?: string | null;
  status: string;
  firmware?: string | null;
  deviceIp?: string | null;
  parkCode?: string | null;
  parkName?: string | null;
  remarks?: string | null;
  userId?: number | null;
  users: DogDeviceUser[];
  userIds: number[];
  createTime: string;
  updateTime?: string | null;
};

const dogDeviceUrls = {
  page: "/api/dogDevice/getPage",
  getAll: "/api/dogDevice/getAll",
  users: "/api/dogDevice/users",
  assign: "/api/dogDevice/assignUsers",
  unassign: "/api/dogDevice/unassignUsers",
  save: "/api/dogDevice",
  upsert: "/api/dogDevice/upsert",
  update: "/api/dogDevice/",
  delete: "/api/dogDevice/"
};

export const dogDevicePage = (query?: object) =>
  http.axiosGetRequest<ResultPage>(dogDeviceUrls.page, query);

export const dogDeviceGetAll = (query?: object) =>
  http.axiosGetRequest<Result>(dogDeviceUrls.getAll, query);

export const dogDeviceSave = (param?: object) =>
  http.axiosPostRequest<Result>(dogDeviceUrls.save, param);

export const dogDeviceUpsert = (param?: object) =>
  http.axiosPostRequest<Result>(dogDeviceUrls.upsert, param);

export const dogDeviceUpdate = (id: string | number, param?: object) =>
  http.axiosPut<Result>(dogDeviceUrls.update + id, param);

export const dogDeviceDelete = (id: string | number) =>
  http.axiosDelete<Result>(dogDeviceUrls.delete + id);

/** 可分配的中台用户 */
export const dogDeviceUsers = () =>
  http.axiosGetRequest<Result>(dogDeviceUrls.users, {});

/** 批量分配：mode=append 追加，mode=replace 覆盖 */
export const dogDeviceAssign = (
  deviceIds: number[],
  userIds: number[],
  mode: "append" | "replace" = "append"
) =>
  http.axiosPostRequest<Result>(dogDeviceUrls.assign, {
    deviceIds,
    userIds,
    mode
  });

/** 批量解除分配 */
export const dogDeviceUnassign = (deviceIds: number[], userIds: number[]) =>
  http.axiosPostRequest<Result>(dogDeviceUrls.unassign, {
    deviceIds,
    userIds
  });

/**
 * 中台手动触发设备同步地图（经业务平台下发 `同步地图` 指令）。
 *
 * 它是长任务：接口只回「已下发」，传了几张 / 哪张失败由设备客户端回报，
 * 状态用 `dogDeviceMediaSyncStatus(id, "同步地图")` 轮询。
 * `requestId` 是幂等键，也是设备回执关联审计的键，一次点击一个值、重试复用。
 */
export const dogDeviceSyncMaps = (
  id: string | number,
  requestId?: string,
  mode?: "manual" | "auto"
) =>
  http.axiosPostRequest<Result>(`/api/dogDevice/${id}/syncMaps`, {
    requestId,
    mode
  });

/**
 * 中台向设备下发一条指令。
 *
 * 中台不直连设备：指令会转发给业务平台，由业务平台的设备网关落地。
 * `requestId` 是幂等键，重试时要原样回传，设备便不会收到重复指令。
 */
export const dogDeviceCommand = (
  id: string | number,
  command: string,
  requestId?: string,
  params?: Record<string, any>
) =>
  http.axiosPostRequest<Result>(`/api/dogDevice/${id}/command`, {
    command,
    requestId,
    params
  });

/**
 * 中台给指定设备下发一条巡检任务。
 *
 * 航点/航段/动作由业务平台的巡检路线维护，中台只选择路线与计划时间。
 */
export const dogDeviceDispatchTask = (
  id: string | number,
  param: {
    taskName: string;
    routeId: number;
    planStart?: string | null;
    planEnd?: string | null;
    executeMode?: string | null;
    /**
     * 结束动作（返航开关）：不传 = 跟随路线（闭环自动返航）；
     * `none` = 原地待命；`return_to_start` / `return_to_charge`
     */
    endTask?: string | null;
    level?: string | null;
    description?: string | null;
    requestId?: string;
  }
) => http.axiosPostRequest<Result>(`/api/dogDevice/${id}/tasks`, param);

/** 设备运行态（在线/任务/进度/电量），只读 */
export const dogDeviceRuntime = (id: string | number) =>
  http.axiosGetRequest<Result>(`/api/dogDevice/${id}/runtime`, {});

/**
 * 最近一次长任务（「同步媒体」/「回传录像」/「同步地图」）的状态（只读）。
 *
 * 三条都是长任务：下发接口只回「已下发」，扫了多少 / 传了多少 / 哪张失败由
 * 设备客户端异步回报。设备页用它轮询，`status=pending` 表示还在跑。
 * `action` 缺省是「同步媒体」（保持老页面兼容）。
 */
export const dogDeviceMediaSyncStatus = (
  id: string | number,
  action?: string
) =>
  http.axiosGetRequest<Result>(
    `/api/dogDevice/${id}/mediaSyncStatus`,
    action && action !== "同步媒体" ? { action } : {}
  );

/**
 * 远程终端：现场独立的 shell 代理（与设备客户端无关的一条通道）。
 *
 * `status` 里带代理是否在线、机器信息、正在跑的命令与最近历史；没有配置
 * `APP_DOG__SHELL_TOKEN` 时 `enabled=false`，页面上应当直接说明「未启用」。
 */
export const dogDeviceShellStatus = (id: string | number) =>
  http.axiosGetRequest<Result>(`/api/dogDevice/${id}/shell/status`, {});

/**
 * 下发一条命令（异步）。
 *
 * 只回 `execId`：输出与结论用 `dogDeviceShellOutput` 轮询。命令可能跑几十秒，
 * 不走同步返回是刻意的（网关会掐长连接，页面也会看起来卡死）。
 */
export const dogDeviceShellExec = (
  id: string | number,
  param: { command: string; cwd?: string; timeoutSecs?: number }
) => http.axiosPostRequest<Result>(`/api/dogDevice/${id}/shell/exec`, param);

/** 增量读取输出：`afterSeq` 之后的新片段；已回收的命令回 `replay=true` 的整段输出 */
export const dogDeviceShellOutput = (
  id: string | number,
  execId: string,
  afterSeq = 0
) =>
  http.axiosGetRequest<Result>(
    `/api/dogDevice/${id}/shell/exec/${encodeURIComponent(execId)}`,
    { afterSeq }
  );

/** 取消一条还在跑的命令（现场端会 SIGKILL 整个进程组） */
export const dogDeviceShellCancel = (id: string | number, execId: string) =>
  http.axiosPostRequest<Result>(
    `/api/dogDevice/${id}/shell/exec/${encodeURIComponent(execId)}/cancel`,
    {}
  );

/**
 * 发布包列表（中台托管的安装包，设备从这台中台下载）。
 *
 * 每项带 `upgradeAction`：后端按包名推断的升级动作（`client` → `install-client`、
 * `shell-agent` → `install-agent`、`backpack` → `install-backpack-agent`），
 * 认不出来是 `null`（只能下载校验）。
 *
 * 为什么不走终端通道传字节：`exec` 是「命令 + 文本输出」，没有上传帧，输出还有
 * 256 KiB 截断。所以流程是「通道跑命令、设备自己用签名 URL 拉包」。
 */
export const dogDeviceReleases = (id: string | number) =>
  http.axiosGetRequest<Result>(`/api/dogDevice/${id}/releases`, {});

/**
 * 下发一条「下载 + sha256 校验 + 安装」命令（异步，回 execId）。
 *
 * `action` 省略 = 按包名自动推断升级目标（`client` → `install-client`，装到
 * `/opt/robodog/client/` 并重启 unit；`shell-agent` → `install-agent`，自升级会断开几秒；
 * `backpack` → `install-backpack-agent`，覆盖 `/opt/xjpt/backpack_dashboard/backend`
 * 并重启 `backpack-agent`，先备份、保留运行数据）。显式传 `download` 只拉包校验不装；
 * `custom` 校验通过后执行 `postInstall`。
 */
export const dogDeviceReleaseDispatch = (
  id: string | number,
  param: {
    name: string;
    action?:
      | "download"
      | "install-client"
      | "install-agent"
      | "install-backpack-agent"
      | "custom";
    unit?: string;
    postInstall?: string;
  }
) =>
  http.axiosPostRequest<Result>(
    `/api/dogDevice/${id}/releases/dispatch`,
    param
  );
