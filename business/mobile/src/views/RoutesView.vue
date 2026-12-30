<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import AppIcon from "@/components/AppIcon.vue";
import EmptyState from "@/components/EmptyState.vue";
import MobileShell from "@/components/MobileShell.vue";
import SheetModal from "@/components/SheetModal.vue";
import StatusTag from "@/components/StatusTag.vue";
import { aiApi, mapApi, parkApi, routeApi, zoneApi } from "@/api/ops";
import type {
  AiCloudInfo,
  AiScene,
  MapRaster,
  MapVersion,
  Park,
  Route,
  RouteData,
  RoutePoint,
  RoutePointAction,
  RouteValidation,
  Zone
} from "@/api/types";
import { showToast } from "@/api/http";
import { confirmAction } from "@/utils/confirm";
import { useCustomLabels } from "@/composables/useCustomLabels";
import {
  ACTION_LIB,
  cloneRouteData,
  computeRouteMetrics,
  headingOf,
  newRouteData,
  normalizeLegs,
  parseRouteData,
  resolveAutoHeadings
} from "@/utils/constants";
import {
  AI_CAMERAS,
  DEFAULT_CLOUD_MODELS,
  LEG_NEAR_ZONES,
  PHOTO_CAMERAS,
  PHOTO_MAX_FRAMES,
  RECORD_CAMERAS,
  RECORD_MAX_CAMERAS,
  SPEAK_MAX_SECS,
  SPEAK_PRESETS,
  THERMAL_LOW_RANGE_MAX,
  THERMAL_MAX_THRESHOLD,
  THERMAL_MIN_THRESHOLD,
  THERMAL_REGION_MAX,
  actionParamSummary,
  actionSummary,
  actionToForm,
  buildActionFromForm,
  defaultActionForm,
  isAiActionType,
  isLightActionType,
  isPhotoActionType,
  isRecordActionType,
  isSpeakActionType,
  isThermalActionType,
  labelsOfScene,
  DEFAULT_LEG_MAX_BOX_RATIO,
  DEFAULT_LEG_MIN_BOX_RATIO,
  legBoxRatioFromPercent,
  legBoxRatioPercentOf,
  legNearFractionFromPercent,
  legNearPercentOf,
  normalizeLegBoxRatioRange,
  taskOfScene,
  validateActionForm,
  type ActionForm,
  type ActionKind
} from "@/utils/actionParams";
import {
  CANVAS_HEIGHT,
  CANVAS_WIDTH,
  canvasToMap,
  frameOf,
  mapToCanvas
} from "@/utils/coords";
import { FAIL_POLICY_OPTIONS, formatFailPolicy, parseFailPolicy, type FailMode } from "@/utils/failPolicy";
import { formatDistance, formatDuration } from "@/utils/format";

interface RouteDraft {
  id: number;
  routeCode: string;
  routeName: string;
  parkId: number | null;
  zoneId: number | null;
  status: string;
  version: string;
  defaultSpeed: number;
  routeDescription: string;
  data: RouteData;
  usedTaskCount: number;
  mapVersionId: string | null;
  updatedAt: string;
}

const routes = ref<Route[]>([]);
const parks = ref<Park[]>([]);
const zones = ref<Zone[]>([]);
const maps = ref<MapVersion[]>([]);
const draft = ref<RouteDraft | null>(null);
const loading = ref(true);
const error = ref("");
const saving = ref(false);
const lastSavedAt = ref("");

const selectedIdx = ref(0);
const activeTab = ref<"point" | "leg">("point");
const mode = ref<"select" | "add">("select");
const snap = ref(true);
const rasterVisible = ref(true);
const labelsVisible = ref(true);
const zoom = ref(1);
/** 地图视图中心相对画布中心的偏移（画布坐标），用于拖动平移 */
const pan = reactive({ x: 0, y: 0 });
const history = ref<string[]>([]);
const moreSheet = ref(false);
const toolSheet = ref(false);
const propertyOpen = ref(true);
const svgRef = ref<SVGSVGElement | null>(null);
const propertyRef = ref<HTMLElement | null>(null);

const raster = ref<MapRaster | null>(null);
const rasterError = ref("");
const rasterCache = new Map<string, MapRaster>();

const mapFrame = computed(() => {
  const map = maps.value.find(item => item.id === draft.value?.mapVersionId) ?? null;
  return frameOf(map);
});

const rasterRect = computed(() => {
  const item = raster.value;
  if (!item || !item.width || !item.height) return null;
  const scale = Math.min(CANVAS_WIDTH / item.width, CANVAS_HEIGHT / item.height);
  const width = item.width * scale;
  const height = item.height * scale;
  return { x: (CANVAS_WIDTH - width) / 2, y: (CANVAS_HEIGHT - height) / 2, width, height };
});

const viewBox = computed(() => {
  const w = CANVAS_WIDTH / zoom.value;
  const h = CANVAS_HEIGHT / zoom.value;
  const maxX = (CANVAS_WIDTH - w) / 2;
  const maxY = (CANVAS_HEIGHT - h) / 2;
  const offsetX = Math.min(maxX, Math.max(-maxX, pan.x));
  const offsetY = Math.min(maxY, Math.max(-maxY, pan.y));
  return {
    x: CANVAS_WIDTH / 2 + offsetX - w / 2,
    y: CANVAS_HEIGHT / 2 + offsetY - h / 2,
    w,
    h
  };
});

const canvasPoints = computed(() => {
  if (!draft.value) return [];
  return draft.value.data.points.map(point => ({
    point,
    ...mapToCanvas(mapFrame.value, point.x, point.y)
  }));
});

const mainPolyline = computed(() => {
  if (!canvasPoints.value.length) return "";
  const list = canvasPoints.value.map(p => `${p.x.toFixed(1)},${p.y.toFixed(1)}`);
  if (draft.value?.data.loop === "闭环" && canvasPoints.value.length > 2) {
    list.push(list[0]);
  }
  return list.join(" ");
});

const returnPolyline = computed(() => {
  const data = draft.value?.data;
  if (!data || data.loop !== "闭环" || data.points.length < 2 || !canvasPoints.value.length) return "";
  const last = canvasPoints.value[canvasPoints.value.length - 1];
  const first = canvasPoints.value[0];
  return `${last.x.toFixed(1)},${last.y.toFixed(1)} ${first.x.toFixed(1)},${first.y.toFixed(1)}`;
});

const metrics = computed(() => {
  if (!draft.value) return null;
  return computeRouteMetrics(draft.value.data, draft.value.defaultSpeed);
});

const selectedPoint = computed<RoutePoint | null>(() => {
  if (!draft.value) return null;
  return draft.value.data.points[selectedIdx.value] ?? null;
});

const selectedLeg = computed(() => {
  if (!draft.value) return null;
  const data = draft.value.data;
  const idx = selectedIdx.value;
  if (idx < data.legs.length) {
    return { leg: data.legs[idx], label: `航段 P${idx + 1} → P${idx + 2}` };
  }
  if (data.loop === "闭环" && data.returnLeg) {
    return { leg: data.returnLeg, label: `返航段 P${data.points.length} → P1` };
  }
  return null;
});

const timelineSteps = computed(() => {
  if (!draft.value) return [];
  const data = draft.value.data;
  const steps: Array<{
    kind: "point" | "leg";
    idx: number;
    title: string;
    sub: string;
    actions: RoutePointAction[];
  }> = [];
  data.points.forEach((point, index) => {
    steps.push({
      kind: "point",
      idx: index,
      title: `航点 ${index + 1}`,
      sub: `${point.name || `P${index + 1}`}${point.skip ? "（跳过不下发）" : ""}`,
      actions: point.actions ?? []
    });
    if (index < data.legs.length && index < data.points.length - 1) {
      steps.push({
        kind: "leg",
        idx: index,
        title: `航段 ${index + 1}`,
        sub: `${data.legs[index].speed} m/s`,
        actions: data.legs[index].actions ?? []
      });
    }
  });
  return steps;
});

const selectedFail = computed(() => parseFailPolicy(selectedPoint.value?.onFail));

/* ── 载入 / 刷新 ───────────────────────── */
async function load() {
  loading.value = true;
  error.value = "";
  try {
    const [routeList, parkList, zoneList, mapList] = await Promise.all([
      routeApi.list(),
      parkApi.list(),
      zoneApi.list(),
      mapApi.list()
    ]);
    routes.value = routeList;
    parks.value = parkList;
    zones.value = zoneList;
    maps.value = mapList;
    if (!draft.value && routeList.length) {
      loadDraft(routeList[0]);
    } else if (draft.value) {
      const updated = routeList.find(item => item.id === draft.value?.id);
      if (!updated) {
        draft.value = null;
        if (routeList.length) loadDraft(routeList[0]);
      }
    }
  } catch {
    error.value = "路线列表加载失败，请重试";
  } finally {
    loading.value = false;
  }
}

function loadDraft(route: Route) {
  draft.value = {
    id: route.id,
    routeCode: route.routeCode,
    routeName: route.routeName,
    parkId: route.parkId,
    zoneId: route.zoneId,
    status: route.status,
    version: route.version,
    defaultSpeed: route.defaultSpeed || 1.2,
    routeDescription: route.routeDescription ?? "",
    data: parseRouteData(route.routeData),
    usedTaskCount: route.usedTaskCount,
    mapVersionId: route.mapVersionId,
    updatedAt: route.updatedAt
  };
  normalizeLegs(draft.value.data, draft.value.defaultSpeed);
  selectedIdx.value = 0;
  activeTab.value = "point";
  history.value = [];
  lastSavedAt.value = "";
  zoom.value = 1;
  pan.x = 0;
  pan.y = 0;
  propertyOpen.value = true;
  void loadRaster(route.mapVersionId);
}

async function loadRaster(mapId: string | null) {
  raster.value = null;
  rasterError.value = "";
  if (!mapId) return;
  const cached = rasterCache.get(mapId);
  if (cached) {
    raster.value = cached;
    return;
  }
  const item = maps.value.find(map => map.id === mapId);
  if (!item || !item.filePath) return;
  try {
    const data = await mapApi.raster(mapId);
    rasterCache.set(mapId, data);
    raster.value = data;
  } catch {
    rasterError.value = "地图底图加载失败，已回退示意图底图";
    raster.value = null;
  }
}

/* ── 编辑历史 / 撤销 ───────────────────── */
function snapshot() {
  if (!draft.value) return;
  history.value.push(JSON.stringify(draft.value.data));
  if (history.value.length > 20) history.value.shift();
}

function undo() {
  if (!draft.value) return;
  const raw = history.value.pop();
  if (!raw) {
    showToast("没有可撤销的操作", "info");
    return;
  }
  draft.value.data = JSON.parse(raw) as RouteData;
  selectedIdx.value = Math.min(selectedIdx.value, Math.max(0, draft.value.data.points.length - 1));
  showToast("已撤销上一步操作", "success");
}

/* ── 画布交互（触屏：单指平移 / 双指缩放 / 拖动航点 / 点击加点） ── */
const pointers = new Map<number, { x: number; y: number }>();
type Gesture =
  | { type: "pan"; startPanX: number; startPanY: number; startClientX: number; startClientY: number }
  | { type: "pinch" }
  | null;
let gesture: Gesture = null;
let pinchStart: {
  dist: number;
  zoom: number;
  mapPoint: { x: number; y: number };
} | null = null;
let dragPointIndex: number | null = null;
let dragPointStart: { clientX: number; clientY: number; moved: boolean } | null = null;

function svgClientToCanvas(clientX: number, clientY: number): { x: number; y: number } | null {
  const svg = svgRef.value;
  if (!svg) return null;
  const rect = svg.getBoundingClientRect();
  if (!rect.width || !rect.height) return null;
  const vb = viewBox.value;
  return {
    x: vb.x + ((clientX - rect.left) / rect.width) * vb.w,
    y: vb.y + ((clientY - rect.top) / rect.height) * vb.h
  };
}

function clampPan() {
  const w = CANVAS_WIDTH / zoom.value;
  const h = CANVAS_HEIGHT / zoom.value;
  const maxX = (CANVAS_WIDTH - w) / 2;
  const maxY = (CANVAS_HEIGHT - h) / 2;
  pan.x = Math.min(maxX, Math.max(-maxX, pan.x));
  pan.y = Math.min(maxY, Math.max(-maxY, pan.y));
}

function resetView() {
  zoom.value = 1;
  pan.x = 0;
  pan.y = 0;
}

function zoomIn() {
  zoom.value = Math.min(4, Math.round((zoom.value + 0.5) * 10) / 10);
  clampPan();
}

function zoomOut() {
  zoom.value = Math.max(1, Math.round((zoom.value - 0.5) * 10) / 10);
  if (zoom.value === 1) {
    pan.x = 0;
    pan.y = 0;
  } else {
    clampPan();
  }
}

function addPointAt(clientX: number, clientY: number) {
  if (!draft.value) return;
  const canvas = svgClientToCanvas(clientX, clientY);
  if (!canvas) return;
  const mapped = canvasToMap(mapFrame.value, canvas.x, canvas.y);
  let { x, y } = mapped;
  if (snap.value) {
    x = Math.round(x * 2) / 2;
    y = Math.round(y * 2) / 2;
  }
  snapshot();
  const data = draft.value.data;
  data.points.push({
    name: `P${data.points.length + 1}`,
    x,
    y,
    dwell: 10,
    heading: 0,
    headingMode: "auto",
    onFail: "终止任务",
    skip: false,
    actions: []
  });
  normalizeLegs(data, draft.value.defaultSpeed);
  selectedIdx.value = data.points.length - 1;
  activeTab.value = "point";
  resolveAutoHeadings(data);
}

function onCanvasPointerDown(event: PointerEvent) {
  if (!draft.value) return;
  if (event.pointerType === "mouse" && event.button !== 0) return;
  svgRef.value?.setPointerCapture?.(event.pointerId);
  pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
  if (pointers.size === 1) {
    gesture = {
      type: "pan",
      startPanX: pan.x,
      startPanY: pan.y,
      startClientX: event.clientX,
      startClientY: event.clientY
    };
  } else if (pointers.size === 2 && svgRef.value) {
    const [a, b] = [...pointers.values()];
    const rect = svgRef.value.getBoundingClientRect();
    const midMap = svgClientToCanvas((a.x + b.x) / 2, (a.y + b.y) / 2);
    if (!rect.width || !rect.height || !midMap) return;
    pinchStart = {
      dist: Math.hypot(a.x - b.x, a.y - b.y) || 1,
      zoom: zoom.value,
      mapPoint: midMap
    };
    gesture = { type: "pinch" };
  }
}

function onCanvasPointerMove(event: PointerEvent) {
  if (dragPointIndex !== null && dragPointStart) {
    if (!draft.value) return;
    const point = draft.value.data.points[dragPointIndex];
    if (!point) return;
    const moved = Math.hypot(event.clientX - dragPointStart.clientX, event.clientY - dragPointStart.clientY) > 3;
    if (!dragPointStart.moved) {
      if (!moved) return;
      // 真正开始拖动时才记录一次撤销快照
      history.value.push(JSON.stringify(draft.value.data));
      if (history.value.length > 20) history.value.shift();
      dragPointStart.moved = true;
    }
    const canvas = svgClientToCanvas(event.clientX, event.clientY);
    if (!canvas) return;
    const mapped = canvasToMap(mapFrame.value, canvas.x, canvas.y);
    let { x, y } = mapped;
    if (snap.value) {
      x = Math.round(x * 2) / 2;
      y = Math.round(y * 2) / 2;
    }
    point.x = x;
    point.y = y;
    resolveAutoHeadings(draft.value.data);
    return;
  }
  if (!pointers.has(event.pointerId)) return;
  pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });

  if (gesture?.type === "pinch" && pointers.size >= 2 && pinchStart && svgRef.value) {
    const [a, b] = [...pointers.values()];
    const dist = Math.hypot(a.x - b.x, a.y - b.y) || 1;
    zoom.value = Math.min(4, Math.max(1, pinchStart.zoom * (dist / pinchStart.dist)));
    const rect = svgRef.value.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const vb = viewBox.value;
    const midX = (a.x + b.x) / 2;
    const midY = (a.y + b.y) / 2;
    const u = (midX - rect.left) / rect.width;
    const v = (midY - rect.top) / rect.height;
    pan.x = pinchStart.mapPoint.x - u * vb.w + vb.w / 2 - CANVAS_WIDTH / 2;
    pan.y = pinchStart.mapPoint.y - v * vb.h + vb.h / 2 - CANVAS_HEIGHT / 2;
    clampPan();
    return;
  }

  if (gesture?.type === "pan" && pointers.size === 1 && svgRef.value && zoom.value > 1) {
    const rect = svgRef.value.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const dx = event.clientX - gesture.startClientX;
    const dy = event.clientY - gesture.startClientY;
    pan.x = gesture.startPanX - dx * (viewBox.value.w / rect.width);
    pan.y = gesture.startPanY - dy * (viewBox.value.h / rect.height);
    clampPan();
  }
}

function onCanvasPointerUp(event: PointerEvent) {
  if (dragPointIndex !== null) {
    dragPointIndex = null;
    dragPointStart = null;
    return;
  }
  if (!pointers.has(event.pointerId)) return;
  const wasPanClick =
    gesture?.type === "pan" &&
    Math.hypot(event.clientX - gesture.startClientX, event.clientY - gesture.startClientY) <= 6;
  pointers.delete(event.pointerId);
  if (pointers.size === 0) {
    if (wasPanClick && mode.value === "add") {
      addPointAt(event.clientX, event.clientY);
    }
    gesture = null;
    pinchStart = null;
  } else if (pointers.size === 1) {
    const [p] = [...pointers.values()];
    gesture = {
      type: "pan",
      startPanX: pan.x,
      startPanY: pan.y,
      startClientX: p.x,
      startClientY: p.y
    };
    pinchStart = null;
  }
}

function startPointDrag(index: number, event: PointerEvent) {
  if (!draft.value || mode.value !== "select") return;
  event.stopPropagation();
  event.preventDefault();
  selectedIdx.value = index;
  activeTab.value = "point";
  svgRef.value?.setPointerCapture?.(event.pointerId);
  dragPointIndex = index;
  dragPointStart = { clientX: event.clientX, clientY: event.clientY, moved: false };
}

function selectPoint(index: number) {
  selectedIdx.value = index;
  activeTab.value = "point";
}

/** 起点 / 途经 / 终点的配色（与桌面端路线编辑器一致） */
function pointColor(index: number) {
  const points = draft.value?.data.points ?? [];
  if (points[index]?.skip) return "#94a3b8";
  const last = (points.length || 1) - 1;
  if (index === 0) return "#0d9488";
  if (index === last) return "#0f172a";
  return "#0284c7";
}

function pointLabel(name?: string) {
  const text = name || "";
  return text.length > 9 ? `${text.slice(0, 9)}…` : text;
}

function selectStep(step: { kind: "point" | "leg"; idx: number }) {
  selectedIdx.value = step.idx;
  activeTab.value = step.kind === "leg" ? "leg" : "point";
}

function deleteSelectedPoint() {
  if (!draft.value || !selectedPoint.value) return;
  const data = draft.value.data;
  snapshot();
  data.points.splice(selectedIdx.value, 1);
  normalizeLegs(data, draft.value.defaultSpeed);
  selectedIdx.value = Math.min(selectedIdx.value, Math.max(0, data.points.length - 1));
}

/* ── 属性编辑 ─────────────────────────── */
function updatePointField<K extends keyof RoutePoint>(key: K, value: RoutePoint[K]) {
  if (!selectedPoint.value) return;
  selectedPoint.value[key] = value;
}

function updateHeadingMode(value: "auto" | "manual") {
  if (!draft.value || !selectedPoint.value) return;
  selectedPoint.value.headingMode = value;
  if (value === "auto") resolveAutoHeadings(draft.value.data);
}

function updateFailMode(value: FailMode) {
  if (!selectedPoint.value) return;
  const retries = selectedFail.value.retries || 2;
  selectedPoint.value.onFail = formatFailPolicy(value, retries);
}

function updateFailRetries(value: number) {
  if (!selectedPoint.value) return;
  const retries = Number.isFinite(value) ? value : 1;
  selectedPoint.value.onFail = formatFailPolicy("retry", retries);
}

/* ── 动作参数编辑（添加 / 修改航点动作与航段任务） ── */
const actionEditorOpen = ref(false);
const actionKind = ref<ActionKind>("point");
const actionEditIndex = ref<number | null>(null);
const actionForm = reactive<ActionForm>(defaultActionForm("可见光拍照", "point"));
const aiCatalog = reactive({
  tasks: [] as AiScene[],
  loading: false,
  error: "",
  cloud: null as AiCloudInfo | null
});

const isAiForm = computed(() => isAiActionType(actionForm.type));
const isPhotoForm = computed(() => isPhotoActionType(actionForm.type));
const isThermalForm = computed(() => isThermalActionType(actionForm.type));
const isSpeakForm = computed(() => isSpeakActionType(actionForm.type));
const isRecordForm = computed(() => isRecordActionType(actionForm.type));
const isLightForm = computed(() => isLightActionType(actionForm.type));
const aiSceneSelected = computed(() => !!taskOfScene(aiCatalog.tasks, actionForm.scene));
const aiFormLabels = computed(() => labelsOfScene(aiCatalog.tasks, actionForm.scene));
const aiCloudModels = computed(() => {
  const cloud = aiCatalog.cloud;
  if (Array.isArray(cloud?.models) && cloud.models.length) return cloud.models;
  return cloud?.model ? [cloud.model] : DEFAULT_CLOUD_MODELS;
});
/** 云端 / 混合引擎允许手动输入模型包之外的标签（本地 RKNN 类别固定） */
const manualEngine = computed(
  () => actionForm.aiEngine === "cloud" || actionForm.aiEngine === "hybrid"
);
const {
  customLabels,
  remember: rememberCustomLabel,
  forget: forgetCustomLabel
} = useCustomLabels();
const newAiLabel = ref("");
const sceneLabelNames = computed(() => new Set(aiFormLabels.value.map(label => label.name)));
/** 自定义标签候选：已勾选的自定义标签 + 本机历史（排除场景自带类别） */
const customLabelOptions = computed(() => {
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (raw: string) => {
    const text = raw.trim();
    if (!text) return;
    const key = text.toLowerCase();
    if (seen.has(key) || sceneLabelNames.value.has(text)) return;
    seen.add(key);
    out.push(text);
  };
  if (!manualEngine.value) return out;
  for (const name of actionForm.labels) push(name);
  for (const name of customLabels.value) push(name);
  return out;
});
const actionPreview = computed(() =>
  actionParamSummary(actionForm, actionKind.value, aiCatalog.tasks)
);
function actionTypesFor(kind: ActionKind) {
  return Object.entries(ACTION_LIB)
    .filter(([, meta]) => {
      const metaKind = meta.kind ?? "both";
      return metaKind === kind || metaKind === "both";
    })
    .map(([name]) => name);
}
const actionTypeOptions = computed(() => {
  const types = actionTypesFor(actionKind.value);
  if (actionForm.type && !types.includes(actionForm.type)) types.push(actionForm.type);
  return types;
});
const pointActionTypes = computed(() => actionTypesFor("point"));
const legActionTypes = computed(() => actionTypesFor("leg"));
const actionEditorTitle = computed(() => {
  const verb = actionEditIndex.value !== null ? "修改" : "添加";
  return `${verb}${actionKind.value === "point" ? "航点动作" : "行进段任务"}`;
});

async function ensureAiCatalog(force = false) {
  if (aiCatalog.loading) return;
  if (aiCatalog.tasks.length && !force) return;
  aiCatalog.loading = true;
  aiCatalog.error = "";
  try {
    const data = await aiApi.scenes();
    aiCatalog.tasks = data.scenes ?? [];
    aiCatalog.cloud = data.cloud ?? null;
    if (!aiCatalog.tasks.length) {
      aiCatalog.error = "平台 AI 模型库还是空的：还没有设备上报过板端模型目录";
    }
  } catch (err) {
    aiCatalog.error = err instanceof Error ? err.message : "读取平台 AI 模型库失败";
  } finally {
    aiCatalog.loading = false;
  }
}

function openActionEditor(kind: ActionKind, index: number | null = null, type?: string) {
  if (!draft.value) return;
  if (kind === "point" && !selectedPoint.value) {
    showToast("请先点选一个航点", "warn");
    return;
  }
  if (kind === "leg" && !selectedLeg.value) {
    showToast("请先点选一段航段", "warn");
    return;
  }
  actionKind.value = kind;
  const target =
    kind === "point" ? selectedPoint.value?.actions : selectedLeg.value?.leg.actions;
  const existing = index === null ? null : target?.[index] ?? null;
  if (existing) {
    Object.assign(actionForm, actionToForm(existing, kind));
    actionEditIndex.value = index;
  } else {
    const fallback = kind === "leg" ? "录像采集" : "可见光拍照";
    const nextType = type && ACTION_LIB[type] ? type : fallback;
    Object.assign(actionForm, defaultActionForm(nextType, kind));
    actionEditIndex.value = null;
  }
  actionEditorOpen.value = true;
  if (isAiActionType(actionForm.type)) void ensureAiCatalog();
}

function closeActionEditor() {
  actionEditorOpen.value = false;
  actionEditIndex.value = null;
}

function onActionTypeChange(event: Event) {
  const type = (event.target as HTMLSelectElement | null)?.value ?? "";
  if (!type) return;
  Object.assign(actionForm, defaultActionForm(type, actionKind.value));
  if (isAiActionType(type)) void ensureAiCatalog();
}

function onAiSceneChange() {
  const known = labelsOfScene(aiCatalog.tasks, actionForm.scene).map(label => label.name);
  // 云端 / 混合引擎切场景时保留模型包之外的自定义标签
  const keepCustom = manualEngine.value
    ? actionForm.labels.filter(name => !known.includes(name))
    : [];
  actionForm.labels = [...known.filter(name => actionForm.labels.includes(name)), ...keepCustom];
}

/** 添加自定义标签（多个用逗号 / 换行分隔）：记入本机历史并立即勾选 */
function addCustomLabel() {
  const parts = newAiLabel.value
    .split(/[,，\n]/)
    .map(item => item.trim())
    .filter(Boolean);
  if (!parts.length) return;
  const next = [...actionForm.labels];
  for (const part of parts) {
    const value = rememberCustomLabel(part);
    if (value && !next.includes(value)) next.push(value);
  }
  actionForm.labels = next;
  newAiLabel.value = "";
}

/** 删除自定义标签：取消勾选 + 从本机历史移除 */
function removeCustomLabel(name: string) {
  forgetCustomLabel(name);
  actionForm.labels = actionForm.labels.filter(item => item !== name);
  if (name in actionForm.aiLabelNotes) {
    const next = { ...actionForm.aiLabelNotes };
    delete next[name];
    actionForm.aiLabelNotes = next;
  }
}

/** 改一个自定义标签的补充说明（云端判定依据） */
function setAiLabelNote(name: string, event: Event) {
  const value = (event.target as HTMLInputElement | null)?.value ?? "";
  actionForm.aiLabelNotes = { ...actionForm.aiLabelNotes, [name]: value };
}

// 切回本地 RKNN：模型包认不了自定义标签，只留场景自带类别
watch(
  () => actionForm.aiEngine,
  value => {
    if (value === "cloud" || value === "hybrid") return;
    if (!sceneLabelNames.value.size) return;
    actionForm.labels = actionForm.labels.filter(name => sceneLabelNames.value.has(name));
  }
);

function isChecked(event: Event) {
  return !!(event.target as HTMLInputElement | null)?.checked;
}

function toggleAiLabel(name: string, checked: boolean) {
  if (checked) {
    if (!actionForm.labels.includes(name)) actionForm.labels.push(name);
  } else {
    actionForm.labels = actionForm.labels.filter(item => item !== name);
  }
}

/** 近距范围输入用百分比（5~95），保存时换算成小数比例 */
function onLegNearPercentChange(event: Event) {
  const target = event.target as HTMLInputElement | null;
  actionForm.aiLegNearFraction = legNearFractionFromPercent(target?.value);
  if (target) target.value = String(legNearPercentOf(actionForm.aiLegNearFraction));
}

/** 目标占比过滤：最小 / 最大百分比输入（min > max 自动互换） */
function applyLegBoxRatio(min: number, max: number) {
  const [lo, hi] = normalizeLegBoxRatioRange(min, max);
  actionForm.aiLegMinBoxRatio = lo;
  actionForm.aiLegMaxBoxRatio = hi;
}

function onLegMinBoxPercentChange(event: Event) {
  const target = event.target as HTMLInputElement | null;
  applyLegBoxRatio(
    legBoxRatioFromPercent(target?.value, DEFAULT_LEG_MIN_BOX_RATIO),
    actionForm.aiLegMaxBoxRatio
  );
  if (target) target.value = String(legBoxRatioPercentOf(actionForm.aiLegMinBoxRatio));
}

function onLegMaxBoxPercentChange(event: Event) {
  const target = event.target as HTMLInputElement | null;
  applyLegBoxRatio(
    actionForm.aiLegMinBoxRatio,
    legBoxRatioFromPercent(target?.value, DEFAULT_LEG_MAX_BOX_RATIO)
  );
  if (target) {
    target.value = String(
      legBoxRatioPercentOf(actionForm.aiLegMaxBoxRatio, DEFAULT_LEG_MAX_BOX_RATIO)
    );
  }
}

function toggleAiCamera(value: string, checked: boolean) {
  if (checked) {
    if (!actionForm.aiCameras.includes(value)) actionForm.aiCameras.push(value);
  } else {
    actionForm.aiCameras = actionForm.aiCameras.filter(item => item !== value);
  }
}

function toggleRecordCamera(value: string, checked: boolean) {
  if (checked) {
    if (actionForm.recordCameras.includes(value)) return;
    if (actionForm.recordCameras.length >= RECORD_MAX_CAMERAS) {
      showToast(`最多同时录 ${RECORD_MAX_CAMERAS} 路，先取消一路再选`, "warn");
      return;
    }
    actionForm.recordCameras.push(value);
  } else {
    actionForm.recordCameras = actionForm.recordCameras.filter(item => item !== value);
  }
}

function pickSpeakPreset(event: Event) {
  const value = (event.target as HTMLSelectElement | null)?.value ?? "";
  if (value) actionForm.speakText = value;
}

function saveActionEditor() {
  if (!draft.value) return;
  const target =
    actionKind.value === "point" ? selectedPoint.value?.actions : selectedLeg.value?.leg.actions;
  if (!target) return;
  const error = validateActionForm(actionForm, {
    kind: actionKind.value,
    dwell: selectedPoint.value?.dwell ?? 0,
    existingActions: target,
    editIndex: actionEditIndex.value,
    tasks: aiCatalog.tasks,
    catalogLoaded: aiCatalog.tasks.length > 0 && !aiCatalog.error
  });
  if (error) {
    showToast(error, "warn");
    return;
  }
  snapshot();
  const action = buildActionFromForm(actionForm, actionKind.value, aiCatalog.tasks);
  const editIndex = actionEditIndex.value;
  if (editIndex !== null && target[editIndex]) {
    target[editIndex] = action;
  } else {
    target.push(action);
  }
  closeActionEditor();
  showToast(`${editIndex !== null ? "已更新" : "已添加"}动作：${action.type}`, "success");
}

function removeAction(target: "point" | "leg", index: number) {
  const list =
    target === "point" ? selectedPoint.value?.actions : selectedLeg.value?.leg.actions;
  if (!list) return;
  snapshot();
  list.splice(index, 1);
}

function applyAutoHeadings() {
  if (!draft.value) return;
  snapshot();
  draft.value.data.points.forEach(point => (point.headingMode = "auto"));
  resolveAutoHeadings(draft.value.data);
  showToast("已按几何自动重算全部航点朝向", "success");
}

/* ── 保存 / 校验 / 发布 / 优化 ─────────── */
function stampSaved() {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  lastSavedAt.value = `${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`;
}

async function persist(silent = false) {
  if (!draft.value) return null;
  normalizeLegs(draft.value.data, draft.value.defaultSpeed);
  resolveAutoHeadings(draft.value.data);
  const updated = await routeApi.update(draft.value.id, {
    routeName: draft.value.routeName,
    parkId: draft.value.parkId,
    zoneId: draft.value.zoneId,
    status: draft.value.status,
    version: draft.value.version,
    loopMode: draft.value.data.loop,
    defaultSpeed: draft.value.defaultSpeed,
    routeDescription: draft.value.routeDescription,
    routeData: cloneRouteData(draft.value.data),
    mapVersionId: draft.value.mapVersionId,
    expectedUpdatedAt: draft.value.updatedAt
  });
  if (draft.value?.id === updated.id) {
    draft.value.status = updated.status;
    draft.value.version = updated.version;
    draft.value.usedTaskCount = updated.usedTaskCount;
    draft.value.updatedAt = updated.updatedAt;
  }
  const index = routes.value.findIndex(item => item.id === updated.id);
  if (index >= 0) routes.value[index] = updated;
  stampSaved();
  if (!silent) showToast("路线已保存", "success");
  return updated;
}

async function saveRoute() {
  if (!draft.value || saving.value) return;
  saving.value = true;
  try {
    await persist(false);
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

const validation = ref<RouteValidation | null>(null);
const validateSheet = ref(false);

async function validateRoute() {
  if (!draft.value || saving.value) return;
  saving.value = true;
  try {
    await persist(true);
    validation.value = await routeApi.validate(draft.value.id);
    validateSheet.value = true;
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

async function publishRoute() {
  if (!draft.value || saving.value) return;
  saving.value = true;
  try {
    await persist(true);
    if (draft.value.data.points.length < 2) {
      showToast("航点不足 2 个，无法发布", "warn");
      return;
    }
    const updated = await routeApi.publish(draft.value.id);
    if (draft.value?.id === updated.id) {
      draft.value.status = updated.status;
      draft.value.version = updated.version;
      draft.value.updatedAt = updated.updatedAt;
    }
    const index = routes.value.findIndex(item => item.id === updated.id);
    if (index >= 0) routes.value[index] = updated;
    showToast(`${updated.routeCode} 已发布为 ${updated.version}`, "success");
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

async function optimizeRoute() {
  if (!draft.value || saving.value) return;
  if (draft.value.data.points.length < 3) {
    showToast("航点不足 3 个，无需优化", "info");
    return;
  }
  saving.value = true;
  try {
    await persist(true);
    const updated = await routeApi.optimize(draft.value.id);
    draft.value.data = parseRouteData(updated.routeData);
    draft.value.status = updated.status;
    draft.value.version = updated.version;
    draft.value.updatedAt = updated.updatedAt;
    normalizeLegs(draft.value.data, draft.value.defaultSpeed);
    selectedIdx.value = 0;
    const index = routes.value.findIndex(item => item.id === updated.id);
    if (index >= 0) routes.value[index] = updated;
    showToast("已按最近邻算法重排航点", "success");
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

/* ── 模拟执行 ─────────────────────────── */
const simulateOpen = ref(false);
const simulateIndex = ref(0);
let simulateTimer: number | null = null;

function startSimulate() {
  if (!draft.value || !draft.value.data.points.length) {
    showToast("暂无航点可模拟执行", "info");
    return;
  }
  simulateOpen.value = true;
  simulateIndex.value = 0;
  if (simulateTimer) clearInterval(simulateTimer);
  simulateTimer = window.setInterval(() => {
    if (!draft.value) return;
    if (simulateIndex.value >= draft.value.data.points.length - 1) {
      if (simulateTimer) clearInterval(simulateTimer);
      simulateTimer = null;
      return;
    }
    simulateIndex.value += 1;
  }, 900);
}

function stopSimulate() {
  simulateOpen.value = false;
  if (simulateTimer) {
    clearInterval(simulateTimer);
    simulateTimer = null;
  }
}

/* ── 路线切换 / 新建 ───────────────────── */
const switchSheet = ref(false);
const createSheet = ref(false);
const createForm = reactive({
  routeName: "",
  parkId: null as number | null,
  zoneId: null as number | null,
  mapVersionId: "",
  defaultSpeed: 1.2,
  routeDescription: ""
});

function mapsOfPark(parkId: number | null, keepId: string | null = null) {
  if (!parkId) return [] as MapVersion[];
  const park = parks.value.find(item => item.id === parkId) ?? null;
  const baselineId = park?.mapVersionId ?? null;
  const usable = (id: string | null) => {
    if (!id) return null;
    const map = maps.value.find(item => item.id === id);
    return map && map.status !== "已归档" ? map : null;
  };
  const result: MapVersion[] = [];
  const baseline = usable(baselineId);
  if (baseline) result.push(baseline);
  for (const id of park?.mapVersionIds ?? []) {
    if (id === baselineId || id === keepId) continue;
    const map = usable(id);
    if (map) result.push(map);
  }
  if (keepId && keepId !== baselineId) {
    const kept = usable(keepId);
    if (kept && !result.some(item => item.id === kept.id)) result.push(kept);
  }
  return result;
}

const createMaps = computed(() => mapsOfPark(createForm.parkId));
const createZones = computed(() => zones.value.filter(zone => zone.parkId === createForm.parkId));

function openCreate() {
  const preferred = parks.value.find(park => park.mapVersionId && mapsOfPark(park.id).length) ?? parks.value[0] ?? null;
  const parkId = preferred?.id ?? null;
  Object.assign(createForm, {
    routeName: "",
    parkId,
    zoneId: zones.value.find(zone => zone.parkId === parkId)?.id ?? null,
    mapVersionId: mapsOfPark(parkId)[0]?.id ?? "",
    defaultSpeed: 1.2,
    routeDescription: ""
  });
  createSheet.value = true;
}

function onCreateParkChange() {
  createForm.zoneId = zones.value.find(zone => zone.parkId === createForm.parkId)?.id ?? null;
  createForm.mapVersionId = mapsOfPark(createForm.parkId)[0]?.id ?? "";
}

async function submitCreate() {
  if (!createForm.routeName.trim()) {
    showToast("请填写路线名称", "warn");
    return;
  }
  if (!createForm.mapVersionId) {
    showToast("请选择地图基线版本；未绑定基线的园区不能编排路线", "warn");
    return;
  }
  saving.value = true;
  try {
    const created = await routeApi.create({
      routeName: createForm.routeName.trim(),
      parkId: createForm.parkId,
      zoneId: createForm.zoneId,
      status: "草稿",
      loopMode: "闭环",
      defaultSpeed: createForm.defaultSpeed,
      routeDescription: createForm.routeDescription || null,
      routeData: newRouteData(),
      mapVersionId: createForm.mapVersionId
    });
    createSheet.value = false;
    routes.value = [created, ...routes.value.filter(item => item.id !== created.id)];
    loadDraft(created);
    mode.value = "add";
    showToast(`路线 ${created.routeCode} 已创建，请点击画布添加航点`, "success");
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

async function deleteRoute() {
  if (!draft.value) return;
  const target = draft.value;
  if (target.usedTaskCount > 0) {
    showToast(`该路线被 ${target.usedTaskCount} 个巡检计划引用，请先换绑再删除`, "warn");
    return;
  }
  const ok = await confirmAction(`删除路线「${target.routeName}」？删除后不可恢复。`, {
    title: "删除路线",
    danger: true
  });
  if (!ok) return;
  try {
    await routeApi.remove(target.id);
    showToast("路线已删除", "success");
    draft.value = null;
    await load();
    if (!draft.value && routes.value.length) loadDraft(routes.value[0]);
  } catch {
    /* 已提示 */
  }
}

onMounted(() => {
  void load();
});
</script>

<template>
  <MobileShell title="巡检任务规划" tab="" :show-tab="true" :back="true">
    <div class="page-head">
      <h1>巡检任务规划</h1>
      <p>可视化编排航点、行进航段与每一点/段执行的采集动作</p>
    </div>

    <div v-if="error" class="error-box">
      <span>{{ error }}</span>
      <button class="btn sm" @click="load()">重试</button>
    </div>

    <template v-if="loading && !draft">
      <div class="card">
        <div class="skeleton" style="width: 50%; height: 16px" />
        <div class="skeleton" style="margin-top: 10px; width: 80%; height: 12px" />
      </div>
      <div class="card">
        <div class="skeleton" style="width: 30%; height: 14px" />
        <div class="skeleton" style="margin-top: 10px; height: 180px" />
      </div>
    </template>

    <div v-else-if="!draft" class="card">
      <EmptyState
        text="暂无路线，请先新建"
        icon="route"
        action-text="新建路线"
        @action="openCreate"
      />
    </div>

    <template v-else>
      <!-- 路线摘要 -->
      <section class="card">
        <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
          <div style="min-width: 0">
            <div class="line-1" style="font-size: 16px; font-weight: 600">
              {{ draft.routeName }}
            </div>
            <div class="small muted" style="margin-top: 2px">
              {{ draft.routeCode }} · {{ draft.version }}
              <StatusTag :tone="draft.status === '已发布' ? 'brand' : 'muted'" style="margin-left: 6px">
                {{ draft.status }}
              </StatusTag>
            </div>
          </div>
          <button class="btn sm" @click="switchSheet = true">
            <AppIcon name="shuffle" :size="14" />切换
          </button>
        </div>
        <div v-if="metrics" class="field-row-inline">
          <span>航点 <b>{{ metrics.pointCount }}</b></span>
          <span>航段 <b>{{ metrics.legCount }}</b></span>
          <span>里程 <b>{{ formatDistance(metrics.distanceM) }}</b></span>
          <span v-if="lastSavedAt" class="muted">已保存 {{ lastSavedAt }}</span>
        </div>
      </section>

      <!-- 地图画布 -->
      <section class="card">
        <div class="route-toolbar">
          <button class="tool-btn" :class="{ on: mode === 'select' }" @click="mode = 'select'">
            <AppIcon name="waypoint" :size="14" />选择
          </button>
          <button class="tool-btn" :class="{ on: mode === 'add' }" @click="mode = 'add'">
            <AppIcon name="plus" :size="14" />加点
          </button>
          <button class="tool-btn" :disabled="!history.length" @click="undo">
            <AppIcon name="undo" :size="14" />撤销
          </button>
          <button
            class="tool-btn"
            :class="{ on: rasterVisible && raster }"
            :disabled="!raster"
            @click="rasterVisible = !rasterVisible"
          >
            <AppIcon name="layers" :size="14" />底图
          </button>
          <button class="tool-btn" @click="toolSheet = true">
            <AppIcon name="more" :size="14" />更多
          </button>
        </div>
        <div v-if="mode === 'add'" class="route-mode-tip">
          <AppIcon name="plus" :size="14" />
          点击地图添加航点{{ snap ? "（吸附 0.5m 网格）" : "" }}
          <button class="btn plain sm" @click="mode = 'select'">完成</button>
        </div>

        <div class="route-canvas-wrap" style="aspect-ratio: 800 / 460">
          <svg
            ref="svgRef"
            :viewBox="`${viewBox.x} ${viewBox.y} ${viewBox.w} ${viewBox.h}`"
            preserveAspectRatio="xMidYMid meet"
            @pointerdown="onCanvasPointerDown"
            @pointermove="onCanvasPointerMove"
            @pointerup="onCanvasPointerUp"
            @pointercancel="onCanvasPointerUp"
          >
            <defs>
              <pattern id="route-grid" width="40" height="40" patternUnits="userSpaceOnUse">
                <path d="M 40 0 L 0 0 0 40" fill="none" stroke="#dbe8f3" stroke-width="1" />
              </pattern>
            </defs>
            <rect x="0" y="0" width="800" height="460" fill="#eaf4fb" />
            <rect x="0" y="0" width="800" height="460" fill="url(#route-grid)" />
            <image
              v-if="rasterVisible && raster && rasterRect"
              :href="raster.image"
              :x="rasterRect.x"
              :y="rasterRect.y"
              :width="rasterRect.width"
              :height="rasterRect.height"
              preserveAspectRatio="none"
              opacity="0.9"
            />
            <!-- 航段：参考桌面端，屏幕恒定粗细 + 虚线 -->
            <polyline
              v-if="mainPolyline"
              :points="mainPolyline"
              fill="none"
              stroke="#0284c7"
              stroke-width="3"
              stroke-dasharray="9 7"
              stroke-linejoin="round"
              stroke-linecap="round"
              opacity="0.85"
              vector-effect="non-scaling-stroke"
            />
            <polyline
              v-if="returnPolyline"
              :points="returnPolyline"
              fill="none"
              stroke="#94a3b8"
              stroke-width="2.4"
              stroke-dasharray="4 7"
              stroke-linecap="round"
              opacity="0.85"
              vector-effect="non-scaling-stroke"
            />
            <!-- 航点：与桌面端同一套视觉（白底 + 彩色内点 + 编号 + 朝向箭头 + 名称牌） -->
            <g
              v-for="(item, index) in canvasPoints"
              :key="index"
              class="route-point"
              :transform="`translate(${item.x},${item.y}) scale(${1 / zoom})`"
              @pointerdown.stop="startPointDrag(index, $event)"
            >
              <!-- 透明点击区（触屏不至于点不中，但不影响视觉大小） -->
              <circle r="18" fill="transparent" pointer-events="all" />
              <!-- 到点朝向：画布 y 轴向下，SVG 旋转取负 -->
              <g v-if="draft" :transform="`rotate(${-headingOf(draft.data, index)})`" opacity="0.9">
                <line
                  x1="11"
                  y1="0"
                  x2="20"
                  y2="0"
                  :stroke="activeTab === 'point' && selectedIdx === index ? '#f59e0b' : '#0ea5e9'"
                  stroke-width="2"
                  stroke-linecap="round"
                />
                <path
                  d="M20 0 l-5 -3 v6 z"
                  :fill="activeTab === 'point' && selectedIdx === index ? '#f59e0b' : '#0ea5e9'"
                />
              </g>
              <circle
                v-if="simulateOpen && index === simulateIndex"
                r="15"
                fill="#06b6d4"
                opacity="0.22"
              />
              <circle
                v-if="activeTab === 'point' && selectedIdx === index"
                r="16"
                fill="none"
                stroke="#f59e0b"
                stroke-width="1.8"
                stroke-dasharray="3.5 2.5"
              />
              <circle r="10" fill="#fff" :stroke="pointColor(index)" stroke-width="2" />
              <circle r="5" :fill="pointColor(index)" />
              <text
                y="2.5"
                font-size="7"
                fill="#fff"
                text-anchor="middle"
                font-weight="700"
                pointer-events="none"
              >
                {{ index + 1 }}
              </text>
              <g v-if="labelsVisible" :transform="`translate(0,${index % 2 ? -24 : 22})`">
                <rect
                  x="-46"
                  y="-9"
                  width="92"
                  height="18"
                  rx="5"
                  fill="#fff"
                  :stroke="activeTab === 'point' && selectedIdx === index ? '#f59e0b' : '#e2e8f0'"
                />
                <text
                  y="3.5"
                  font-size="9.5"
                  fill="#334155"
                  text-anchor="middle"
                  font-weight="600"
                  pointer-events="none"
                >
                  {{ pointLabel(item.point.name || `P${index + 1}`) }}
                </text>
              </g>
            </g>
            <text
              v-if="!canvasPoints.length"
              x="400"
              y="230"
              font-size="14"
              fill="#94a3b8"
              text-anchor="middle"
              pointer-events="none"
            >
              {{ mode === "add" ? "点击画布添加第一个航点" : "还没有航点：先切到「加点」再点画布" }}
            </text>
          </svg>

          <div class="zoom-controls">
            <button aria-label="放大" @click="zoomIn">
              <AppIcon name="plus" :size="16" />
            </button>
            <button aria-label="缩小" @click="zoomOut">
              <AppIcon name="minus" :size="16" />
            </button>
            <button aria-label="定位全部" @click="resetView">
              <AppIcon name="maximize" :size="16" />
            </button>
          </div>
          <div
            style="
              position: absolute;
              left: 8px;
              bottom: 8px;
              font-size: 11px;
              color: #475569;
              background: rgba(255, 255, 255, 0.85);
              padding: 2px 6px;
              border-radius: 4px;
            "
          >
            {{ rasterVisible && raster ? "ROS 栅格底图" : "示意图底图" }} · {{ mapFrame.schematic ? "示意坐标" : "地图米制" }}
          </div>
        </div>

        <div v-if="rasterError" class="small" style="color: var(--warn); margin-top: 6px">
          {{ rasterError }}
        </div>

        <div class="map-legend">
          <span><i style="background: #047857" />起点</span>
          <span><i style="background: #b91c1c" />终点</span>
          <span><i style="background: #0369a1" />途经 / 选中</span>
          <span><i style="background: #06b6d4" />返航段</span>
        </div>

      </section>

      <!-- 执行时序 -->
      <section class="card">
        <div class="card-head">
          <div class="card-title">
            <AppIcon name="activity" :size="16" />执行时序
          </div>
        </div>
        <div class="small muted">到达航点 → 执行点动作 → 行进段持续任务 → 下一航点</div>
        <div v-if="timelineSteps.length" class="step-row" style="margin-top: 8px">
          <button
            v-for="step in timelineSteps"
            :key="`${step.kind}-${step.idx}`"
            class="step-card"
            :class="{ on: selectedIdx === step.idx && activeTab === step.kind }"
            @click="selectStep(step)"
          >
            <b>{{ step.title }}</b>
            <span class="line-1" style="display: block">{{ step.sub }}</span>
            <span v-if="step.actions.length" class="small">{{ step.actions.length }} 个动作</span>
          </button>
        </div>
        <div v-else class="empty-state" style="padding: 12px 0">添加航点后生成执行时序</div>
      </section>

      <!-- 属性面板 -->
      <section ref="propertyRef" class="card">
        <div class="card-head">
          <div class="card-title"><AppIcon name="settings" :size="16" />属性面板</div>
          <div style="display: inline-flex; align-items: center; gap: 4px">
            <button v-if="selectedPoint" class="btn plain sm danger" @click="deleteSelectedPoint">
              <AppIcon name="trash" :size="14" />删点
            </button>
            <button class="btn plain sm" @click="propertyOpen = !propertyOpen">
              {{ propertyOpen ? "收起" : "展开" }}
            </button>
          </div>
        </div>
        <template v-if="propertyOpen">
        <div class="segmented" style="width: 100%">
          <button
            style="flex: 1"
            :class="{ on: activeTab === 'point' }"
            @click="activeTab = 'point'"
          >
            航点属性
          </button>
          <button
            style="flex: 1"
            :class="{ on: activeTab === 'leg' }"
            @click="activeTab = 'leg'"
          >
            航段属性
          </button>
        </div>

        <template v-if="activeTab === 'point'">
          <template v-if="selectedPoint">
            <div class="small muted" style="margin-top: 10px">
              当前编辑：航点 {{ selectedIdx + 1 }}（{{ selectedPoint.name || `P${selectedIdx + 1}` }}）
            </div>
            <div class="field-row">
              <div class="field">
                <label>航点名称</label>
                <input v-model="selectedPoint.name" placeholder="P1" />
              </div>
              <div class="field">
                <label>到点停留（秒）</label>
                <input v-model.number="selectedPoint.dwell" type="number" min="0" step="1" />
              </div>
            </div>
            <div class="field-row">
              <div class="field">
                <label>X（米）</label>
                <input v-model.number="selectedPoint.x" type="number" step="0.1" />
              </div>
              <div class="field">
                <label>Y（米）</label>
                <input v-model.number="selectedPoint.y" type="number" step="0.1" />
              </div>
            </div>
            <div class="field">
              <label>跳过该航点</label>
              <label class="small" style="display: inline-flex; align-items: center; gap: 6px">
                <input v-model="selectedPoint.skip" type="checkbox" />
                不下发这个航点（下发时剔除它和它的动作）
              </label>
            </div>
            <div class="field-row">
              <div class="field">
                <label>朝向模式</label>
                <select
                  :value="selectedPoint.headingMode === 'auto' ? 'auto' : 'manual'"
                  @change="updateHeadingMode(($event.target as HTMLSelectElement).value as 'auto' | 'manual')"
                >
                  <option value="auto">自动朝向下一点</option>
                  <option value="manual">手动绝对角度</option>
                </select>
              </div>
              <div class="field">
                <label>偏航角（度）</label>
                <input
                  :value="Math.round(headingOf(draft.data, selectedIdx) * 10) / 10"
                  type="number"
                  step="1"
                  :disabled="selectedPoint.headingMode === 'auto'"
                  @input="selectedPoint.heading = Number(($event.target as HTMLInputElement).value)"
                />
              </div>
            </div>
            <div class="field-row">
              <div class="field">
                <label>失败策略</label>
                <select
                  :value="selectedFail.mode"
                  @change="updateFailMode(($event.target as HTMLSelectElement).value as FailMode)"
                >
                  <option v-for="opt in FAIL_POLICY_OPTIONS" :key="opt.value" :value="opt.value">
                    {{ opt.label }}
                  </option>
                </select>
              </div>
              <div v-if="selectedFail.mode === 'retry'" class="field">
                <label>最多重跑次数</label>
                <input
                  :value="selectedFail.retries"
                  type="number"
                  min="1"
                  max="5"
                  @input="updateFailRetries(Number(($event.target as HTMLInputElement).value))"
                />
              </div>
            </div>

            <div class="field">
              <label>到点动作（{{ selectedPoint.actions.length }}）</label>
              <div v-if="selectedPoint.actions.length" class="action-list">
                <div v-for="(action, index) in selectedPoint.actions" :key="index" class="action-row">
                  <button class="action-main" @click="openActionEditor('point', index)">
                    <span
                      class="action-ico"
                      :class="ACTION_LIB[action.type]?.tone ?? 'gray'"
                    >
                      <AppIcon :name="ACTION_LIB[action.type]?.icon ?? 'check'" :size="15" />
                    </span>
                    <span class="action-text">
                      <b>{{ action.type }}</b>
                      <span class="small muted">{{ actionSummary(action, 'point') }}</span>
                    </span>
                    <AppIcon name="edit" :size="14" />
                  </button>
                  <button class="action-del" aria-label="删除动作" @click="removeAction('point', index)">
                    <AppIcon name="trash" :size="15" />
                  </button>
                </div>
              </div>
              <div v-else class="small muted">暂未配置动作</div>
              <div class="add-action-grid">
                <button
                  v-for="type in pointActionTypes"
                  :key="type"
                  @click="openActionEditor('point', null, type)"
                >
                  <AppIcon :name="ACTION_LIB[type]?.icon ?? 'check'" :size="15" />{{ type }}
                </button>
              </div>
            </div>
          </template>
          <div v-else class="empty-state" style="padding: 16px 0">
            暂无航点，切换到「加点」后在画布上点击添加
          </div>
        </template>

        <template v-else>
          <template v-if="selectedLeg">
            <div class="small muted" style="margin-top: 10px">{{ selectedLeg.label }}</div>
            <div class="field">
              <label>行进速度（m/s）</label>
              <input v-model.number="selectedLeg.leg.speed" type="number" min="0.2" max="3" step="0.1" />
            </div>
            <div class="field">
              <label>行进段任务（{{ selectedLeg.leg.actions.length }}）</label>
              <div v-if="selectedLeg.leg.actions.length" class="action-list">
                <div v-for="(action, index) in selectedLeg.leg.actions" :key="index" class="action-row">
                  <button class="action-main" @click="openActionEditor('leg', index)">
                    <span
                      class="action-ico"
                      :class="ACTION_LIB[action.type]?.tone ?? 'gray'"
                    >
                      <AppIcon :name="ACTION_LIB[action.type]?.icon ?? 'check'" :size="15" />
                    </span>
                    <span class="action-text">
                      <b>{{ action.type }}</b>
                      <span class="small muted">{{ actionSummary(action, 'leg') }}</span>
                    </span>
                    <AppIcon name="edit" :size="14" />
                  </button>
                  <button class="action-del" aria-label="删除动作" @click="removeAction('leg', index)">
                    <AppIcon name="trash" :size="15" />
                  </button>
                </div>
              </div>
              <div v-else class="small muted">暂未配置行进段任务</div>
              <div class="add-action-grid">
                <button
                  v-for="type in legActionTypes"
                  :key="type"
                  @click="openActionEditor('leg', null, type)"
                >
                  <AppIcon :name="ACTION_LIB[type]?.icon ?? 'check'" :size="15" />{{ type }}
                </button>
              </div>
            </div>
          </template>
          <div v-else class="empty-state" style="padding: 16px 0">
            {{ selectedIdx >= draft.data.points.length - 1 ? "开放路线最后一点没有下一段" : "暂无航段" }}
          </div>
        </template>
        </template>
        <div v-else class="small muted" style="padding: 8px 0">
          已收起属性面板，点击右上角「展开」继续编辑。
        </div>
      </section>

      <div class="route-bottom-space" />
    </template>

    <!-- 固定底部操作栏 -->
    <div class="route-action-bar">
      <template v-if="draft">
        <button class="btn sm" @click="moreSheet = true">
          <AppIcon name="more" :size="15" />更多
        </button>
        <button class="btn sm" :disabled="saving" @click="validateRoute">校验</button>
        <button class="btn sm" :disabled="saving" @click="saveRoute">保存</button>
        <button class="btn sm primary" :disabled="saving" @click="publishRoute">发布</button>
      </template>
      <button v-else class="btn sm primary" @click="openCreate">
        <AppIcon name="plus" :size="15" />新建路线
      </button>
    </div>

    <!-- 更多操作 -->
    <SheetModal v-if="moreSheet" title="更多操作" @close="moreSheet = false">
      <button class="list-row" @click="moreSheet = false; openCreate()">
        <AppIcon name="plus" :size="17" />
        <span class="grow">新建路线</span>
        <AppIcon name="chevron-right" :size="15" />
      </button>
      <button
        class="list-row"
        :disabled="!draft || saving"
        @click="moreSheet = false; optimizeRoute()"
      >
        <AppIcon name="shuffle" :size="17" />
        <span class="grow">优化顺序（最近邻）</span>
        <AppIcon name="chevron-right" :size="15" />
      </button>
      <button
        class="list-row"
        :disabled="!draft"
        @click="moreSheet = false; applyAutoHeadings()"
      >
        <AppIcon name="compass" :size="17" />
        <span class="grow">自动计算朝向</span>
        <AppIcon name="chevron-right" :size="15" />
      </button>
      <button
        class="list-row"
        :disabled="!draft"
        @click="moreSheet = false; startSimulate()"
      >
        <AppIcon name="play" :size="17" />
        <span class="grow">模拟执行</span>
        <AppIcon name="chevron-right" :size="15" />
      </button>
      <button
        class="list-row"
        :disabled="!draft"
        @click="moreSheet = false; propertyOpen = true; propertyRef?.scrollIntoView({ behavior: 'smooth', block: 'start' })"
      >
        <AppIcon name="settings" :size="17" />
        <span class="grow">编辑属性</span>
        <AppIcon name="chevron-right" :size="15" />
      </button>
      <button
        v-if="draft"
        class="list-row"
        style="color: var(--danger)"
        @click="moreSheet = false; deleteRoute()"
      >
        <AppIcon name="trash" :size="17" />
        <span class="grow">删除当前路线</span>
        <AppIcon name="chevron-right" :size="15" />
      </button>
    </SheetModal>

    <!-- 地图工具 -->
    <SheetModal v-if="toolSheet" title="地图工具" @close="toolSheet = false">
      <button class="list-row" @click="snap = !snap">
        <AppIcon name="magnet" :size="17" />
        <span class="grow">吸附 0.5m 网格</span>
        <StatusTag :tone="snap ? 'ok' : 'muted'">{{ snap ? "已开启" : "已关闭" }}</StatusTag>
      </button>
      <button class="list-row" :disabled="!raster" @click="rasterVisible = !rasterVisible">
        <AppIcon name="layers" :size="17" />
        <span class="grow">显示栅格底图</span>
        <StatusTag :tone="rasterVisible && raster ? 'ok' : 'muted'">
          {{ rasterVisible && raster ? "已开启" : "已关闭" }}
        </StatusTag>
      </button>
      <button class="list-row" @click="labelsVisible = !labelsVisible">
        <AppIcon name="pin" :size="17" />
        <span class="grow">显示航点名称</span>
        <StatusTag :tone="labelsVisible ? 'ok' : 'muted'">
          {{ labelsVisible ? "已开启" : "已关闭" }}
        </StatusTag>
      </button>
      <button class="list-row" @click="toolSheet = false; resetView()">
        <AppIcon name="maximize" :size="17" />
        <span class="grow">定位全部航点</span>
      </button>
    </SheetModal>

    <!-- 路线切换 -->
    <SheetModal v-if="switchSheet" title="切换路线" @close="switchSheet = false">
      <div v-if="!routes.length" class="empty-state">暂无路线</div>
      <button
        v-for="route in routes"
        :key="route.id"
        class="list-row"
        @click="loadDraft(route); switchSheet = false"
      >
        <div class="grow">
          <div class="line-1" style="font-weight: 600">{{ route.routeName }}</div>
          <div class="small muted">
            {{ route.routeCode }} · {{ route.pointCount }} 点 · {{ formatDistance(route.distanceM) }} ·
            {{ formatDuration(route.durationS) }}
          </div>
        </div>
        <StatusTag :tone="route.status === '已发布' ? 'brand' : 'muted'">{{ route.status }}</StatusTag>
        <AppIcon name="chevron-right" :size="16" />
      </button>
    </SheetModal>

    <!-- 新建路线 -->
    <SheetModal v-if="createSheet" title="新建路线" @close="createSheet = false">
      <div class="field">
        <label>路线名称</label>
        <input v-model="createForm.routeName" placeholder="如：1 号园区白天巡检" />
      </div>
      <div class="field-row">
        <div class="field">
          <label>园区</label>
          <select v-model="createForm.parkId" @change="onCreateParkChange">
            <option :value="null">请选择园区</option>
            <option v-for="park in parks" :key="park.id" :value="park.id">{{ park.parkName }}</option>
          </select>
        </div>
        <div class="field">
          <label>区域</label>
          <select v-model="createForm.zoneId" :disabled="!createForm.parkId">
            <option :value="null">不指定区域</option>
            <option v-for="zone in createZones" :key="zone.id" :value="zone.id">{{ zone.zoneName }}</option>
          </select>
        </div>
      </div>
      <div class="field">
        <label>地图基线</label>
        <select v-model="createForm.mapVersionId">
          <option value="">请选择地图基线</option>
          <option v-for="map in createMaps" :key="map.id" :value="map.id">
            {{ map.mapName }} · {{ map.version }}
          </option>
        </select>
        <div v-if="!createMaps.length" class="small muted" style="margin-top: 4px">
          该园区未绑定可用地图基线，请先在园区管理里绑定
        </div>
      </div>
      <div class="field">
        <label>默认速度（m/s）</label>
        <input v-model.number="createForm.defaultSpeed" type="number" min="0.2" max="3" step="0.1" />
      </div>
      <div class="field">
        <label>路线说明</label>
        <textarea v-model="createForm.routeDescription" rows="2" placeholder="可选" />
      </div>
      <template #footer>
        <button class="btn" @click="createSheet = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="submitCreate">
          {{ saving ? "创建中…" : "创建路线" }}
        </button>
      </template>
    </SheetModal>

    <!-- 校验结果 -->
    <SheetModal v-if="validateSheet && validation" :title="`校验结果 · ${validation.passed}/${validation.total} 通过`" @close="validateSheet = false">
      <div class="kv"><span class="k">航点 / 里程</span><span class="v">{{ validation.metrics.pointCount }} 点 · {{ formatDistance(validation.metrics.distanceM) }}</span></div>
      <div class="kv"><span class="k">预计耗时</span><span class="v">{{ formatDuration(validation.metrics.durationS) }}</span></div>
      <div class="kv"><span class="k">动作数</span><span class="v">{{ validation.metrics.actionCount }}</span></div>
      <div class="kv"><span class="k">电量预估</span><span class="v">{{ validation.metrics.batteryPct }}%</span></div>
      <div class="field">
        <label>校验项</label>
        <div v-for="(item, index) in validation.items" :key="index" class="list-row">
          <StatusTag :tone="item.ok ? 'ok' : 'danger'">{{ item.ok ? "通过" : "不通过" }}</StatusTag>
          <div class="grow">
            <div style="font-size: 14px; font-weight: 500">{{ item.title }}</div>
            <div class="small muted">{{ item.description }}</div>
          </div>
        </div>
      </div>
      <template #footer>
        <button class="btn primary" @click="validateSheet = false">关闭</button>
      </template>
    </SheetModal>

    <!-- 模拟执行 -->
    <SheetModal v-if="simulateOpen && draft" title="模拟执行" @close="stopSimulate">
      <div class="kv"><span class="k">路线</span><span class="v">{{ draft.routeName }}</span></div>
      <div v-if="metrics" class="kv">
        <span class="k">预计</span>
        <span class="v">{{ formatDistance(metrics.distanceM) }} · {{ formatDuration(metrics.durationS) }}</span>
      </div>
      <div class="progress" style="margin-top: 10px">
        <i
          :style="{
            width: `${draft.data.points.length ? ((simulateIndex + 1) / draft.data.points.length) * 100 : 0}%`
          }"
        />
      </div>
      <div v-if="draft.data.points[simulateIndex]" class="card" style="box-shadow: none; border: 1px solid var(--line)">
        <div class="card-title">航点 {{ simulateIndex + 1 }} · {{ draft.data.points[simulateIndex].name || `P${simulateIndex + 1}` }}</div>
        <div class="small muted" style="margin-top: 4px">
          停留 {{ draft.data.points[simulateIndex].dwell }}s · 朝向
          {{ Math.round(headingOf(draft.data, simulateIndex)) }}° ·
          {{ draft.data.points[simulateIndex].actions.length }} 个动作
        </div>
      </div>
      <div class="small muted" style="margin-top: 8px">
        正在模拟第 {{ simulateIndex + 1 }} / {{ draft.data.points.length }} 个航点
      </div>
      <template #footer>
        <button class="btn" @click="startSimulate">重新开始</button>
        <button class="btn primary" @click="stopSimulate">结束模拟</button>
      </template>
    </SheetModal>

    <!-- 动作参数（添加 / 修改航点动作、行进段任务） -->
    <SheetModal v-if="actionEditorOpen" :title="actionEditorTitle" @close="closeActionEditor">
      <div class="field">
        <label>动作类型</label>
        <select :value="actionForm.type" @change="onActionTypeChange">
          <option v-for="type in actionTypeOptions" :key="type" :value="type">{{ type }}</option>
        </select>
      </div>

      <!-- AI 识别 -->
      <template v-if="isAiForm">
        <div class="field">
          <label>识别场景（模型包）</label>
          <select v-model="actionForm.scene" @change="onAiSceneChange">
            <option value="">不指定（手填执行参数关键词）</option>
            <option v-for="task in aiCatalog.tasks" :key="task.task" :value="task.task">
              {{ task.name || task.task }}
            </option>
          </select>
          <div v-if="aiCatalog.loading" class="small muted" style="margin-top: 4px">
            正在读取平台 AI 模型库…
          </div>
          <div v-else-if="aiCatalog.error" class="small" style="margin-top: 4px; color: var(--warn)">
            {{ aiCatalog.error }}
            <button class="btn plain sm" @click="ensureAiCatalog(true)">重试</button>
          </div>
        </div>
        <div v-if="aiFormLabels.length" class="field">
          <label>识别类别 <span class="small muted">（不勾 = 全部类别）</span></label>
          <div class="check-grid">
            <label v-for="label in aiFormLabels" :key="label.name" class="chk">
              <input
                type="checkbox"
                :checked="actionForm.labels.includes(label.name)"
                @change="toggleAiLabel(label.name, isChecked($event))"
              />
              {{ label.zh || label.name }}
            </label>
          </div>
        </div>
        <div v-if="manualEngine" class="field">
          <label>
            自定义标签
            <span class="small muted">（云端 / 混合可识别模型包之外的类别，已记住在本机）</span>
          </label>
          <div v-if="customLabelOptions.length" class="check-grid">
            <label
              v-for="name in customLabelOptions"
              :key="`custom-${name}`"
              class="chk custom-label"
            >
              <input
                type="checkbox"
                :checked="actionForm.labels.includes(name)"
                @change="toggleAiLabel(name, isChecked($event))"
              />
              <span>{{ name }}</span>
              <button
                type="button"
                class="label-del"
                aria-label="删除自定义标签"
                @click.stop.prevent="removeCustomLabel(name)"
              >
                <AppIcon name="close" :size="11" />
              </button>
            </label>
          </div>
          <div class="custom-label-add">
            <input
              v-model="newAiLabel"
              maxlength="64"
              placeholder="输入标签名（多个用逗号分隔）"
              @keydown.enter.prevent="addCustomLabel"
            />
            <button type="button" class="btn sm" @click="addCustomLabel">添加</button>
          </div>
          <div v-if="customLabelOptions.length" class="custom-label-notes">
            <label v-for="name in customLabelOptions" :key="`note-${name}`" class="field">
              <span class="small muted">{{ name }} 说明</span>
              <input
                type="text"
                maxlength="120"
                placeholder="补充说明（云端判定依据，选填）"
                :value="actionForm.aiLabelNotes[name] ?? ''"
                @input="setAiLabelNote(name, $event)"
              />
            </label>
          </div>
        </div>
        <div class="field-row">
          <div class="field">
            <label>置信度阈值</label>
            <input
              v-model.number="actionForm.aiConf"
              type="number"
              min="0.05"
              max="0.95"
              step="0.05"
            />
          </div>
          <div class="field">
            <label>推理引擎</label>
            <select v-model="actionForm.aiEngine">
              <option value="local">板端 RKNN</option>
              <option value="cloud">云端大模型</option>
              <option value="hybrid">本地优先 + 云端确认</option>
            </select>
          </div>
        </div>
        <div v-if="actionForm.aiEngine !== 'local'" class="field">
          <label>云端模型</label>
          <select v-if="aiCloudModels.length" v-model="actionForm.aiCloudModel">
            <option value="">板端默认模型</option>
            <option v-for="model in aiCloudModels" :key="model" :value="model">
              {{ model }}
            </option>
          </select>
          <input v-else v-model="actionForm.aiCloudModel" placeholder="留空 = 板端默认模型" />
        </div>
        <div class="field">
          <label>识别相机 <span class="small muted">（可多选，不选 = 用板端当前那几路）</span></label>
          <div class="check-grid">
            <label v-for="camera in AI_CAMERAS" :key="camera.value" class="chk">
              <input
                type="checkbox"
                :checked="actionForm.aiCameras.includes(camera.value)"
                @change="toggleAiCamera(camera.value, isChecked($event))"
              />
              {{ camera.label }}
            </label>
          </div>
        </div>
        <div v-if="actionKind === 'leg'" class="field">
          <label>
            近距离判定
            <span
              style="
                display: inline-flex;
                align-items: center;
                margin-left: 4px;
                color: var(--muted);
                cursor: help;
                vertical-align: -2px;
              "
              title="画框进入所选方位的近距范围才算近距离目标；默认下方、范围 1/3（历史行为）"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <select v-model="actionForm.aiLegNearZone">
            <option v-for="zone in LEG_NEAR_ZONES" :key="zone.value" :value="zone.value">
              {{ zone.label }}
            </option>
          </select>
        </div>
        <div v-if="actionKind === 'leg'" class="field">
          <label>
            近距范围（%，默认 33 ≈ 1/3）
            <span
              style="
                display: inline-flex;
                align-items: center;
                margin-left: 4px;
                color: var(--muted);
                cursor: help;
                vertical-align: -2px;
              "
              title="画框进入所选方位、占画面该轴的比例即算近距离；默认 1/3（33%），可自定义 5%~95%"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <input
            type="number"
            min="5"
            max="95"
            step="1"
            :value="legNearPercentOf(actionForm.aiLegNearFraction)"
            @change="onLegNearPercentChange"
          />
        </div>
        <div v-if="actionKind === 'leg'" class="field">
          <label>
            采集间隔（秒）
          </label>
          <input
            v-model.number="actionForm.aiLegAlertInterval"
            type="number"
            min="0"
            max="3600"
            step="1"
          />
        </div>
        <div v-if="actionKind === 'leg'" class="field">
          <label class="chk">
            <input v-model="actionForm.aiLegBoxRatioEnabled" type="checkbox" />
            目标占比过滤
            <span
              style="
                display: inline-flex;
                align-items: center;
                margin-left: 4px;
                color: var(--muted);
                cursor: help;
                vertical-align: -2px;
              "
              title="开启后只保留「画框面积 / 整帧面积」在最小~最大占比之间的目标（存在性 / 数量任务都过滤）；关 = 不过滤（默认，老路线行为不变）"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
        </div>
        <template v-if="actionKind === 'leg' && actionForm.aiLegBoxRatioEnabled">
          <div class="field-row">
            <div class="field">
              <label>最小占比（%）</label>
              <input
                type="number"
                min="0"
                max="95"
                step="1"
                :value="legBoxRatioPercentOf(actionForm.aiLegMinBoxRatio)"
                @change="onLegMinBoxPercentChange"
              />
            </div>
            <div class="field">
              <label>最大占比（%）</label>
              <input
                type="number"
                min="0"
                max="100"
                step="1"
                :value="
                  legBoxRatioPercentOf(actionForm.aiLegMaxBoxRatio, DEFAULT_LEG_MAX_BOX_RATIO)
                "
                @change="onLegMaxBoxPercentChange"
              />
            </div>
          </div>
        </template>
        <div class="field-row">
          <div class="field">
            <label>检测类型</label>
            <select v-model="actionForm.checkType">
              <option value="exist">检测是否存在</option>
              <option value="count">检测数量是否正确</option>
            </select>
          </div>
          <div v-if="actionForm.checkType === 'count'" class="field">
            <label>检查目标数量 *</label>
            <input
              v-model.number="actionForm.expectCount"
              type="number"
              min="1"
              max="999"
              step="1"
              placeholder="如 3"
            />
          </div>
        </div>
        <template v-if="actionForm.checkType === 'exist'">
          <div class="field" style="margin-top: 10px">
            <label>
              告警条件
              <span
                style="
                  display: inline-flex;
                  align-items: center;
                  margin-left: 4px;
                  color: var(--muted);
                  cursor: help;
                  vertical-align: -2px;
                "
                title="检出目标时告警：适合不该出现的目标（明火、消防通道占用）；未检出目标时告警：适合必须存在的目标（灭火器、气体钢瓶），命中只落任务时间线、不告警"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <label class="chk" title="检出目标即告警（告警中心 + 企业微信 + 自动建单）">
              <input v-model="actionForm.alertOn" type="radio" value="present" />
              检出目标时告警
            </label>
            <label class="chk" title="看满停留时长仍零检出才告警；命中只记任务时间线、不告警">
              <input v-model="actionForm.alertOn" type="radio" value="missing" />
              未检出目标时告警
            </label>
          </div>
        </template>
        <label class="chk" style="margin-top: 10px">
          <input v-model="actionForm.notifyWhenOk" type="checkbox" />
          {{ actionForm.checkType === "count" ? "数量一致也通知" : "未触发告警也通知" }}
        </label>
        <div v-if="!aiSceneSelected" class="field">
          <label>执行参数关键词</label>
          <input v-model="actionForm.param" placeholder="烟火检测 · 火焰 / 烟雾" />
        </div>
      </template>

      <!-- 可见光拍照 -->
      <template v-else-if="isPhotoForm">
        <div class="field-row">
          <div class="field">
            <label>抓拍相机</label>
            <select v-model="actionForm.photoCamera">
              <option v-for="camera in PHOTO_CAMERAS" :key="camera.value" :value="camera.value">
                {{ camera.label }}
              </option>
            </select>
          </div>
          <div class="field">
            <label>抓拍张数（1~{{ PHOTO_MAX_FRAMES }}）</label>
            <input
              v-model.number="actionForm.photoFrames"
              type="number"
              min="1"
              :max="PHOTO_MAX_FRAMES"
              step="1"
            />
          </div>
        </div>
      </template>

      <!-- 红外测温 -->
      <template v-else-if="isThermalForm">
        <div class="field-row">
          <div class="field">
            <label>告警阈值（℃）</label>
            <input
              v-model.number="actionForm.thermalThreshold"
              type="number"
              :min="THERMAL_MIN_THRESHOLD"
              :max="THERMAL_MAX_THRESHOLD"
              step="0.5"
              placeholder="如 65"
              :title="`读数 ≥ 阈值就告警（${THERMAL_MIN_THRESHOLD}~${THERMAL_MAX_THRESHOLD}℃，超过 ${THERMAL_LOW_RANGE_MAX}℃ 自动切高量程）`"
            />
          </div>
          <div class="field">
            <label>测温区域</label>
            <select v-model="actionForm.thermalRegion">
              <option :value="null">全屏最高温（推荐）</option>
              <option v-for="index in THERMAL_REGION_MAX + 1" :key="index" :value="index - 1">
                测温区域 {{ index }}
              </option>
            </select>
          </div>
        </div>
      </template>

      <!-- 语音播报 -->
      <template v-else-if="isSpeakForm">
        <div class="field">
          <label>播报内容 *</label>
          <select @change="pickSpeakPreset">
            <option value="">选择常用话术…</option>
            <option v-for="preset in SPEAK_PRESETS" :key="preset" :value="preset">
              {{ preset }}
            </option>
          </select>
          <input
            v-model="actionForm.speakText"
            style="margin-top: 8px"
            maxlength="40"
            :placeholder="SPEAK_PRESETS[0]"
          />
        </div>
        <div class="field">
          <label>循环播报时长（秒，0 = 只说一次）</label>
          <input
            v-model.number="actionForm.speakSeconds"
            type="number"
            min="0"
            :max="SPEAK_MAX_SECS"
            step="10"
          />
        </div>
      </template>

      <!-- 录像采集 -->
      <template v-else-if="isRecordForm">
        <div v-if="actionKind === 'point'" class="field">
          <label>录制时长（秒，3~300，需 ≤ 航点停留时长）</label>
          <input v-model.number="actionForm.recordSeconds" type="number" min="3" max="300" step="1" />
        </div>
        <div v-else class="field">
          <label>切片长度（秒，30~1800）</label>
          <input
            v-model.number="actionForm.recordSegmentSeconds"
            type="number"
            min="30"
            max="1800"
            step="10"
          />
        </div>
        <div class="field">
          <label>录像相机 <span class="small muted">（可多选，最多 {{ RECORD_MAX_CAMERAS }} 路）</span></label>
          <div class="check-grid">
            <label v-for="camera in RECORD_CAMERAS" :key="camera.value" class="chk">
              <input
                type="checkbox"
                :checked="actionForm.recordCameras.includes(camera.value)"
                @change="toggleRecordCamera(camera.value, isChecked($event))"
              />
              {{ camera.label }}
            </label>
          </div>
        </div>
      </template>

      <!-- 补光 -->
      <template v-else-if="isLightForm">
        <div class="field">
          <label>
            {{ actionKind === "leg" ? "整段开灯" : "到点开灯" }}
            <span class="small muted">（离开航点 / 任务结束时自动关）</span>
          </label>
          <div class="check-grid">
            <label class="chk">
              <input v-model="actionForm.lightFill" type="checkbox" />
              补光灯
            </label>
            <label class="chk">
              <input v-model="actionForm.lightLed" type="checkbox" />
              LED 灯带
            </label>
          </div>
        </div>
      </template>

      <div
        v-else
        class="small muted"
        style="margin-top: 12px"
      >
        该动作无需额外参数。
      </div>

      <div class="field">
        <label>执行参数（自动生成）</label>
        <div class="param-preview">{{ actionPreview || "—" }}</div>
      </div>

      <template #footer>
        <button class="btn" @click="closeActionEditor">取消</button>
        <button class="btn primary" @click="saveActionEditor">
          {{ actionEditIndex !== null ? "保存修改" : "添加动作" }}
        </button>
      </template>
    </SheetModal>
  </MobileShell>
</template>

<style scoped>
.route-point {
  cursor: pointer;
  touch-action: none;
}

.route-mode-tip {
  display: flex;
  align-items: center;
  gap: 6px;
  margin: -2px 0 8px;
  padding: 6px 10px;
  border-radius: var(--r-m);
  background: var(--brand-soft);
  color: var(--primary);
  font-size: 12px;
}

.route-mode-tip .btn {
  margin-left: auto;
  height: 28px;
  font-size: 12px;
}

.route-bottom-space {
  height: 68px;
}

.route-action-bar {
  position: fixed;
  left: 50%;
  transform: translateX(-50%);
  bottom: calc(var(--tab-h) + var(--safe-bottom));
  width: 100%;
  max-width: 520px;
  z-index: 35;
  display: grid;
  grid-template-columns: 0.9fr 1fr 1fr 1.15fr;
  gap: 6px;
  padding: 8px 12px;
  background: var(--surface);
  border-top: 1px solid var(--line);
  box-shadow: 0 -4px 14px rgb(15 23 42 / 8%);
}

.route-action-bar .btn {
  width: 100%;
  min-width: 0;
  height: 38px;
  padding: 0 6px;
  font-size: 13px;
  border-radius: 19px;
  gap: 4px;
}

.route-action-bar > .btn:only-child {
  grid-column: 1 / -1;
}

.list-row:disabled {
  opacity: 0.45;
}
</style>