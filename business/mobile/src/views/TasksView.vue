<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { useRouter } from "vue-router";
import AppIcon from "@/components/AppIcon.vue";
import EmptyState from "@/components/EmptyState.vue";
import MobileShell from "@/components/MobileShell.vue";
import SheetModal from "@/components/SheetModal.vue";
import StatusTag from "@/components/StatusTag.vue";
import MobileFrontCamera from "@/components/MobileFrontCamera.vue";
import { deviceApi, mapApi, routeApi, taskApi } from "@/api/ops";
import type {
  Device,
  MapRaster,
  MapVersion,
  Route,
  RouteData,
  RouteSnapshot,
  Task,
  TaskEvent
} from "@/api/types";
import { showToast } from "@/api/http";
import { confirmAction } from "@/utils/confirm";
import { dateTime, shortTime, taskStatusTone } from "@/utils/format";
import { parseRouteData, TASK_STATUSES } from "@/utils/constants";
import { frameOf, mapToCanvas, parseMapPosition, rasterRectOf } from "@/utils/coords";

const router = useRouter();
const tasks = ref<Task[]>([]);
const stats = ref<{ total: number; counts: Record<string, number>; doneRate: number }>({
  total: 0,
  counts: {},
  doneRate: 0
});
const loading = ref(true);
const error = ref("");
const statusFilter = ref("全部");
const viewMode = ref<"list" | "board">("list");
const expandedTags = ref<Record<number, boolean>>({});
let refreshTimer: number | null = null;
let busy = false;

function countOf(key: string) {
  if (key === "全部") return stats.value.total;
  return stats.value.counts[key] ?? 0;
}

async function load(options: { silent?: boolean } = {}) {
  if (busy) return;
  busy = true;
  if (!options.silent) {
    loading.value = true;
    error.value = "";
  }
  try {
    const reqOptions = options.silent ? { silent: true } : undefined;
    const [list, statsData] = await Promise.all([
      taskApi.list(undefined, reqOptions),
      taskApi.stats(reqOptions)
    ]);
    tasks.value = list;
    stats.value = statsData;
    error.value = "";
    if (detailTask.value) {
      detailTask.value = list.find(item => item.id === detailTask.value?.id) ?? detailTask.value;
    }
  } catch {
    if (!options.silent) error.value = "任务列表加载失败，请重试";
  } finally {
    loading.value = false;
    busy = false;
  }
}

const filteredTasks = computed(() => {
  if (statusFilter.value === "全部") return tasks.value;
  return tasks.value.filter(task => task.taskStatus === statusFilter.value);
});

const boardColumns = computed(() =>
  TASK_STATUSES.map(status => ({
    status,
    items: tasks.value.filter(task => task.taskStatus === status)
  }))
);

function isDraft(task: Task) {
  return task.publishStatus === "草稿";
}

function pointTotalOf(task: Task): number | null {
  const raw = task.routeSnapshot?.routeData;
  if (raw) {
    try {
      const data =
        typeof raw === "string" ? parseRouteData(raw) : (raw as RouteData);
      if (Array.isArray(data.points) && data.points.length) return data.points.length;
    } catch {
      /* ignore */
    }
  }
  return null;
}

function progressText(task: Task) {
  const total = pointTotalOf(task);
  if (total) {
    const current = Math.round((Math.max(0, Math.min(100, task.progress)) / 100) * total);
    return `进度 ${current}/${total} · ${task.progress}%`;
  }
  return `进度 ${task.progress}%`;
}

function resumePoint(task: Task) {
  const index = task.resumeIndex;
  return typeof index === "number" && index >= 0 ? index + 1 : null;
}

interface TagItem {
  text: string;
  tone: string;
}

function abnormalTags(task: Task): TagItem[] {
  const items: TagItem[] = [];
  if (task.skippedWaypoints > 0) items.push({ text: `跳过 ${task.skippedWaypoints}`, tone: "warn" });
  if (resumePoint(task) !== null) items.push({ text: `断点 P${resumePoint(task)}`, tone: "warn" });
  if (task.failStreak > 0) items.push({ text: `熔断 ${task.failStreak}`, tone: "danger" });
  if (task.autoRetryCount > 0) items.push({ text: `自动重派 ${task.autoRetryCount}`, tone: "info" });
  return items;
}

function visibleTags(task: Task) {
  const tags = abnormalTags(task);
  if (expandedTags.value[task.id] || tags.length <= 2) return tags;
  return tags.slice(0, 2);
}

function hiddenTagCount(task: Task) {
  const tags = abnormalTags(task);
  return expandedTags.value[task.id] ? 0 : Math.max(0, tags.length - 2);
}

function toggleTags(task: Task) {
  expandedTags.value = { ...expandedTags.value, [task.id]: !expandedTags.value[task.id] };
}

function metaOf(task: Task) {
  const device = task.deviceCode || task.parkName || "未绑定设备";
  const route = task.routeName || task.routeCode || "临时路径";
  const plan =
    task.planStart || task.planEnd
      ? `${task.planStart || "--:--"}-${task.planEnd || "--:--"}`
      : task.executeMode || "立即";
  return `${device} · ${route} · ${plan}`;
}

/* ── 任务操作 ─────────────────────────── */
async function pauseTask(task: Task) {
  try {
    await taskApi.updateStatus(task.id, "已暂停", task.progress);
    showToast(`${task.taskName} 已暂停`, "info");
    await load({ silent: true });
  } catch {
    /* 已提示 */
  }
}

async function resumeTask(task: Task) {
  try {
    await taskApi.updateStatus(task.id, "执行中");
    showToast(`${task.taskName} 已恢复执行`, "success");
    await load({ silent: true });
  } catch {
    /* 已提示 */
  }
}

async function dispatchTask(task: Task, resume: boolean) {
  const ok = await confirmAction(
    resume
      ? `从断点 P${resumePoint(task) ?? 1} 继续执行「${task.taskName}」？之前的航点不再执行。`
      : `立即向设备下发「${task.taskName}」？`,
    { title: resume ? "断点继续" : "开始执行" }
  );
  if (!ok) return;
  try {
    await taskApi.dispatch(task.id, resume ? { resume: true } : {});
    showToast(resume ? "已从断点继续执行" : "任务已下发", "success");
    await load({ silent: true });
  } catch {
    /* 已提示 */
  }
}

async function publishTask(task: Task) {
  try {
    await taskApi.publish(task.id);
    showToast(`${task.taskName} 已发布`, "success");
    await load({ silent: true });
  } catch {
    /* 已提示 */
  }
}

async function unpublishTask(task: Task) {
  const ok = await confirmAction(`将「${task.taskName}」撤回为草稿？撤回后不再自动下发。`, {
    title: "撤回计划"
  });
  if (!ok) return;
  try {
    await taskApi.unpublish(task.id);
    showToast("已撤回为草稿", "info");
    await load({ silent: true });
  } catch {
    /* 已提示 */
  }
}

/* ── 详情 / 监控 ───────────────────────── */
const detailTask = ref<Task | null>(null);
const detailEvents = ref<TaskEvent[]>([]);
const eventsLoading = ref(false);
const detailDevice = ref<Device | null>(null);
const detailRoute = ref<Route | null>(null);
const maps = ref<MapVersion[]>([]);
const detailRaster = ref<MapRaster | null>(null);
const detailRasterLoading = ref(false);
const detailRasterError = ref("");
const detailRasterCache = new Map<string, MapRaster>();
let detailRasterToken = 0;
let eventsTimer: number | null = null;

async function ensureMaps() {
  if (maps.value.length) return;
  try {
    maps.value = await mapApi.list(undefined, { silent: true });
  } catch {
    /* 地图列表失败不影响任务主数据 */
  }
}

async function refreshDetail() {
  if (!detailTask.value) return;
  const id = detailTask.value.id;
  eventsLoading.value = true;
  try {
    const [task, events] = await Promise.all([
      taskApi.get(id, { silent: true }),
      taskApi.events(id, { silent: true })
    ]);
    if (detailTask.value?.id !== id) return;
    detailTask.value = task;
    detailEvents.value = events;
    if (task.deviceId) {
      try {
        const device = await deviceApi.get(task.deviceId, { silent: true });
        if (detailTask.value?.id === id) detailDevice.value = device;
      } catch {
        /* 设备详情失败不影响任务信息 */
      }
    }
  } catch {
    /* 静默 */
  } finally {
    eventsLoading.value = false;
  }
}

async function loadDetailMapContext(task: Task) {
  await ensureMaps();
  if (!task.routeId) return;
  try {
    const route = await routeApi.get(task.routeId);
    if (detailTask.value?.id === task.id) detailRoute.value = route;
  } catch {
    /* 路线读取失败时仍可用任务路线快照 / 园区地图 */
  }
}

async function openDetail(task: Task) {
  detailTask.value = task;
  detailEvents.value = [];
  detailDevice.value = null;
  detailRoute.value = null;
  detailRasterError.value = "";
  await refreshDetail();
  void loadDetailMapContext(task);
  if (eventsTimer) clearInterval(eventsTimer);
  eventsTimer = window.setInterval(() => {
    if (detailTask.value && document.visibilityState === "visible") void refreshDetail();
  }, 5000);
}

function closeDetail() {
  detailTask.value = null;
  detailDevice.value = null;
  detailRoute.value = null;
  if (eventsTimer) {
    clearInterval(eventsTimer);
    eventsTimer = null;
  }
}

/* ── 任务地图（栅格底图 + 路线航点 + 设备实时位置） ───────── */
const detailMap = computed<MapVersion | null>(() => {
  const task = detailTask.value;
  if (!task) return null;
  const snapshot = task.routeSnapshot as RouteSnapshot | null | undefined;
  const candidates = [
    snapshot?.mapVersionId ?? null,
    detailRoute.value?.mapVersionId ?? null,
    detailDevice.value?.activeMapId ?? null
  ];
  for (const id of candidates) {
    if (!id) continue;
    const found = maps.value.find(map => map.id === id);
    if (found) return found;
  }
  return maps.value.find(map => map.parkId === task.parkId && map.status !== "已归档") ?? null;
});

const detailMapFrame = computed(() => frameOf(detailMap.value));
const detailRasterBox = computed(() => rasterRectOf(detailMapFrame.value, detailRaster.value));

async function loadDetailRaster(map: MapVersion | null) {
  const token = ++detailRasterToken;
  detailRasterError.value = "";
  if (!map || !map.filePath) {
    detailRaster.value = null;
    detailRasterLoading.value = false;
    return;
  }
  const cached = detailRasterCache.get(map.id);
  if (cached) {
    detailRaster.value = cached;
    detailRasterLoading.value = false;
    return;
  }
  detailRasterLoading.value = true;
  try {
    const data = await mapApi.raster(map.id);
    detailRasterCache.set(map.id, data);
    if (token === detailRasterToken) detailRaster.value = data;
  } catch {
    if (token === detailRasterToken) {
      detailRaster.value = null;
      detailRasterError.value = "地图底图加载失败，已回退示意地图";
    }
  } finally {
    if (token === detailRasterToken) detailRasterLoading.value = false;
  }
}

watch(
  () => detailMap.value?.id ?? null,
  () => void loadDetailRaster(detailMap.value)
);

const detailRouteData = computed<RouteData | null>(() => {
  const snapshot = detailTask.value?.routeSnapshot as RouteSnapshot | null | undefined;
  let raw: unknown = snapshot?.routeData;
  if (raw) {
    if (typeof raw === "string") {
      const parsed = parseRouteData(raw);
      if (parsed.points.length) return parsed;
    } else if (typeof raw === "object") {
      const obj = raw as Partial<RouteData>;
      if (Array.isArray(obj.points)) {
        return {
          schemaVersion: obj.schemaVersion ?? 3,
          coordFrame: obj.coordFrame,
          loop: obj.loop ?? "闭环",
          points: obj.points,
          legs: Array.isArray(obj.legs) ? obj.legs : [],
          returnLeg: obj.returnLeg ?? null
        };
      }
    }
  }
  raw = detailRoute.value?.routeData;
  if (typeof raw === "string") {
    const parsed = parseRouteData(raw);
    if (parsed.points.length) return parsed;
  }
  return null;
});

const detailMapGeometry = computed(() => {
  const data = detailRouteData.value;
  const frame = detailMapFrame.value;
  const rawPoints = data?.points ?? [];
  const devicePos = parseMapPosition(detailDevice.value?.position);
  const legacyCanvas = Boolean(data && data.coordFrame !== "map");
  const needNormalize = !legacyCanvas && frame.schematic;
  const all = [
    ...rawPoints.map(point => ({ x: point.x, y: point.y })),
    ...(devicePos ? [devicePos] : [])
  ];
  let minX = 0;
  let maxX = 1;
  let minY = 0;
  let maxY = 1;
  if (needNormalize && all.length) {
    minX = Math.min(...all.map(item => item.x));
    maxX = Math.max(...all.map(item => item.x));
    minY = Math.min(...all.map(item => item.y));
    maxY = Math.max(...all.map(item => item.y));
  }
  const spanX = Math.max(0.001, maxX - minX);
  const spanY = Math.max(0.001, maxY - minY);
  function project(point: { x: number; y: number }) {
    if (legacyCanvas) return { x: point.x, y: point.y };
    if (!needNormalize) return mapToCanvas(frame, point.x, point.y);
    if (all.length < 2) return { x: 400, y: 230 };
    return {
      x: 60 + ((point.x - minX) / spanX) * 680,
      y: 400 - ((point.y - minY) / spanY) * 340
    };
  }
  const skipped = new Set(detailTask.value?.skippedWaypointIndexes ?? []);
  const points = rawPoints.map((point, index) => {
    const pos = project({ x: point.x, y: point.y });
    return {
      index,
      name: point.name || `P${index + 1}`,
      cx: pos.x,
      cy: pos.y,
      skipped: skipped.has(index)
    };
  });
  let polyline = "";
  if (points.length) {
    const list = points.map(point => `${point.cx.toFixed(1)},${point.cy.toFixed(1)}`);
    if (data?.loop === "闭环" && points.length > 2) list.push(list[0]);
    polyline = list.join(" ");
  }
  let deviceMarker: { cx: number; cy: number; label: string } | null = null;
  if (devicePos) {
    const pos = project(devicePos);
    deviceMarker = {
      cx: pos.x,
      cy: pos.y,
      label: detailDevice.value?.deviceId || detailTask.value?.deviceCode || "设备"
    };
  }
  return { points, polyline, deviceMarker };
});

/* ── 新建计划 ─────────────────────────── */
const createSheet = ref(false);
const devices = ref<Device[]>([]);
const routes = ref<Route[]>([]);
const saving = ref(false);
const createForm = reactive({
  taskName: "",
  deviceId: null as number | null,
  routeId: null as number | null,
  executeMode: "周期任务",
  planStart: "08:00",
  planEnd: "18:00",
  scheduleDays: [] as number[],
  publishStatus: "已发布",
  description: ""
});
const weekDays = [
  { value: 1, label: "一" },
  { value: 2, label: "二" },
  { value: 3, label: "三" },
  { value: 4, label: "四" },
  { value: 5, label: "五" },
  { value: 6, label: "六" },
  { value: 7, label: "日" }
];

async function openCreate() {
  createForm.taskName = "";
  createForm.deviceId = devices.value.find(d => d.status !== "离线")?.id ?? devices.value[0]?.id ?? null;
  createForm.routeId = routes.value[0]?.id ?? null;
  createForm.executeMode = "周期任务";
  createForm.planStart = "08:00";
  createForm.planEnd = "18:00";
  createForm.scheduleDays = [];
  createForm.publishStatus = "已发布";
  createForm.description = "";
  createSheet.value = true;
  if (!devices.value.length || !routes.value.length) {
    try {
      const [deviceList, routeList] = await Promise.all([deviceApi.list(), routeApi.list()]);
      devices.value = deviceList;
      routes.value = routeList;
      if (createForm.deviceId == null) {
        createForm.deviceId = deviceList.find(d => d.status !== "离线")?.id ?? deviceList[0]?.id ?? null;
      }
      if (createForm.routeId == null) createForm.routeId = routeList[0]?.id ?? null;
    } catch {
      /* 已提示 */
    }
  }
}

function toggleDay(day: number) {
  const index = createForm.scheduleDays.indexOf(day);
  if (index >= 0) createForm.scheduleDays.splice(index, 1);
  else createForm.scheduleDays.push(day);
  createForm.scheduleDays.sort((a, b) => a - b);
}

async function submitCreate() {
  if (!createForm.taskName.trim()) {
    showToast("请填写任务名称", "warn");
    return;
  }
  if (!createForm.deviceId) {
    showToast("请选择执行设备", "warn");
    return;
  }
  const route = routes.value.find(item => item.id === createForm.routeId) ?? null;
  if (createForm.executeMode === "周期任务") {
    if (!createForm.planStart || !createForm.planEnd) {
      showToast("周期任务必须填写计划时间段", "warn");
      return;
    }
    if (createForm.planStart === createForm.planEnd) {
      showToast("计划时间段开始与结束不能相同", "warn");
      return;
    }
  }
  saving.value = true;
  try {
    await taskApi.create({
      taskName: createForm.taskName.trim(),
      taskType: "巡检任务",
      executeMode: createForm.executeMode,
      deviceId: createForm.deviceId,
      parkId: route?.parkId ?? null,
      zoneId: route?.zoneId ?? null,
      routeId: createForm.routeId,
      planStart: createForm.executeMode === "周期任务" ? createForm.planStart : null,
      planEnd: createForm.executeMode === "周期任务" ? createForm.planEnd : null,
      scheduleDays: createForm.scheduleDays.length ? createForm.scheduleDays.join(",") : null,
      publishStatus: createForm.publishStatus,
      taskStatus: "待执行",
      description: createForm.description || null
    });
    showToast("计划已创建", "success");
    createSheet.value = false;
    await load();
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

onMounted(() => {
  void ensureMaps();
  void load();
  refreshTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") void load({ silent: true });
  }, 15000);
});

onBeforeUnmount(() => {
  if (refreshTimer) clearInterval(refreshTimer);
  if (eventsTimer) clearInterval(eventsTimer);
});

watch(statusFilter, () => {
  expandedTags.value = {};
});
</script>

<template>
  <MobileShell title="计划管理" tab="tasks">
    <div class="page-head">
      <h1>计划管理</h1>
      <p>巡检计划的创建、下发、执行跟踪与看板协作</p>
    </div>

    <div class="action-row">
      <button class="btn sm" @click="router.push('/routes')">
        <AppIcon name="route" :size="15" />路线规划
      </button>
      <button class="btn sm primary" @click="openCreate">
        <AppIcon name="plus" :size="15" />新建计划
      </button>
    </div>

    <div v-if="loading && !tasks.length" class="stat-grid cols-6">
      <div v-for="n in 6" :key="n" class="stat-card">
        <div class="skeleton" style="margin: 4px auto; width: 60%; height: 18px" />
        <div class="skeleton" style="margin: 8px auto 2px; width: 70%; height: 10px" />
      </div>
    </div>
    <div v-else class="stat-grid cols-6">
      <button
        v-for="status in ['全部', ...TASK_STATUSES]"
        :key="status"
        class="stat-card"
        :class="{ on: statusFilter === status }"
        @click="statusFilter = status"
      >
        <div class="val" :class="{ danger: status === '异常' }">{{ countOf(status) }}</div>
        <div class="lbl">{{ status }}</div>
      </button>
    </div>

    <div style="display: flex; align-items: center; justify-content: space-between; margin-top: 12px">
      <div class="segmented">
        <button :class="{ on: viewMode === 'list' }" @click="viewMode = 'list'">
          <AppIcon name="list" :size="14" />列表
        </button>
        <button :class="{ on: viewMode === 'board' }" @click="viewMode = 'board'">
          <AppIcon name="board" :size="14" />看板
        </button>
      </div>
      <span class="live-hint" style="margin-top: 0">
        <i class="live-dot" />进度 5s 上报
      </span>
    </div>

    <div v-if="error" class="error-box">
      <span>{{ error }}</span>
      <button class="btn sm" @click="load()">重试</button>
    </div>

    <template v-if="loading && !tasks.length">
      <div v-for="n in 2" :key="n" class="task-card">
        <div class="skeleton" style="width: 55%; height: 16px" />
        <div class="skeleton" style="margin-top: 10px; width: 80%; height: 12px" />
        <div class="skeleton" style="margin-top: 12px; width: 100%; height: 6px" />
        <div class="skeleton" style="margin-top: 12px; width: 100%; height: 34px" />
      </div>
    </template>

    <div v-else-if="!tasks.length" class="card">
      <EmptyState text="暂无计划，请新建" icon="task" action-text="新建计划" @action="openCreate" />
    </div>

    <!-- 列表视图 -->
    <template v-else-if="viewMode === 'list'">
      <div v-if="!filteredTasks.length" class="card">
        <EmptyState :text="`暂无「${statusFilter}」状态的任务`" icon="task" />
      </div>
      <article v-for="task in filteredTasks" :key="task.id" class="task-card">
        <div style="display: flex; align-items: flex-start; justify-content: space-between; gap: 8px">
          <div style="min-width: 0">
            <div class="line-1" style="font-size: 16px; font-weight: 600">{{ task.taskName }}</div>
            <div class="small muted" style="margin-top: 2px">{{ task.taskCode }}</div>
          </div>
          <div style="display: flex; flex-direction: column; align-items: flex-end; gap: 4px; flex: none">
            <StatusTag :tone="taskStatusTone(task.taskStatus)">{{ task.taskStatus }}</StatusTag>
            <StatusTag :tone="isDraft(task) ? 'muted' : 'brand'">{{ task.publishStatus }}</StatusTag>
          </div>
        </div>

        <div v-if="abnormalTags(task).length" class="chip-row" style="padding: 8px 0 0">
          <StatusTag
            v-for="tag in visibleTags(task)"
            :key="tag.text"
            :tone="tag.tone"
          >
            {{ tag.text }}
          </StatusTag>
          <button v-if="hiddenTagCount(task)" class="tag" @click="toggleTags(task)">
            +{{ hiddenTagCount(task) }} 更多
          </button>
          <button v-if="expandedTags[task.id] && abnormalTags(task).length > 2" class="tag" @click="toggleTags(task)">
            收起
          </button>
        </div>

        <div class="sub line-1" style="margin-top: 8px; font-size: 13px">{{ metaOf(task) }}</div>

        <div class="progress" style="margin-top: 10px">
          <i :style="{ width: `${Math.max(0, Math.min(100, task.progress))}%` }" />
        </div>
        <div class="small muted" style="margin-top: 4px">{{ progressText(task) }}</div>

        <div
          class="card-actions"
          style="flex-wrap: wrap"
        >
          <button
            v-if="task.taskStatus === '执行中'"
            class="btn"
            @click="pauseTask(task)"
          >
            <AppIcon name="pause" :size="14" />暂停
          </button>
          <button
            v-if="task.taskStatus === '已暂停'"
            class="btn primary"
            @click="resumeTask(task)"
          >
            <AppIcon name="play" :size="14" />恢复
          </button>
          <button
            v-if="resumePoint(task) !== null && task.taskStatus !== '执行中'"
            class="btn"
            @click="dispatchTask(task, true)"
          >
            <AppIcon name="flag" :size="14" />断点继续
          </button>
          <button
            v-if="task.taskStatus === '待执行' || task.taskStatus === '异常'"
            class="btn primary"
            @click="dispatchTask(task, false)"
          >
            <AppIcon name="play" :size="14" />开始执行
          </button>
          <button
            v-if="isDraft(task) && task.taskStatus !== '执行中' && task.taskStatus !== '已暂停'"
            class="btn"
            @click="publishTask(task)"
          >
            <AppIcon name="send" :size="14" />发布
          </button>
          <button
            v-if="!isDraft(task) && task.taskStatus !== '执行中' && task.taskStatus !== '已暂停'"
            class="btn"
            @click="unpublishTask(task)"
          >
            <AppIcon name="undo" :size="14" />撤回
          </button>
          <button class="btn" @click="openDetail(task)">
            <AppIcon name="eye" :size="14" />监控 / 详情
          </button>
        </div>
      </article>
    </template>

    <!-- 看板视图 -->
    <template v-else>
      <div class="board">
        <section v-for="col in boardColumns" :key="col.status" class="board-col">
          <div class="board-col-head">
            <span style="display: inline-flex; align-items: center; gap: 5px">
              <StatusTag :tone="taskStatusTone(col.status)" :dot="true">{{ col.status }}</StatusTag>
            </span>
            <span class="small muted">{{ col.items.length }}</span>
          </div>
          <div v-if="!col.items.length" class="small muted" style="padding: 8px 2px">暂无任务</div>
          <article v-for="task in col.items" :key="task.id" class="task-card" @click="openDetail(task)">
            <div class="line-1" style="font-weight: 600">{{ task.taskName }}</div>
            <div class="small muted line-1" style="margin-top: 2px">{{ metaOf(task) }}</div>
            <div class="progress" style="margin-top: 8px">
              <i :style="{ width: `${Math.max(0, Math.min(100, task.progress))}%` }" />
            </div>
            <div class="small muted" style="margin-top: 4px">{{ progressText(task) }}</div>
            <div v-if="abnormalTags(task).length" class="chip-row" style="padding-top: 6px">
              <StatusTag v-for="tag in visibleTags(task)" :key="tag.text" :tone="tag.tone">
                {{ tag.text }}
              </StatusTag>
            </div>
          </article>
        </section>
      </div>
    </template>

    <!-- 任务详情 / 监控 -->
    <SheetModal v-if="detailTask" :title="`任务详情 · ${detailTask.taskCode}`" @close="closeDetail">
      <!-- 监控画面：与设备详情 / 实时视频同源同路（背包 dogcam） -->
      <div class="task-video">
        <div class="task-video-head">
          <span><AppIcon name="video" :size="15" />实时监控</span>
          <span class="small muted">{{ detailTask.deviceCode || "未绑定设备" }}</span>
        </div>
        <MobileFrontCamera
          v-if="detailTask.deviceCode"
          :device="detailTask.deviceCode"
          :title="`${detailTask.deviceCode} · 前置摄像头`"
        />
        <div v-else class="task-video-empty">
          <AppIcon name="video" :size="24" />
          <span>任务未绑定执行设备，暂无视频源</span>
        </div>
      </div>

      <!-- 任务地图：地图底图 + 路线航点 + 设备位置 -->
      <div class="task-map">
        <div class="task-map-head">
          <span><AppIcon name="pin" :size="15" />任务地图</span>
          <span class="small muted">
            {{ detailMap?.mapName || (detailMapGeometry.points.length ? "示意地图" : "暂无地图") }}
          </span>
        </div>
        <div class="map-stage" style="aspect-ratio: 800 / 460">
          <svg viewBox="0 0 800 460" preserveAspectRatio="xMidYMid meet">
            <defs>
              <pattern id="task-map-grid" width="40" height="40" patternUnits="userSpaceOnUse">
                <path d="M 40 0 L 0 0 0 40" fill="none" stroke="#dbe8f3" stroke-width="1" />
              </pattern>
            </defs>
            <rect x="0" y="0" width="800" height="460" fill="#eaf4fb" />
            <image
              v-if="detailRasterBox"
              :href="detailRasterBox.href"
              :x="detailRasterBox.x"
              :y="detailRasterBox.y"
              :width="detailRasterBox.width"
              :height="detailRasterBox.height"
              preserveAspectRatio="none"
            />
            <template v-else>
              <rect x="0" y="0" width="800" height="460" fill="url(#task-map-grid)" />
              <path
                d="M60 120 Q200 40 360 110 T690 90"
                fill="none"
                stroke="#c6dcec"
                stroke-width="10"
                stroke-linecap="round"
              />
              <path
                d="M90 340 Q260 300 420 350 T720 300"
                fill="none"
                stroke="#c6dcec"
                stroke-width="10"
                stroke-linecap="round"
              />
            </template>

            <polyline
              v-if="detailMapGeometry.polyline"
              :points="detailMapGeometry.polyline"
              fill="none"
              stroke="#0369a1"
              stroke-width="4"
              stroke-linecap="round"
              stroke-linejoin="round"
            />

            <g v-for="point in detailMapGeometry.points" :key="`p-${point.index}`">
              <circle
                :cx="point.cx"
                :cy="point.cy"
                r="8"
                :fill="point.skipped ? '#dc2626' : '#0369a1'"
                stroke="#fff"
                stroke-width="2"
              />
              <text
                :x="point.cx"
                :y="point.cy - 13"
                text-anchor="middle"
                font-size="14"
                font-weight="600"
                fill="#0f172a"
              >
                {{ point.index + 1 }}
              </text>
            </g>

            <g v-if="detailMapGeometry.deviceMarker">
              <circle
                :cx="detailMapGeometry.deviceMarker.cx"
                :cy="detailMapGeometry.deviceMarker.cy"
                r="16"
                fill="#0284c7"
                opacity="0.2"
              />
              <circle
                :cx="detailMapGeometry.deviceMarker.cx"
                :cy="detailMapGeometry.deviceMarker.cy"
                r="8"
                fill="#0284c7"
                stroke="#fff"
                stroke-width="2"
              />
              <text
                :x="detailMapGeometry.deviceMarker.cx"
                :y="detailMapGeometry.deviceMarker.cy - 18"
                text-anchor="middle"
                font-size="14"
                font-weight="600"
                fill="#0369a1"
              >
                {{ detailMapGeometry.deviceMarker.label }}
              </text>
            </g>
          </svg>

          <div
            v-if="detailRasterLoading || detailRasterError"
            class="task-map-status"
          >
            {{ detailRasterLoading ? "地图加载中…" : detailRasterError }}
          </div>
          <div
            v-if="!detailMapGeometry.points.length && !detailMapGeometry.deviceMarker"
            class="task-map-empty"
          >
            <AppIcon name="pin" :size="24" />
            <span>暂无路线或设备位置数据</span>
          </div>
        </div>
      </div>

      <div class="kv">
        <span class="k">任务名称</span>
        <span class="v">{{ detailTask.taskName }}</span>
      </div>
      <div class="kv">
        <span class="k">状态</span>
        <span class="v">
          <StatusTag :tone="taskStatusTone(detailTask.taskStatus)">{{ detailTask.taskStatus }}</StatusTag>
          <StatusTag :tone="isDraft(detailTask) ? 'muted' : 'brand'" style="margin-left: 6px">
            {{ detailTask.publishStatus }}
          </StatusTag>
        </span>
      </div>
      <div class="kv"><span class="k">设备 / 园区</span><span class="v">{{ detailTask.deviceCode || "—" }} · {{ detailTask.parkName || "—" }}</span></div>
      <div class="kv"><span class="k">路线</span><span class="v">{{ detailTask.routeName || detailTask.routeCode || "临时路径" }}</span></div>
      <div class="kv"><span class="k">执行模式</span><span class="v">{{ detailTask.executeMode || "—" }}</span></div>
      <div class="kv"><span class="k">计划时间</span><span class="v">{{ detailTask.planStart || "--:--" }} - {{ detailTask.planEnd || "--:--" }}</span></div>
      <div class="kv"><span class="k">进度</span><span class="v">{{ progressText(detailTask) }}</span></div>
      <div v-if="resumePoint(detailTask) !== null" class="kv">
        <span class="k">断点</span>
        <span class="v">P{{ resumePoint(detailTask) }}（修复后可「断点继续」）</span>
      </div>
      <div v-if="detailTask.skippedWaypoints > 0" class="kv">
        <span class="k">跳过航点</span>
        <span class="v">{{ detailTask.skippedWaypoints }} 个（索引：{{ detailTask.skippedWaypointIndexes.join(", ") || "—" }}）</span>
      </div>
      <div v-if="detailTask.failStreak > 0" class="kv">
        <span class="k">连续失败</span>
        <span class="v">{{ detailTask.failStreak }} 次（{{ dateTime(detailTask.failStreakStartedAt) }} 起）</span>
      </div>
      <div v-if="detailTask.autoRetryCount > 0" class="kv">
        <span class="k">自动重派</span>
        <span class="v">{{ detailTask.autoRetryCount }} 次 · {{ dateTime(detailTask.autoRetryAt) }}</span>
      </div>
      <div class="kv"><span class="k">更新时间</span><span class="v small">{{ dateTime(detailTask.updatedAt) }}</span></div>

      <div class="field">
        <label>实时事件 <span v-if="eventsLoading" class="muted">刷新中…</span></label>
        <template v-if="detailEvents.length">
          <div v-for="event in detailEvents.slice(0, 20)" :key="event.id" class="list-row">
            <div class="grow">
              <div class="line-1" style="font-size: 13px">{{ event.title }}</div>
              <div class="small muted">
                {{ shortTime(event.createdAt) }}{{ event.actor ? ` · ${event.actor}` : "" }}{{ event.description ? ` · ${event.description}` : "" }}
              </div>
            </div>
          </div>
        </template>
        <div v-else class="small muted" style="padding: 8px 0">暂无事件</div>
      </div>

      <template #footer>
        <button v-if="detailTask.taskStatus === '执行中'" class="btn" @click="pauseTask(detailTask)">
          暂停
        </button>
        <button v-if="detailTask.taskStatus === '已暂停'" class="btn" @click="resumeTask(detailTask)">
          恢复
        </button>
        <button
          v-if="resumePoint(detailTask) !== null && detailTask.taskStatus !== '执行中'"
          class="btn"
          @click="dispatchTask(detailTask, true)"
        >
          断点继续
        </button>
        <button
          v-if="detailTask.taskStatus === '待执行' || detailTask.taskStatus === '异常'"
          class="btn primary"
          @click="dispatchTask(detailTask, false)"
        >
          开始执行
        </button>
        <button class="btn" @click="closeDetail">关闭</button>
      </template>
    </SheetModal>

    <!-- 新建计划 -->
    <SheetModal v-if="createSheet" title="新建计划" @close="createSheet = false">
      <div class="field">
        <label>计划名称</label>
        <input v-model="createForm.taskName" placeholder="如：1 号园区夜间巡检" />
      </div>
      <div class="field">
        <label>执行设备</label>
        <select v-model="createForm.deviceId">
          <option :value="null">请选择设备</option>
          <option v-for="device in devices" :key="device.id" :value="device.id">
            {{ device.deviceId }}{{ device.parkName ? ` · ${device.parkName}` : "" }}
          </option>
        </select>
      </div>
      <div class="field">
        <label>巡检路线</label>
        <select v-model="createForm.routeId">
          <option :value="null">临时路径（不绑路线）</option>
          <option v-for="route in routes" :key="route.id" :value="route.id">
            {{ route.routeName }}（{{ route.pointCount }} 点）
          </option>
        </select>
        <button
          class="btn plain sm"
          style="margin-top: 4px"
          @click="createSheet = false; router.push('/routes')"
        >
          <AppIcon name="route" :size="14" />管理 / 新建路线
        </button>
      </div>
      <div class="field-row">
        <div class="field">
          <label>执行模式</label>
          <select v-model="createForm.executeMode">
            <option>周期任务</option>
            <option>立即执行</option>
          </select>
        </div>
        <div class="field">
          <label>发布状态</label>
          <select v-model="createForm.publishStatus">
            <option>已发布</option>
            <option>草稿</option>
          </select>
        </div>
      </div>
      <template v-if="createForm.executeMode === '周期任务'">
        <div class="field-row">
          <div class="field">
            <label>开始时间</label>
            <input v-model="createForm.planStart" type="time" />
          </div>
          <div class="field">
            <label>结束时间</label>
            <input v-model="createForm.planEnd" type="time" />
          </div>
        </div>
        <div class="field">
          <label>执行日（不选 = 每天）</label>
          <div class="chip-row">
            <button
              v-for="day in weekDays"
              :key="day.value"
              type="button"
              class="chip"
              :class="{ on: createForm.scheduleDays.includes(day.value) }"
              @click="toggleDay(day.value)"
            >
              周{{ day.label }}
            </button>
          </div>
        </div>
      </template>
      <div class="field">
        <label>备注</label>
        <textarea v-model="createForm.description" rows="2" placeholder="可选" />
      </div>
      <template #footer>
        <button class="btn" @click="createSheet = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="submitCreate">
          {{ saving ? "创建中…" : "创建计划" }}
        </button>
      </template>
    </SheetModal>
  </MobileShell>
</template>

<style scoped>
.task-video {
  margin-bottom: 10px;
}

.task-video-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 6px;
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
}

.task-video-head > span:first-child {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.task-video-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  aspect-ratio: 16 / 9;
  border-radius: 10px;
  border: 1px dashed var(--line);
  background: var(--muted-bg);
  color: var(--muted);
  font-size: 12px;
}

.task-map {
  margin-bottom: 10px;
}

.task-map-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 6px;
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
}

.task-map-head > span:first-child {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.task-map-status {
  position: absolute;
  left: 8px;
  top: 8px;
  max-width: calc(100% - 16px);
  padding: 3px 8px;
  border-radius: 999px;
  background: rgba(15, 23, 42, 0.62);
  color: #e2e8f0;
  font-size: 10px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  pointer-events: none;
}

.task-map-empty {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  color: var(--muted);
  font-size: 12px;
  background: rgba(255, 255, 255, 0.55);
  pointer-events: none;
}
</style>
