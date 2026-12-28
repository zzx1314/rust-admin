import {
  computed,
  nextTick,
  onBeforeUnmount,
  onMounted,
  reactive,
  ref
} from "vue";
import type { PaginationProps } from "@pureadmin/table";
import type { FormRules } from "element-plus";
import { ElMessageBox } from "element-plus";
import {
  dogDeviceAssign,
  dogDeviceCommand,
  dogDeviceReleaseDispatch,
  dogDeviceReleases,
  dogDeviceDelete,
  dogDeviceDispatchTask,
  dogDeviceMediaSyncStatus,
  dogDevicePage,
  dogDeviceRuntime,
  dogDeviceSave,
  dogDeviceSyncMaps,
  dogDeviceUnassign,
  dogDeviceUpdate,
  dogDeviceUsers,
  type DogDevice,
  type DogDeviceUser
} from "@/api/dogDevice";
import { SUCCESS } from "@/api/base";
import { message } from "@/utils/message";
import type { DogSearchField } from "../components/search";

/** 设备状态取值，与业务平台 `devices.status` 对齐。 */
export const DEVICE_STATUS = [
  "离线",
  "在线待命",
  "执行任务",
  "待绑定",
  "故障",
  "维护中"
];

/** 状态徽标配色，与地图 / 模型页的 el-tag 用法保持一致。 */
const DEVICE_STATUS_TAG_TYPE: Record<
  string,
  "success" | "warning" | "info" | "danger" | "primary"
> = {
  在线待命: "success",
  执行任务: "primary",
  待绑定: "warning",
  维护中: "warning",
  故障: "danger",
  离线: "info"
};

/** 「同步媒体」：长任务，下发后要靠 `mediaSyncStatus` 轮询才看得到结果 */
export const MEDIA_SYNC_COMMAND = "同步媒体";

/**
 * 「回传录像」：把板端 `RECORD_DIR` 里攺着的巡检录像按需回传到业务平台的
 * 「任务录像」。与「同步媒体」同一套长任务回执（进度 / 结论）。
 */
export const RECORD_SYNC_COMMAND = "回传录像";

/**
 * 「同步地图」：把本体 4012 列表里的图逐张回传中台（新增/变化才传）。
 *
 * 与上面两条同一套长任务回执：下发只回「已下发」，扫了几张、传上去没有要看
 * `mediaSyncStatus?action=同步地图`。2026-11-27 之前中台把它当同步指令，
 * 图没上来审计也已经写「成功」，现场只能靠人去地图列表里数。
 */
export const SYNC_MAP_COMMAND = "同步地图";

/**
 * 设备页「更多 → 下发指令」里暴露的指令。
 *
 * **只留长任务**：巡检启停、召回充电、远程接管/释放这些动作都在业务平台
 * （现场控制台 / 遥控台）做，中台这边重复放一份容易两头操作打架。中台只保留
 * 自己独有的两条：
 *
 * - 「同步媒体」：把板端 `/media/media-data/picture` 的航点 AI 存证图回传到
 *   「媒体资源」（目录/帧数在「参数配置」页维护，见 media_picture_dir / media_frames）；
 * - 「回传录像」：把板端攺着的巡检录像（任务终态**不再自动回传**）回传到业务平台
 *   「任务录像」，要哪一轮就点哪一轮。
 *
 * 后端白名单（`backend/.../device/handlers.rs::ALLOWED_COMMANDS`）没有跟着收窄：
 * 接口保持兼容，老页面 / 脚本仍可调，只是中台页面不再展示。
 */
export const DEVICE_COMMANDS = [MEDIA_SYNC_COMMAND, RECORD_SYNC_COMMAND];

/**
 * 幂等键：一次用户操作一个值，失败重试时复用同一个值，
 * 中台与业务平台都不会把同一条指令下发给设备两次。
 */
function newRequestId(deviceId: string) {
  const random =
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
  return `ui-${deviceId}-${random}`;
}

/** 表单默认值（新增 / 重置共用）。 */
function emptyForm() {
  return {
    id: null as number | null,
    deviceId: "",
    deviceName: "",
    model: "",
    status: "离线",
    firmware: "",
    deviceIp: "",
    parkCode: "",
    parkName: "",
    remarks: ""
  };
}

export function useDogDevice() {
  const rules = reactive<FormRules>({
    deviceId: [{ required: true, message: "设备编号必填", trigger: "blur" }]
  });

  const columns: TableColumnList = [
    {
      type: "selection",
      width: 55,
      align: "left",
      fixed: "left",
      label: "勾选列"
    },
    { label: "序号", type: "index", fixed: "left", width: 70 },
    {
      label: "设备编号",
      prop: "deviceId",
      minWidth: 160,
      cellRenderer: ({ row }) => <span class="font-mono">{row.deviceId}</span>
    },
    {
      label: "设备名称",
      prop: "deviceName",
      minWidth: 140,
      cellRenderer: ({ row }) => row.deviceName || "-"
    },
    { label: "型号", prop: "model", width: 120 },
    {
      label: "状态",
      prop: "status",
      width: 110,
      cellRenderer: ({ row, props }) => (
        <el-tag size={props.size} type={DEVICE_STATUS_TAG_TYPE[row.status]}>
          {row.status}
        </el-tag>
      )
    },
    {
      label: "归属园区",
      prop: "parkName",
      minWidth: 160,
      cellRenderer: ({ row }) =>
        row.parkName || row.parkCode ? (
          <span>{row.parkName || row.parkCode}</span>
        ) : (
          <span class="dog-placeholder">未关联</span>
        )
    },
    {
      label: "分配用户",
      prop: "users",
      minWidth: 200,
      cellRenderer: ({ row, props }) =>
        row.users?.length ? (
          <div class="flex flex-wrap justify-center gap-1">
            {row.users.map((user: DogDeviceUser) => (
              <el-tag key={user.id} size={props.size} type="info">
                {user.realName || user.username}
              </el-tag>
            ))}
          </div>
        ) : (
          <span class="dog-placeholder">未分配</span>
        )
    },
    { label: "设备 IP", prop: "deviceIp", width: 140 },
    { label: "固件", prop: "firmware", width: 120 },
    { label: "创建时间", prop: "createTime", width: 180 },
    { label: "操作", fixed: "right", width: 180, slot: "operation" }
  ];

  const queryForm = ref({
    deviceId: "",
    deviceName: "",
    status: "",
    parkCode: "",
    userId: undefined as number | undefined
  });
  const queryFields = computed<DogSearchField[]>(() => [
    { label: "设备编号", prop: "deviceId" },
    { label: "设备名称", prop: "deviceName" },
    {
      label: "设备状态",
      prop: "status",
      type: "select",
      options: DEVICE_STATUS.map(item => ({ label: item, value: item }))
    },
    { label: "园区编码", prop: "parkCode" }
  ]);
  /** 更多条件：只看分配给某个中台用户的设备（后端 `user_id`）。 */
  const moreQueryFields = computed<DogSearchField[]>(() => [
    {
      label: "分配用户",
      prop: "userId",
      type: "select",
      options: users.value.map(user => ({
        label: user.realName || user.username,
        value: user.id
      }))
    }
  ]);

  const dataList = ref<DogDevice[]>([]);
  const loading = ref(true);
  const pagination = reactive<PaginationProps>({
    total: 0,
    pageSize: 10,
    currentPage: 1,
    background: true
  });
  const selection = ref<DogDevice[]>([]);
  const selectedIds = computed(() => selection.value.map(item => item.id));

  const users = ref<DogDeviceUser[]>([]);
  const syncingId = ref<number | null>(null);
  const sendingId = ref<number | null>(null);
  const dispatchingId = ref<number | null>(null);

  const dialogFormVisible = ref(false);
  const title = ref("新增设备");
  const addForm = ref(emptyForm());

  const assignVisible = ref(false);
  const assignUsers = ref<number[]>([]);
  const assignMode = ref<"append" | "replace">("append");
  const assignIds = ref<number[]>([]);

  const dispatchVisible = ref(false);
  const dispatchDevice = ref<DogDevice | null>(null);
  const dispatchForm = reactive({
    taskName: "",
    routeId: undefined as number | undefined,
    planStart: "",
    planEnd: "",
    /** 结束动作（返航开关）：空 = 跟随路线；none / return_to_start / return_to_charge */
    endTask: "",
    description: ""
  });

  const runtimeVisible = ref(false);
  const runtimeLoading = ref(false);
  const runtimeDevice = ref<DogDevice | null>(null);
  const runtimeData = ref<Record<string, any> | null>(null);

  /** 长任务（「同步媒体」/「回传录像」）进度与结论：下发只回「已下发」，真实状态靠轮询 */
  const mediaSyncVisible = ref(false);
  const mediaSyncLoading = ref(false);
  const mediaSyncDevice = ref<DogDevice | null>(null);
  const mediaSyncStatus = ref<Record<string, any> | null>(null);
  const mediaSyncPolling = ref(false);
  /** 当前看的是哪一条长任务（决定弹窗文案与查询的 `?action=`） */
  const mediaSyncAction = ref<string>(MEDIA_SYNC_COMMAND);
  let mediaSyncTimer: ReturnType<typeof setTimeout> | null = null;

  /** 远程终端（现场独立 shell 代理，与设备客户端无关） */
  const shellVisible = ref(false);
  const shellDevice = ref<DogDevice | null>(null);
  /** 从「发布包」过来的命令：抽屉一打开就接着轮询这条 execId */
  const shellInitialExec = ref<{ execId: string; command: string } | null>(
    null
  );

  /** 发布包：列表 + 一键下发（下载/校验/安装都经终端通道执行） */
  const releaseVisible = ref(false);
  const releaseLoading = ref(false);
  const releaseDevice = ref<DogDevice | null>(null);
  const releasePackages = ref<Array<Record<string, any>>>([]);
  const releaseDispatching = ref("");

  async function onSearch() {
    loading.value = true;
    const page = { size: pagination.pageSize, current: pagination.currentPage };
    const { data } = await dogDevicePage({ ...page, ...queryForm.value });
    dataList.value = data.records ?? [];
    pagination.total = data.total ?? 0;
    setTimeout(() => {
      loading.value = false;
    }, 500);
  }

  async function loadUsers() {
    const res = await dogDeviceUsers();
    if (res.code === SUCCESS) {
      users.value = res.data ?? [];
    }
  }

  function handleSizeChange(val: number) {
    pagination.pageSize = val;
    onSearch();
  }

  function handleCurrentChange(val: number) {
    pagination.currentPage = val;
    onSearch();
  }

  function handleSelectionChange(rows: DogDevice[]) {
    selection.value = rows;
  }

  function openDia(param: string, row?: DogDevice) {
    title.value = param;
    addForm.value = row
      ? {
          id: row.id,
          deviceId: row.deviceId,
          deviceName: row.deviceName ?? "",
          model: row.model ?? "",
          status: row.status || "离线",
          firmware: row.firmware ?? "",
          deviceIp: row.deviceIp ?? "",
          parkCode: row.parkCode ?? "",
          parkName: row.parkName ?? "",
          remarks: row.remarks ?? ""
        }
      : emptyForm();
    dialogFormVisible.value = true;
  }

  function handleUpdate(row: DogDevice, formEl?: any) {
    openDia("修改设备", row);
    if (formEl) nextTick(() => formEl.clearValidate?.());
  }

  async function handleSubmit() {
    const form = addForm.value;
    if (!form.deviceId.trim()) {
      message("设备编号必填", { type: "error" });
      return;
    }
    const payload = {
      deviceId: form.deviceId.trim(),
      deviceName: form.deviceName || null,
      model: form.model || null,
      status: form.status || null,
      firmware: form.firmware || null,
      deviceIp: form.deviceIp || null,
      parkCode: form.parkCode || null,
      parkName: form.parkName || null,
      remarks: form.remarks || null
    };
    const res = form.id
      ? await dogDeviceUpdate(form.id, payload)
      : await dogDeviceSave(payload);
    if (res.code === SUCCESS) {
      message(form.id ? "修改成功！" : "保存成功！", { type: "success" });
      cancel();
    } else {
      message(res.msg || "保存失败", { type: "error" });
    }
  }

  function handleDelete(row: DogDevice) {
    dogDeviceDelete(row.id).then(res => {
      if (res.code === SUCCESS) {
        message("删除成功！", { type: "success" });
        onSearch();
      } else {
        message(res.msg, { type: "error" });
      }
    });
  }

  function openAssign(rows: DogDevice[]) {
    if (!rows.length) {
      message("请先勾选设备", { type: "warning" });
      return;
    }
    assignIds.value = rows.map(row => row.id);
    assignUsers.value = [];
    assignMode.value = "append";
    assignVisible.value = true;
  }

  async function submitAssign() {
    if (!assignUsers.value.length) {
      message("请选择要分配的用户", { type: "warning" });
      return;
    }
    const res = await dogDeviceAssign(
      assignIds.value,
      assignUsers.value,
      assignMode.value
    );
    if (res.code === SUCCESS) {
      message(`已更新 ${assignIds.value.length} 台设备的用户分配`, {
        type: "success"
      });
      assignVisible.value = false;
      onSearch();
    } else {
      message(res.msg || "分配失败", { type: "error" });
    }
  }

  async function submitUnassign() {
    if (!assignUsers.value.length) {
      message("请选择要解除分配的用户", { type: "warning" });
      return;
    }
    const res = await dogDeviceUnassign(assignIds.value, assignUsers.value);
    if (res.code === SUCCESS) {
      message("已解除分配", { type: "success" });
      assignVisible.value = false;
      onSearch();
    } else {
      message(res.msg || "操作失败", { type: "error" });
    }
  }

  /**
   * 同步地图：确认 → 下发 → 打开状态弹窗轮询。
   *
   * 下发接口只回「已下发」，真正的结论（传了几张、哪张失败）要等设备回报，
   * 所以下发成功就顺手把状态弹窗打开，省得再回菜单里点一次。
   */
  async function syncMaps(row: DogDevice) {
    try {
      await ElMessageBox.confirm(
        `将通知设备「${row.deviceName || row.deviceId}」用 4012 获取地图列表，` +
          `把中台缺失的地图补进来、本体上已变化的图刷新到原记录（已发布版本不会被覆盖）。` +
          `设备需在线且空闲。是否继续？`,
        "同步设备地图",
        {
          type: "warning",
          confirmButtonText: "开始同步",
          cancelButtonText: "取消"
        }
      );
    } catch {
      return;
    }
    syncingId.value = row.id;
    try {
      const res = await dogDeviceSyncMaps(row.id, newRequestId(row.deviceId));
      if (res.code === SUCCESS) {
        message("同步指令已下发，设备会上报同步结果", { type: "success" });
        openMediaSync(row, SYNC_MAP_COMMAND);
      } else {
        message(res.msg || "下发失败", { type: "error" });
      }
    } finally {
      syncingId.value = null;
    }
  }

  async function sendCommand(row: DogDevice, command: string) {
    try {
      await ElMessageBox.confirm(
        `将向设备「${row.deviceName || row.deviceId}」下发指令：${command}。是否继续？`,
        "下发指令",
        {
          type: "warning",
          confirmButtonText: "下发",
          cancelButtonText: "取消"
        }
      );
    } catch {
      return;
    }
    sendingId.value = row.id;
    try {
      const res = await dogDeviceCommand(
        row.id,
        command,
        newRequestId(row.deviceId)
      );
      if (res.code === SUCCESS) {
        message(`指令「${command}」已下发`, { type: "success" });
        onSearch();
        // 长任务（「同步媒体」/「回传录像」）：下发成功只代表客户端收到了，
        // 图片要一张张 / 录像要一段段传。直接把状态弹窗打开，让人看到进度与结论。
        if (command === MEDIA_SYNC_COMMAND) {
          openMediaSync(row);
        } else if (command === RECORD_SYNC_COMMAND) {
          openMediaSync(row, RECORD_SYNC_COMMAND);
        }
      } else {
        message(res.msg || "下发失败", { type: "error" });
      }
    } finally {
      sendingId.value = null;
    }
  }

  function openDispatch(row: DogDevice) {
    dispatchDevice.value = row;
    dispatchForm.taskName = `${row.deviceName || row.deviceId} 巡检`;
    dispatchForm.routeId = undefined;
    dispatchForm.planStart = "";
    dispatchForm.planEnd = "";
    dispatchForm.endTask = "";
    dispatchForm.description = "";
    dispatchVisible.value = true;
  }

  async function submitDispatch() {
    const device = dispatchDevice.value;
    if (!device) return;
    if (!dispatchForm.taskName.trim()) {
      message("任务名称必填", { type: "error" });
      return;
    }
    if (!dispatchForm.routeId) {
      message("请填写业务平台的路线 ID", { type: "error" });
      return;
    }
    dispatchingId.value = device.id;
    try {
      const res = await dogDeviceDispatchTask(device.id, {
        taskName: dispatchForm.taskName.trim(),
        routeId: dispatchForm.routeId,
        planStart: dispatchForm.planStart || null,
        planEnd: dispatchForm.planEnd || null,
        // 空串 = 跟随路线：不传 endTask，让业务平台保持老行为（闭环自动返航）
        endTask: dispatchForm.endTask || null,
        description: dispatchForm.description || null,
        requestId: newRequestId(device.deviceId)
      });
      if (res.code === SUCCESS) {
        message("任务已下发，设备上线后自动执行", { type: "success" });
        dispatchVisible.value = false;
        onSearch();
      } else {
        message(res.msg || "下发失败", { type: "error" });
      }
    } finally {
      dispatchingId.value = null;
    }
  }

  function openMediaSync(
    row: DogDevice | null,
    action: string = MEDIA_SYNC_COMMAND
  ) {
    if (!row) return;
    mediaSyncDevice.value = row;
    mediaSyncAction.value = action;
    mediaSyncStatus.value = null;
    mediaSyncVisible.value = true;
    startMediaSyncPolling();
  }

  /** 状态弹窗「还没有记录」时的说明（按当前看的指令区分） */
  const mediaSyncEmptyHint = computed(() => {
    switch (mediaSyncAction.value) {
      case RECORD_SYNC_COMMAND:
        return "在「下发指令」里点「回传录像」，板端会把 RECORD_DIR 里攒着的巡检录像回传到业务平台「任务录像」（录像不再自动回传）。";
      case SYNC_MAP_COMMAND:
        return "在「更多 → 同步地图」里点一次，设备会按本体 4012 的地图列表逐张回传，这里能看到传了几张、哪张失败。";
      default:
        return "在「下发指令」里点「同步媒体」，板端会把 /media/media-data/picture 下的存证图回传到媒体资源。";
    }
  });

  /** 停掉轮询（弹窗关闭 / 有结论 / 组件卸载） */
  function stopMediaSyncPolling() {
    mediaSyncPolling.value = false;
    if (mediaSyncTimer) {
      clearTimeout(mediaSyncTimer);
      mediaSyncTimer = null;
    }
  }

  /** `pending` 才是进行中；其它（succeeded/failed/null）都不用再轮询 */
  function isMediaSyncRunning() {
    const status = mediaSyncStatus.value;
    if (!status) return false;
    return status.status === "pending" && !status.stale;
  }

  async function fetchMediaSyncStatus() {
    const device = mediaSyncDevice.value;
    if (!device) return;
    mediaSyncLoading.value = true;
    try {
      const res = await dogDeviceMediaSyncStatus(
        device.id,
        mediaSyncAction.value
      );
      if (res.code === SUCCESS) {
        mediaSyncStatus.value = res.data ?? null;
      } else {
        message(res.msg || "读取同步状态失败", { type: "error" });
      }
    } finally {
      mediaSyncLoading.value = false;
    }
  }

  /**
   * 轮询「同步媒体」状态。
   *
   * 长任务（扫板端目录 → 逐个压缩包传中台）在 4G 上可能跑几分钟，下发接口
   * 只回「已下发」，所以这里每 3s 拉一次，直到出结论或者判定「没有回报」。
   */
  function startMediaSyncPolling() {
    stopMediaSyncPolling();
    mediaSyncPolling.value = true;
    const tick = async () => {
      if (!mediaSyncVisible.value) {
        stopMediaSyncPolling();
        return;
      }
      await fetchMediaSyncStatus();
      if (!isMediaSyncRunning()) {
        stopMediaSyncPolling();
        return;
      }
      mediaSyncTimer = setTimeout(tick, 3000);
    };
    void tick();
  }

  /** 文件大小（发布包列表用） */
  function formatBytes(bytes?: number | null) {
    const value = Number(bytes ?? 0);
    if (value >= 1024 * 1024) return `${(value / 1024 / 1024).toFixed(1)} MB`;
    if (value >= 1024) return `${(value / 1024).toFixed(0)} KB`;
    return `${value} B`;
  }

  function openShell(
    row: DogDevice,
    initialExec?: { execId: string; command: string } | null
  ) {
    shellDevice.value = row;
    shellInitialExec.value = initialExec ?? null;
    shellVisible.value = true;
  }

  async function openRelease(row: DogDevice) {
    releaseDevice.value = row;
    releaseVisible.value = true;
    await loadReleases();
  }

  /** 发布包升级目标文案（升级动作由后端按包名推断，页面只有一个「升级」按钮） */
  function releaseTargetLabel(action?: string) {
    switch (action) {
      case "install-client":
        return "客户端";
      case "install-agent":
        return "终端代理";
      case "install-backpack-agent":
        return "背包 Agent";
      default:
        return "未识别";
    }
  }

  /** 下发并直接打开「远程终端」看输出（下载 / 校验 / 重启都在那一条里） */
  async function runRelease(
    name: string,
    action: "download" | "upgrade" = "upgrade"
  ) {
    const device = releaseDevice.value;
    const result = await dispatchRelease(name, action);
    if (result && device) {
      openShell(device, result);
    }
    return result;
  }

  async function loadReleases() {
    if (!releaseDevice.value) return;
    releaseLoading.value = true;
    try {
      const res = await dogDeviceReleases(releaseDevice.value.id);
      if (res.code === SUCCESS) {
        releasePackages.value = res.data?.packages ?? [];
      } else {
        message(res.msg || "读取发布包列表失败", { type: "error" });
      }
    } finally {
      releaseLoading.value = false;
    }
  }

  /**
   * 下发发布包动作：成功返回 `{execId, command}`，页面据此打开「远程终端」
   * 接着看下载 / 校验 / 重启的实时输出。
   *
   * 「升级」不下发 action，由后端按包名推断升级目标（client / shell-agent / backpack）；
   * 「下载」显式传 `download`，只拉包校验不安装。
   */
  async function dispatchRelease(name: string, action: "download" | "upgrade") {
    if (!releaseDevice.value) return null;
    const pkg = releasePackages.value.find(item => item.name === name);
    const upgradeAction = String(pkg?.upgradeAction ?? "");
    if (action === "upgrade") {
      if (!upgradeAction) {
        message(
          "无法从包名识别升级目标（包名需包含 client / shell-agent / backpack）",
          { type: "error" }
        );
        return null;
      }
      const hint =
        upgradeAction === "install-client"
          ? "会覆盖 /opt/robodog/client/robodog-device-client 并重启客户端（sha256 校验通过才装）。确认下发？"
          : upgradeAction === "install-backpack-agent"
            ? "会覆盖 /opt/xjpt/backpack_dashboard/backend 并重启 backpack-agent（先备份，保留 cell_keys/运行数据；校验通过才装）。确认下发？"
            : "会覆盖 /opt/robodog/shell-agent 并重启终端代理，当前连接会断开几秒后自动重连。确认下发？";
      try {
        await ElMessageBox.confirm(hint, "确认下发发布包", {
          type: "warning",
          confirmButtonText: "下发",
          cancelButtonText: "取消"
        });
      } catch {
        return null;
      }
    }
    releaseDispatching.value = `${name}:${action}`;
    try {
      const res = await dogDeviceReleaseDispatch(
        releaseDevice.value.id,
        action === "download" ? { name, action: "download" } : { name }
      );
      if (res.code !== SUCCESS) {
        message(res.msg || "下发失败", { type: "error" });
        return null;
      }
      releaseVisible.value = false;
      const data = res.data ?? {};
      const doneAction = String(
        data.action ?? (action === "download" ? "download" : upgradeAction)
      );
      message(`已下发：${name}（${doneAction}）`, { type: "success" });
      return {
        execId: String(data.execId ?? ""),
        command: String(data.command ?? "")
      };
    } finally {
      releaseDispatching.value = "";
    }
  }

  async function openRuntime(row: DogDevice) {
    runtimeDevice.value = row;
    runtimeData.value = null;
    runtimeVisible.value = true;
    runtimeLoading.value = true;
    try {
      const res = await dogDeviceRuntime(row.id);
      if (res.code === SUCCESS) {
        runtimeData.value = res.data ?? null;
      } else {
        message(res.msg || "读取运行态失败", { type: "error" });
      }
    } finally {
      runtimeLoading.value = false;
    }
  }

  /**
   * 操作列「更多」菜单分发。
   * `cmd:` 前缀为设备指令（与 `DEVICE_COMMANDS` 同名，加前缀避免和页面操作撞车），
   * 其余值为页面操作，直接复用弹窗 / 抽屉的 open 函数。
   */
  function handleRowCommand(row: DogDevice, command: string) {
    if (command.startsWith("cmd:")) {
      sendCommand(row, command.slice(4));
      return;
    }
    switch (command) {
      case "assign":
        openAssign([row]);
        break;
      case "dispatch":
        openDispatch(row);
        break;
      case "sync":
        syncMaps(row);
        break;
      case "mapSync":
        openMediaSync(row, SYNC_MAP_COMMAND);
        break;
      case "runtime":
        openRuntime(row);
        break;
      case "shell":
        openShell(row);
        break;
      case "release":
        openRelease(row);
        break;
      case "media":
        openMediaSync(row);
        break;
      case "records":
        openMediaSync(row, RECORD_SYNC_COMMAND);
        break;
    }
  }

  /** 重置查询条件并回到第一页（查询栏「重置」与弹窗取消共用）。 */
  function cancel() {
    addForm.value = emptyForm();
    queryForm.value = {
      deviceId: "",
      deviceName: "",
      status: "",
      parkCode: "",
      userId: undefined
    };
    dialogFormVisible.value = false;
    pagination.currentPage = 1;
    onSearch();
  }

  onMounted(() => {
    onSearch();
    loadUsers();
  });

  // 弹窗关掉 / 页面切走时别再轮询，避免留下一串后台请求
  onBeforeUnmount(() => {
    stopMediaSyncPolling();
  });

  return {
    rules,
    columns,
    queryForm,
    queryFields,
    moreQueryFields,
    dataList,
    loading,
    pagination,
    selection,
    selectedIds,
    users,
    syncingId,
    sendingId,
    dispatchingId,
    dialogFormVisible,
    title,
    addForm,
    assignVisible,
    assignUsers,
    assignMode,
    assignIds,
    dispatchVisible,
    dispatchDevice,
    dispatchForm,
    runtimeVisible,
    runtimeLoading,
    runtimeDevice,
    runtimeData,
    shellVisible,
    shellDevice,
    shellInitialExec,
    releaseVisible,
    releaseLoading,
    releaseDevice,
    releasePackages,
    releaseDispatching,
    releaseTargetLabel,
    formatBytes,
    mediaSyncVisible,
    mediaSyncLoading,
    mediaSyncDevice,
    mediaSyncAction,
    mediaSyncStatus,
    mediaSyncPolling,
    mediaSyncEmptyHint,
    onSearch,
    handleSizeChange,
    handleCurrentChange,
    handleSelectionChange,
    openDia,
    handleUpdate,
    handleSubmit,
    handleDelete,
    openAssign,
    submitAssign,
    submitUnassign,
    handleRowCommand,
    syncMaps,
    sendCommand,
    openDispatch,
    submitDispatch,
    openRuntime,
    openShell,
    openRelease,
    loadReleases,
    dispatchRelease,
    runRelease,
    openMediaSync,
    fetchMediaSyncStatus,
    stopMediaSyncPolling,
    cancel
  };
}
