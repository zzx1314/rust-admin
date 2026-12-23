<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { ElMessage, ElMessageBox } from "element-plus";
import {
  deviceApi,
  mapApi,
  parkApi,
  photoApi,
  recordingApi,
  routeApi,
  taskApi,
  zoneApi
} from "@/api/ops";
import type {
  BodyPath,
  Device,
  MapVersion,
  Park,
  Route,
  RouteSnapshot,
  Task,
  TaskAlert,
  TaskAlertSummary,
  TaskEvent,
  TaskPhoto,
  TaskRecording,
  Zone
} from "@/api/types";
import PageHeader from "@/components/PageHeader.vue";
import AppIcon from "@/components/AppIcon.vue";
import StatusBadge from "@/components/StatusBadge.vue";
import ProgressBar from "@/components/ProgressBar.vue";
import TaskLiveMonitor from "@/components/TaskLiveMonitor.vue";
import TaskHoldCountdown from "@/components/TaskHoldCountdown.vue";
import FoldSection from "@/components/FoldSection.vue";
import {
  END_ACTIONS,
  EXECUTE_MODES,
  PUBLISH_STATUSES,
  TASK_STATUSES,
  TASK_TYPES,
  endActionLabel,
  planLightSummary
} from "@/utils/constants";
import { parseRouteData } from "@/utils/format";
import { apiBaseUrl } from "@/utils/runtime";
import { normalizeSpeakText } from "@/utils/speak";
import { useAuthStore } from "@/stores/auth";
import { phoneCallSupport, usePhoneCall } from "@/composables/usePhoneCall";

const router = useRouter();
const auth = useAuthStore();
const tasks = ref<Task[]>([]);
/** 计划 ↔ 告警汇总（`/tasks/alert-summary`）：卡片 / 列表 / 详情都显示关联告警数 */
const alertSummaries = ref<Record<number, TaskAlertSummary>>({});
/** 当前打开的详情里关联的告警（按 `alerts.task_id`） */
const detailAlerts = ref<TaskAlert[]>([]);
/** 正在验收的计划 id（防止重复点击） */
const verifyingTaskId = ref<number | null>(null);
const devices = ref<Device[]>([]);
const parks = ref<Park[]>([]);
const zones = ref<Zone[]>([]);
const routes = ref<Route[]>([]);
/** 地图版本：任务执行监控要把设备位置画到「路线所用的那张地图」上 */
const maps = ref<MapVersion[]>([]);
const stats = ref<{ total: number; counts: Record<string, number>; doneRate: number }>({
  total: 0,
  counts: {},
  doneRate: 0
});
const viewMode = ref<"board" | "table">("board");
/** 首屏加载中：没有任务时要区分「还没拉完」和「真的没有」 */
const loading = ref(true);
const activeStatus = ref("全部");
const draggedId = ref<number | null>(null);
const taskDialog = ref(false);
const editingTaskId = ref<number | null>(null);
const isEditing = computed(() => editingTaskId.value !== null);
const taskForm = reactive({
  taskName: "",
  taskType: "定时巡检",
  executeMode: "周期任务",
  /** 结束动作（返航开关）：空 = 跟随路线（闭环自动返航） */
  endTask: "",
  /**
   * 计划级「自动开灯」：勾了哪盏，整个计划期间就开哪盏。
   *
   * 勾上后**以计划为准**：路线里航点动作的「到点开灯 / 离开关灯」全部不生效
   * （灯从任务开始亮到终态 / 取消）。两盏都不勾 = 沿用航点动作的老行为。
   */
  lightFill: false,
  lightLed: false,
  /**
   * 计划级「仅夜间自动开灯」：自动开灯只在板端夜间时段生效。
   * 夜间判定在板端（板子本地时间）。
   */
  lightNightOnly: false,
  /**
   * 自定义夜间时段（`HH:MM`，可跨零点）；两个都留空 = 用板端默认（18:00-06:00）。
   * 平台只存时段，判夜仍在板端。
   */
  lightNightStart: "" as string | null,
  lightNightEnd: "" as string | null,
  /**
   * 计划级定位容错：定位类失败后自动从断点重新派单的次数（0~10）。
   *
   * 长直道 / 广场 / 走廊这类**周围特征重复**的路段，SLAM 跑着跑着就漂了；在这种
   * 路段起步也常定位不收敛。一次重试 = 一条完整下发（重新载图定位，有断点就从断点
   * 继续），所以它同时覆盖「起步失败」和「途中失效」。0 = 不自动重试。
   */
  locateRetries: 1,
  /** 计划级定位容错：单次载图重定位等收敛的上限（秒，10~600） */
  locateTimeoutSecs: 60,
  /**
   * 优先级 / 下发策略：表单里不再让用户选（现场用不到），但仍随载荷固定送出默认值，
   * 编辑老任务时也保留原值 —— 后端这两个字段仍是必填。
   */
  level: "常规",
  parkId: 1,
  zoneId: null as number | null,
  deviceId: 1,
  routeId: null as number | null,
  planStart: "09:30",
  planEnd: "10:10",
  /** 执行日：1=周一 … 7=周日；空数组 = 每天 */
  scheduleDays: [] as number[],
  /** 发布状态：只有「已发布」的计划才会到点自动执行 */
  publishStatus: "已发布" as string,
  dispatchPolicy: "按路线顺序执行",
  description: ""
});

/** 周期任务的执行日选项（与后端 `schedule_days` 一一对应） */
const WEEKDAYS = [
  { value: 1, label: "一" },
  { value: 2, label: "二" },
  { value: 3, label: "三" },
  { value: 4, label: "四" },
  { value: 5, label: "五" },
  { value: 6, label: "六" },
  { value: 7, label: "日" }
];

/** 只有周期任务按时间窗调度；立即执行 / 临时下发 建好就发 */
const isPeriodic = computed(() => taskForm.executeMode === "周期任务");
const detailVisible = ref(false);
const detailTask = ref<Task | null>(null);
/**
 * 打开监控 / 详情时单独取的**路线快照**（下发时冻结，迁移 048）。
 *
 * 为什么不放在任务列表里：`/tasks` 不分页，一条任务的 `routeData` 几 KB~几十 KB
 * （含每个航点的动作参数），几十条就上 MB；快照只在**新下发**时才变，打开弹窗取一次
 * 单条任务就够。取不到（老任务 / 网络抖动）时为 `null`，地图退回当前路线（老行为）。
 */
const detailSnapshot = ref<RouteSnapshot | null>(null);
const monitorSnapshot = ref<RouteSnapshot | null>(null);
/**
 * 已加载的快照对应的轻量版本号（列表里的 `routeSnapshotVersion`，迁移 050）。
 *
 * `-1` = 还没取到 / 正在取；5s 轮询拿列表里的版本与它比对，变了才重取单条任务
 * —— 弹窗开着期间又下发了一轮（心跳补发 / 自动重派 / 从断点继续）时，
 * 地图 / 事件序列要跟着换成这一轮真正收到的坐标。
 */
const detailSnapshotVersion = ref(-1);
const monitorSnapshotVersion = ref(-1);
/** 同一条任务的快照请求已经在飞：轮询别重复发（等它回来比对下一次轮询） */
const snapshotInFlight: Record<"detail" | "monitor", number | null> = {
  detail: null,
  monitor: null
};
/** 任务事件流：定位未就绪、下发失败等可读原因都在这里 */
const detailEvents = ref<TaskEvent[]>([]);
/**
 * 右侧「任务事件」常驻栏。
 *
 * 以前事件是正文里的一块（夹在航点序列和录像之间）：盯地图的时候它在下面好几屏外，
 * 出了告警要滚下去看一眼、再滚回来看狗走到哪了。现在它单独占右侧一栏（正文滚动时
 * 跟着 sticky 不动），地图旁边就能一直看到；嫌占地方可以一键收起，地图回到整宽。
 */
const eventsRail = ref(true);
/**
 * 任务录像（航点 / 航段「录像采集」）。
 *
 * 板端录完 → 客户端回传 → 这里列出来回看。录像比图大得多，按需播放：
 * 点「播放」才取字节（带 Bearer），播放完/关弹窗立刻 revoke object URL。
 */
const detailRecordings = ref<TaskRecording[]>([]);
const recordingDialog = ref(false);
const recordingPlaying = ref<TaskRecording | null>(null);
const recordingUrl = ref("");
const recordingLoading = ref(false);
/**
 * 任务照片（航点动作「可见光拍照」）。
 *
 * 照片要带 Bearer 取字节（`<img src>` 带不上头），所以列表拿到后按需取 Blob；
 * 为了不让 4G 上的操作员一开详情就拉十几张图：**先只取前
 * `PHOTO_THUMBS` 张缩略图**，其余点「加载全部」再取。
 */
const detailPhotos = ref<TaskPhoto[]>([]);
/** id → objectURL（缩略图 / 查看大图共用一份，别重复取） */
const photoUrls = reactive(new Map<number, string>());
const photoLoading = ref(false);
const photoDialog = ref(false);
const photoViewing = ref<TaskPhoto | null>(null);
/** 一次自动取几张缩略图（后面的等操作员点按钮） */
const PHOTO_THUMBS = 8;
/** 已经发起过缩略图加载的张数（避免重复请求） */
const photoRequested = ref(0);
/** 实时监控弹窗（只看视频 + 地图，不打开整个详情） */
const monitorVisible = ref(false);
const monitorTaskId = ref<number | null>(null);

/**
 * 看板列（顺序即执行生命周期）。
 *
 * 后端合法状态是「待执行 / 执行中 / 已暂停 / 已完成 / 异常」；少一个列就会让该状态的
 * 任务在看板上凭空消失（列表视图却能看到）。额外再加一层兜底：库里出现未登记的状态
 * （历史数据 / 后续新增枚举）也会自动生成一列，不再静默丢数据。
 */
const BASE_COLUMNS = [
  { key: "待执行", color: "#94a3b8" },
  { key: "执行中", color: "#3b82f6" },
  { key: "已暂停", color: "#f59e0b" },
  { key: "已完成", color: "#10b981" },
  { key: "异常", color: "#ef4444" }
];

const columns = computed(() => {
  const known = new Set(BASE_COLUMNS.map(column => column.key));
  const extra = Array.from(new Set(tasks.value.map(task => task.taskStatus)))
    .filter(status => status && !known.has(status))
    .sort();
  return [...BASE_COLUMNS, ...extra.map(key => ({ key, color: "#a855f7" }))];
});

const filteredTasks = computed(() =>
  activeStatus.value === "全部"
    ? tasks.value
    : tasks.value.filter(task => task.taskStatus === activeStatus.value)
);

/**
 * 列表视图的查询条件（仅落前端：/tasks 不分页、本来就要全量拉回来看板，
 * 所以这里按需过滤，不再多发请求）。
 *
 * 状态复用顶部统计工作台 / 统计 tab 的 `activeStatus`，其余条件只在列表视图生效：
 * 看板的列本身就是状态，多一层「发布状态 / 园区」会让人以为任务凭空消失了。
 */
const tableFilter = reactive({
  keyword: "",
  publishStatus: "全部",
  taskType: "全部",
  executeMode: "全部",
  parkId: "全部",
  deviceId: "全部"
});

/** 选中园区后，设备下拉只列该园区的设备 */
const filterDeviceOptions = computed(() =>
  tableFilter.parkId === "全部"
    ? devices.value
    : devices.value.filter(device => String(device.parkId ?? "") === tableFilter.parkId)
);

watch(
  () => tableFilter.parkId,
  () => {
    if (
      tableFilter.deviceId !== "全部" &&
      !filterDeviceOptions.value.some(device => String(device.id) === tableFilter.deviceId)
    ) {
      tableFilter.deviceId = "全部";
    }
  }
);

const hasTableFilter = computed(
  () =>
    activeStatus.value !== "全部" ||
    tableFilter.keyword.trim() !== "" ||
    tableFilter.publishStatus !== "全部" ||
    tableFilter.taskType !== "全部" ||
    tableFilter.executeMode !== "全部" ||
    tableFilter.parkId !== "全部" ||
    tableFilter.deviceId !== "全部"
);

const listTasks = computed(() => {
  const keyword = tableFilter.keyword.trim().toLowerCase();
  const parkId = tableFilter.parkId === "全部" ? null : Number(tableFilter.parkId);
  const deviceId = tableFilter.deviceId === "全部" ? null : Number(tableFilter.deviceId);
  return filteredTasks.value.filter(task => {
    if (tableFilter.publishStatus !== "全部" && task.publishStatus !== tableFilter.publishStatus) {
      return false;
    }
    if (tableFilter.taskType !== "全部" && (task.taskType ?? "") !== tableFilter.taskType) {
      return false;
    }
    if (tableFilter.executeMode !== "全部" && (task.executeMode ?? "") !== tableFilter.executeMode) {
      return false;
    }
    if (parkId !== null && task.parkId !== parkId) return false;
    if (deviceId !== null && task.deviceId !== deviceId) return false;
    if (!keyword) return true;
    const haystack = [
      task.taskCode,
      task.taskName,
      task.deviceCode ?? "",
      task.routeCode ?? "",
      task.routeName ?? "",
      task.parkName ?? "",
      task.zoneName ?? "",
      task.taskType ?? "",
      task.executeMode ?? ""
    ]
      .join(" ")
      .toLowerCase();
    return haystack.includes(keyword);
  });
});

/** 表格状态列可选项：含历史 / 后续新增状态（与看板列口径一致） */
const statusOptions = computed(() => columns.value.map(column => column.key));

function resetTableFilters() {
  tableFilter.keyword = "";
  tableFilter.publishStatus = "全部";
  tableFilter.taskType = "全部";
  tableFilter.executeMode = "全部";
  tableFilter.parkId = "全部";
  tableFilter.deviceId = "全部";
  activeStatus.value = "全部";
}

const zonesOfPark = computed(() =>
  zones.value.filter(zone => zone.parkId === taskForm.parkId)
);

/**
 * 巡检路线按园区过滤：后端会校验「路线园区 = 任务园区」，
 * 下拉里列出其他园区的路线只会让人选了之后才报错。
 */
const routesOfForm = computed(() =>
  routes.value.filter(route => route.parkId === taskForm.parkId)
);

/** 还没有任何巡检路线时，任务只能按临时路径下发 */
const routesEmpty = computed(() => routes.value.length === 0);

function goRoutes() {
  router.push("/routes");
}

// 切园区后，原来选中的路线属于别的园区就清掉（回到「临时路径」）
watch(
  () => taskForm.parkId,
  () => {
    if (!zonesOfPark.value.some(zone => zone.id === taskForm.zoneId)) {
      taskForm.zoneId = zonesOfPark.value[0]?.id ?? null;
    }
    if (taskForm.routeId !== null && !routesOfForm.value.some(route => route.id === taskForm.routeId)) {
      taskForm.routeId = routesOfForm.value[0]?.id ?? null;
    }
  }
);

function countOf(status: string) {
  return status === "全部" ? stats.value.total : stats.value.counts[status] ?? 0;
}

function tasksOf(status: string) {
  // 与状态筛选保持一致：看板也服从顶部筛选（全部时就是所有任务）
  return filteredTasks.value.filter(task => task.taskStatus === status);
}

function alertSummaryOf(task?: Task | null): TaskAlertSummary | null {
  if (!task) return null;
  return alertSummaries.value[task.id] ?? null;
}

function alertCountOf(task?: Task | null): number {
  return alertSummaryOf(task)?.alertCount ?? 0;
}

function pendingAlertCountOf(task?: Task | null): number {
  return alertSummaryOf(task)?.pendingAlertCount ?? 0;
}

function pendingVerifyCountOf(task?: Task | null): number {
  return alertSummaryOf(task)?.pendingVerifyCount ?? 0;
}

function alertSummaryTitle(task: Task): string {
  const summary = alertSummaryOf(task);
  if (!summary) return "该计划暂未关联告警";
  const parts = [`关联告警 ${summary.alertCount} 条`];
  if (summary.pendingAlertCount > 0) parts.push(`未处理 ${summary.pendingAlertCount} 条`);
  if (summary.pendingVerifyCount > 0) parts.push(`待验收 ${summary.pendingVerifyCount} 条`);
  return parts.join(" · ");
}

/**
 * 验收计划关联的告警工单：关联告警都已处理完的工单自动标记「已完成」，
 * 没处理完的留在原状态并给出提示。同时刷新计划汇总 / 详情。
 */
function scopeLabel(points?: number[], legs?: number[]) {
  const parts: string[] = [];
  if (points?.length) {
    parts.push(`航点 ${points.map(index => `P${index + 1}`).join("、")}`);
  }
  if (legs?.length) {
    parts.push(`航段 ${legs.map(index => `P${index + 1} 出发`).join("、")}`);
  }
  return parts.join(" / ");
}

async function verifyTaskAlerts(task: Task) {
  if (verifyingTaskId.value !== null) return;
  verifyingTaskId.value = task.id;
  try {
    const result = await taskApi.verifyAlerts(task.id);
    const orderSummary =
      result.verifiedOrders > 0
        ? `本次自动完成工单 ${result.verifiedOrders} 张`
        : "没有需要自动完成的工单";
    if (result.verifyTaskId) {
      const scope = scopeLabel(result.verifyPoints, result.verifyLegs);
      const taskPart = `已生成验收任务 ${result.verifyTaskCode}${scope ? `，仅执行${scope}` : ""}`;
      if (result.verifyDispatched) {
        ElMessage.success(
          `${orderSummary}；${taskPart}并已下发${result.pendingOrders > 0 ? `（仍有 ${result.pendingOrders} 张工单未完成）` : ""}`
        );
      } else {
        ElMessage.warning(
          `${orderSummary}；${taskPart}，但暂未下发：${result.verifyDispatchError ?? "设备未就绪或正在执行其他任务"}`
        );
      }
    } else if (!result.totalAlerts && !result.totalOrders) {
      ElMessage.info("该计划暂无关联告警");
    } else if (result.verifiedOrders > 0) {
      const tail =
        result.pendingOrders > 0 ? `，仍有 ${result.pendingOrders} 张工单未完成` : "";
      ElMessage.success(
        `验收完成：关联告警 ${result.totalAlerts} 条（已处理 ${result.handledAlerts}），本次自动完成工单 ${result.verifiedOrders} 张${tail}；没有待验收告警，未生成验收任务`
      );
    } else if (result.pendingOrders > 0) {
      ElMessage.warning(
        `仍有 ${result.pendingOrders} 张工单关联的告警未处理完（已处理 ${result.handledAlerts}/${result.totalAlerts}）`
      );
    } else {
      ElMessage.success("验收完成：关联告警已全部处理，工单均已结束，未生成验收任务");
    }
    await load();
    if (detailVisible.value && detailTask.value?.id === task.id) {
      await refreshDetail(task.id, true);
    }
    window.dispatchEvent(new CustomEvent("robodog:workorders-changed"));
  } finally {
    verifyingTaskId.value = null;
  }
}

function openWorkOrderFromTask(alert: TaskAlert) {
  if (!alert.workOrderId) return;
  detailVisible.value = false;
  router.push({ path: "/workorders", query: { focus: String(alert.workOrderId) } });
}

async function load() {
  loading.value = true;
  try {
    const [
      taskList,
      statsData,
      alertSummaryList,
      deviceList,
      parkList,
      zoneList,
      routeList,
      mapList
    ] = await Promise.all([
      taskApi.list(),
      taskApi.stats(),
      taskApi.alertSummary(),
      deviceApi.list(),
      parkApi.list(),
      zoneApi.list(),
      routeApi.list(),
      mapApi.list()
    ]);
    tasks.value = taskList;
    stats.value = statsData;
    alertSummaries.value = Object.fromEntries(
      (alertSummaryList ?? []).map(item => [item.taskId, item])
    );
    devices.value = deviceList;
    parks.value = parkList;
    zones.value = zoneList;
    routes.value = routeList;
    maps.value = mapList;
  } catch (error) {
    // 接口失败时也要把页面渲染出来（空数据 + 空状态），不能只剩一片空白
    console.error(error);
    liveError.value = error instanceof Error ? error.message : "任务数据加载失败";
    ElMessage.error("任务数据加载失败，请稍后重试");
  } finally {
    loading.value = false;
  }
}

/** `1,2,3` → `[1,2,3]`；非法 / 空值返回空数组（= 每天） */
function parseScheduleDays(raw?: string | null): number[] {
  return (raw ?? "")
    .split(",")
    .map(item => Number(item.trim()))
    .filter(day => Number.isInteger(day) && day >= 1 && day <= 7);
}

/** 执行日的人话：每天 / 工作日 / 周一、周三 */
function daysLabel(raw?: string | null): string {
  const days = parseScheduleDays(raw);
  if (!days.length || days.length === 7) return "每天";
  if (days.join(",") === "1,2,3,4,5") return "工作日";
  return days.map(day => `周${WEEKDAYS.find(item => item.value === day)?.label ?? "?"}`).join("、");
}

/**
 * 计划时间的人话：`工作日 09:30-10:10`。
 *
 * 立即执行 / 临时下发不看时间窗，这里直接标「立即」，避免运维以为它还要等到点。
 */
function scheduleSummary(task: Task): string {
  const range = task.planStart && task.planEnd ? `${task.planStart}-${task.planEnd}` : "—";
  if (task.executeMode !== "周期任务") return `立即执行 · ${range}`;
  return `${daysLabel(task.scheduleDays)} ${range}`;
}

/** 表单提交体：时间 / 执行日由选择器产出，后端再校验一次 */
function formPayload() {
  const nightOnly = taskForm.lightNightOnly;
  return {
    ...taskForm,
    // 空数组 = 每天：这里必须送空串（`null` 表示「保持原值」，清不掉已选的执行日）
    scheduleDays: taskForm.scheduleDays.join(","),
    // 没勾「仅夜间」= 时段没意义：送空串把旧时段清掉（服务端：空串 = 回板端默认）。
    // `el-time-select` 清空时给 null，这里统一成空串（`null` 表示「保持原值」，清不掉）。
    lightNightStart: nightOnly ? (taskForm.lightNightStart ?? "") : "",
    lightNightEnd: nightOnly ? (taskForm.lightNightEnd ?? "") : ""
  };
}

function tagTone(type?: string | null) {
  const map: Record<string, string> = {
    定时巡检: "blue",
    应急处置: "orange",
    定点拍照: "purple",
    夜巡任务: "purple",
    设备维护: "orange",
    地图采集: "teal"
  };
  return map[type || ""] || "";
}

async function changeStatus(task: Task, status: string) {
  if (task.taskStatus === status) return;
  // 「执行中」不是纯状态改动：必须走 dispatch 把航点 / 地图真正推给设备
  if (status === "执行中") {
    await startTask(task);
    return;
  }
  const progress = status === "已完成" ? 100 : status === "待执行" ? 0 : task.progress;
  await taskApi.updateStatus(task.id, status, progress);
  await load();
  ElMessage.info(`${task.taskCode} 状态已改为「${status}」`);
}

/** 列表视图状态下拉：走后端状态机（与看板拖动同一套 changeStatus） */
async function onStatusSelect(task: Task, event: Event) {
  const select = event.target as HTMLSelectElement;
  const status = select.value;
  if (status === task.taskStatus) return;
  try {
    await changeStatus(task, status);
  } catch (error) {
    // 失败原因 http.ts 已弹过；把下拉还原成任务真实状态，别停在未生效的值上
    select.value = task.taskStatus;
    console.error(error);
  }
}

function onDragStart(task: Task) {
  draggedId.value = task.id;
}

async function onDrop(status: string) {
  const task = tasks.value.find(item => item.id === draggedId.value);
  draggedId.value = null;
  if (task) await changeStatus(task, status);
}

// 手机端看板：卡片支持「按住拖动到其他列改状态」，拖到屏幕左右边缘时看板自动滑动；
// 没按住的横向滑动仍然可以翻列（触屏上 HTML5 draggable 不生效，所以自己接管手势）。
const kanbanRef = ref<HTMLElement | null>(null);
const boardTouch = ref(false);
let boardTouchQuery: MediaQueryList | null = null;
let boardSwipe: {
  x: number;
  y: number;
  scrollLeft: number;
  index: number;
  horizontal: boolean | null;
} | null = null;
const BOARD_SWIPE_MIN = 36;

interface CardTouchDrag {
  task: Task;
  startX: number;
  startY: number;
  x: number;
  y: number;
  activated: boolean;
  timer: number;
  scrollRaf: number;
  scrollSpeed: number;
}
let cardDrag: CardTouchDrag | null = null;
const dragGhost = ref<{ name: string; x: number; y: number } | null>(null);
const dragTargetStatus = ref("");
const dragOriginId = ref<number | null>(null);
let suppressCardClickUntil = 0;

function syncBoardTouch() {
  boardTouch.value = boardTouchQuery?.matches ?? false;
}

function nearestBoardColumn(el: HTMLElement, cols: HTMLElement[]): number {
  const left = el.getBoundingClientRect().left;
  let best = 0;
  let bestDistance = Number.POSITIVE_INFINITY;
  cols.forEach((col, index) => {
    const distance = Math.abs(col.getBoundingClientRect().left - left);
    if (distance < bestDistance) {
      bestDistance = distance;
      best = index;
    }
  });
  return best;
}

function onKanbanTouchStart(event: TouchEvent) {
  const el = kanbanRef.value;
  if (!el || event.touches.length !== 1) {
    boardSwipe = null;
    return;
  }
  const cols = Array.from(el.querySelectorAll<HTMLElement>(".kcol"));
  const touch = event.touches[0];
  boardSwipe = {
    x: touch.clientX,
    y: touch.clientY,
    scrollLeft: el.scrollLeft,
    index: cols.length ? nearestBoardColumn(el, cols) : 0,
    horizontal: null
  };
}

function onKanbanTouchMove(event: TouchEvent) {
  const el = kanbanRef.value;
  const touch = event.touches[0];
  if (!el || !touch) return;
  if (cardDrag) {
    if (cardDrag.activated) return;
    // 还没长按激活前就明显移动了：当作普通滑动（翻列 / 滚页面），取消长按拖动
    if (Math.hypot(touch.clientX - cardDrag.startX, touch.clientY - cardDrag.startY) > 10) {
      clearCardTouchDrag();
    } else {
      return;
    }
  }
  const start = boardSwipe;
  if (!start) return;
  const dx = touch.clientX - start.x;
  const dy = touch.clientY - start.y;
  if (start.horizontal === null) {
    // 先看几像素再决定方向，免得竖向滚页面被抢走
    if (Math.abs(dx) < 6 && Math.abs(dy) < 6) return;
    if (Math.abs(dx) >= Math.abs(dy) * 1.1) {
      start.horizontal = true;
      // 拖动期间先关掉吸附，否则改 scrollLeft 会被立刻弹回列边界，跟不动手指
      el.style.scrollSnapType = "none";
    } else {
      boardSwipe = null;
      return;
    }
  }
  if (!start.horizontal) return;
  event.preventDefault();
  el.scrollLeft = start.scrollLeft - dx;
}

function onKanbanTouchEnd(event: TouchEvent) {
  const start = boardSwipe;
  boardSwipe = null;
  const el = kanbanRef.value;
  if (!start || !el) return;
  if (!start.horizontal) return;
  el.style.scrollSnapType = "";
  const touch = event.changedTouches[0];
  if (!touch) return;
  const dx = touch.clientX - start.x;
  if (Math.abs(dx) < BOARD_SWIPE_MIN) {
    // 滑动不够：回到当前列
    snapBoardToColumn(el, start.index);
    return;
  }
  const cols = Array.from(el.querySelectorAll<HTMLElement>(".kcol"));
  if (!cols.length) return;
  // 拖动距离超过阈值（或拖过了半列）就去下一列 / 上一列
  const movedColumn = Math.round(el.scrollLeft / Math.max(1, cols[0].offsetWidth + 10));
  const byDirection = start.index + (dx < 0 ? 1 : -1);
  const byPosition = Math.max(0, Math.min(cols.length - 1, movedColumn));
  const target = Math.abs(dx) >= cols[0].offsetWidth * 0.5 ? byPosition : byDirection;
  snapBoardToColumn(el, Math.max(0, Math.min(cols.length - 1, target)));
}

function snapBoardToColumn(el: HTMLElement, target: number) {
  const cols = Array.from(el.querySelectorAll<HTMLElement>(".kcol"));
  if (!cols.length) return;
  const index = Math.max(0, Math.min(cols.length - 1, target));
  const left =
    cols[index].getBoundingClientRect().left - el.getBoundingClientRect().left + el.scrollLeft;
  el.scrollTo({ left, behavior: "smooth" });
}

function onKanbanTouchCancel() {
  boardSwipe = null;
  clearCardTouchDrag();
  if (kanbanRef.value) kanbanRef.value.style.scrollSnapType = "";
}

function onKanbanClickCapture(event: MouseEvent) {
  if (Date.now() < suppressCardClickUntil) {
    event.stopPropagation();
    event.preventDefault();
  }
}

function cardColumnAtPoint(x: number): string {
  const colEl = kanbanRef.value;
  if (!colEl) return "";
  const cols = Array.from(colEl.querySelectorAll<HTMLElement>(".kcol"));
  let nearest = "";
  let best = Number.POSITIVE_INFINITY;
  cols.forEach(col => {
    const rect = col.getBoundingClientRect();
    if (!rect.width) return;
    const distance = Math.abs(x - (rect.left + rect.right) / 2);
    if (distance < best) {
      best = distance;
      nearest = col.dataset.status ?? "";
    }
  });
  return nearest;
}

function updateCardDrag() {
  const d = cardDrag;
  const el = kanbanRef.value;
  if (!d?.activated || !el) return;
  const rect = el.getBoundingClientRect();
  const zone = 60;
  let speed = 0;
  if (d.x <= rect.left + zone) speed = -Math.min(1, (rect.left + zone - d.x) / zone);
  else if (d.x >= rect.right - zone) speed = Math.min(1, (d.x - (rect.right - zone)) / zone);
  d.scrollSpeed = speed * 10;
  dragTargetStatus.value = cardColumnAtPoint(d.x);
  if (Math.abs(d.scrollSpeed) > 0.1 && !d.scrollRaf) {
    d.scrollRaf = requestAnimationFrame(tickCardDragScroll);
  }
}

function tickCardDragScroll() {
  const d = cardDrag;
  const el = kanbanRef.value;
  if (!d?.activated || !el) {
    if (d) d.scrollRaf = 0;
    return;
  }
  d.scrollRaf = 0;
  if (Math.abs(d.scrollSpeed) <= 0.1) return;
  const before = el.scrollLeft;
  el.scrollLeft = before + d.scrollSpeed;
  if (el.scrollLeft === before) {
    d.scrollSpeed = 0;
    return;
  }
  updateCardDrag();
}

function onCardDragMove(event: TouchEvent) {
  const d = cardDrag;
  const touch = event.touches[0];
  if (!d?.activated || !touch) return;
  event.preventDefault();
  d.x = touch.clientX;
  d.y = touch.clientY;
  if (dragGhost.value) {
    dragGhost.value = { ...dragGhost.value, x: d.x, y: d.y };
  }
  updateCardDrag();
}

function onCardDragEnd(event: TouchEvent) {
  const d = cardDrag;
  if (!d) return;
  if (!d.activated) {
    clearCardTouchDrag();
    return;
  }
  event.preventDefault();
  suppressCardClickUntil = Date.now() + 400;
  const touch = event.changedTouches[0];
  const target = (touch && cardColumnAtPoint(touch.clientX)) || dragTargetStatus.value;
  const task = d.task;
  clearCardTouchDrag();
  if (target && target !== task.taskStatus) void changeStatus(task, target);
}

function onCardDragCancel() {
  clearCardTouchDrag();
}

function clearCardTouchDrag() {
  const d = cardDrag;
  if (!d) return;
  if (d.timer) window.clearTimeout(d.timer);
  if (d.scrollRaf) cancelAnimationFrame(d.scrollRaf);
  cardDrag = null;
  dragGhost.value = null;
  dragTargetStatus.value = "";
  dragOriginId.value = null;
  window.removeEventListener("touchmove", onCardDragMove);
  window.removeEventListener("touchend", onCardDragEnd);
  window.removeEventListener("touchcancel", onCardDragCancel);
}

function activateCardDrag() {
  const d = cardDrag;
  if (!d) return;
  d.timer = 0;
  d.activated = true;
  boardSwipe = null;
  if (kanbanRef.value) kanbanRef.value.style.scrollSnapType = "none";
  dragGhost.value = { name: d.task.taskName, x: d.x, y: d.y };
  dragTargetStatus.value = d.task.taskStatus;
  dragOriginId.value = d.task.id;
  window.addEventListener("touchmove", onCardDragMove, { passive: false });
  navigator.vibrate?.(12);
}

function onCardTouchStart(task: Task, event: TouchEvent) {
  if (!boardTouch.value || event.touches.length !== 1) return;
  const targetEl = event.target as HTMLElement | null;
  // 点在操作按钮上不进入长按拖动（否则点按钮会被当成起拖）
  if (targetEl?.closest("button, a, input, select, textarea")) return;
  clearCardTouchDrag();
  const touch = event.touches[0];
  const timer = window.setTimeout(() => activateCardDrag(), 180);
  cardDrag = {
    task,
    startX: touch.clientX,
    startY: touch.clientY,
    x: touch.clientX,
    y: touch.clientY,
    activated: false,
    timer,
    scrollRaf: 0,
    scrollSpeed: 0
  };
  window.addEventListener("touchend", onCardDragEnd);
  window.addEventListener("touchcancel", onCardDragCancel);
}

async function startTask(task: Task) {
  // dispatch 会真正下发 task_dispatch；设备离线时接口报错，状态不会被改成假「执行中」。
  // 不带 `resume` = 从起点重跑（断点会被清掉），「从断点继续」走 resumeTaskFromBreakpoint
  await taskApi.dispatch(task.id);
  await load();
  ElMessage.success(`${task.taskName} 已下发执行`);
  // 下发成功顺手打开实时监控：执行中要看的就是画面和地图位置
  openMonitor(task);
}

/** 这个任务有可用的断点吗（异常 + 服务端记下了中断时的航点） */
function resumePoint(task: Task): number | null {
  if (task.taskStatus !== "异常") return null;
  const index = task.resumeIndex;
  return typeof index === "number" && index >= 0 ? index : null;
}

/** 「P3」这种给现场看的航点标签（0 基下标 → 1 基序号） */
function resumeLabel(task: Task): string {
  const index = resumePoint(task);
  return index === null ? "" : `P${index + 1}`;
}

/**
 * 从断点继续：修复完本体故障后只跑中断点之后的航点，之前巡检过的点不再执行。
 *
 * 服务端拼 `startIndex` 下发，任务 / 任务号 / 计划都不变；断点用完就随本轮进度更新。
 */
async function resumeFromBreakpoint(task: Task) {
  const label = resumeLabel(task);
  if (!label) return;
  await ElMessageBox.confirm(
    `从 ${label} 继续「${task.taskName}」？${label} 之前的航点已经巡检过，本轮不再执行。`,
    "从断点继续",
    { type: "info", confirmButtonText: `从 ${label} 继续`, cancelButtonText: "取消" }
  );
  await taskApi.dispatch(task.id, { resume: true });
  await load();
  ElMessage.success(`${task.taskName} 已从 ${label} 继续执行`);
  openMonitor(task);
}

/** 草稿：只保存、不参与自动调度（人工「开始执行」仍可跑） */
function isDraft(task: Task) {
  return task.publishStatus === "草稿";
}

/**
 * 发布计划：之后才会到点自动执行。
 *
 * 服务端发布前会校验周期任务的时间窗与路线坐标——跑不起来的计划当场报错，
 * 而不是发布完在「待执行」里干等到退役。
 */
async function publishTask(task: Task) {
  await taskApi.publish(task.id);
  await load();
  ElMessage.success(`${task.taskCode} 已发布，将按计划时间自动执行`);
}

async function unpublishTask(task: Task) {
  await ElMessageBox.confirm(
    `确定把「${task.taskName}」撤回为草稿吗？撤回后不再按计划时间自动下发；已经下发的那一次不受影响。`,
    "撤回计划",
    { type: "warning", confirmButtonText: "撤回为草稿", cancelButtonText: "返回" }
  );
  await taskApi.unpublish(task.id);
  await load();
  ElMessage.info(`${task.taskCode} 已撤回为草稿，不再自动执行`);
}

/** 详情里的发布 / 撤回：完成后把详情行换成最新一份，不关弹窗 */
async function publishFromDetail() {
  const task = detailTask.value;
  if (!task) return;
  await publishTask(task);
  detailTask.value = tasks.value.find(item => item.id === task.id) ?? null;
}

async function unpublishFromDetail() {
  const task = detailTask.value;
  if (!task) return;
  await unpublishTask(task);
  detailTask.value = tasks.value.find(item => item.id === task.id) ?? null;
}

/**
 * 恢复已暂停的任务：走 `PUT /tasks/{id}/status`，由服务端判断
 * 「本体已受理过（有 robot_task_id）→ 5006 恢复」还是「没真正下发过 → 重新下发」。
 */
async function resumeTask(task: Task) {
  await taskApi.updateStatus(task.id, "执行中");
  await load();
  ElMessage.success(`${task.taskName} 已恢复执行`);
}

async function pauseTask(task: Task) {
  await taskApi.updateStatus(task.id, "已暂停", task.progress);
  await load();
  ElMessage.info(`${task.taskName} 已暂停`);
}

/**
 * 取消任务：把本体上挂着的任务真正收尾（服务端下发 `task_control cancel`）。
 *
 * 为什么需要：暂停只是 `5004`，本体上的导航任务会一直挂着占住导航能力，
 * 之后重新下发会被回 13897 capability busy。取消走「异常」终态，
 * 服务端 `control_action` 会把它翻译成 `cancel`（客户端用真实 task_id 发 5002）。
 */
async function cancelTask(task: Task) {
  await ElMessageBox.confirm(
    `确定取消「${task.taskName}」吗？会立即终止本体上正在执行/暂停的任务。`,
    "取消任务",
    { type: "warning", confirmButtonText: "取消任务", cancelButtonText: "返回" }
  );
  await taskApi.updateStatus(task.id, "异常", task.progress);
  await load();
  ElMessage.success(`${task.taskName} 已取消`);
}

async function removeTask(task: Task) {
  await ElMessageBox.confirm(`确定删除任务「${task.taskName}」吗？`, "删除任务", {
    type: "warning"
  });
  await taskApi.remove(task.id);
  ElMessage.success("任务已删除");
  await load();
}

function openCreate() {
  editingTaskId.value = null;
  const parkId = parks.value[0]?.id ?? 1;
  Object.assign(taskForm, {
    taskName: "",
    taskType: "定时巡检",
    executeMode: "周期任务",
    endTask: "",
    lightFill: false,
    lightLed: false,
    lightNightOnly: false,
    lightNightStart: "",
    lightNightEnd: "",
    locateRetries: 1,
    locateTimeoutSecs: 60,
    level: "常规",
    parkId,
    zoneId: zones.value.find(zone => zone.parkId === parkId)?.id ?? null,
    deviceId: devices.value[0]?.id ?? 1,
    routeId: routes.value.find(route => route.parkId === parkId)?.id ?? null,
    planStart: "09:30",
    planEnd: "10:10",
    scheduleDays: [],
    publishStatus: "已发布",
    dispatchPolicy: "按路线顺序执行",
    description: ""
  });
  taskDialog.value = true;
}

/// 仅「待执行」的任务允许修改，其余状态需先在看板中回到待执行
function openEdit(task: Task) {
  if (task.taskStatus !== "待执行") {
    ElMessage.warning("仅「待执行」的任务可以修改");
    return;
  }
  editingTaskId.value = task.id;
  Object.assign(taskForm, {
    taskName: task.taskName ?? "",
    taskType: task.taskType ?? "定时巡检",
    executeMode: task.executeMode ?? "周期任务",
    endTask: task.endTask ?? "",
    lightFill: task.lightFill === true,
    lightLed: task.lightLed === true,
    lightNightOnly: task.lightNightOnly === true,
    lightNightStart: task.lightNightStart ?? "",
    lightNightEnd: task.lightNightEnd ?? "",
    locateRetries: task.locateRetries ?? 1,
    locateTimeoutSecs: task.locateTimeoutSecs ?? 60,
    level: task.level ?? "常规",
    parkId: task.parkId ?? parks.value[0]?.id ?? 1,
    zoneId: task.zoneId ?? null,
    deviceId: task.deviceId ?? devices.value[0]?.id ?? 1,
    routeId: task.routeId ?? null,
    planStart: task.planStart ?? "09:30",
    planEnd: task.planEnd ?? "10:10",
    scheduleDays: parseScheduleDays(task.scheduleDays),
    publishStatus: task.publishStatus ?? "已发布",
    dispatchPolicy: task.dispatchPolicy ?? "按路线顺序执行",
    description: task.description ?? ""
  });
  taskDialog.value = true;
}

async function saveTask() {
  if (!taskForm.taskName.trim()) {
    ElMessage.warning("请填写任务名称");
    return;
  }
  if (!taskForm.deviceId) {
    ElMessage.warning("请选择执行设备");
    return;
  }
  // 定位容错：范围与后端一致，超范围直接拦（静默夹到边界会让现场以为配了没生效）
  if (
    !Number.isInteger(taskForm.locateRetries) ||
    taskForm.locateRetries < 0 ||
    taskForm.locateRetries > 10
  ) {
    ElMessage.warning("定位重试次数请填 0~10 的整数（0 = 不自动重试）");
    return;
  }
  if (
    !Number.isInteger(taskForm.locateTimeoutSecs) ||
    taskForm.locateTimeoutSecs < 10 ||
    taskForm.locateTimeoutSecs > 600
  ) {
    ElMessage.warning("单次定位超时请填 10~600 秒（走廊 / 长直道建议 90~180 秒）");
    return;
  }
  // 周期任务的时间窗就是调度依据：必须选完整时间段（后端同样会拒）
  if (isPeriodic.value) {
    if (!taskForm.planStart || !taskForm.planEnd) {
      ElMessage.warning("请选择计划时间段");
      return;
    }
    if (taskForm.planStart === taskForm.planEnd) {
      ElMessage.warning("计划开始与结束时间不能相同");
      return;
    }
  }
  const editingId = editingTaskId.value;
  if (editingId !== null) {
    await taskApi.update(editingId, formPayload());
    taskDialog.value = false;
    editingTaskId.value = null;
    ElMessage.success("任务已更新");
    await load();
    return;
  }
  await taskApi.create(formPayload());
  taskDialog.value = false;
  viewMode.value = "board";
  if (taskForm.publishStatus === "草稿") {
    ElMessage.success("计划已存为草稿：发布之后才会按时段自动执行");
  } else {
    ElMessage.success(
      isPeriodic.value ? "任务已创建，将在配置的时间段内自动下发" : "任务已创建并下发"
    );
  }
  await load();
}

// ---------------- 详情分区折叠 ----------------
//
// 详情里 6 块内容（地图/视频、任务信息、呼叫、航点序列、录像、照片）叠在一起
// 太长，一开详情就要滚半天。每块标题可点折叠（`components/FoldSection.vue`），
// 顶部再给一个「全部折叠 / 全部展开」。
//
// 版面按「地图优先」排：第一块就是实时地图（视频缩在它右上角画中画），后面才是文字。
// 「任务事件」不在这 6 块里 —— 它是正文右侧的常驻栏（`eventsRail`），看地图时不用
// 滚下去找。默认只展开「地图/视频 + 呼叫」：「任务信息」虽然已改成多列网格（不再
// 一屏），但它是静态快照（执行状态 / 进度在地图的 chip 里也有），序列 / 录像 / 照片
// 是翻旧账时才看的 —— 都默认收起。条数写在标题里（「任务照片（12）」），收起也不会把
// 「有没有东西」藏起来。
const FOLD_KEYS = ["live", "info", "alerts", "call", "sequence", "recordings", "photos"] as const;
type FoldKey = (typeof FOLD_KEYS)[number];
const foldOpen = reactive<Record<FoldKey, boolean>>({
  live: true,
  info: false,
  alerts: true,
  call: true,
  sequence: false,
  recordings: false,
  photos: false
});
/** 全部收起时，顶部按钮换成「全部展开」 */
const allFolded = computed(() => FOLD_KEYS.every(key => !foldOpen[key]));

function toggleAllFolds() {
  const next = allFolded.value;
  for (const key of FOLD_KEYS) foldOpen[key] = next;
}

// 照片区默认收起：4G 上别为了看不见的缩略图先拉 8 张，展开时才取
watch(
  () => foldOpen.photos,
  open => {
    if (open && detailPhotos.value.length && photoRequested.value === 0) void loadPhotoThumbs();
  }
);

async function openDetail(task: Task) {
  detailTask.value = task;
  detailSnapshot.value = null;
  detailSnapshotVersion.value = -1;
  // 路线快照不在列表里（见 `loadRouteSnapshot`）：打开时取一次单条任务
  void loadRouteSnapshot("detail", task.id);
  detailEvents.value = [];
  detailAlerts.value = [];
  detailPhotos.value = [];
  stopRecordingPullPoll();
  void stopWebPhone("切换任务");
  revokeAllPhotoUrls();
  detailVisible.value = true;
  // 地图上的「本体规划路径」立刻拉一次（不等 2s 定时器）
  void refreshPath();
  await refreshDetail(task.id);
}

/** 拉取详情（任务行 + 事件流 + 录像 + 照片）；任务已被删除时关掉弹窗 */
async function refreshDetail(taskId: number, silent = false) {
  const options = silent ? { silent: true } : undefined;
  const [events, alerts, recordings, photos] = await Promise.all([
    taskApi.events(taskId, options).catch(() => {
      // 事件流取不到不影响详情主体（例如旧任务没有事件记录）
      detailEvents.value = [];
    }),
    taskApi.alerts(taskId, options).catch(() => {
      // 告警列表取不到不影响详情主体（旧任务 / 服务端还没升级）
      detailAlerts.value = [];
    }),
    recordingApi.list(taskId, options).catch(() => {
      // 旧任务没有录像 / 服务端还没升级：当作没有，不打扰操作员
      detailRecordings.value = [];
    }),
    photoApi.list(taskId, options).catch(() => {
      // 同上：没有照片 / 服务端还没升级都当作没有
      detailPhotos.value = [];
    })
  ]);
  // 成功分支必须显式回填：`.catch` 里只处理失败，结果值不会自己落到 ref 上
  // （加录像/照片时把它写成了 `const [, recordings, photos]`，任务事件整段空了）
  if (Array.isArray(events)) detailEvents.value = events;
  if (Array.isArray(alerts)) detailAlerts.value = alerts;
  if (Array.isArray(recordings)) detailRecordings.value = recordings;
  if (Array.isArray(photos)) {
    const before = detailPhotos.value.map(photo => photo.id).join(",");
    detailPhotos.value = photos;
    // 换任务 / 新照片回传：重新按需取缩略图（照片区收起时先不取：展开那条 watch 再拉，
    // 4G 上别为看不见的缩略图先掏带宽）
    if (before !== photos.map(photo => photo.id).join(",")) {
      photoRequested.value = 0;
      if (foldOpen.photos) void loadPhotoThumbs();
    }
  }
}

// ---------------- 远程呼叫（人工喊话） ----------------
//
// 链路：本页 → `POST /tasks/{id}/call` → 设备客户端 → 板端 `/api/speak/call`
// → 聆思 FIFO 的 `call 0|1 <内容>`（见 `backpack_dashboard/backend/speak.py`）。
// 与路线里的「语音播报」区别只有两点：**不去重**（同一句话可以再喊一遍）、内容现填。

const callText = ref("");
/** 循环秒数：0 = 只说一遍；> 0 = 循环播这么久（板端上限 600s） */
const callLoopSeconds = ref(0);
const callBusy = ref(false);

/**
 * 下发一次呼叫；内容校验与路线编辑器同一份（`@/utils/speak`）。
 * 板端只会默默丢字符 + 截断，所以这里先把不合规的内容当场报出来。
 * 设备客户端不在线时服务端直接报错（不会假成功）。
 */
async function sendCall() {
  const task = detailTask.value;
  if (!task) return;
  const { text, error } = normalizeSpeakText(callText.value);
  if (!text) {
    ElMessage.warning(error || "呼叫内容不能为空");
    return;
  }
  callText.value = text;
  callBusy.value = true;
  try {
    await taskApi.call(task.id, text, callLoopSeconds.value);
    ElMessage.success(
      callLoopSeconds.value > 0
        ? `已呼叫：${text}（循环 ${callLoopSeconds.value}s，别忘了点「停止」）`
        : `已呼叫：${text}`
    );
    // 服务端写了一条 `call` 任务事件：刷新后详情里能看到“谁在什么时候喊了什么”
    void refreshDetail(task.id);
  } finally {
    callBusy.value = false;
  }
}

/** 停止呼叫（板端单通道，航点上正在循环的播报也会一起停——这正是操作员要的） */
async function stopCall() {
  const task = detailTask.value;
  if (!task) return;
  callBusy.value = true;
  try {
    await taskApi.callStop(task.id);
    ElMessage.info("已下发「停止呼叫」");
  } finally {
    callBusy.value = false;
  }
}

// ---------------- 电话（对讲） ----------------
//
// 网页直连：本页 → WS `/api/devices/{id}/audio/ws` → 平台 → 设备客户端（当板端的
// 本机 UDP 对端）→ 板端 voice_call。协议与带宽见 `usePhoneCall.ts` /
// `business/docs/phone-intercom.md`。

/**
 * 网页直连对讲：音频经设备客户端中继（浏览器发不了裸 UDP），不需要填 IP。
 * 板端 FIFO / UDP 只有一路，所以同一时间只能有一个页面在说话。
 */
/**
 * 网页对讲依赖 AudioWorklet + 麦克风，两者都只在安全上下文（https / localhost /
 * 浏览器白名单）可用。http + 明文 IP 打开时按钮要禁用并给出开启办法，否则一点就报
 * 「Cannot read properties of undefined (reading 'addModule')」。
 */
const callSupport = phoneCallSupport();
const pageOrigin = typeof location === "undefined" ? "" : location.origin;

const {
  active: webPhoneActive,
  connecting: webPhoneConnecting,
  muted: webPhoneMuted,
  status: webPhoneStatus,
  error: webPhoneError,
  stats: webPhoneStats,
  start: startWebPhone,
  stop: stopWebPhone,
  setMuted: setWebPhoneMuted
} = usePhoneCall();

async function toggleWebPhone() {
  const device = deviceOf(detailTask.value);
  if (!device) {
    ElMessage.warning("任务未绑定执行设备，无法通话");
    return;
  }
  if (webPhoneActive.value || webPhoneConnecting.value) {
    await stopWebPhone("挂断");
    return;
  }
  await startWebPhone({ deviceId: device.id });
}

/** 相机短名（照片 / 录像列表共用）：`cam0` → 「左前」 */
function cameraName(value?: string | null) {
  const camera = String(value ?? "").trim();
  return (
    {
      dogcam: "前置",
      dogcam720: "前置",
      "dog-ipcam": "红外",
      cam0: "左前",
      cam1: "右前",
      cam2: "右后",
      cam3: "左后"
    }[camera] ?? camera
  );
}

/** 照片标注：「航点3 · P3 · 前置」 */
function photoLabel(item: TaskPhoto) {
  const name = item.pointName?.trim();
  return `航点${item.pointIndex + 1}${name ? ` · ${name}` : ""} · ${cameraName(item.camera)}`;
}

/** 取一张照片的字节（带 Bearer），缓存成 objectURL；失败返回空串 */
async function ensurePhotoUrl(item: TaskPhoto) {
  const cached = photoUrls.get(item.id);
  if (cached) return cached;
  const blob = await photoApi.blob(item.id);
  const url = URL.createObjectURL(blob);
  photoUrls.set(item.id, url);
  return url;
}

/** 按需取缩略图：默认只取前 `PHOTO_THUMBS` 张（4G 上别一次拉几十张） */
async function loadPhotoThumbs(force = false) {
  if (photoLoading.value) return;
  const limit = force ? detailPhotos.value.length : Math.min(PHOTO_THUMBS, detailPhotos.value.length);
  const pending = detailPhotos.value.slice(photoRequested.value, limit);
  if (!pending.length) return;
  photoLoading.value = true;
  try {
    for (const item of pending) {
      await ensurePhotoUrl(item).catch(() => "");
      photoRequested.value = Math.max(photoRequested.value, detailPhotos.value.indexOf(item) + 1);
    }
  } finally {
    photoLoading.value = false;
  }
}

/** 点开大图（同一张图用同一份 Blob，别为了看图再下一次） */
async function openPhoto(item: TaskPhoto) {
  photoViewing.value = item;
  photoDialog.value = true;
  try {
    await ensurePhotoUrl(item);
  } catch {
    // http.ts 已经弹过错误提示（弱网 / 文件被清理）：别让弹窗停在「正在取照片…」
    photoDialog.value = false;
    photoViewing.value = null;
  }
}

function closePhotoDialog() {
  photoViewing.value = null;
}

/** 下载原图：Blob → `<a download>`，文件名带航点与相机，方便归档 */
async function downloadPhoto(item: TaskPhoto) {
  let blob: Blob;
  try {
    blob = await photoApi.blob(item.id);
  } catch {
    return; // http.ts 已经弹过提示（弱网 / 文件被清理）
  }
  const link = document.createElement("a");
  link.href = URL.createObjectURL(blob);
  const suffix = item.fileName.replace(/^.*\./, "");
  // 文件名里不能有路径分隔符与 Windows 保留字符：统一换成下划线
  link.download = `${item.taskCode}-${photoLabel(item)}.${suffix || "jpg"}`.replace(
    /[\\/:*?"<>|]/g,
    "_"
  );
  link.click();
  URL.revokeObjectURL(link.href);
}

async function removePhoto(item: TaskPhoto) {
  try {
    await ElMessageBox.confirm(
      `删除这张照片（${photoLabel(item)}，${recordingSize(item.fileSize)}）？平台侧删除不可恢复。`,
      "删除照片",
      { type: "warning", confirmButtonText: "删除", cancelButtonText: "取消" }
    );
  } catch {
    return;
  }
  await photoApi.remove(item.id);
  revokePhotoUrl(item.id);
  detailPhotos.value = detailPhotos.value.filter(photo => photo.id !== item.id);
  ElMessage.success("照片已删除");
}

function revokePhotoUrl(id: number) {
  const url = photoUrls.get(id);
  if (url) {
    URL.revokeObjectURL(url);
    photoUrls.delete(id);
  }
}

/**
 * 关详情：先收掉网页对讲（板端 FIFO 单通道，不收会让狗一直停在 phone 模式），
 * 再释放照片的 objectURL。
 */
function onDetailClosed() {
  void stopWebPhone("关闭详情");
  revokeAllPhotoUrls();
}

/** 关详情 / 换任务：所有 objectURL 一起释放（一次巡检几十张，不释放会一直占内存） */
function revokeAllPhotoUrls() {
  for (const [id] of photoUrls) revokePhotoUrl(id);
  photoRequested.value = 0;
}

/** 录像的大小（服务端回的是字节数） */
function recordingSize(bytes: number) {
  if (!bytes) return "—";
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function recordingDuration(seconds: number) {
  if (!seconds) return "—";
  const total = Math.round(seconds);
  const minutes = Math.floor(total / 60);
  return minutes ? `${minutes}分${total % 60}秒` : `${total}秒`;
}

/** 「航段3→4」/「航点3 · P3」/ 旧数据的「全程录像」 */
function recordingLabel(item: TaskRecording) {
  // 多选相机时同一航点/同一段会有多段录像，必须把相机标出来，否则看着像重复
  const camera = item.camera ? ` · ${cameraName(item.camera)}` : "";
  // `task` 是 2026-11-26 之前的老「全程录像」（整条任务一条流），只在老数据里出现
  if (item.scope === "task") return `全程录像${camera}`;
  if (item.scope === "leg") {
    const name = item.pointName?.trim() || `航段${item.pointIndex + 1}→${item.pointIndex + 2}`;
    return `${name} 录像${camera}`;
  }
  const name = item.pointName?.trim();
  return `航点${item.pointIndex + 1}${name ? ` · ${name}` : ""} 录像${camera}`;
}

/** 关弹窗：播放地址带 `?pt=` 令牌，留着没用 */
function revokeRecordingUrl() {
  recordingUrl.value = "";
}

/** `<video>` 自己报错：文件被清理 / 超出留存期 / 令牌过期 */
function onRecordingError() {
  ElMessage.error("这段录像打不开：文件可能已被清理或超出留存期");
}

/**
 * 播放一段录像：先换一个只对这一条有效的 `?pt=` 令牌，再把地址交给 `<video>`。
 *
 * 以前是先把整段（37~64MB）取成 Blob 再 `createObjectURL`：弱网下要等几十秒到几分钟、
 * axios 还有 120s 硬超时，现场看到的就是「点了一点反应都没有」。直连 Range 流是秒开，
 * 还能拖进度条；令牌 10 分钟过期，过期后重点一次即可。
 */
async function playRecording(item: TaskRecording) {
  revokeRecordingUrl();
  recordingPlaying.value = item;
  recordingDialog.value = true;
  // 只覆盖「换令牌」这一小步：真正的拉流交给浏览器，边下边播
  recordingLoading.value = true;
  try {
    const link = await recordingApi.play(item.id);
    recordingUrl.value =
      `${apiBaseUrl()}/recordings/${item.id}/file?pt=` + encodeURIComponent(link.token);
  } catch {
    // http.ts 已经弹过错误提示（弱网 / 文件被清理 / 计划已被删且无权限）
    recordingDialog.value = false;
    recordingPlaying.value = null;
  } finally {
    recordingLoading.value = false;
  }
}

function closeRecordingDialog() {
  revokeRecordingUrl();
  recordingPlaying.value = null;
}

/* ---------------- 按需回传板端录像 ---------------- */

/** 「回传录像」下发后轮询详情列表的定时器（传上来一段就多一行） */
let recordingPullTimer = 0;
const pullingRecordings = ref(false);

function stopRecordingPullPoll() {
  if (recordingPullTimer) {
    window.clearInterval(recordingPullTimer);
    recordingPullTimer = 0;
  }
}

/**
 * 让设备把板端攺着的录像回传上来。
 *
 * 2026-11-25 起录像**不再自动回传**（任务终态 / 客户端启动都只留在板端
 * `RECORD_DIR`），要看录像就点一下这个：下发给设备执行 `回传录像`，板端从自己的
 * 目录里逐段上传，**传成功才删板端文件**。
 *
 * 这是长任务（4G 上一段几分钟，几百 MB 要几十分钟），下发接口只回「已下发」，
 * 所以这里轻量轮询录像列表（只拉 /recordings，不整页刷新），传上来一段就多一行。
 */
async function pullRecordings() {
  const task = detailTask.value;
  if (!task) return;
  const device = deviceOf(task);
  if (!device) {
    ElMessage.warning("这条任务没有绑定设备，无法回传录像");
    return;
  }
  pullingRecordings.value = true;
  try {
    const res = await deviceApi.command(device.id, "回传录像");
    if (!res.wsDelivered) {
      ElMessage.warning(`${device.deviceId} 未连接，回传指令沒有送达`);
      return;
    }
    ElMessage.success(
      "已下发「回传录像」：板端开始上传，录像会陆续出现在列表里（大文件可能要几分钟）"
    );
    // 轮询录像列表：10s 一次、最多 6 分钟（够 4G 传完一两段；不够就再点一次）
    stopRecordingPullPoll();
    let tries = 0;
    recordingPullTimer = window.setInterval(() => {
      tries += 1;
      const taskId = detailTask.value?.id;
      if (!detailVisible.value || !taskId || tries > 36) {
        stopRecordingPullPoll();
        return;
      }
      void recordingApi
        .list(taskId)
        .then(list => {
          if (Array.isArray(list)) detailRecordings.value = list;
        })
        .catch(() => undefined);
    }, 10000);
  } finally {
    pullingRecordings.value = false;
  }
}

async function removeRecording(item: TaskRecording) {
  try {
    await ElMessageBox.confirm(
      `删除${recordingLabel(item)}（${recordingSize(item.fileSize)}）？板端文件已回传后删除，平台侧删除不可恢复。`,
      "删除录像",
      { type: "warning", confirmButtonText: "删除", cancelButtonText: "取消" }
    );
  } catch {
    return;
  }
  await recordingApi.remove(item.id);
  detailRecordings.value = detailRecordings.value.filter(record => record.id !== item.id);
  ElMessage.success("录像已删除");
}

function editFromDetail() {
  const task = detailTask.value;
  if (!task) return;
  detailVisible.value = false;
  openEdit(task);
}

// 详情优先用下发时冻结的路线快照（`loadRouteSnapshot` 异步取回）；没有快照才退回当前路线。
const detailRoute = computed(() => routeOf(detailTask.value, detailSnapshot.value));

/**
 * 闭环与否以**下发时那份 `routeData`** 为准。
 *
 * `Route.loopMode` 是路线行上的冗余字段：路线被改过 / 被删后，用它会把历史任务的
 * 「跑完去哪」算成当前路线（2026-12-14 现场就是改过路线后回看旧任务）。
 */
const detailLoopMode = computed(() => {
  const route = detailRoute.value;
  return route ? parseRouteData(route.routeData).loop : "";
});

/**
 * 本轮被跳过的航点（人看的那句话）：`P2 新航点2、P5`。
 *
 * 下标是 0 基（= `routeData.points` 下标）：路线上找不到（路线改过 / 临时路径）时退回
 * 「第 N 个航点」，别显示成空白。
 */
function skippedLabels(task: Task): string {
  const indexes = task.skippedWaypointIndexes ?? [];
  if (!indexes.length) return "";
  const data = detailRoute.value ? parseRouteData(detailRoute.value.routeData) : null;
  return indexes
    .map(index => {
      const point = data?.points[index];
      return point?.name ? `P${index + 1} ${point.name}` : `第 ${index + 1} 个航点`;
    })
    .join("、");
}

/** 任务对应的执行设备（实时位置 / 电量 / 定位状态），来自设备列表轮询 */
function deviceOf(task: Task | null): Device | null {
  if (!task?.deviceId) return null;
  return devices.value.find(device => device.id === task.deviceId) ?? null;
}

/**
 * 取一条任务的路线快照（单条任务接口，`/tasks/{id}`）。
 *
 * 只在打开监控 / 详情时调：列表里没有这一列（见 `detailSnapshot` 的注释）。
 * 快照冻结的是**下发时那份坐标**，所以打开弹窗期间不用轮询。
 */
async function loadRouteSnapshot(target: "detail" | "monitor", taskId: number) {
  if (snapshotInFlight[target] === taskId) return;
  snapshotInFlight[target] = taskId;
  let snapshot: RouteSnapshot | null = null;
  let version = -1;
  try {
    const fresh = await taskApi.get(taskId, { silent: true });
    snapshot = fresh.routeSnapshot ?? null;
    version = fresh.routeSnapshotVersion ?? 0;
  } catch {
    // 取不到不影响地图：退回当前路线，别为一条展示数据弹错。
    // 不动已加载的版本号：下一轮轮询发现版本对不上还会再试。
    return;
  } finally {
    if (snapshotInFlight[target] === taskId) snapshotInFlight[target] = null;
  }
  // 打开期间又切了别的任务：晚到的响应不能盖掉现在这条
  if (target === "detail") {
    if (detailTask.value?.id === taskId) {
      detailSnapshot.value = snapshot;
      detailSnapshotVersion.value = version;
    }
  } else if (monitorTaskId.value === taskId) {
    monitorSnapshot.value = snapshot;
    monitorSnapshotVersion.value = version;
  }
}

function routeOf(task: Task | null, snapshotOverride?: RouteSnapshot | null): Route | null {
  if (!task) return null;
  const current = task.routeId
    ? (routes.value.find(route => route.id === task.routeId) ?? null)
    : null;
  const snapshot = snapshotOverride ?? task.routeSnapshot;
  // 没有快照（老任务 / 临时路径）/ 快照里没坐标 → 照旧用当前那份路线
  if (!snapshot?.routeData) return current;
  const base: Route = current ?? {
    id: snapshot.routeId ?? 0,
    routeCode: snapshot.routeCode ?? "",
    routeName: snapshot.routeName ?? task.taskName,
    parkId: task.parkId ?? null,
    parkName: null,
    zoneId: null,
    zoneName: null,
    status: "",
    version: "",
    loopMode: "",
    defaultSpeed: 1,
    routeDescription: null,
    routeData: null,
    pointCount: 0,
    distanceM: 0,
    durationS: 0,
    batteryPct: 0,
    publishedAt: null,
    mapVersionId: snapshot.mapVersionId ?? null,
    mapStatus: null,
    createdAt: "",
    updatedAt: "",
    usedTaskCount: 0
  };
  // ⚠️ 坐标以快照为准：路线发布后还能拖点 / 换朝向 / 重排，地图不能跟着变
  // （2026-12-14 现场：路线 11:29 改过，回看 11:15 那轮就像「规划只到半路」）。
  return {
    ...base,
    routeData: JSON.stringify(snapshot.routeData),
    mapVersionId: snapshot.mapVersionId ?? base.mapVersionId
  };
}

/**
 * 任务执行要看的图：路线冻结的地图 → 本体当前载图 → 园区地图基线。
 *
 * 优先路线地图：下发到本体的航点坐标就是按这张图换算的，拿别的图会把点位画歪。
 */
function mapOf(
  task: Task | null,
  snapshot?: RouteSnapshot | null
): MapVersion | null {
  if (!task) return null;
  const park = parks.value.find(item => item.id === task.parkId);
  const candidates = [
    snapshot?.mapVersionId ?? null,
    routeOf(task, snapshot)?.mapVersionId,
    deviceOf(task)?.activeMapId,
    park?.mapVersionId
  ];
  for (const id of candidates) {
    if (!id) continue;
    const found = maps.value.find(map => map.id === id);
    if (found) return found;
  }
  return null;
}

/** 监控弹窗里的任务：始终从轮询结果取最新一行，进度 / 阶段才是实时的 */
const monitorTask = computed(
  () => tasks.value.find(task => task.id === monitorTaskId.value) ?? null
);

function openMonitor(task: Task) {
  monitorTaskId.value = task.id;
  monitorVisible.value = true;
  monitorSnapshot.value = null;
  monitorSnapshotVersion.value = -1;
  void loadRouteSnapshot("monitor", task.id);
  void refreshPath();
}

/**
 * 本体自己规划的路径 + 执行期位姿（只有任务在跑时才有）。
 *
 * 与 `devices.position`（心跳 10s）分开轮询：这份是 1Hz 的，地图上的狗才不是
 * 每 10s 瞬移一次；任务终态 / 弹窗关掉就清空。
 */
const livePath = ref<BodyPath | null>(null);
let pathTimer = 0;

/** 执行中的任务：能看实时监控（视频走背包前置，地图位置由轮询驱动） */
function isRunning(task: Task) {
  return task.taskStatus === "执行中" || task.taskStatus === "已暂停";
}

const detailSequence = computed(() => {
  const route = detailRoute.value;
  if (!route) return [];
  const data = parseRouteData(route.routeData);
  return data.points.map((point, index) => {
    const leg = data.legs[index];
    return {
      name: `P${index + 1} ${point.name}`,
      actions: point.actions.map(action => action.type).join(" / ") || "无动作",
      leg: leg
        ? leg.actions.map(action => action.type).join(" / ") || "静默通行"
        : data.loop === "闭环"
          ? "闭环返航"
          : "—"
    };
  });
});

function openRoutePlanner() {
  if (!detailRoute.value) return;
  detailVisible.value = false;
  router.push({ path: "/routes", query: { routeId: detailRoute.value.id } });
}

async function sendFromDetail(command: string) {
  const task = detailTask.value;
  if (!task) return;
  if (command === "start") {
    await taskApi.dispatch(task.id);
    ElMessage.success("任务已下发执行");
  } else if (command === "continue") {
    await taskApi.dispatch(task.id, { resume: true });
    ElMessage.success(`任务已从 ${resumeLabel(task)} 继续执行`);
  } else if (command === "resume") {
    await taskApi.updateStatus(task.id, "执行中");
    ElMessage.success("任务已恢复执行");
  } else {
    await taskApi.updateStatus(task.id, "已暂停", task.progress);
    ElMessage.info("任务已暂停");
  }
  detailVisible.value = false;
  await load();
  // 「开始执行 / 重新下发 / 从断点继续」后直接进监控：和看板上的执行按钮保持一致
  if (command === "start" || command === "continue") openMonitor(task);
}

function clickStat(status: string) {
  activeStatus.value = status;
  viewMode.value = "table";
}

function clickStatusBadge(status: string) {
  activeStatus.value = status;
}

/** 自动刷新周期（毫秒）：任务进度由设备 5s 上报一次，页面同步即可 */
const REFRESH_MS = 5000;
/**
 * 本体规划路径 / 执行期位姿的刷新周期（毫秒）。
 *
 * 比上面快一档：路径由本体 1Hz 推上来、位姿也是 1Hz，5s 一拉的话地图上的狗就是
 * 5s 跳一次，看不出「实时」（见 `components/TaskLiveMap.vue`）。只在监控 / 详情
 * 弹窗打开、且任务正在跑时才请求，关掉就停。
 */
const PATH_REFRESH_MS = 2000;
const lastRefreshed = ref("");
const liveRefreshing = ref(false);
/**
 * 最近一次拉数据的失败原因（`""` = 正常）。
 *
 * 以前自动刷新失败是**静默**的（只在 console 里），页面就停在一份空列表上，
 * 看着像「这台设备没有计划」——排查时极易误判（尤其 http/https 两个源各有一份登录态时）。
 */
const liveError = ref("");
let refreshTimer = 0;

function stampNow() {
  lastRefreshed.value = new Date().toLocaleTimeString("zh-CN", { hour12: false });
}

/**
 * 轮询任务数据（看板 / 列表 / 详情 / 监控共用）。
 *
 * 除了 `tasks` + `stats`，每轮也拉一次 `devices`：任务监控要的实时位置 / 电量 /
 * 定位状态都在设备行上（`position` 由心跳 10s 上报），这样才能在任务页看到
 * 机器狗走到哪了。视频不走这里（统一由背包前置 `dogcam` 提供，与实时视频同源），
 * 设备/园区/路线/地图这类台账只在建任务时用，不重复拉。
 */
async function refreshLive() {
  // 页面在后台 / 编辑弹窗打开时先不抢刷新，避免把用户正在改的上下文顶掉
  if (document.hidden || taskDialog.value || liveRefreshing.value) return;
  liveRefreshing.value = true;
  try {
    // 5s 一轮的后台轮询：失败静默（页面自己有 `liveError` 留痕），
    // 否则断网时 3 个并发请求每轮弹 3 条、一分钟刷几十个 toast
    const silent = { silent: true };
    const [taskList, statsData, alertSummaryList, deviceList] = await Promise.all([
      taskApi.list(undefined, silent),
      taskApi.stats(silent),
      taskApi.alertSummary(silent),
      deviceApi.list(undefined, silent)
    ]);
    tasks.value = taskList;
    stats.value = statsData;
    alertSummaries.value = Object.fromEntries(
      (alertSummaryList ?? []).map(item => [item.taskId, item])
    );
    devices.value = deviceList;
    liveError.value = "";
    stampNow();
    // 监控弹窗里的任务被删了就直接关掉，避免停在一份过期数据上；还在的话看这一轮
    // 有没有重新下发过（快照版本号变了）→ 重取单条任务换掉地图上的路线。
    if (monitorVisible.value && monitorTaskId.value !== null) {
      const fresh = taskList.find(item => item.id === monitorTaskId.value);
      if (!fresh) {
        monitorVisible.value = false;
        monitorTaskId.value = null;
      } else if ((fresh.routeSnapshotVersion ?? 0) !== monitorSnapshotVersion.value) {
        void loadRouteSnapshot("monitor", fresh.id);
      }
    }
    if (detailVisible.value && detailTask.value) {
      const fresh = taskList.find(item => item.id === detailTask.value?.id);
      if (!fresh) {
        // 任务被删了（或不在当前账号可见范围）：关掉弹窗
        detailVisible.value = false;
        detailTask.value = null;
        return;
      }
      detailTask.value = fresh;
      if ((fresh.routeSnapshotVersion ?? 0) !== detailSnapshotVersion.value) {
        void loadRouteSnapshot("detail", fresh.id);
      }
      await refreshDetail(fresh.id, true);
    }
  } catch (error) {
    // 不弹窗刷屏，但要在页面上留痕：空列表 + 没有提示会被误判成「这里没有计划」
    liveError.value =
      error instanceof Error ? error.message : "网络异常或登录已失效";
  } finally {
    liveRefreshing.value = false;
  }
}

/**
 * 拉一次「本体自己规划的路径 + 执行期位姿」。
 *
 * 只在监控 / 详情弹窗打开、且任务正在跑的时候拉：本体只在任务执行期间推
 * `1405/1407/1401`，空闲时拉也只会拿到空数组。任务号一起传下去 —— 后端按它认领，
 * 对不上（上一轮巡检的残留）就返回空，不会把旧路径画在新任务的地图上。
 */
async function refreshPath() {
  const task = monitorVisible.value ? monitorTask.value : detailVisible.value ? detailTask.value : null;
  if (!task || !isRunning(task)) {
    livePath.value = null;
    return;
  }
  const device = deviceOf(task);
  if (!device) {
    livePath.value = null;
    return;
  }
  try {
    livePath.value = await deviceApi.bodyPath(device.id, task.taskCode, { silent: true });
  } catch {
    // 路径是页面上的「锦上添花」：拉不到就当没有，不要弹窗打断监控
    livePath.value = null;
  }
}

onMounted(async () => {
  boardTouchQuery = window.matchMedia("(max-width: 900px), (pointer: coarse)");
  syncBoardTouch();
  boardTouchQuery.addEventListener?.("change", syncBoardTouch);
  await load();
  stampNow();
  refreshTimer = window.setInterval(() => void refreshLive(), REFRESH_MS);
  pathTimer = window.setInterval(() => void refreshPath(), PATH_REFRESH_MS);
});

onBeforeUnmount(() => {
  clearCardTouchDrag();
  boardTouchQuery?.removeEventListener?.("change", syncBoardTouch);
  boardTouchQuery = null;
  window.clearInterval(refreshTimer);
  window.clearInterval(pathTimer);
  stopRecordingPullPoll();
  revokeRecordingUrl();
});</script>

<template>
  <div>
    <PageHeader title="计划管理" subtitle="巡检计划的创建、下发、执行跟踪与看板协作">
      <template #actions>
        <button class="btn primary" @click="openCreate">
          <AppIcon name="plus" />新建计划
        </button>
      </template>
    </PageHeader>

    <div
      v-if="liveError"
      class="card"
      style="
        margin-bottom: 10px;
        padding: 10px 14px;
        border-color: #fecaca;
        background: #fef2f2;
        color: #b91c1c;
        font-size: 12.5px;
        display: flex;
        gap: 8px;
        align-items: center;
      "
    >
      <AppIcon name="warn" />
      <span>
        数据刷新失败：{{ liveError }}（页面显示的可能不是最新的；每
        {{ REFRESH_MS / 1000 }}s 自动重试）
      </span>
    </div>

    <div class="stat-strip">
      <div
        class="stat-tab"
        :class="{ on: activeStatus === '全部' }"
        @click="clickStat('全部')"
      >
        <div class="st-label"><i style="background: #0284c7" />计划总数</div>
        <div class="st-val">{{ stats.total }} <small>项</small></div>
      </div>
      <div
        v-for="column in columns"
        :key="column.key"
        class="stat-tab"
        :class="{ on: activeStatus === column.key }"
        @click="clickStat(column.key)"
      >
        <div class="st-label"><i :style="{ background: column.color }" />{{ column.key }}</div>
        <div class="st-val">{{ countOf(column.key) }} <small>项</small></div>
      </div>
    </div>

    <div class="toolbar">
      <span v-if="activeStatus !== '全部'" class="tag blue">
        当前筛选：{{ activeStatus }}
        <button
          style="border: 0; background: transparent; color: inherit; cursor: pointer"
          @click="activeStatus = '全部'"
        >
          ×
        </button>
      </span>
      <div class="sep" />
      <div class="seg">
        <button :class="{ on: viewMode === 'board' }" @click="viewMode = 'board'">
          <AppIcon name="board" />看板视图
        </button>
        <button :class="{ on: viewMode === 'table' }" @click="viewMode = 'table'">
          <AppIcon name="list" />列表视图
        </button>
      </div>
      <span class="muted live-hint" title="任务进度由设备每 5s 上报，页面同步轮询">
        <i class="live-dot" />实时 {{ REFRESH_MS / 1000 }}s
        <template v-if="lastRefreshed"> · 上次 {{ lastRefreshed }}</template>
      </span>
    </div>

    <div v-if="viewMode === 'table' && tasks.length" class="toolbar tasks-filterbar">
      <div class="search">
        <AppIcon name="search" />
        <input
          v-model="tableFilter.keyword"
          class="input"
          placeholder="搜索计划编号 / 名称 / 设备 / 路线 / 园区"
          title="按计划编号、名称、设备、路线、园区、区域、类型搜索"
        />
      </div>
      <select
        v-model="activeStatus"
        class="select"
        style="width: 130px"
        title="按执行状态筛选"
      >
        <option value="全部">全部状态</option>
        <option v-for="status in statusOptions" :key="status" :value="status">
          {{ status }}
        </option>
      </select>
      <select
        v-model="tableFilter.publishStatus"
        class="select"
        style="width: 130px"
        title="按发布状态筛选"
      >
        <option value="全部">全部发布状态</option>
        <option v-for="status in PUBLISH_STATUSES" :key="status" :value="status">
          {{ status }}
        </option>
      </select>
      <select
        v-model="tableFilter.taskType"
        class="select"
        style="width: 130px"
        title="按计划类型筛选"
      >
        <option value="全部">全部类型</option>
        <option v-for="type in TASK_TYPES" :key="type" :value="type">{{ type }}</option>
      </select>
      <select
        v-model="tableFilter.executeMode"
        class="select"
        style="width: 130px"
        title="按执行模式筛选"
      >
        <option value="全部">全部执行模式</option>
        <option v-for="mode in EXECUTE_MODES" :key="mode" :value="mode">{{ mode }}</option>
      </select>
      <select
        v-model="tableFilter.parkId"
        class="select"
        style="width: 140px"
        title="按园区筛选"
      >
        <option value="全部">全部园区</option>
        <option v-for="park in parks" :key="park.id" :value="String(park.id)">
          {{ park.parkName }}
        </option>
      </select>
      <select
        v-model="tableFilter.deviceId"
        class="select"
        style="width: 150px"
        title="按执行设备筛选"
      >
        <option value="全部">全部设备</option>
        <option v-for="device in filterDeviceOptions" :key="device.id" :value="String(device.id)">
          {{ device.deviceId }}
        </option>
      </select>
      <button v-if="hasTableFilter" class="btn sm" title="清空列表视图的全部查询条件" @click="resetTableFilters()">
        <AppIcon name="close" />重置查询
      </button>
      <span class="muted" style="font-size: 12px">
        共 {{ listTasks.length }} / {{ tasks.length }} 项
      </span>
    </div>

    <div v-if="!tasks.length && !loading" class="card tasks-empty">
      <div class="tasks-empty-icon"><AppIcon name="task" /></div>
      <b>还没有巡检任务</b>
      <p>
        任务把巡检路线（或临时航点）下发给指定设备，按计划时间执行；<br />
        在下方看板里可以直接新建、下发和跟踪进度。
      </p>
      <p
        v-if="auth.user && !auth.user.isAdmin"
        class="rt-hint"
        style="margin: 0 0 6px; line-height: 1.7"
      >
        当前账号 <b>{{ auth.user.username }}</b>（{{ auth.user.role }}）只能看到
        <b>自己创建</b>的计划，管理员可见全部。<br />
        如果别的地址（http / https）里能看到任务，多半是两边登录的账号不同 ——
        浏览器按「源」分别保存登录状态，<code>http://…:3008</code> 与
        <code>https://…:3443</code> 互不相通。
      </p>
      <p v-if="routesEmpty" class="rt-hint" style="margin: 0 0 4px">
        当前还没有巡检路线：可以先到「巡检任务」编排一条，或直接新建计划用
        “临时路径”下发。
      </p>
      <div class="actions" style="justify-content: center; margin-top: 10px">
        <button class="btn primary" @click="openCreate">
          <AppIcon name="plus" />新建计划
        </button>
        <button class="btn" @click="goRoutes">
          <AppIcon name="route" />去编排路线
        </button>
      </div>
    </div>

    <div
      v-else-if="viewMode === 'board'"
      ref="kanbanRef"
      class="kanban"
      @click.capture="onKanbanClickCapture"
      @touchstart.passive="onKanbanTouchStart"
      @touchmove="onKanbanTouchMove"
      @touchend="onKanbanTouchEnd"
      @touchcancel="onKanbanTouchCancel"
    >
      <div
        v-for="column in columns"
        :key="column.key"
        class="kcol"
        :class="{ 'drop-target': dragGhost && dragTargetStatus === column.key }"
        :data-status="column.key"
        @dragover.prevent
        @drop="onDrop(column.key)"
      >
        <div class="kcol-head">
          <b><i :style="{ background: column.color }" />{{ column.key }}</b>
          <span class="kcol-count">{{ tasksOf(column.key).length }}</span>
        </div>
        <div
          v-for="task in tasksOf(column.key)"
          :key="task.id"
          class="task-card"
          :class="{ dragging: dragOriginId === task.id }"
          :draggable="!boardTouch"
          @dragstart="onDragStart(task)"
          @touchstart.passive="onCardTouchStart(task, $event)"
        >
          <div class="tc-top">
            <span class="tag" :class="tagTone(task.taskType)">{{ task.taskType }}</span>
            <span
              v-if="task.verifySourceTaskId"
              class="tag purple"
              :title="`由原计划生成的验收任务，仅执行告警范围：${scopeLabel(task.verifyPoints, task.verifyLegs) || '告警航点/航段'}`"
            >
              验收任务
            </span>
            <span v-if="isDraft(task)" class="tag" title="草稿：只保存，不按计划时间自动下发">
              草稿
            </span>
            <span
              v-if="task.level === '紧急' || task.level === '重要'"
              class="tag orange"
            >
              {{ task.level }}
            </span>
          </div>
          <div class="tc-name">{{ task.taskName }}</div>
          <div class="tc-info">
            <span><AppIcon name="dog" />{{ task.deviceCode }} · {{ task.executeMode }}</span>
            <span><AppIcon name="pin" />{{ task.parkName }} / {{ task.zoneName }}</span>
            <span><AppIcon name="clock" />{{ scheduleSummary(task) }}</span>
            <span>
              <AppIcon name="route" />路线
              {{ task.routeCode ?? "—" }} · {{ task.routeId ? "已编排" : "临时路径" }}
            </span>
            <span v-if="isRunning(task)" :title="`实时位置（地图米）：${deviceOf(task)?.position || '未上报'}`">
              <AppIcon name="waypoint" />{{ deviceOf(task)?.position || "位置未上报" }}
            </span>
            <span
              v-if="resumePoint(task) !== null"
              :title="`上一轮中断在 ${resumeLabel(task)}：点「从 ${resumeLabel(task)} 继续」只跑这个点之后的航点`"
            >
              <AppIcon name="warn" />断点 {{ resumeLabel(task) }}
            </span>
            <span
              v-if="task.autoRetryCount > 0"
              class="tag auto-retry"
              :title="`本轮平台已自动重派 ${task.autoRetryCount} 次（最近 ${task.autoRetryAt ?? '—'}）：异常自愈会把状态写回「执行中」，不是有人在点`"
            >
              <AppIcon name="refresh" />自动重试 {{ task.autoRetryCount }} 次
            </span>
            <span
              v-if="task.skippedWaypoints > 0"
              class="tag skip-waypoint"
              :title="`本轮按航点异常策略「跳过继续」跳过了 ${task.skippedWaypoints} 个航点：这些点的作业（AI 识别 / 播报 / 测温 / 拍照 / 录像）没有执行——「已完成」不等于全都做了，详情「执行记录」里有是哪几个点`"
            >
              <AppIcon name="warn" />跳过 {{ task.skippedWaypoints }} 个航点
            </span>
            <span
              v-if="alertCountOf(task) > 0"
              class="tag alert-badge"
              :title="alertSummaryTitle(task)"
            >
              <AppIcon name="bell" />告警 {{ alertCountOf(task) }}
              <template v-if="pendingAlertCountOf(task) > 0">
                · 待处理 {{ pendingAlertCountOf(task) }}
              </template>
              <template v-if="pendingVerifyCountOf(task) > 0">
                · 待验收 {{ pendingVerifyCountOf(task) }}
              </template>
            </span>
            <span
              v-if="task.failStreak >= 3"
              class="tag fail-streak"
              :title="`连续失败 ${task.failStreak} 次（自 ${task.failStreakStartedAt ?? '—'}）：到熔断阈值（默认 5 次 / 30 分钟）后平台不再自动重派，人工「开始执行 / 从断点继续」不受限制`"
            >
              <AppIcon name="warn" />连续失败 {{ task.failStreak }} 次
            </span>
          </div>
          <div class="tc-prog">
            <ProgressBar
              :value="task.progress"
              :tone="task.taskStatus === '异常' ? 'danger' : task.taskStatus === '已完成' ? 'ok' : ''"
            />
          </div>
          <div class="tc-foot">
            <span class="time mono">{{ task.taskCode }}</span>
            <div class="actions">
              <button
                v-if="task.taskStatus === '待执行'"
                class="btn sm ghost icon"
                title="立即执行"
                @click="startTask(task)"
              >
                <AppIcon name="play" />
              </button>
              <button
                v-if="task.taskStatus === '已暂停'"
                class="btn sm ghost icon"
                title="恢复执行"
                @click="resumeTask(task)"
              >
                <AppIcon name="play" />
              </button>
              <button
                v-if="resumePoint(task) !== null"
                class="btn sm ghost icon"
                :title="`从 ${resumeLabel(task)} 继续（之前的航点不再执行）`"
                style="color: #0f766e"
                @click="resumeFromBreakpoint(task)"
              >
                <AppIcon name="play" />
              </button>
              <button
                v-if="task.taskStatus === '待执行'"
                class="btn sm ghost icon"
                title="编辑"
                @click="openEdit(task)"
              >
                <AppIcon name="edit" />
              </button>
              <button
                v-if="isDraft(task) && task.taskStatus !== '执行中' && task.taskStatus !== '已暂停'"
                class="btn sm ghost icon"
                title="发布（之后才按计划时间自动执行）"
                @click="publishTask(task)"
              >
                <AppIcon name="send" />
              </button>
              <button
                v-if="!isDraft(task) && task.taskStatus !== '执行中' && task.taskStatus !== '已暂停'"
                class="btn sm ghost icon"
                title="撤回为草稿（停止自动执行）"
                @click="unpublishTask(task)"
              >
                <AppIcon name="close" />
              </button>
              <button
                v-if="isRunning(task)"
                class="btn sm ghost icon"
                title="实时监控（视频 + 地图位置）"
                @click="openMonitor(task)"
              >
                <AppIcon name="video" />
              </button>
              <button
                v-if="task.taskStatus === '执行中'"
                class="btn sm ghost icon"
                title="暂停"
                @click="pauseTask(task)"
              >
                <AppIcon name="pause" />
              </button>
              <button
                v-if="task.taskStatus === '执行中' || task.taskStatus === '已暂停'"
                class="btn sm ghost icon"
                title="取消任务（终止本体上的任务）"
                @click="cancelTask(task)"
              >
                <AppIcon name="close" />
              </button>
              <button
                v-if="alertCountOf(task) > 0"
                class="btn sm ghost icon"
                :title="`验收关联告警工单（${alertCountOf(task)} 条告警）`"
                :disabled="verifyingTaskId === task.id"
                @click="verifyTaskAlerts(task)"
              >
                <AppIcon name="check-circle" />
              </button>
              <button class="btn sm ghost icon" title="详情" @click="openDetail(task)">
                <AppIcon name="eye" />
              </button>
              <button
                class="btn sm ghost icon"
                title="删除"
                style="color: #dc2626"
                @click="removeTask(task)"
              >
                <AppIcon name="trash" />
              </button>
            </div>
          </div>
        </div>
        <div v-if="!tasksOf(column.key).length" class="empty-box" style="padding: 24px 0">
          暂无任务
        </div>
      </div>
      <!-- 触屏拖动卡片时的跟随浮层（松手放到哪列就改到哪个状态） -->
      <div
        v-if="dragGhost"
        class="touch-drag-ghost"
        :style="{ left: `${dragGhost.x}px`, top: `${dragGhost.y}px` }"
      >
        <AppIcon name="task" />
        <span>{{ dragGhost.name }}</span>
        <small v-if="dragTargetStatus">→ {{ dragTargetStatus }}</small>
      </div>
    </div>

    <div v-else class="card">
      <div class="table-wrap">
        <table class="table">
          <thead>
            <tr>
              <th>计划编号</th>
              <th>计划名称</th>
              <th>类型</th>
              <th>执行设备</th>
              <th>关联路线</th>
              <th>园区 / 区域</th>
              <th>计划时间</th>
              <th>状态</th>
              <th>发布</th>
              <th>进度</th>
              <th>告警</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="task in listTasks" :key="task.id">
              <td class="mono cell-main">{{ task.taskCode }}</td>
              <td>
                <div class="cell-main">
                  {{ task.taskName }}
                  <span
                    v-if="task.verifySourceTaskId"
                    class="tag purple"
                    :title="`仅执行告警范围：${scopeLabel(task.verifyPoints, task.verifyLegs) || '告警航点/航段'}`"
                  >
                    验收任务
                  </span>
                </div>
                <div class="cell-sub">{{ task.executeMode }}</div>
              </td>
              <td><span class="tag" :class="tagTone(task.taskType)">{{ task.taskType }}</span></td>
              <td class="mono">{{ task.deviceCode }}</td>
              <td>
                <div class="cell-main mono">{{ task.routeCode ?? "—" }}</div>
                <div class="cell-sub">{{ task.routeName ?? "临时路径" }}</div>
              </td>
              <td>
                {{ task.parkName }}
                <div class="cell-sub">{{ task.zoneName }}</div>
              </td>
              <td class="mono muted">{{ scheduleSummary(task) }}</td>
              <td>
                <div class="status-cell">
                  <StatusBadge
                    :status="task.taskStatus"
                    title="点击按此状态筛选"
                    @click="clickStatusBadge(task.taskStatus)"
                  />
                  <select
                    class="select status-select"
                    :value="task.taskStatus"
                    title="修改计划状态"
                    aria-label="修改计划状态"
                    @change="onStatusSelect(task, $event)"
                  >
                    <option v-for="status in statusOptions" :key="status" :value="status">
                      {{ status }}
                    </option>
                  </select>
                </div>
                <div v-if="resumePoint(task) !== null" class="cell-sub">
                  断点 {{ resumeLabel(task) }}
                </div>
                <div v-if="task.autoRetryCount > 0" class="cell-sub" style="color: #b45309">
                  自动重试 {{ task.autoRetryCount }} 次
                </div>
                <div v-if="task.skippedWaypoints > 0" class="cell-sub" style="color: #b45309">
                  跳过 {{ task.skippedWaypoints }} 个航点（作业未执行）
                </div>
              </td>
              <td>
                <span
                  :title="isDraft(task) ? '草稿：只保存，不按计划时间自动下发' : '已发布：到点自动执行'"
                >
                  <StatusBadge :status="task.publishStatus" />
                </span>
              </td>
              <td style="min-width: 120px">
                <ProgressBar
                  :value="task.progress"
                  :tone="task.taskStatus === '异常' ? 'danger' : ''"
                />
              </td>
              <td>
                <template v-if="alertCountOf(task) > 0">
                  <span class="tag alert-badge" :title="alertSummaryTitle(task)">
                    {{ alertCountOf(task) }}
                  </span>
                  <div v-if="pendingVerifyCountOf(task) > 0" class="cell-sub" style="color: #7c3aed">
                    待验收 {{ pendingVerifyCountOf(task) }}
                  </div>
                  <div v-else-if="pendingAlertCountOf(task) > 0" class="cell-sub" style="color: #b45309">
                    未处理 {{ pendingAlertCountOf(task) }}
                  </div>
                </template>
                <span v-else class="muted">—</span>
              </td>
              <td>
                <div class="actions">
                  <button
                    v-if="isRunning(task)"
                    class="btn sm ghost icon"
                    title="实时监控（视频 + 地图位置）"
                    @click="openMonitor(task)"
                  >
                    <AppIcon name="video" />
                  </button>
                  <button
                    v-if="resumePoint(task) !== null"
                    class="btn sm ghost icon"
                    :title="`从 ${resumeLabel(task)} 继续（之前的航点不再执行）`"
                    style="color: #0f766e"
                    @click="resumeFromBreakpoint(task)"
                  >
                    <AppIcon name="play" />
                  </button>
                  <button
                    v-if="task.taskStatus === '待执行'"
                    class="btn sm ghost icon"
                    title="编辑"
                    @click="openEdit(task)"
                  >
                    <AppIcon name="edit" />
                  </button>
                  <button
                    v-if="isDraft(task) && task.taskStatus !== '执行中' && task.taskStatus !== '已暂停'"
                    class="btn sm ghost icon"
                    title="发布（之后才按计划时间自动执行）"
                    @click="publishTask(task)"
                  >
                    <AppIcon name="send" />
                  </button>
                  <button
                    v-if="!isDraft(task) && task.taskStatus !== '执行中' && task.taskStatus !== '已暂停'"
                    class="btn sm ghost icon"
                    title="撤回为草稿（停止自动执行）"
                    @click="unpublishTask(task)"
                  >
                    <AppIcon name="close" />
                  </button>
                  <button
                    v-if="alertCountOf(task) > 0"
                    class="btn sm ghost icon"
                    :title="`验收关联告警工单（${alertCountOf(task)} 条告警）`"
                    :disabled="verifyingTaskId === task.id"
                    @click="verifyTaskAlerts(task)"
                  >
                    <AppIcon name="check-circle" />
                  </button>
                  <button class="btn sm ghost icon" title="详情" @click="openDetail(task)">
                    <AppIcon name="eye" />
                  </button>
                  <button
                    class="btn sm ghost icon"
                    style="color: #dc2626"
                    @click="removeTask(task)"
                  >
                    <AppIcon name="trash" />
                  </button>
                </div>
              </td>
            </tr>
            <tr v-if="!listTasks.length">
              <td colspan="12"><div class="empty-box">没有符合条件的任务</div></td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="tfoot"><span>共 {{ listTasks.length }} 项任务</span></div>
    </div>

    <el-dialog
      v-model="taskDialog"
      :title="isEditing ? '编辑巡检计划' : '新建巡检计划'"
      width="680px"
    >
      <div class="form-grid">
        <div class="field" style="grid-column: 1 / -1">
          <label>计划名称 <em>*</em></label>
          <input v-model="taskForm.taskName" class="input" placeholder="例如：A区上午例行巡检" />
        </div>
        <div class="field">
          <label>计划类型</label>
          <select v-model="taskForm.taskType" class="select">
            <option v-for="type in TASK_TYPES" :key="type">{{ type }}</option>
          </select>
        </div>
        <div class="field">
          <label>执行模式</label>
          <select v-model="taskForm.executeMode" class="select">
            <option v-for="mode in EXECUTE_MODES" :key="mode">{{ mode }}</option>
          </select>
        </div>
        <div class="field">
          <label>
            发布状态
            <span
              class="rt-info"
              :title="
                taskForm.publishStatus === '草稿'
                  ? '只保存、不自动执行：建好不下发、设备上线也不补发，发布后才按计划时间跑'
                  : '已发布：到点自动下发（人工「开始执行」随时可跑）'
              "
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <select v-model="taskForm.publishStatus" class="select">
            <option v-for="status in PUBLISH_STATUSES" :key="status">{{ status }}</option>
          </select>
        </div>
        <div class="field">
          <label>
            跑完去哪（返航开关）
            <span
              class="rt-info"
              title="默认跟随路线：闭环路线跑完自动返回起点。「原地待命」会停在最后一个航点，需要人再去处理；「返回充电点」要求地图已设置回充点。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <select v-model="taskForm.endTask" class="select">
            <option v-for="item in END_ACTIONS" :key="item.value" :value="item.value">
              {{ item.label }}
            </option>
          </select>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>
            定位容错（长直道 / 特征重复路段）
            <span
              class="rt-info"
              :title="`定位失效时平台自动从断点重新派单（没有断点就从起点重跑），最多重试 ${taskForm.locateRetries} 次；单次重定位最多等 ${taskForm.locateTimeoutSecs} 秒。走廊 / 长直道建议超时 90~180 秒。`"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div class="locate-card">
            <div class="locate-row">
              <span class="locate-label">重试次数</span>
              <el-input-number
                v-model="taskForm.locateRetries"
                :min="0"
                :max="10"
                :step="1"
                step-strictly
                controls-position="right"
              />
              <span class="locate-unit">次</span>
              <span class="locate-label" style="margin-left: 12px">单次定位超时</span>
              <el-input-number
                v-model="taskForm.locateTimeoutSecs"
                :min="10"
                :max="600"
                :step="10"
                step-strictly
                controls-position="right"
              />
              <span class="locate-unit">秒</span>
            </div>
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>
            自动开灯（补光灯 / LED）
            <span
              class="rt-info"
              title="勾了任意一盏就以计划为准：路线里航点动作的「到点开灯 / 离开关灯」不再生效，灯从任务开始一直亮到任务结束（终态 / 取消）。两盏都不勾 = 沿用航点动作的老行为。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div class="light-card">
            <div class="light-switches">
              <label
                class="chk"
                title="整个计划期间打开背包补光灯（任务开始就开，终态 / 取消才关）"
              >
                <input v-model="taskForm.lightFill" type="checkbox" />
                补光灯
              </label>
              <label
                class="chk"
                title="整个计划期间打开 LED 灯带（任务开始就开，终态 / 取消才关）"
              >
                <input v-model="taskForm.lightLed" type="checkbox" />
                LED 灯带
              </label>
              <label
                class="chk"
                title="只在板端夜间时段开（默认 18:00-06:00，板子本地时间）；白天派单直接跳过开灯"
              >
                <input v-model="taskForm.lightNightOnly" type="checkbox" />
                仅夜间
              </label>
            </div>
            <div v-if="taskForm.lightNightOnly" class="light-night">
              <span class="light-night-label">
                夜间时段
                <span
                  class="rt-info"
                  title="留空 = 板端默认 18:00 - 06:00 · 可跨零点（如 22:00 - 06:00）· 判夜在板端本地时间"
                >
                  <AppIcon name="info" :size="13" />
                </span>
              </span>
              <div class="light-night-times">
                <el-time-select
                  v-model="taskForm.lightNightStart"
                  start="00:00"
                  step="00:05"
                  end="23:55"
                  placeholder="18:00"
                  clearable
                />
                <span class="time-sep">-</span>
                <el-time-select
                  v-model="taskForm.lightNightEnd"
                  start="00:05"
                  step="00:05"
                  end="23:59"
                  placeholder="06:00"
                  clearable
                />
              </div>
            </div>
          </div>
        </div>
        <div class="field">
          <label>执行园区</label>
          <select v-model.number="taskForm.parkId" class="select">
            <option v-for="park in parks" :key="park.id" :value="park.id">{{ park.parkName }}</option>
          </select>
        </div>
        <div class="field">
          <label>巡检区域</label>
          <select v-model="taskForm.zoneId" class="select">
            <option :value="null">— 不指定区域</option>
            <option v-for="zone in zonesOfPark" :key="zone.id" :value="zone.id">
              {{ zone.zoneName }}
            </option>
          </select>
          <div v-if="!zonesOfPark.length" class="rt-hint" style="margin: 4px 0 0">
            该园区还未划分巡检区域，可直接下发
          </div>
        </div>
        <div class="field">
          <label>执行设备</label>
          <select v-model.number="taskForm.deviceId" class="select">
            <option v-for="device in devices" :key="device.id" :value="device.id">
              {{ device.deviceId }} · {{ device.model }}
            </option>
          </select>
        </div>
        <div class="field">
          <label>巡检路线</label>
          <select v-model="taskForm.routeId" class="select">
            <option :value="null">— 临时路径（不引用路线模板）</option>
            <option v-for="route in routesOfForm" :key="route.id" :value="route.id">
              {{ route.routeCode }} · {{ route.routeName }} · {{ route.status }}
            </option>
          </select>
          <div v-if="routesEmpty" class="rt-hint" style="margin: 4px 0 0">
            还没有任何巡检路线：任务会按临时路径下发；
            <button
              style="border: 0; background: transparent; color: var(--primary); cursor: pointer; padding: 0"
              @click="taskDialog = false; goRoutes()"
            >
              先去编排路线
            </button>
          </div>
          <div v-else-if="!routesOfForm.length" class="rt-hint" style="margin: 4px 0 0">
            该园区还没有巡检路线（共 {{ routes.length }} 条在其它园区）；任务可以走临时路径，
            或
            <button
              style="border: 0; background: transparent; color: var(--primary); cursor: pointer; padding: 0"
              @click="taskDialog = false; goRoutes()"
            >
              去编排
            </button>
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>
            计划时间段 <em v-if="isPeriodic">*</em>
            <span
              class="rt-info"
              :title="
                !isPeriodic
                  ? `「${taskForm.executeMode}」创建后立即下发，不需要计划时间`
                  : taskForm.planEnd && taskForm.planStart && taskForm.planEnd < taskForm.planStart
                    ? `跨零点执行：${taskForm.planStart} 开始，次日 ${taskForm.planEnd} 结束`
                    : '只在时间段内到点自动下发，设备就绪后不会提前跑'
              "
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div class="time-range" :class="{ disabled: !isPeriodic }">
            <el-time-select
              v-model="taskForm.planStart"
              :disabled="!isPeriodic"
              start="00:00"
              step="00:05"
              end="23:55"
              placeholder="开始"
            />
            <span class="time-sep">-</span>
            <el-time-select
              v-model="taskForm.planEnd"
              :disabled="!isPeriodic"
              start="00:05"
              step="00:05"
              end="23:59"
              placeholder="结束"
            />
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>执行日</label>
          <div class="weekday-row" :class="{ disabled: !isPeriodic }">
            <button
              v-for="day in WEEKDAYS"
              :key="day.value"
              type="button"
              class="weekday-chip"
              :class="{ on: taskForm.scheduleDays.includes(day.value) }"
              :disabled="!isPeriodic"
              @click="
                taskForm.scheduleDays = taskForm.scheduleDays.includes(day.value)
                  ? taskForm.scheduleDays.filter(item => item !== day.value)
                  : [...taskForm.scheduleDays, day.value].sort()
              "
            >
              {{ day.label }}
            </button>
            <span class="rt-hint" style="margin-left: 6px">
              {{ taskForm.scheduleDays.length ? daysLabel(taskForm.scheduleDays.join(",")) : "不选 = 每天" }}
            </span>
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>任务说明</label>
          <textarea v-model="taskForm.description" class="textarea" rows="3" placeholder="选填" />
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="taskDialog = false"><AppIcon name="close" />取消</button>
        <button class="btn primary" @click="saveTask">
          <AppIcon name="check" />{{ isEditing ? "保存修改" : "创建任务" }}
        </button>
      </template>
    </el-dialog>

    <el-dialog
      v-model="detailVisible"
      class="task-live-dialog task-detail-dialog"
      title="任务详情"
      width="min(1320px, 96vw)"
      top="4vh"
      destroy-on-close
      @closed="onDetailClosed"
    >
      <template v-if="detailTask">
        <!--
          「已完成」不等于「全都做了」：按异常策略「跳过继续」跳掉的航点，作业
          （AI / 播报 / 测温 / 拍照 / 录像）没有执行。以前只落一行事件，卡片和详情
          都是绿的，现场看到的只有「已完成」——2026-12-04 的疑惑就是这么来的。
        -->
        <div v-if="detailTask.skippedWaypoints > 0" class="skip-banner">
          <AppIcon name="warn" />
          <div>
            <b v-if="detailTask.taskStatus === '已完成'">
              本次执行已结束，但有 {{ detailTask.skippedWaypoints }} 个航点按异常策略被跳过
            </b>
            <b v-else>本轮已跳过 {{ detailTask.skippedWaypoints }} 个航点</b>
            <div v-if="skippedLabels(detailTask)" style="margin-top: 3px">
              <b>跳过：</b><span class="mono">{{ skippedLabels(detailTask) }}</span>
              <span class="muted" style="margin-left: 6px">
                （实时地图上是红圈加斜杠，图例「已跳过」）
              </span>
            </div>
            <div class="muted" style="line-height: 1.7; margin-top: 2px">
              跳过的航点里，AI 识别 / 播报 / 测温 / 拍照 / 录像这些作业<b>没有执行</b>，
              其余航点正常跑完。逐条记录看下方「执行记录」里的「航点异常·已跳过」。
              要补跑就重新下发（或「从断点继续」）；如果那个点本身没问题（当时只是被临时
              挡住 / 有人经过），建议把它在路线里的异常策略从「跳过继续」改成「重试 N 次」。
            </div>
          </div>
        </div>
        <div class="detail-bar">
          <div class="live-hint">
            <i class="live-dot" />详情实时更新（每 {{ REFRESH_MS / 1000 }}s）
            <template v-if="lastRefreshed"> · 上次 {{ lastRefreshed }}</template>
          </div>
          <div style="display: flex; gap: 6px; flex-wrap: wrap">
            <button
              class="btn sm ghost"
              :title="
                eventsRail
                  ? '收起右侧任务事件栏，地图回到整宽'
                  : `展开右侧任务事件栏（${detailEvents.length} 条）：看地图时也能看到事件`
              "
              @click="eventsRail = !eventsRail"
            >
              <AppIcon name="clock" />任务事件（{{ detailEvents.length }}）
            </button>
            <button
              class="btn sm ghost"
              :title="allFolded ? '展开全部内容' : '收起全部内容，一屏看完执行状态'"
              @click="toggleAllFolds"
            >
              <AppIcon name="layers" />{{ allFolded ? "全部展开" : "全部折叠" }}
            </button>
          </div>
        </div>

        <!--
          正文左栏（地图 / 信息 / 录像…）+ 右栏「任务事件」常驻。
          事件跟着正文一起滚会跑到下面几屏外，所以它单独成栏、`position: sticky`；
          窄屏（弹窗本身就窄）自动变回上下两栏，事件紧跟在正文后面。
        -->
        <div class="detail-body" :class="{ 'no-rail': !eventsRail }">
        <div class="detail-main">

        <!-- 地图是这一步的主体（狗在哪 / 下一站去哪），视频缩在它右上角 -->
        <FoldSection v-model:open="foldOpen.live" title="实时地图 / 前置视频" icon="video">
          <TaskLiveMonitor
            :task="detailTask"
            :device="deviceOf(detailTask)"
            :route="detailRoute"
            :map="mapOf(detailTask, detailSnapshot)"
            :path="livePath"
            :refreshed-at="lastRefreshed"
          />
        </FoldSection>

        <!--
          任务信息：16 项静态字段。以前「一行一项 + 值右对齐」，全展开能占满满一屏；
          改成自适应多列（宽屏 3~4 列、窄屏 1 列），同样的信息只占三分之一高度。
          带长说明的（自动开灯 / 定位容错 / 关联路线 / 断点 / 异常自愈）跨整行。
        -->
        <FoldSection v-model:open="foldOpen.info" title="任务信息" icon="task">
        <div class="kv-grid">
        <div class="kv"><span>任务名称</span><b>{{ detailTask.taskName }}</b></div>
        <div class="kv">
          <span>任务类型 / 模式</span><b>{{ detailTask.taskType }} / {{ detailTask.executeMode }}</b>
        </div>
        <div class="kv">
          <span>跑完去哪</span><b>{{ endActionLabel(detailTask.endTask, detailLoopMode) }}</b>
        </div>
        <div class="kv kv-wide">
          <span>自动开灯</span>
          <b>{{ planLightSummary(detailTask) }}</b>
        </div>
        <div class="kv kv-wide">
          <span>定位容错</span>
          <b>
            重试 {{ detailTask.locateRetries ?? 0 }} 次 / 单次 {{ detailTask.locateTimeoutSecs ?? 60 }} 秒
            <template v-if="(detailTask.locateRetryCount ?? 0) > 0">
              （本轮已自动重试 {{ detailTask.locateRetryCount }} 次）
            </template>
          </b>
        </div>
        <div class="kv"><span>执行设备</span><b class="mono">{{ detailTask.deviceCode }}</b></div>
        <div class="kv">
          <span>园区 / 区域</span><b>{{ detailTask.parkName }} / {{ detailTask.zoneName }}</b>
        </div>
        <div class="kv">
          <span>计划时间</span><b class="mono">{{ scheduleSummary(detailTask) }}</b>
        </div>
        <div class="kv">
          <span>发布状态</span>
          <b>
            <StatusBadge :status="detailTask.publishStatus" />
            <span v-if="detailTask.publishedAt" class="muted" style="margin-left: 6px">
              发布于 {{ detailTask.publishedAt.slice(0, 16) }}
            </span>
            <span v-else-if="isDraft(detailTask)" class="muted" style="margin-left: 6px">
              未发布，不会自动执行
            </span>
          </b>
        </div>
        <div class="kv">
          <span>最近自动下发</span>
          <b class="mono">{{ detailTask.lastDispatchedOn || "—" }}</b>
        </div>
        <div class="kv kv-wide">
          <span>关联路线</span>
          <b>{{ detailRoute ? `${detailRoute.routeCode} · ${detailRoute.routeName}` : "未关联（临时路径）" }}</b>
        </div>
        <div class="kv"><span>下发策略</span><b>{{ detailTask.dispatchPolicy }}</b></div>
        <div class="kv"><span>执行状态</span><b><StatusBadge :status="detailTask.taskStatus" /></b></div>
        <div v-if="resumePoint(detailTask) !== null" class="kv kv-wide">
          <span>中断断点</span>
          <b>
            {{ resumeLabel(detailTask) }}
            <span class="muted" style="font-weight: 400; margin-left: 6px">
              修复后点「从 {{ resumeLabel(detailTask) }} 继续」，之前的航点不再执行
            </span>
          </b>
        </div>
        <div class="kv"><span>完成进度</span><b>{{ detailTask.progress }}%</b></div>
        <div v-if="alertCountOf(detailTask) > 0" class="kv kv-wide">
          <span>关联告警</span>
          <b>
            {{ alertCountOf(detailTask) }} 条
            <span class="muted" style="font-weight: 400; margin-left: 6px">
              未处理 {{ pendingAlertCountOf(detailTask) }} 条 · 待验收工单
              {{ pendingVerifyCountOf(detailTask) }} 条
            </span>
          </b>
        </div>
        <div v-if="detailTask.verifySourceTaskId" class="kv kv-wide">
          <span>验收范围</span>
          <b>
            {{ scopeLabel(detailTask.verifyPoints, detailTask.verifyLegs) || "告警航点/航段" }}
            <span class="muted" style="font-weight: 400; margin-left: 6px">
              由原计划 #{{ detailTask.verifySourceTaskId }} 生成，其余航点/航段不执行任务
            </span>
          </b>
        </div>
        <!--
          自动重试 / 连续失败：现场最容易被误读的一项 ——
          「计划处于异常，怎么又变成执行中了」十有八九是平台在自动重派，不是有人在点。
          连续失败到熔断阈值后平台会停手，修好本体后人工点「开始执行 / 从断点继续」不受限制。
        -->
        <div
          v-if="detailTask.autoRetryCount > 0 || detailTask.failStreak > 0"
          class="kv kv-wide"
        >
          <span>异常自愈</span>
          <b>
            <span v-if="detailTask.autoRetryCount > 0">
              本轮自动重试 {{ detailTask.autoRetryCount }} 次
              <span class="muted" style="font-weight: 400; margin-left: 4px">
                最近 {{ detailTask.autoRetryAt ?? "—" }}
              </span>
            </span>
            <span v-if="detailTask.failStreak > 0" :style="detailTask.autoRetryCount > 0 ? 'margin-left: 8px' : ''">
              连续失败 {{ detailTask.failStreak }} 次
              <span class="muted" style="font-weight: 400; margin-left: 4px">
                自 {{ detailTask.failStreakStartedAt ?? "—" }}
              </span>
            </span>
            <div class="muted" style="font-weight: 400; margin-top: 3px; line-height: 1.6">
              连续失败到阈值（默认 5 次 / 30 分钟）后平台不再自动重派，任务停在「异常」等人工处理
            </div>
          </b>
        </div>
        </div>
        <div class="bar" style="margin-top: 12px">
          <i :style="{ width: `${detailTask.progress}%` }" />
        </div>

        </FoldSection>

        <FoldSection
          v-model:open="foldOpen.alerts"
          :title="`关联告警（${detailAlerts.length}）`"
          icon="bell"
        >
          <template #actions>
            <button
              class="btn sm"
              :disabled="verifyingTaskId === detailTask.id"
              title="检查该计划关联的全部告警工单是否已处理完；已处理完的自动标记「已完成」"
              @click="verifyTaskAlerts(detailTask)"
            >
              <AppIcon name="check-circle" />{{
                verifyingTaskId === detailTask.id ? "验收中…" : "验收"
              }}
            </button>
          </template>
          <div v-if="detailAlerts.length" class="alert-list">
            <div v-for="alert in detailAlerts" :key="alert.id" class="alert-row">
              <div style="min-width: 0">
                <div class="alert-content">{{ alert.content }}</div>
                <div class="alert-meta muted">
                  <span class="mono">{{ alert.alertCode }}</span>
                  · {{ alert.level }} · 告警 {{ alert.status }}
                  <template v-if="alert.workOrderCode">
                    · 工单 <span class="mono">{{ alert.workOrderCode }}</span>
                    <template v-if="alert.workOrderStatus">
                      （<StatusBadge :status="alert.workOrderStatus" />）
                    </template>
                  </template>
                  <template v-if="alert.assignee"> · 责任人 {{ alert.assignee }}</template>
                  · {{ alert.occurredAt.slice(0, 16) }}
                </div>
              </div>
              <button
                v-if="alert.workOrderId"
                class="btn sm ghost"
                title="打开来源工单详情"
                @click="openWorkOrderFromTask(alert)"
              >
                <AppIcon name="ticket" />工单
              </button>
            </div>
          </div>
          <div v-else class="empty-box" style="padding: 16px 0">
            {{ alertCountOf(detailTask) > 0 ? "加载关联告警…" : "该计划暂无关联告警" }}
          </div>
        </FoldSection>

        <FoldSection v-model:open="foldOpen.call" title="远程呼叫（喊话）" icon="sound">
        <div class="call-row">
          <input
            v-model="callText"
            class="input"
            maxlength="40"
            placeholder="要狗喊的话，例如：设备巡检，请勿靠近"
            @keyup.enter="sendCall"
          />
          <select v-model.number="callLoopSeconds" class="select" style="max-width: 128px">
            <option :value="0">只说一遍</option>
            <option :value="15">循环 15 秒</option>
            <option :value="30">循环 30 秒</option>
            <option :value="60">循环 1 分钟</option>
            <option :value="120">循环 2 分钟</option>
          </select>
          <button class="btn sm" :disabled="callBusy || !callText.trim()" @click="sendCall">
            <AppIcon name="send" />呼叫
          </button>
          <button class="btn sm ghost" :disabled="callBusy" @click="stopCall">
            <AppIcon name="close" />停止呼叫
          </button>
        </div>
        <div class="muted" style="font-size: 11px; margin-top: 4px; line-height: 1.6">
          狗用聆思 TTS 播报（云端合成，需要背包联网 + asr）：只认中文汉字、中文标点与数字
          （≤30 字，空格会被去掉）。循环播报会占住语音通道，走之前记得点「停止呼叫」；
          板端看门狗最多 600 秒兜底。
        </div>

        <div class="call-row" style="margin-top: 10px; align-items: center">
          <span class="muted" style="font-size: 11.5px">电话（对讲）</span>
          <button
            class="btn sm"
            :disabled="webPhoneConnecting || !callSupport.ok"
            :title="callSupport.ok ? '' : callSupport.reason"
            @click="toggleWebPhone"
          >
            <AppIcon :name="webPhoneActive ? 'close' : 'sound'" />
            {{ webPhoneActive || webPhoneConnecting ? "挂断" : "网页直连通话" }}
          </button>
          <label
            v-if="webPhoneActive"
            class="muted"
            style="font-size: 11.5px; display: inline-flex; align-items: center; gap: 4px"
          >
            <input
              type="checkbox"
              :checked="webPhoneMuted"
              @change="setWebPhoneMuted(($event.target as HTMLInputElement).checked)"
            />静音
          </label>
          <span
            class="mono muted"
            style="font-size: 11.5px"
            :style="{ color: webPhoneActive ? '#15803d' : undefined }"
          >
            {{ webPhoneStatus }}
            <template v-if="webPhoneActive">
              · 收 {{ webPhoneStats.rx }} / 发 {{ webPhoneStats.tx }} · 积压
              {{ webPhoneStats.backlog }}ms · 欠载 {{ webPhoneStats.underruns }}ms<template
                v-if="webPhoneStats.drops > 0"
              >
                · <span style="color: #b91c1c">丢 {{ webPhoneStats.drops }} 帧（帧长不是 640B）</span></template
              >
            </template>
          </span>
        </div>
        <div class="muted" style="font-size: 11px; margin-top: 4px; line-height: 1.6">
          <strong>网页直连</strong>不需要填 IP：音频经设备客户端中继（板端 UDP → 客户端 →
          平台 → 浏览器），公网也能用；占用约 256kbps 上行。<strong>建议戴耳机</strong>
          （外放会啸叫），并避开正在跑视频中继的时候不要长时间占用。
          <span v-if="webPhoneError" style="color: #b91c1c">· {{ webPhoneError }}</span>
        </div>
        <div
          v-if="!callSupport.ok"
          class="muted"
          style="font-size: 11px; margin-top: 4px; line-height: 1.7; color: #b45309"
        >
          ⚠ {{ callSupport.reason }}。
          <template v-if="callSupport.insecure">
            <br />
            · Chrome / Edge：地址栏打开
            <code>chrome://flags/#unsafely-treat-insecure-origin-as-secure</code>，把
            <code>{{ pageOrigin }}</code> 填进去并设为 Enabled，重启浏览器；
            <br />
            · Firefox：<code>about:config</code> 里把 <code>media.devices.insecure.enabled</code>
            与 <code>media.getusermedia.insecure.enabled</code> 设为 true；
            <br />
            · 长期方案：给控制台配 https（域名 + 证书），一次配好所有操作员都能直接用。
          </template>
        </div>

        </FoldSection>

        <FoldSection v-model:open="foldOpen.sequence" title="下发后的航点执行序列" icon="route">
        <div v-if="detailSequence.length" class="act-kv" style="font-size: 11.5px; gap: 7px">
          <div v-for="step in detailSequence" :key="step.name">
            <b>{{ step.name }}</b> · {{ step.actions }}
            <span v-if="step.leg" style="color: #0284c7"> → 行进：{{ step.leg }}</span>
          </div>
        </div>
        <div v-else class="empty-box" style="padding: 20px 0">
          该任务使用临时路径，未绑定路线模板
        </div>

        </FoldSection>

        <FoldSection
          v-model:open="foldOpen.recordings"
          :title="`任务录像（${detailRecordings.length}）`"
          icon="video"
        >
          <template #actions>
            <button
              class="btn sm"
              :disabled="pullingRecordings"
              title="让设备把板端攒着的录像回传上来（录像不再自动回传，需要时点一下）"
              @click="pullRecordings"
            >
              <AppIcon name="download" />{{ pullingRecordings ? "下发中…" : "回传板端录像" }}
            </button>
          </template>
        <div v-if="detailRecordings.length" class="act-kv" style="font-size: 11.5px; gap: 7px">
          <div
            v-for="item in detailRecordings"
            :key="item.id"
            style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap"
          >
            <b>{{ recordingLabel(item) }}</b>
            <span class="mono muted">
              {{ recordingDuration(item.durationSec) }} · {{ recordingSize(item.fileSize) }}
            </span>
            <span class="mono muted">
              {{ (item.startedAt || item.createdAt).slice(5, 16) }}
            </span>
            <button class="btn sm" @click="playRecording(item)">
              <AppIcon name="play" />播放
            </button>
            <button class="btn sm ghost" title="删除这条录像" @click="removeRecording(item)">
              <AppIcon name="trash" />
            </button>
          </div>
        </div>
        <div v-else class="empty-box" style="padding: 16px 0">
          暂无录像。路线里给航点 / 航段配「录像采集」，任务跑完会攒在板端；
          点上面「回传板端录像」让设备传上来。
        </div>

        </FoldSection>

        <FoldSection
          v-model:open="foldOpen.photos"
          :title="`任务照片（${detailPhotos.length}）`"
          icon="camera"
        >
        <template v-if="detailPhotos.length">
          <div
            style="
              display: grid;
              grid-template-columns: repeat(auto-fill, minmax(132px, 1fr));
              gap: 8px;
            "
          >
            <div
              v-for="item in detailPhotos"
              :key="item.id"
              style="
                border: 1px solid #e2e8f0;
                border-radius: 8px;
                overflow: hidden;
                background: #0f172a;
                cursor: zoom-in;
              "
              :title="`${photoLabel(item)} · ${recordingSize(item.fileSize)} · ${(item.capturedAt || item.createdAt).slice(5, 16)}`"
              @click="openPhoto(item)"
            >
              <img
                v-if="photoUrls.get(item.id)"
                :src="photoUrls.get(item.id)"
                alt=""
                style="width: 100%; height: 96px; object-fit: cover; display: block"
              />
              <div
                v-else
                style="height: 96px; display: flex; align-items: center; justify-content: center; color: #94a3b8; font-size: 11.5px"
              >
                点开加载
              </div>
              <div
                class="mono muted"
                style="font-size: 10.5px; padding: 3px 6px; background: #111827; color: #cbd5e1"
              >
                {{ photoLabel(item) }}
              </div>
            </div>
          </div>
          <div style="display: flex; gap: 8px; align-items: center; margin-top: 8px; flex-wrap: wrap">
            <button
              v-if="photoRequested < detailPhotos.length"
              class="btn sm"
              :disabled="photoLoading"
              @click="loadPhotoThumbs(true)"
            >
              <AppIcon name="camera" />{{ photoLoading ? "加载中…" : `加载全部（还有 ${detailPhotos.length - photoRequested} 张）` }}
            </button>
            <span
              class="rt-info"
              title="点开看大图 / 下载。照片是背包相机在到点那一刻抓的（航点动作「可见光拍照」的抓拍源可选机器狗前置 / 背包四路 / 红外）。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </div>
        </template>
        <div v-else class="empty-box" style="padding: 16px 0">
          暂无照片。路线里给航点配「可见光拍照」，任务跑到该点（或任务结束后）会出现在这里。
        </div>

        </FoldSection>

        </div>
        <!-- /detail-main -->

        <!--
          任务事件：右侧常驻栏（正文滚动时 sticky 不动）—— 看地图 / 看录像时不用
          再滚下去找事件。
          事件流会一直堆（每轮下发 / 告警 / 呼叫留痕都写一条，接口默认回最新 40 条、
          新的在上），所以列自己滚动。
        -->
        <aside v-if="eventsRail" class="detail-events-rail">
          <div class="rail-head">
            <span class="rail-title"><AppIcon name="clock" />任务事件（{{ detailEvents.length }}）</span>
            <button class="rail-hide" title="收起事件栏，地图回到整宽" @click="eventsRail = false">
              <AppIcon name="chevron-right" />
            </button>
          </div>
          <!-- 当前航点停留倒计时（口径见 components/TaskHoldCountdown.vue） -->
          <TaskHoldCountdown :task="detailTask" :route="detailRoute" :events="detailEvents" />
          <div v-if="detailEvents.length" class="rail-list">
            <div v-for="event in detailEvents" :key="event.id" class="rail-item">
              <div class="rail-item-top">
                <b class="mono muted">{{ event.createdAt.slice(5, 16) }}</b>
                <!--
                  操作人：`系统` = 自动重试 / 看门狗 / 到点下发；账号名 = 人在控制台点的。
                  以前事件流不记这个，现场只能上服务器翻日志猜「谁把它拖回待执行的」。
                -->
                <span
                  v-if="event.actor"
                  class="tag"
                  :class="event.actor === '系统' ? 'actor-system' : 'actor-human'"
                >{{ event.actor }}</span>
              </div>
              <div class="rail-item-title">{{ event.title }}</div>
              <div v-if="event.description" class="rail-item-desc">{{ event.description }}</div>
            </div>
          </div>
          <div v-else class="empty-box" style="padding: 16px 0">暂无事件记录</div>
        </aside>
        </div>
        <!-- /detail-body -->

        <!--
          操作栏贴着弹窗底部（详情很高，按钮在末尾时要先滚到底才能点；
          执行 / 暂停这些恰恰是最常用的）。
        -->
        <div class="detail-actions">
          <button
            v-if="alertCountOf(detailTask) > 0"
            class="btn sm"
            :disabled="verifyingTaskId === detailTask.id"
            title="检查关联告警工单是否已处理完；已处理完的自动完成"
            @click="verifyTaskAlerts(detailTask)"
          >
            <AppIcon name="check-circle" />验收告警（{{ alertCountOf(detailTask) }}）
          </button>
          <button
            v-if="detailTask.taskStatus === '待执行'"
            class="btn sm"
            @click="editFromDetail"
          >
            <AppIcon name="edit" />编辑任务
          </button>
          <button
            v-if="isDraft(detailTask) && detailTask.taskStatus !== '执行中' && detailTask.taskStatus !== '已暂停'"
            class="btn primary sm"
            title="发布后才会按计划时间自动执行"
            @click="publishFromDetail"
          >
            <AppIcon name="send" />发布计划
          </button>
          <button
            v-if="!isDraft(detailTask) && detailTask.taskStatus !== '执行中' && detailTask.taskStatus !== '已暂停'"
            class="btn sm"
            title="撤回为草稿，停止自动执行"
            @click="unpublishFromDetail"
          >
            <AppIcon name="close" />撤回为草稿
          </button>
          <button
            v-if="detailRoute"
            class="btn sm"
            @click="openRoutePlanner"
          >
            <AppIcon name="route" />打开路线编排
          </button>
          <button
            v-if="detailTask.taskStatus !== '执行中' && detailTask.taskStatus !== '已暂停'"
            class="btn primary sm"
            @click="sendFromDetail('start')"
          >
            <AppIcon name="play" />开始执行
          </button>
          <button
            v-if="detailTask.taskStatus === '已暂停'"
            class="btn primary sm"
            title="本体已受理的任务走 5006 恢复，否则重新下发"
            @click="sendFromDetail('resume')"
          >
            <AppIcon name="play" />恢复执行
          </button>
          <button
            v-if="resumePoint(detailTask) !== null"
            class="btn primary sm"
            :title="`从 ${resumeLabel(detailTask)} 继续：之前的航点不再执行，带的还是这个计划`"
            @click="sendFromDetail('continue')"
          >
            <AppIcon name="play" />从 {{ resumeLabel(detailTask) }} 继续
          </button>
          <button
            v-if="detailTask.taskStatus === '执行中'"
            class="btn sm"
            @click="sendFromDetail('pause')"
          >
            <AppIcon name="pause" />暂停任务
          </button>
          <button
            v-if="detailTask.taskStatus === '执行中'"
            class="btn sm ghost"
            title="向设备重新下发一次任务（卡在执行中或需要重跑时使用）"
            @click="sendFromDetail('start')"
          >
            <AppIcon name="play" />重新下发
          </button>
        </div>
      </template>
    </el-dialog>
    <el-dialog
      v-model="recordingDialog"
      title="录像回放"
      width="min(860px, 94vw)"
      destroy-on-close
      @closed="closeRecordingDialog"
    >
      <div v-if="recordingPlaying" class="rt-hint" style="margin-bottom: 8px">
        {{ recordingLabel(recordingPlaying) }} ·
        {{ recordingDuration(recordingPlaying.durationSec) }} ·
        {{ recordingSize(recordingPlaying.fileSize) }}
      </div>
      <div
        v-if="recordingLoading"
        class="empty-box"
        style="padding: 40px 0"
      >
        正在打开录像…
      </div>
      <video
        v-else-if="recordingUrl"
        :src="recordingUrl"
        controls
        autoplay
        playsinline
        preload="metadata"
        style="width: 100%; border-radius: 8px; background: #000"
        @error="onRecordingError"
      />
      <template #footer>
        <button class="btn" @click="recordingDialog = false">
          <AppIcon name="close" />关闭
        </button>
      </template>
    </el-dialog>

    <el-dialog
      v-model="photoDialog"
      :title="photoViewing ? photoLabel(photoViewing) : '任务照片'"
      width="min(960px, 94vw)"
      top="6vh"
      destroy-on-close
      @closed="closePhotoDialog"
    >
      <div v-if="photoViewing" class="rt-hint" style="margin-bottom: 8px">
        {{ recordingSize(photoViewing.fileSize) }} ·
        {{ (photoViewing.capturedAt || photoViewing.createdAt).slice(0, 19) }}
      </div>
      <img
        v-if="photoViewing && photoUrls.get(photoViewing.id)"
        :src="photoUrls.get(photoViewing.id)"
        alt=""
        style="width: 100%; max-height: 68vh; object-fit: contain; background: #000; border-radius: 8px"
      />
      <div v-else class="empty-box" style="padding: 40px 0">正在取照片…</div>
      <template #footer>
        <button
          v-if="photoViewing"
          class="btn"
          title="下载原图"
          @click="downloadPhoto(photoViewing)"
        >
          <AppIcon name="download" />下载
        </button>
        <button
          v-if="photoViewing"
          class="btn ghost"
          title="删除这张照片"
          @click="removePhoto(photoViewing).then(() => (photoDialog = false))"
        >
          <AppIcon name="trash" />删除
        </button>
        <button class="btn" @click="photoDialog = false"><AppIcon name="close" />关闭</button>
      </template>
    </el-dialog>

    <el-dialog
      v-model="monitorVisible"
      class="task-live-dialog"
      title="任务实时监控"
      width="min(1180px, 96vw)"
      top="4vh"
      destroy-on-close
    >
      <template v-if="monitorTask">
        <div class="live-hint" style="margin-bottom: 10px">
          <i class="live-dot" />{{ monitorTask.taskCode }} · {{ monitorTask.taskName }}
          <span class="muted">
            {{ isRunning(monitorTask) ? "执行中" : monitorTask.taskStatus }} · 每
            {{ REFRESH_MS / 1000 }}s 刷新
          </span>
          <template v-if="lastRefreshed">
            <span class="muted"> · 上次 {{ lastRefreshed }}</span>
          </template>
        </div>
        <TaskLiveMonitor
          :task="monitorTask"
          :device="deviceOf(monitorTask)"
          :route="routeOf(monitorTask, monitorSnapshot)"
          :map="mapOf(monitorTask, monitorSnapshot)"
          :path="livePath"
          :refreshed-at="lastRefreshed"
        />
      </template>
      <div v-else class="empty-box" style="padding: 24px 0">任务已不存在</div>
    </el-dialog>
  </div>
</template>

<style scoped>
/* 列表视图：状态列 = 状态徽标（点击筛选）+ 状态下拉（直接改状态） */
.status-cell {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.status-select {
  width: auto;
  min-width: 84px;
  height: 28px;
  padding: 0 7px;
  font-size: 12px;
}

/* 手机端拖动卡片：跟手浮层 + 目标列高亮 */
.touch-drag-ghost {
  position: fixed;
  z-index: 2200;
  display: flex;
  align-items: center;
  gap: 6px;
  max-width: 78vw;
  padding: 9px 12px;
  border-radius: 10px;
  border: 1px solid #7dd3fc;
  background: #fff;
  box-shadow: 0 10px 26px rgb(15 23 42 / 24%);
  color: var(--text, #0f172a);
  font-size: 12px;
  font-weight: 600;
  pointer-events: none;
  transform: translate(-50%, -50%);
}

.touch-drag-ghost .ic {
  width: 14px;
  height: 14px;
  flex: none;
  color: #0284c7;
}

.touch-drag-ghost span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.touch-drag-ghost small {
  flex: none;
  padding: 2px 6px;
  border-radius: 999px;
  background: #e0f2fe;
  color: #0369a1;
  font-size: 10.5px;
  font-weight: 700;
}

.kcol.drop-target {
  outline: 2px dashed #0284c7;
  outline-offset: -3px;
  background: #dbeefe;
}

/* 详情顶部：实时更新提示 + 全部折叠（内容很长，先给个一键收起） */
.detail-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 10px;
}

/* 详情 / 监控内容较长（视频 + 地图 + 事件流）：弹窗主体自己滚动，
   标题栏固定，避免整页跟着滚、关闭按钮被顶出屏幕 */
.task-live-dialog :deep(.el-dialog__body) {
  max-height: 82vh;
  overflow: auto;
}

/* 详情弹窗底部内边距给 0：操作栏是 sticky 的，它自己带背景与内边距，
   否则滚动时下面会露出一条透出内容的缝 */
.task-detail-dialog :deep(.el-dialog__body) {
  padding-bottom: 0;
}

/* 任务信息：自适应多列（宽屏 3~4 列），值改成上下排 —— 一行一项的右对齐
   在窄列里会把长值折成好几行，反而更高。 */
.kv-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(196px, 1fr));
  gap: 0 20px;
}

.kv-grid .kv {
  flex-direction: column;
  align-items: stretch;
  gap: 2px;
  padding: 7px 0;
}

.kv-grid .kv b {
  text-align: left;
}

/* 带长说明 / 会换行的项跨整行，不要在窄列里挤成一条 */
.kv-grid .kv-wide {
  grid-column: 1 / -1;
}

/* 详情底部操作栏：始终贴底可见（弹窗主体是滚动容器） */
.detail-actions {
  position: sticky;
  bottom: 0;
  z-index: 4;
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin: 16px -22px 0;
  padding: 10px 22px;
  background: rgb(255 255 255 / 97%);
  border-top: 1px solid var(--line, #e2e8f0);
  box-shadow: 0 -4px 12px rgb(15 23 42 / 5%);
}

/* 计划关联告警：一行一条，右侧「工单」直达来源工单详情 */
.alert-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.alert-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 10px;
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 8px;
  background: #f8fafc;
}
.alert-content {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-1, #0f172a);
  line-height: 1.5;
  word-break: break-word;
}
.alert-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  margin-top: 3px;
  font-size: 11px;
  line-height: 1.5;
}

/* 自动开灯：卡片式布局，勾选框一行、夜间时段单独一块，
   避免「夜间时段 + 两颗时间选择器 + 说明」挤在半列宽度里换行 */
.light-card {
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 10px;
  padding: 10px 12px;
  background: var(--bg-1, #fff);
}
.light-switches {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 20px;
}
.light-switches .chk {
  white-space: nowrap;
}
.light-night {
  display: grid;
  grid-template-columns: auto 1fr;
  align-items: center;
  gap: 8px 12px;
  margin-top: 10px;
  padding: 10px 12px;
  border: 1px solid #eef2f7;
  border-radius: 9px;
  background: #f8fafc;
}
.light-night-label {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2, #475569);
  white-space: nowrap;
}
.light-night-times {
  display: flex;
  align-items: center;
  gap: 8px;
}
.light-night-times :deep(.el-select) {
  width: 124px;
  flex: 0 0 124px;
}
.light-night-tip {
  grid-column: 1 / -1;
  margin: 0;
  font-size: 10.5px;
  line-height: 1.6;
  color: var(--text-3, #94a3b8);
}
.light-note {
  margin: 10px 0 0;
  padding-top: 8px;
  border-top: 1px dashed #eef2f7;
  font-size: 10.5px;
  line-height: 1.7;
  color: var(--text-3, #64748b);
}
@media (max-width: 900px) {
  .detail-actions {
    margin: 16px -16px 0;
    padding: 10px 16px calc(10px + env(safe-area-inset-bottom));
  }
  .detail-actions .btn {
    flex: 1 1 auto;
    justify-content: center;
  }
}
@media (max-width: 640px) {
  .kv-grid {
    grid-template-columns: repeat(auto-fit, minmax(142px, 1fr));
    gap: 0 14px;
  }
  .light-night {
    grid-template-columns: 1fr;
  }
  .light-night-times :deep(.el-select) {
    width: 100%;
    flex: 1 1 0;
  }
}

/* 定位容错：长直道 / 特征重复路段的两个旋钮 */
.locate-card {
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 10px;
  padding: 10px 12px;
  background: var(--bg-1, #fff);
}
.locate-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}
.locate-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2, #475569);
  white-space: nowrap;
}
.locate-unit {
  font-size: 11.5px;
  color: var(--text-3, #94a3b8);
}
.locate-row :deep(.el-input-number) {
  width: 120px;
}
.locate-tip {
  margin: 8px 0 0;
  font-size: 10.5px;
  line-height: 1.7;
  color: var(--text-3, #64748b);
}

/* 计划时间段：两颗时间选择器 + 分隔符。用选择器而不是输入框，
   时间窗是调度依据，手填一个 `9点` 就等于这条计划永远不跑 */
.time-range {
  display: flex;
  align-items: center;
  gap: 6px;
}
.time-range :deep(.el-select) {
  flex: 0 1 220px;
  min-width: 120px;
}
.time-range .time-sep {
  color: var(--text-3, #94a3b8);
}
.time-range.disabled {
  opacity: 0.55;
}

/* 执行日：周一到周日的开关片 */
.weekday-row {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}
.weekday-row.disabled {
  opacity: 0.55;
}
.weekday-chip {
  width: 28px;
  height: 28px;
  border-radius: 8px;
  border: 1px solid var(--line, #e2e8f0);
  background: var(--bg-1, #fff);
  color: var(--text-2, #475569);
  font-size: 12px;
  cursor: pointer;
  transition: all 0.15s ease;
}
.weekday-chip:hover:not(:disabled) {
  border-color: var(--primary, #2563eb);
  color: var(--primary, #2563eb);
}
.weekday-chip.on {
  background: var(--primary, #2563eb);
  border-color: var(--primary, #2563eb);
  color: #fff;
}
.weekday-chip:disabled {
  cursor: not-allowed;
}

/* 详情正文：左「地图 / 信息 / 录像…」+ 右「任务事件」常驻栏。
   以前事件是正文里的一块（夹在序列与录像之间），盯地图时它在下面好几屏外，
   出了告警要滚下去看一眼再滚回来。现在地图旁边就一直能看到。 */
.detail-body {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 296px;
  gap: 4px 14px;
  align-items: start;
}

/* 收起事件栏：正文回到整宽（地图能看大一点） */
.detail-body.no-rail {
  grid-template-columns: minmax(0, 1fr);
}

.detail-main {
  min-width: 0;
}

/* 事件栏跟着正文滚但自己不动。
   ⚠ `.el-dialog` 带 `overflow: hidden`，它就是一个（永远不会滚的）滚动容器，
   里面所有 `position: sticky` 都会退化成静止——而它是 Element Plus 自己的样式、
   拿不到本组件的 `data-v` 属性（`class` 传进组件后没带上去，现有的
   `.task-detail-dialog :deep(.el-dialog__body)` 就是这么失效的），所以只能用
   `:global()` 改它。 */
:global(.task-detail-dialog.el-dialog) {
  overflow: visible;
}

.detail-events-rail {
  position: sticky;
  top: 12px;
  z-index: 2;
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 72vh;
  padding: 8px 10px 10px;
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 10px;
  background: var(--bg-1, #fff);
}

.rail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--line-2, #eef2f7);
}

.rail-title {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  font-weight: 700;
  color: var(--text, #0f172a);
  white-space: nowrap;
}

.rail-title .ic {
  width: 13px;
  height: 13px;
  color: var(--brand, #0284c7);
}

.rail-hide {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px 4px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: var(--muted, #64748b);
  font-size: 10.5px;
  cursor: pointer;
}

.rail-hide:hover {
  background: #f1f5f9;
  color: var(--brand, #0284c7);
}

/* 事件流会一直堆（每轮下发 / 告警 / 呼叫留痕都写一条）：列自己滚动、新记录在上 */
.rail-list {
  flex: 1 1 auto;
  min-height: 0;
  overflow-y: auto;
  overscroll-behavior: contain;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-right: 2px;
}

.rail-item {
  padding: 6px 8px;
  border: 1px solid var(--line-2, #eef2f7);
  border-radius: 8px;
  background: #fcfdff;
  font-size: 11.5px;
  line-height: 1.6;
}

.rail-item-top {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.rail-item-title {
  margin-top: 1px;
  color: var(--text, #0f172a);
  word-break: break-word;
}

.rail-item-desc {
  margin-top: 2px;
  color: var(--text-2, #475569);
  word-break: break-word;
}

/* 弹窗窄到放不下两栏（企业微信内置浏览器 / 笔记本半屏 / 平板 / 手机）：
   回上下两栏；事件栏不再坠到正文最底下（那里要滑过地图 / 信息 / 录像…才好翻到），
   改成排在顶部「详情条」下面、地图上面，限制高度自己滚动，默认一眼就能看到最新事件。 */
@media (max-width: 1000px) {
  .detail-body {
    grid-template-columns: minmax(0, 1fr);
  }
  .detail-events-rail {
    position: static;
    order: -1;
    max-height: 200px;
    margin-bottom: 4px;
  }
}

@media (max-width: 640px) {
  .detail-events-rail {
    max-height: 168px;
  }
}

/* 远程呼叫：输入框 + 时长下拉 + 呼叫 / 停止，窄屏自动换行 */
.call-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.call-row .input {
  flex: 1 1 240px;
  min-width: 0;
  height: 32px;
  font-size: 12px;
}
.call-row .btn {
  flex: 0 0 auto;
}
</style>
