<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import { ElMessage, ElMessageBox } from "element-plus";
import { parkApi, mapApi, routeApi, zoneApi, deviceApi } from "@/api/ops";
import type {
  AiAlertOn,
  AiCheckType,
  AiLegNearZone,
  Device,
  MapMarker,
  MapRaster,
  MapVersion,
  Park,
  Route,
  RouteData,
  RouteLeg,
  RoutePoint,
  RoutePointAction,
  RouteValidation,
  Zone
} from "@/api/types";
import PageHeader from "@/components/PageHeader.vue";
import AppIcon from "@/components/AppIcon.vue";
import StatusBadge from "@/components/StatusBadge.vue";
import RouteBaseMap from "@/components/RouteBaseMap.vue";
import MapChip from "@/components/MapChip.vue";
import FoldSection from "@/components/FoldSection.vue";
import AiActionPicker from "@/components/backpack/AiActionPicker.vue";
import AiActionFields from "@/components/backpack/AiActionFields.vue";

const MapBaselineDialog = defineAsyncComponent(
  () => import("@/components/MapBaselineDialog.vue")
);
import {
  ACTION_LIB,
  aiCamerasLabel,
  PHOTO_CAMERAS,
  PHOTO_MAX_FRAMES,
  RECORD_CAMERAS,
  RECORD_MAX_CAMERAS,
  RETIRED_ACTION_REPLACEMENTS,
  RETIRED_ACTIONS,
  SPEAK_LEG_DEFAULT_SECS,
  SPEAK_MAX_CHARS,
  SPEAK_MAX_SECS,
  SPEAK_PRESETS,
  THERMAL_DEFAULT_THRESHOLD,
  THERMAL_LOW_RANGE_MAX,
  THERMAL_MAX_THRESHOLD,
  THERMAL_MIN_THRESHOLD,
  THERMAL_REGION_MAX,
  clampThermalThreshold,
  thermalRegionLabel,
  thermalThresholdText
} from "@/utils/constants";
import { PinchTracker } from "@/utils/pinch";
import { normalizeSpeakText } from "@/utils/speak";
import {
  FAIL_MAX_RETRIES,
  FAIL_POLICY_OPTIONS,
  failPolicyHint,
  failPolicyLabel,
  formatFailPolicy,
  parseFailPolicy,
  type FailMode
} from "@/utils/failPolicy";
import {
  autoHeadingOf,
  cloneRouteData,
  computeRouteMetrics,
  formatDuration,
  headingOf,
  insertPointInLeg,
  isAutoHeading,
  isLocReady,
  locStatusMeta,
  newLeg,
  newPoint,
  newRouteData,
  normalizeHeadingDegrees,
  parseRouteData,
  pointHoldConflictMessage,
  pointHoldConflicts,
  resolveAutoHeadings
} from "@/utils/format";
import {
  CANVAS_HEIGHT,
  CANVAS_WIDTH,
  canvasToMap,
  frameContains,
  frameOf,
  mapToCanvas,
  parseMapPosition,
  type MapFrame
} from "@/utils/coords";
import { useAiCatalog } from "@/composables/useAiCatalog";
import {
  fillLabelNoteDefaults,
  rememberLabelNotes
} from "@/composables/useAiLabelNotes";
import { ensureAiLabelMemory } from "@/composables/useAiLabelMemory";
import {
  actionAiCameras,
  aiActionFormFromExisting,
  buildAiActionFields,
  cleanAiLabelNotes,
  composeAiParamValues,
  createAiActionFormState,
  isAiActionKind,
  mergeAiAction,
  parseConfidence,
  type AiActionFormState,
  type AiPatchGroups
} from "@/utils/aiAction";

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
  mapStatus: string | null;
  /** 后端返回的 `updatedAt`：每次保存带上做乐观锁，防止旧页面覆盖别人的修改 */
  updatedAt: string;
}

const vueRoute = useRoute();
const router = useRouter();
const routes = ref<Route[]>([]);
const parks = ref<Park[]>([]);
const zones = ref<Zone[]>([]);
const maps = ref<MapVersion[]>([]);
const draft = ref<RouteDraft | null>(null);
const currentId = ref<number | null>(null);
const showSkeleton = ref(false);
/** 首屏加载中：加载完且没有任何路线时要显式给空状态，不能一直躺在骨架屏里 */
const loading = ref(true);
let skeletonTimer = 0;
const routeQuery = ref("");
// 进页面默认「选择」：点航点 / 航段只是看属性、拖空白是平移，不会因为误点
// 画布就多出一个航点（以前默认「添加航点」，一进页面点哪儿都在加点）。
// 要加航点由操作员自己切到「添加航点」（新建路线后仍会自动切过去）。
const mode = ref<"add" | "select">("select");
const snap = ref(true);
const selType = ref<"point" | "leg">("point");
const selIdx = ref(0);
const activeTab = ref<"point" | "leg">("point");
const history = ref<string[]>([]);
const dragIndex = ref<number | null>(null);
const justDragged = ref(false);
const canvasRef = ref<SVGSVGElement>();
const simActive = ref(false);
const simIndex = ref(0);
let simTimer = 0;
/** 「保存」旁的时间戳：上一次写库成功的时刻（自动保存成功也刷新），让人知道改动真的落库了 */
const lastSavedAt = ref("");
/** 自动保存的防抖定时器 / 串行队列（见 [`autoSave`]） */
let autoSaveTimer = 0;
let autoSaveChain: Promise<unknown> = Promise.resolve();
/** 程序自己写 draft 时先置上：那种改动不需要再存一趟（见 [`withoutAutoSave`]） */
let autoSaveSuppressed = false;

/* ---------------- 工作区布局（笔记本上把宽度让给地图） ----------------
 * 中间地图列的高度被 800:460 的画布比例按住 —— 「少一列就高一截」，所以左右两块都能收：
 * - 左「路线模板」：选一次路线要干半天活，宽屏以下默认收成 58px 图标轨；
 * - 右「属性配置」：只在地图上点航点 / 航段时用，默认展开、一键收起；
 * - 「执行时序」：与右侧属性面板信息重叠，默认**收起**成一行摘要。它在地图下面，
 *   默认展开时在 1440×900 上要滚到底才看得见；现在中间列自己 sticky 到视口高度
 *   （prototype.css `.rt-col-main`），时序卡就停在列底正常流里，不浮在地图上。
 *   收起态只占一行，点标题栏 / 箭头展开，批量选择会自动展开。
 * 三项都只影响本机显示：默认值按屏宽给，之后记住操作员自己的选择。
 */
const RAIL_STORE = "robodog.route.listRail";
const PROP_STORE = "robodog.route.propCollapsed";
const TIMELINE_STORE = "robodog.route.timelineOpen";
/** 这个宽度以下（1366 / 1440 / 1512 / 1600 笔记本都在里面）左栏默认收起 */
const NARROW_LAYOUT = 1700;

function readLayoutFlag(key: string, fallback: boolean) {
  try {
    const raw = localStorage.getItem(key);
    return raw === null ? fallback : raw === "1";
  } catch {
    return fallback;
  }
}

function writeLayoutFlag(key: string, on: boolean) {
  try {
    localStorage.setItem(key, on ? "1" : "0");
  } catch {
    /* 隐私模式 / 存储被禁用：只影响下次进页面，不影响本次操作 */
  }
}

const listRail = ref(readLayoutFlag(RAIL_STORE, window.innerWidth < NARROW_LAYOUT));
/**
 * 工具条密度（0 完整 / 1 收「模拟执行」 / 2 再收模式文字）。
 *
 * 为什么不写 CSS 容器查询：企业微信内置浏览器 / 老 Chrome 没有 `@container`，那种环境下
 * 窄屏就是「按钮被挤 + 图标折行」（现场两次反馈都是这个）。这里改成量出来的：
 * 中间列一窄就按 0→1→2 逐档收紧，**只要不折行就停**，屏幕上不出现半个像素的挤压。
 *
 * 判据用「图标是不是落在同一行」（`getBoundingClientRect().top`），**不能用 scrollWidth**：
 * 悬停气泡是绝对定位的 `::after`，会把子元素的 scrollWidth 撑到比可见宽度大几十像素。
 */
const toolbarRef = ref<HTMLElement>();
const toolbarDensity = ref(0);
let toolbarObserver: ResizeObserver | null = null;
/** 上一次量到的宽度：密度变化会改高度但不改宽度，用它挡掉自身触发的重算 */
let toolbarSeenWidth = -1;

function toolbarWrapped() {
  const group = toolbarRef.value?.querySelector(".rt-tool-group");
  if (!group) return false;
  const tops = [...group.querySelectorAll<HTMLElement>(".rt-tool")].map(el =>
    Math.round(el.getBoundingClientRect().top)
  );
  return new Set(tops).size > 1;
}

async function syncToolbarDensity(force = false) {
  const el = toolbarRef.value;
  if (!el) return;
  const width = el.clientWidth;
  if (!force && width === toolbarSeenWidth) return;
  toolbarSeenWidth = width;
  for (let level = 0; level <= 2; level += 1) {
    toolbarDensity.value = level;
    await nextTick();
    if (!toolbarWrapped()) return;
  }
}
const propCollapsed = ref(readLayoutFlag(PROP_STORE, false));
const timelineOpen = ref(readLayoutFlag(TIMELINE_STORE, false));

function toggleRail(collapse: boolean) {
  listRail.value = collapse;
  writeLayoutFlag(RAIL_STORE, collapse);
}

function toggleProp() {
  propCollapsed.value = !propCollapsed.value;
  writeLayoutFlag(PROP_STORE, propCollapsed.value);
}

function toggleTimeline() {
  timelineOpen.value = !timelineOpen.value;
  writeLayoutFlag(TIMELINE_STORE, timelineOpen.value);
}

const routeDialog = ref(false);
const baseDialog = ref(false);
const baselineDialog = ref(false);
const baselineMapId = ref<string | null>(null);
const actionDialog = ref(false);
const validateVisible = ref(false);
const validation = ref<RouteValidation | null>(null);
const actionKind = ref<"point" | "leg">("point");
/** 正在修改的动作下标（null = 新建）；对话框就地改参数，写回原位置 */
const actionEditIndex = ref<number | null>(null);

const routeForm = reactive({
  routeName: "",
  parkId: 1,
  zoneId: null as number | null,
  defaultSpeed: 1.2,
  status: "草稿",
  routeDescription: "",
  mapVersionId: ""
});
/** 新建路线时「复制自现有路线」：源路线 id + 深拷贝的 routeData */
const copyFromId = ref<number | null>(null);
const copyRouteData = ref<RouteData | null>(null);
const copySourceMapId = ref<string | null>(null);

const actionForm = reactive({
  type: "可见光拍照",
  param: "",
  // 动作一律**到点执行**（2026-02 起表单不再提供「触发时机」，见 saveAction 里的 trigger）
  threshold: "—",
  retry: 1,
  /** AI 识别：从「实时视频」同一份模型目录里选的模型包 / 类别 / 置信度 */
  scene: "",
  /** AI 识别：推理引擎（local = 板端 RKNN；cloud = 云端视觉大模型；hybrid = 本地先筛 + 云端确认） */
  aiEngine: "local" as "local" | "cloud" | "hybrid",
  /** AI 识别：云端模型名（空 = 板端默认 DASHSCOPE_MODEL，默认 qwen3.8-omni-flash） */
  aiCloudModel: "",
  /** AI 识别（云端 / 混合）：自定义标签说明 {标签: 补充说明} */
  aiLabelNotes: {} as Record<string, string>,
  labels: [] as string[],
  aiConf: 0.35,
  /**
   * AI 识别：两类任务。
   * - `exist`  检测是否存在：找到目标就存证/上报，不判数量；
   * - `count`  检测数量是否正确：还要核对数量，不一致（含「一个都没找到」）告警。
   */
  checkType: "exist" as AiCheckType,
  /**
   * AI 识别：检查目标数量（仅 `count` 任务必填）。
   * 与板端 AI 检出的目标数比对，不一致上报数量告警。
   */
  expectCount: null as number | null,
  /**
   * AI 识别（仅 `exist` 任务）：告警条件（二选一）。
   * - `present`：检出目标就告警，适合「不该出现」的目标（明火、消防通道占用）；
   * - `missing`：看满停留仍零检出才告警，适合「必须有」的目标（灭火器、气体钢瓶），
   *   命中只写任务时间线、不告警。
   */
  alertOn: "present" as AiAlertOn,
  /**
   * AI 识别：未触发告警时也通知（存在性 / 数量任务通用）。
   * 只发企业微信群回执，不落告警、不派单、不建工单；默认关。
   */
  notifyWhenOk: false,
  /**
   * AI 识别同时用哪几路相机（`aiCameras`，可多选）：`dogcam` 机器狗前置 +
   * `cam0`~`cam3` 背包四路，空数组 = 不指定（板端用当前那几路）。
   *
   * 现场用途：机器狗前置被遮挡 / 朝墙时，只有换到背包相机才看得见目标
   * （2026-12-01 现场：挡住前置后 AI 全黑，怎么配都没用）。多路是板端 NPU
   * 分时轮询，不是真并发，所以每路帧率会按路数摊薄（最多 `AI_CAMERA_MAX` 路）。
   */
  aiCameras: [] as string[],
  /**
   * 「AI 识别」（仅航段）：近距离判定方位（默认下方）与范围（占画面该轴比例，
   * 默认 1/3，5%~95%）。画框进入所选方位的近距范围才算近距离目标。
   */
  aiLegNearZone: "bottom" as AiLegNearZone,
  aiLegNearFraction: 1 / 3,
  /**
   * 「AI 识别」（仅航段）：目标占比过滤（画框面积 / 整帧面积，默认 2%~100%）。
   * 开关默认关；开启后存在性 / 数量任务都按最小~最大占比过滤。
   */
  aiLegBoxRatioEnabled: false,
  aiLegMinBoxRatio: 0.02,
  aiLegMaxBoxRatio: 1,
  /**
   * 「AI 识别」（仅航段）：采集 / 上报间隔（秒，默认 10）。
   * 同一类别的近距离目标按这个间隔采集上报。
   */
  aiLegAlertInterval: 10,
  /**
   * 到点开补光灯（背包板 GPIO，走板端 Agent `/api/lights`）。
   * 离开航点 / 任务结束时自动关；计划勾了「仅夜间自动开灯」时只在夜间开。
   * 界面上只有动作类型选「补光」时才显示这两个勾（见 `showLightFields`）。
   */
  lightFill: false,
  /** 到点开 LED 灯带（板端拉起厂商 `test_rgbrun`，循环闪烁） */
  lightLed: false,
  /**
   * 「录像采集」：这个航点录多久（秒）。
   *
   * 客户端到点调板端 Agent 起 ffmpeg（本机 mediamtx 的 dogcam），离开航点就停；
   * 录完的 mp4 由客户端回传平台，任务详情里可回放。
   */
  recordSeconds: 15,
  /**
   * 航段「录像采集」：板端切片长度（秒）。
   *
   * 从起步（离开起点航点）录到下一个航点，按这个长度切 mp4 逐段回传
   * （弱网断一段只重传一段）。老数据的「全程录像」走同一份字段。
   */
  recordSegmentSeconds: 300,
  /**
   * 「录像采集」（航点 / 航段都算）：录哪几路（可多选）。
   *
   * 选几路板端就起几个 ffmpeg（各自一个 mp4）：`dogcam` = 正前（机器狗前置），
   * `cam0`~`cam3` = 背包四路（左前 / 右前 / 右后 / 左后），`dog-ipcam` = 红外。
   * 新建动作默认只录正前；老数据没这个字段时客户端按板端默认源（dogcam）录。
   */
  recordCameras: ["dogcam"] as string[],
  /**
   * 「语音播报」：真正被念出来的话术。
   *
   * 板端 TTS 只认中文汉字 + 中文标点 + 数字（无空格，中文 ≤30 字），
   * 保存时写进动作的 `speakText`，同时把 `param` 同步成它（动作卡片上就能看到内容）。
   */
  speakText: "",
  /**
   * 「语音播报」：循环播报时长（秒）。
   *
   * `0` = 只播一次；`>0` = 循环播这么久（航点离开 / 航段走完 / 终态会提前停）。
   * 航段播报从「起步（离开起点航点）」开始计时，到点的那一刻不播。
   */
  speakSeconds: 0,
  /**
   * 「可见光拍照」：抓拍源（板端 `/api/photo` 的 `camera`）。
   *
   * `dogcam` = 机器狗前置可见光（默认，走当前分辨率档位）；`cam0~cam3` = 背包四路
   * USB；`dog-ipcam` = 红外。板端从本机 mediamtx 抓 JPEG。
   */
  photoCamera: "dogcam",
  /**
   * 「可见光拍照」：这个航点抓几张（1~5）。
   *
   * 多帧按板端 `PHOTO_FPS`（默认 2fps）拉开，用来避开运动模糊；
   * 张数越多上传越慢，一般 1 张够用。
   */
  photoFrames: 1,
  /**
   * 「红外测温」：告警阈值（℃，动作字段 `thermalThreshold`）。
   *
   * 板端读热成像模组的区域温度，读数 ≥ 阈值就上报（`over`）→ 平台落告警 + 推企业微信。
   * 超过 150℃ 时板端自动把模组切到高量程（0~400℃）；表单里按数字输入框收集，
   * 不再让操作员手写「> 65℃ 生成告警」这种文案（`threshold` 只是展示摘要）。
   */
  thermalThreshold: THERMAL_DEFAULT_THRESHOLD,
  /**
   * 「红外测温」：测温区域（动作字段 `thermalRegion`）。
   *
   * `null` = 全屏最高温（推荐，模组不需要额外配置）；`0`~`9` = 模组上已配好的
   * 第 N 个测温区域（在热成像模组自己的页面上配，平台只按编号读）。
   */
  thermalRegion: null as number | null
});

/** 当前动作是不是录像类（航点 / 航段都叫「录像采集」；老数据是「全程录像」） */
const isRecordAction = computed(() => String(actionForm.type).includes("录像"));
/** 航段上的录像采集：与航点的参数不同——一个录多久（`recordSeconds`）、一个切多长（`recordSegmentSeconds`） */
const isTaskRecordAction = computed(
  () => isRecordAction.value && actionKind.value === "leg"
);

/**
 * 当前动作是不是「语音播报」（航点动作 / 行进任务都算）。
 *
 * 与后端 `client/src/actions/speak.rs::is_speak_action` 同规则：类型名含「语音/播报」，
 * 但「静默通行」这类反义动作不算。
 */
const isSpeakAction = computed(
  () =>
    String(actionForm.type).includes("播报") &&
    !String(actionForm.type).includes("静默")
);

/**
 * 选了常用话术：直接填进输入框（还允许继续手改）
 */
function pickSpeakPreset(event: Event) {
  const value = (event.target as HTMLSelectElement | null)?.value ?? "";
  if (value) actionForm.speakText = value;
}

/**
 * 当前动作是不是「补光」（航点 / 航段都叫这个，`kind: "both"`）。
 *
 * 灯光开关只挂在「补光」动作上：以前这两个勾出现在所有动作类型的表单里，
 * 现场分不清灯到底是谁开的（AI 识别 / 拍照 / 播报的表单里都能勾灯）。
 */
const isLightAction = computed(() => actionForm.type === "补光");

/**
 * 灯光开关要不要显示：**选「补光」时显示**，另外老数据里别的动作类型已经配了灯
 * （客户端仍按 `lightFill` / `lightLed` 字段生效）也要显示出来，否则操作员改不掉它。
 */
const showLightFields = computed(
  () => isLightAction.value || actionForm.lightFill === true || actionForm.lightLed === true
);

/** 动作卡片上的播报文案：没配内容返回空串（不占一行） */
function actionSpeakLabel(action: {
  speakText?: string;
  speakSeconds?: number;
  param?: string;
}) {
  const raw = action.speakText ?? "";
  const { text } = normalizeSpeakText(raw);
  if (!text) return "";
  const seconds = Math.max(0, Math.min(SPEAK_MAX_SECS, Number(action.speakSeconds) || 0));
  return seconds > 0 ? `播报「${text}」· 循环 ${seconds} 秒` : `播报「${text}」· 单次`;
}

/**
 * 当前动作是不是「拍照」（航点动作「可见光拍照」）。
 *
 * 与客户端 `photo.rs::is_photo_action` 同规则：含「拍照 / 抓拍」，但**录像不算**
 * （录像有自己的「录像采集」动作，别的字段）。
 */
const isPhotoAction = computed(
  () =>
    (String(actionForm.type).includes("拍照") || String(actionForm.type).includes("抓拍")) &&
    !String(actionForm.type).includes("录像")
);

/** 抓拍源的展示名（`dogcam` → 「机器狗前置（可见光）」） */
function photoCameraLabel(value?: string | null) {
  const camera = value || "dogcam";
  return PHOTO_CAMERAS.find(item => item.value === camera)?.label ?? camera;
}

/** 拍照参数文案：「机器狗前置（可见光） · 2 张」 */
function photoParamLabel(camera?: string | null, frames?: number | null) {
  const count = Math.min(PHOTO_MAX_FRAMES, Math.max(1, Number(frames) || 1));
  return `${photoCameraLabel(camera)} · ${count} 张`;
}

/** 动作卡片上的拍照文案：没配返回空串（不占一行） */
function actionPhotoLabel(action: {
  type?: string;
  photoCamera?: string;
  photoFrames?: number;
}) {
  const type = String(action?.type ?? "");
  if (!type.includes("拍照") || type.includes("录像")) return "";
  return photoParamLabel(action.photoCamera, action.photoFrames);
}

/**
 * 当前动作是不是「红外测温」（航点动作）。
 *
 * 与客户端 `thermal.rs::is_thermal_action` 同规则：含「测温」但**不含「连续」**
 * （「连续测温」是航段动作，语义是行进中持续采样，不是到点单次测温）。
 */
const isThermalAction = computed(
  () => String(actionForm.type).includes("测温") && !String(actionForm.type).includes("连续")
);

/** 从老动作里还原告警阈值：数字字段优先，老数据只有 `threshold` 文案（`> 65℃ 生成告警`） */
function thermalThresholdOf(action: { thermalThreshold?: number; threshold?: string } | null) {
  const number = Number(action?.thermalThreshold);
  if (action?.thermalThreshold != null && Number.isFinite(number)) {
    return clampThermalThreshold(number);
  }
  const match = /(\d*\.?\d+)/.exec(String(action?.threshold ?? ""));
  return match ? clampThermalThreshold(Number(match[1])) : THERMAL_DEFAULT_THRESHOLD;
}

/** 从老动作里还原测温区域：只有 0~9 的整数才认，其它一律当全屏最高温 */
function thermalRegionOf(action: { thermalRegion?: number | string | null } | null) {
  const value = action?.thermalRegion;
  // ⚠️ 必须先判空再转数字：`Number(null) === 0`，直接转会把握手「全屏最高温」
  // 回显成「测温区域 1」（2026-12-01 现场反馈：选了全屏最高温，再打开编辑变成区域 1，
  // 顺手保存还会把 `0` 写回路线数据）。
  if (value === null || value === undefined || value === "") return null;
  const region = Number(value);
  return Number.isInteger(region) && region >= 0 && region <= THERMAL_REGION_MAX ? region : null;
}

/** 测温参数文案：「全屏最高温 · 最高温 ≥ 65℃ 告警」 */
function thermalParamLabel(threshold?: number | null, region?: number | null) {
  return `${thermalRegionLabel(region)} · ${thermalThresholdText(threshold)}`;
}

/** 背包 AI 模型目录（场景 + 类别）：仅在配「AI 识别」动作时按需加载 */
const aiCatalog = useAiCatalog();
const isAiAction = computed(() => actionForm.type === "AI 识别");
/** 这个 AI 动作引用的模型包（`scene`）在板端目录里找不到了？→ 返回那个名字 */
function staleSceneOf(action: { type?: string; scene?: string } | null | undefined) {
  if (!action || !isAiActionKind(action.type)) return "";
  const scene = (action.scene ?? "").trim();
  if (!scene || !aiCatalog.tasks.value.length) return "";
  return aiCatalog.taskOf(scene) ? "" : scene;
}

/**
 * 整条路线里「配的模型包在板端已经不存在」的 AI 识别动作。
 *
 * 背景（2026-12 广汇园区二期 v1.1-东区 P3 / P8）：板端把 `model_1207_*` 删了，平台既没
 * 提示也没拦住，任务照跑 —— 老平台还会退回关键词匹配跑成**另一个**模型，告警正文写的
 * 却是被删掉的那个场景。现在编辑时就把它们列出来、拦住保存。
 *
 * 目录读不到（不在园区 / 板端离线 / 目录为空）时**不猜**：返回空，宁可漏报也不误报。
 */
const staleAiActions = computed(() => {
  const out: {
    kind: "point" | "leg";
    index: number;
    label: string;
    actionIndex: number;
    scene: string;
  }[] = [];
  const data = draft.value?.data;
  if (!data || !aiCatalog.tasks.value.length || aiCatalog.error.value) return out;
  const push = (
    kind: "point" | "leg",
    index: number,
    label: string,
    actions: { type?: string; scene?: string }[] | undefined
  ) => {
    (actions ?? []).forEach((action, actionIndex) => {
      const scene = staleSceneOf(action);
      if (scene) out.push({ kind, index, label, actionIndex, scene });
    });
  };
  data.points.forEach((point, index) =>
    push("point", index, `航点 P${index + 1}「${point.name}」`, point.actions)
  );
  data.legs.forEach((leg, index) => {
    const from = data.points[index]?.name ?? `P${index + 1}`;
    const to = data.points[index + 1]?.name ?? `P${index + 2}`;
    push("leg", index, `航段 ${from} → ${to}`, leg.actions);
  });
  if (data.returnLeg) {
    const last = data.points[data.points.length - 1]?.name ?? "终点";
    push("leg", data.legs.length, `返航段（${last} → 起点）`, data.returnLeg.actions);
  }
  return out;
});

/** 路线里有没有「AI 识别」动作：有才去读板端模型目录（首屏不为它等） */
function routeHasAiActions(data: RouteData | null | undefined) {
  if (!data) return false;
  const any = (actions?: { type?: string }[]) =>
    (actions ?? []).some(action => isAiActionKind(action.type));
  return (
    data.points.some(point => any(point.actions)) ||
    data.legs.some(leg => any(leg.actions)) ||
    any(data.returnLeg?.actions)
  );
}

/** 目录里选中了场景时，执行参数由场景 + 类别自动生成，不用手填 */
const aiParamAuto = computed(
  () => isAiAction.value && !!aiCatalog.taskOf(actionForm.scene)
);

/**
 * 「告警阈值」只在动作本身有阈值语义时才显示（动作库里 `threshold` 不是 `—` 的那些，
 * 例如红外测温）。拍照 / 录像 / 补光 / 播报 / 扫码 上的阈值没人读（板端不解析），
 * 摆出来只会让人当成必填项乱填；老动作上已存的值仍然原样保存，不丢数据。
 */
const showThresholdField = computed(() => {
  if (isAiAction.value) return true;
  // 红外测温有自己的数字输入框（`thermalThreshold`），不再走这条文字阈值
  if (isThermalAction.value) return false;
  const threshold = (ACTION_LIB[actionForm.type]?.threshold ?? "").trim();
  return !!threshold && threshold !== "—";
});

/**
 * 已保存动作是不是「AI 识别」：与后端 `is_ai_action` 同规则
 * （类型名含 `AI` 或 `识别`），只用于在动作卡片上展示任务类型。
 */
function isAiActionOf(action: { type?: string } | null | undefined) {
  const kind = String(action?.type ?? "");
  return kind.toUpperCase().includes("AI") || kind.includes("识别");
}

/** 秒数夹回区间：录像时长前后端都卡一遍，现场改坏也不会下发一个跑飞的 ffmpeg */
function clampSeconds(value: unknown, min: number, max: number, fallback: number) {
  const number = Math.round(Number(value));
  if (!Number.isFinite(number) || number <= 0) return fallback;
  return Math.min(max, Math.max(min, number));
}

/** 动作是不是录像类（航点 / 航段「录像采集」；老数据「全程录像」也算） */
function isRecordActionOf(action: { type?: string } | null | undefined) {
  return String(action?.type ?? "").includes("录像");
}

/** 相机短名（录像卡片上用）：「正前 / 左前 / 右前 / 右后 / 左后 / 红外」 */
function recordCameraLabel(value?: string | null) {
  const camera = String(value ?? "").trim();
  const found = RECORD_CAMERAS.find(item => item.value === camera);
  if (!found) return camera || "正前";
  // 去掉括号里的说明（卡片一行放得下）
  return found.label.replace(/（.*?）/g, "");
}

/** 多路相机的展示名：`dogcam,cam0` → 「正前+左前」；空 = 板端默认源 */
function recordCamerasLabel(cameras?: string[] | null) {
  const list = Array.isArray(cameras) ? cameras.filter(Boolean) : [];
  if (!list.length) return "正前";
  return list.map(recordCameraLabel).join("+");
}

/** 动作卡片上的录像参数（老数据没字段时按默认值展示） */
function actionRecordLabel(
  action: {
    type?: string;
    recordSeconds?: number;
    recordSegmentSeconds?: number;
    recordCameras?: string[];
  },
  kind: "point" | "leg" = "point"
) {
  const cameras = recordCamerasLabel(action?.recordCameras);
  // 航段 = 起步录到下一个航点，按切片长度落盘；航点 = 到点录固定时长。
  // 老数据里的「全程录像」也当航段处理（客户端已按段级语义解析）
  if (kind === "leg" || String(action?.type ?? "").includes("全程")) {
    return `航段录像 · 每段 ${clampSeconds(action?.recordSegmentSeconds, 30, 1800, 300)} 秒 · ${cameras}`;
  }
  return `航点录像 · ${clampSeconds(action?.recordSeconds ?? 15, 3, 300, 15)} 秒 · ${cameras}`;
}

/**
 * 多选相机：勾上 / 取消勾选，超过上限就挡回去（与板端 / 客户端同一上限）。
 *
 * 不用 `v-model` 直接绑数组：超限时静默丢最后一个会让人以为按钮坏了。
 */
function toggleRecordCamera(value: string, checked: boolean) {
  const picked = actionForm.recordCameras;
  if (checked) {
    if (picked.includes(value)) return;
    if (picked.length >= RECORD_MAX_CAMERAS) {
      ElMessage.warning(`最多同时录 ${RECORD_MAX_CAMERAS} 路，先取消一路再选`);
      return;
    }
    picked.push(value);
  } else {
    const index = picked.indexOf(value);
    if (index >= 0) picked.splice(index, 1);
  }
}

/** 模板里的复选框事件 → `toggleRecordCamera`（不在模板里写 TS 断言） */
function onRecordCameraChange(value: string, event: Event) {
  const target = event.target as HTMLInputElement | null;
  toggleRecordCamera(value, !!target?.checked);
}

/** 动作卡片上的任务类型文案：老数据没 `checkType` 时按有无 `expectCount` 推断 */
function actionCheckTypeLabel(action: {
  checkType?: string;
  expectCount?: number | null;
  alertOn?: string;
  notifyWhenOk?: boolean;
  alertWhenMissing?: boolean;
  notifyWhenCountOk?: boolean;
}) {
  const countMode = action.checkType
    ? action.checkType === "count"
    : action.expectCount != null && Number(action.expectCount) > 0;
  const notify = action.notifyWhenOk ?? action.notifyWhenCountOk === true;
  if (countMode) {
    return `数量是否正确（检查 ${action.expectCount ?? "—"} 个，不一致告警${
      notify ? "，一致也通知" : ""
    }）`;
  }
  // 存在性任务：告警条件是二选一，卡片上必须能看出配的是哪种，否则现场会以为配错
  const missingMode = action.alertOn
    ? action.alertOn === "missing"
    : action.alertWhenMissing === true;
  return `${missingMode ? "是否存在（未检出告警）" : "是否存在（检出告警）"}${
    notify ? "，正常也通知" : ""
  }`;
}

/** 动作卡片上的识别相机文案：没配返回空串（不占一行）
 *
 * 空数组 = 不指定：板端用它当前那几路（`DETECT_CAMS` / 操作员在实时视频里手动切的）。
 */
function actionAiCameraLabel(action: { aiCameras?: string[] | null; aiCamera?: string | null }) {
  return aiCamerasLabel(actionAiCameras(action));
}

/** 动作卡片上的灯光文案：没配灯返回空串（不占一行）
 *
 * 航点动作 = 「到点开…」（离开航点关）；航段动作 = 「整段开…」（起步开、走完这一段关）。
 * 计划里配了「自动开灯」时这两处都会被忽略，灯从任务开始亮到结束。
 */
function actionLightLabel(
  action: { lightFill?: boolean; lightLed?: boolean },
  kind: "point" | "leg" = "point"
) {
  const lights = [
    action.lightFill ? "补光灯" : "",
    action.lightLed ? "LED" : ""
  ].filter(Boolean);
  if (!lights.length) return "";
  return `${kind === "leg" ? "整段开" : "到点开"}${lights.join(" + ")}`;
}

const filteredRoutes = computed(() => {
  const keyword = routeQuery.value.trim().toLowerCase();
  return routes.value.filter(route => {
    const haystack = `${route.routeName}${route.routeCode}${route.parkName}${route.zoneName}`;
    return !keyword || haystack.toLowerCase().includes(keyword);
  });
});

const zonesOfForm = computed(() =>
  zones.value.filter(zone => zone.parkId === routeForm.parkId)
);

/** 基本信息编辑：路线**当前**用的地图（编辑态要把它带进候选，见 `mapsOfForm`） */
const editingMapId = ref<string | null>(null);

/**
 * 这条路线可选的地图 = 园区**绑定**的地图（含共用别园区的）+ 园区当前基线；
 * 编辑已有路线时还要把**它现在用的那张**带上，否则下拉会变成空值（见 `mapsOfPark`）。
 *
 * `keepId` 不再管「是否还属于同一个园区」：换园区时那张**冻结的**地图仍要留在候选里，
 * 否则（草稿换基线这颗下拉）会跟着园区一起跳成别的图，看着像已经换掉了。
 */
const mapsOfForm = computed(() => mapsOfPark(routeForm.parkId, editingMapId.value));

const draftMap = computed(() =>
  maps.value.find(item => item.id === draft.value?.mapVersionId) ?? null
);

/**
 * 地图基线能不能改：**只有草稿**。
 *
 * 航点存的是「这张地图的米制坐标」（`x/y` 按该版本的 resolution / origin 换算，见
 * `utils/coords.ts::frameOf`），换基线就等于换坐标系，旧航点会整体错位；发布后还要为
 * 历史任务 / 录像 / 照片保留它当时跑的那张图（后端 `update_route` 同样只放行草稿）。
 */
const baseMapEditable = computed(() => draft.value?.status === "草稿");

/**
 * 当前冻结的那张图**不在候选里**时（中台已删 / 已归档，`mapsOfPark` 会滤掉）的 id。
 * 不补一条 option，换基线下拉会显示成空白（看着像「没有基线」），
 * 其实路线还引用着它 —— 只是它已经不能当新基线了。
 */
const staleBaselineId = computed(() => {
  const current = draft.value?.mapVersionId ?? "";
  if (!current) return "";
  return mapsOfForm.value.some(map => map.id === current) ? "" : current;
});

const raster = ref<MapRaster | null>(null);
const rasterVisible = ref(false);
const rasterCache = new Map<string, MapRaster>();

/**
 * 当前草稿的坐标几何（地图版本 → 米/像素 + 原点）。
 *
 * 航点在 `draft.data.points` 里存的是**地图米**，画布上看到的是换算后的坐标：
 * 两者只在这里转换，模板/拖拽一律不碰原始米制数值。
 */
const mapFrame = computed<MapFrame>(() => frameOf(draftMap.value));

/** 画布坐标（显示用）：由米制航点反算出来 */
const canvasPoints = computed(() =>
  (draft.value?.data.points ?? []).map(point => {
    const { x, y } = mapToCanvas(mapFrame.value, point.x, point.y);
    return { cx: x, cy: y };
  })
);

/** 编辑器里的坐标是否可下发（示意坐标 / 未迁移的历史数据都不行） */
const coordReady = computed(
  () => !mapFrame.value.schematic && draft.value?.data.coordFrame === "map"
);

/**
 * 画布能否铺真实栅格底图。
 *
 * 只要地图版本有地图包（`filePath`）就试一下：`source === "backend"` 是早期只有
 * 「中台地图导入」才有包时的判断，机器人建图回传（`source = robot-mapping`）
 * 同样带包，也被服务端 `GET /api/map-versions/{id}/raster` 支持。
 * 只按来源判断会让真机地图退回「示意图底图」，画出来跟本体上的图对不上。
 */
const hasRaster = computed(() => Boolean(draftMap.value?.filePath));

const rasterRect = computed(() => {
  const item = raster.value;
  if (!item || !item.width || !item.height) return null;
  const scale = Math.min(800 / item.width, 460 / item.height);
  const width = item.width * scale;
  const height = item.height * scale;
  return {
    x: (800 - width) / 2,
    y: (460 - height) / 2,
    width,
    height
  };
});

async function loadRaster(mapId: string | null) {
  raster.value = null;
  void loadMarkers(mapId);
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
    raster.value = null;
  }
}

// ─── 中台「标注」点位 ────────────────────────────────────────────────
//
// 标注（垃圾桶 / 消防栓 / 灭火器 / 其他）是**中台独有**的数据：存在中台
// `dog_map_marker`，不在地图包里、也不下发本体。业务平台以前完全没这个概念，
// 现场在中台图上标了三个点、路线上什么都看不到（2026-11-29）。
//
// 这里按 `map-versions/{id}/markers` **只读**取来画在底图上（不落业务库、不加
// 同步），坐标与中台一致是栅格像素（左上角原点、y 向下），按底图的同一个
// `rasterRect` 比例映射到画布，所以放大 / 缩放后位置不会偏。

const mapMarkers = ref<MapMarker[]>([]);
const markersVisible = ref(true);
const markerCache = new Map<string, MapMarker[]>();

/** 标注样式：与中台编辑器同一套图标 + 颜色（圆底 + 单字，不依赖图片资源） */
const MARKER_STYLE: Record<string, { glyph: string; color: string; label: string }> = {
  trash: { glyph: "桶", color: "#16a34a", label: "垃圾桶" },
  hydrant: { glyph: "栓", color: "#2563eb", label: "消防栓" },
  extinguisher: { glyph: "灭", color: "#dc2626", label: "灭火器" },
  other: { glyph: "标", color: "#7a3e9d", label: "标注" }
};

function markerMeta(type: string) {
  return MARKER_STYLE[type] ?? MARKER_STYLE.other;
}

/** 标注悬停/图例文案：类型 + 备注名 + 说明 */
function markerLabel(marker: MapMarker) {
  const meta = markerMeta(marker.markerType);
  return [meta.label, marker.markerName, marker.remarks]
    .filter(Boolean)
    .join(" · ");
}

/** 标注开关：打开时顺带把真实地图打开（标注画在底图上） */
function toggleMarkers() {
  if (rasterVisible.value && markersVisible.value) {
    markersVisible.value = false;
    return;
  }
  markersVisible.value = true;
  if (!rasterVisible.value && raster.value) rasterVisible.value = true;
}

async function loadMarkers(mapId: string | null) {
  mapMarkers.value = [];
  if (!mapId) return;
  const cached = markerCache.get(mapId);
  if (cached) {
    mapMarkers.value = cached;
    return;
  }
  try {
    const list = await mapApi.markers(mapId);
    markerCache.set(mapId, list);
    mapMarkers.value = list;
  } catch {
    // 中台不可达 / 老中台没有标注表：当作没有标注，路线编辑照常用
    mapMarkers.value = [];
  }
}

/**
 * 标注点位在画布上的坐标。
 *
 * ⚠️ 分母必须是**地图自身的原始栅格尺寸** `mapFrame.width/height`（= `map_versions.mapWidth`，
 * 与中台 `dog_map.map_width` 一致），**不是** `/raster` 返回的 `width/height`：
 * 后端会 `downscale_raster(_, 1600)` 把栅格缩到最长边 1600px（这张图 3947×5973 →
 * 1057×1600），拿缩放后的尺寸当分母会把标注放到 3.7 倍远、直接落到画布外
 * （2026-11-29 现场「标了 3 个点，业务平台上怎么都看不到」就是这个）。
 * 缩放不改变宽高比，所以用 `rasterRect`（按缩放后的宽高比排版）做比例映射仍然对。
 */
const markerPoints = computed(() => {
  const rect = rasterRect.value;
  const frame = mapFrame.value;
  if (!rect || frame.schematic || !frame.width || !frame.height) return [];
  return mapMarkers.value.map(marker => ({
    ...marker,
    cx: rect.x + (marker.x / frame.width) * rect.width,
    cy: rect.y + (marker.y / frame.height) * rect.height
  }));
});

/**
 * 园区可用的地图基线：归属本园区的 + 园区当前基线。
 *
 * 不同园区可以共用同一张地图基线——这时基线图的 `parkId` 指向的是别的园区，
 * 只按 `item.parkId === parkId` 筛会把新建路线的版本下拉变空，路线就编不下去了。
 */
/**
 * 这条路线可用的地图 = 园区**绑定**的地图（`park_map_bindings`）+ 园区当前基线。
 *
 * ⚠️ **不再把 `map_versions.park_id` 归属本园区的历史建图并进来**：园区可能认领过 4 张
 * 老图、只绑了 1 张，新建路线时却列出 4 张让人误选（2026-11-29 金澳国际现场，和园区卡片
 * 「绑定地图 N」口径对不上）。要用老图就先在「园区管理 → 地图基线绑定（可多选）」里勾上。
 *
 * `keepId`：编辑已有路线时把它**当前**的地图带上——那张可能已经不在绑定里了
 * （绑定被改过 / 老版园区），不下拉里保留就会变成空值、保存时丢掉引用。
 * 归档的图一律不进候选（新建路线本来也不允许）。
 */
function mapsOfPark(parkId: number | null, keepId: string | null = null) {
  if (!parkId) return [];
  const park = parks.value.find(item => item.id === parkId) ?? null;
  const baselineId = park?.mapVersionId ?? null;
  const findUsable = (id: string | null) => {
    if (!id) return null;
    const map = maps.value.find(item => item.id === id);
    return map && map.status !== "已归档" ? map : null;
  };
  const baseline = findUsable(baselineId);
  const boundIds = (park?.mapVersionIds ?? []).filter(
    id => id !== baselineId && id !== keepId
  );
  const bound = boundIds
    .map(id => findUsable(id))
    .filter((map): map is MapVersion => Boolean(map));
  // 编辑态：当前用的那张（即使已不在绑定里）也要在候选里
  const kept = keepId && keepId !== baselineId ? findUsable(keepId) : null;
  return [...(baseline ? [baseline] : []), ...bound, ...(kept ? [kept] : [])];
}

/** 有可用地图基线（且至少有一张未归档地图）的园区，空状态下用来给出可行引导 */
const parksWithBaseline = computed(() =>
  parks.value.filter(park => park.mapVersionId && mapsOfPark(park.id).length > 0)
);

/** 新建路线时优先选一个「真的有地图基线」的园区，否则下拉里全是空的 */
function preferredPark() {
  return parksWithBaseline.value[0] ?? parks.value[0] ?? null;
}

function goParks() {
  router.push("/parks");
}

function openBaseline(mapId: string | null | undefined) {
  baselineMapId.value = mapId ?? null;
  baselineDialog.value = true;
}

const metrics = computed(() =>
  draft.value
    ? computeRouteMetrics(draft.value.data, draft.value.defaultSpeed)
    : null
);

const selectedPoint = computed<RoutePoint | null>(() => {
  if (!draft.value || selType.value !== "point") return null;
  return draft.value.data.points[selIdx.value] ?? null;
});

/** 整条路线里「停留时长 < 航点录像时长」的航点（保存时拦截，面板上也一直提示） */
const holdConflicts = computed(() =>
  draft.value ? pointHoldConflicts(draft.value.data) : []
);
const selectedPointHoldConflict = computed(
  () => holdConflicts.value.find(item => item.index === selIdx.value) ?? null
);

/**
 * 选中航点**实际生效**的到点朝向（度）：自动模式按几何算（朝下一个航点），
 * 手动模式用存下来的值。见 [`headingOf`]。
 */
const selectedHeading = computed<number | null>(() => {
  if (!draft.value || !selectedPoint.value) return null;
  return headingOf(draft.value.data, selIdx.value);
});

/** 仍是手动角度的航点数：0 就不用显示工具栏的「全部自动朝向」 */
const manualHeadingCount = computed(
  () => (draft.value ? draft.value.data.points.filter(point => !isAutoHeading(point)).length : 0)
);
const hasManualHeading = computed(() => manualHeadingCount.value > 0);

const selectedLeg = computed<RouteLeg | null>(() => {
  if (!draft.value || selType.value !== "leg") return null;
  if (selIdx.value < draft.value.data.legs.length) {
    return draft.value.data.legs[selIdx.value];
  }
  return draft.value.data.returnLeg;
});

const isReturnLeg = computed(
  () => Boolean(draft.value) && selIdx.value >= (draft.value?.data.legs.length ?? 0)
);

/**
 * 可选中的航段数量：普通航段 + 闭环返航段（返航段也能选中看段长 / 改速度，只是不能插点）。
 * 航点密集时画布上的航段点不中（`.wp-hit` 盖住 `.leg-hit`，徽标又按间距隐藏），
 * 面板 / 执行时序 / `[` `]` 都按这个上界走。
 */
const legSlotCount = computed(() => {
  const data = draft.value?.data;
  if (!data) return 0;
  const closed = data.loop === "闭环" && data.points.length > 2;
  return data.legs.length + (closed ? 1 : 0);
});

const pointActions = computed(() => selectedPoint.value?.actions ?? []);
const legActions = computed(() => selectedLeg.value?.actions ?? []);

/** 属性面板分区折叠状态：本机记忆，刷新/切点保持操作员习惯 */
const POINT_FOLD_STORE = "robodog.route.pointSectionsOpen";
const pointFoldOpen = reactive(readPointFoldOpen());

function readPointFoldOpen(): { prop: boolean; action: boolean } {
  try {
    const raw = localStorage.getItem(POINT_FOLD_STORE);
    if (raw) return { prop: true, action: true, ...JSON.parse(raw) };
  } catch {
    /* 忽略坏数据 / 存储不可用 */
  }
  return { prop: true, action: true };
}

function setPointFoldOpen(key: "prop" | "action", open: boolean) {
  pointFoldOpen[key] = open;
  try {
    localStorage.setItem(POINT_FOLD_STORE, JSON.stringify(pointFoldOpen));
  } catch {
    /* 只影响下次进页面 */
  }
}

const simDog = computed(() => {
  const points = draft.value?.data.points ?? [];
  const point = points[Math.min(simIndex.value, points.length - 1)];
  if (!point) return null;
  const { x, y } = mapToCanvas(mapFrame.value, point.x, point.y);
  return { x, y };
});

const draftParkName = computed(
  () => parks.value.find(park => park.id === draft.value?.parkId)?.parkName ?? "—"
);

const draftZoneName = computed(
  () => zones.value.find(zone => zone.id === draft.value?.zoneId)?.zoneName ?? "—"
);

function actionMeta(type: string) {
  return (
    ACTION_LIB[type] ||
    // 已下线的动作（气体检测 / 等待 / 周界扫描 …）：老路线里还存着，卡片照样要有图标
    RETIRED_ACTIONS[type] || {
      icon: "cpu",
      tone: "gray",
      param: "—",
      kind: "point" as const
    }
  );
}

/**
 * 新建动作时的默认类型。
 *
 * **不能拿 `actionOptions(kind)[0]`**：「AI 识别」「语音播报」「录像采集」都是 `both`
 * （两侧都能挂），按对象插入顺序它们会排在航段列表最前面，新建行进任务就默认变成
 * 「AI 识别」——现场想要的默认是「这一路录下来」，也就是段级「录像采集」。
 */
const DEFAULT_ACTION: Record<"point" | "leg", string> = {
  point: "可见光拍照",
  leg: "录像采集"
};

function actionOptions(kind: "point" | "leg") {
  const names = Object.entries(ACTION_LIB)
    // `both` 的动作两侧都能配（语音播报：航点到点播 / 航段行进中播）
    .filter(([, meta]) => meta.kind === kind || meta.kind === "both")
    .map(([name]) => name);
  // 正在修改的是一条**已下线**的动作（老路线）：把它留在下拉里，
  // 否则 `<select v-model>` 找不到选项会显示空白，操作员以为动作坏了。
  // 有替代动作的（全程录像 → 录像采集）不补回：`openActionDialog` 已经把它
  // 换成替代动作打开，下拉里不该再出现老名字。
  const current = actionForm.type;
  const retired = current ? RETIRED_ACTIONS[current] : undefined;
  if (
    retired &&
    !RETIRED_ACTION_REPLACEMENTS[current] &&
    (retired.kind === kind || retired.kind === "both") &&
    !names.includes(current)
  ) {
    names.push(current);
  }
  return names;
}

async function load(selectZoneId?: number) {
  loading.value = true;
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

    const target =
      (currentId.value ? routeList.find(item => item.id === currentId.value) : null) ??
      (selectZoneId ? routeList.find(item => item.zoneId === selectZoneId) : null) ??
      routeList[0];
    if (target) selectRoute(target, false);
  } finally {
    loading.value = false;
    showSkeleton.value = false;
  }
}

function selectRoute(route: Route, notify = true) {
  // 在 400 ms 防抖窗口里就切了路线：先把上一条改完的动作写回它自己（persist 里的
  // 数据快照在第一个 await 之前取，随后才换 draft，不会写到新路线头上）
  if (autoSaveTimer) {
    window.clearTimeout(autoSaveTimer);
    autoSaveTimer = 0;
    void persist(true).catch(error => console.warn("切换路线前的补存失败", error));
  }
  stopSimulation();
  if (batchMode.value) exitBatchMode();
  batchDialog.value = false;
  skipDialog.value = false;
  currentId.value = route.id;
  // 换草稿是「加载」不是「用户编辑」，不能触发自动保存
  withoutAutoSave(() => {
    draft.value = {
      id: route.id,
      routeCode: route.routeCode,
      routeName: route.routeName,
      parkId: route.parkId,
      zoneId: route.zoneId,
      status: route.status,
      version: route.version,
      defaultSpeed: route.defaultSpeed,
      routeDescription: route.routeDescription ?? "",
      data: parseRouteData(route.routeData),
      usedTaskCount: route.usedTaskCount,
      mapVersionId: route.mapVersionId,
      mapStatus: route.mapStatus,
      updatedAt: route.updatedAt
    };
  });
  selType.value = "point";
  selIdx.value = 0;
  activeTab.value = "point";
  history.value = [];
  rasterVisible.value = Boolean(
    maps.value.find(item => item.id === route.mapVersionId)?.filePath
  );
  void loadRaster(route.mapVersionId);
  // 路线里有「AI 识别」动作就读一份板端模型目录：用来提示「这个模型包已经被删了 /
  // 改名了」（见 `staleAiActions`）。读不到只影响提示，不影响编辑。
  if (routeHasAiActions(draft.value?.data)) void aiCatalog.load();
  if (notify) ElMessage.info(`已切换至「${route.routeName}」`);
}

function snapshot() {
  if (!draft.value) return;
  history.value.push(JSON.stringify(draft.value.data));
  if (history.value.length > 20) history.value.shift();
}

function undo() {
  if (!draft.value) return;
  const raw = history.value.pop();
  if (!raw) {
    ElMessage.info("没有可撤销的操作");
    return;
  }
  draft.value.data = JSON.parse(raw) as RouteData;
  selIdx.value = Math.min(selIdx.value, Math.max(0, draft.value.data.points.length - 1));
  ElMessage.success("已撤销上一步操作");
  // 撤销也要落库：动作改动刚被自动保存过，不回写就会出现「页面已撤销、平台还是新参数」
  autoSave("撤销");
}

/* ---------------- 画布缩放 / 平移 ----------------
 * 底图、栅格、航线、航点全部画在 800×460 的内容坐标系里，缩放平移只是一个
 * `<g transform>`，**不碰**航点里存的地图米制坐标（`RouteData.points[].x/y`）。
 * 所以所有「屏幕 → 画布」的换算必须先还原这个变换（见 [svgCoords]）：漏还原
 * 的话放大 2 倍后点一下画布，新航点会落在鼠标旁边的别处。
 */
const ZOOM_MIN = 0.6;
// 窄路线的航点间距常常只有几十厘米，400% 也就是十几个像素，根本分不开：放到 800%
const ZOOM_MAX = 8;
const ZOOM_WHEEL_STEP = 1.15;
const zoom = ref(1);
const panX = ref(0);
const panY = ref(0);
const panning = ref(false);
/** 鼠标悬停中的航点：名称牌密集时被隐藏，悬停这一点要能临时露出来 */
const hoverIdx = ref<number | null>(null);
/** 键盘微调步长（米）：窄路线上比鼠标拖准得多，Shift ×10 */
const NUDGE_METERS = 0.05;
let panOrigin = { x: 0, y: 0, panX: 0, panY: 0, moved: false, button: 0 };
/** 平移结束时吞掉随之而来的那次 click（否则 Shift+拖拽会顺手落一个航点） */
let swallowClick = false;
/** 双指缩放手势（触屏）：第二根手指落下后接管，避免和单指平移 / 拖航点互相打架 */
const pinch = new PinchTracker();
/** 双指手势开始时，两指中点下面的内容坐标（手不动时它必须一直待在两指中点下） */
let pinchOrigin: { zoom: number; contentX: number; contentY: number } | null = null;
/** 双指手势结束后的一小段时间内，不让随后的 click 生效（否则会误加 / 误选航点） */
let tapSuppressUntil = 0;

const viewTransform = computed(
  () => `translate(${panX.value} ${panY.value}) scale(${zoom.value})`
);
/** 标注 / 徽标反向缩放：地图放大 4 倍时航点名称不该跟着变成巨字 */
const labelScale = computed(() => 1 / zoom.value);
const zoomPct = computed(() => Math.round(zoom.value * 100));

/**
 * 航点标记的反向缩放：**放大只拉开间距，不把圆点一起吹大**。
 *
 * 以前圆点写在内容坐标里（r=10），放大到 400% 屏幕上就是 40px 的实心大圆，
 * 窄路线（相邻航点 0.5 m ≈ 十几个像素）一点就被自己盖住，既看不见也摸不到。
 * 现在标记恒定为 10px 屏幕尺寸（缩小到 100% 以下时仍随图一起缩，不至于糊成一团）。
 */
const markerScale = computed(() => Math.min(1, 1 / zoom.value));

/**
 * 航段箭头的屏幕尺寸（像素）：与航点圆点同一套反向缩放。
 *
 * 以前用 SVG `<marker>`（marker-end），它挂在 `<g class="rt-view" scale(zoom)>` 里，
 * 放大就跟着一起放大；线段又用了 `vector-effect="non-scaling-stroke"`，
 * 结果 400% 下是「细线 + 巨大箭头」。marker 没有反向缩放的办法，所以直接按
 * 画布坐标自己画 chevron，尺寸乘 markerScale（箭头末端始终贴住目标航点圆周）。
 */
const LEG_ARROW_LEN = 11;
/** 箭头尖端离**目标航点圆心**的屏幕距离（圆点半径 10px + 1，正好贴住圆周） */
const LEG_ARROW_TIP_GAP = 11;

/** 一条航段的箭头路径（画布坐标）；段太短、放不下箭头时返回空串不画 */
function legArrowPath(
  a?: { cx: number; cy: number },
  b?: { cx: number; cy: number }
) {
  if (!a || !b) return "";
  const dx = b.cx - a.cx;
  const dy = b.cy - a.cy;
  const len = Math.hypot(dx, dy);
  if (len < 1) return "";
  const k = markerScale.value;
  const size = LEG_ARROW_LEN * k;
  const tipGap = LEG_ARROW_TIP_GAP * k;
  // 屏幕上这一段本身就装不下「缺口 + 箭头」（< ~24px）：画出来会从起点那头趋出去，干脆不画
  if (len * zoom.value < (LEG_ARROW_TIP_GAP + LEG_ARROW_LEN) * 1.1) return "";
  const ux = dx / len;
  const uy = dy / len;
  const tipX = b.cx - ux * tipGap;
  const tipY = b.cy - uy * tipGap;
  const baseX = tipX - ux * size;
  const baseY = tipY - uy * size;
  // 箭头张开半宽（跟长度成比例，看起来才是同一个箭头）
  const half = size * 0.5;
  const px = -uy * half;
  const py = ux * half;
  const f = (n: number) => n.toFixed(2);
  return `M${f(baseX + px)} ${f(baseY + py)} L${f(tipX)} ${f(tipY)} L${f(baseX - px)} ${f(baseY - py)}`;
}

/** 两个画布点之间在**屏幕上**的像素距离（名称牌 / 徽标是否叠字全看它） */
function screenGap(
  a?: { cx: number; cy: number },
  b?: { cx: number; cy: number }
) {
  if (!a || !b) return Number.POSITIVE_INFINITY;
  return Math.hypot(a.cx - b.cx, a.cy - b.cy) * zoom.value;
}

/** 名称牌宽 92px：间距小于它就叠字；奇偶交替挂在上下两侧，所以只有同侧才算冲突 */
const LABEL_MIN_GAP = 62;
/** 挤到这个程度，不管挂哪一侧都读不出来 */
const LABEL_MIN_GAP_ANY = 22;
/** 航段「N 项」徽标宽 40px：段太短就不画，否则窄路线上全是白块 */
const LEG_BADGE_MIN_GAP = 56;

/**
 * 需要隐藏名称牌的航点下标。
 *
 * 窄路线上每个航点都挂一块 92×18 的白底名牌，它们互相盖住、也盖住邻居的点击区，
 * 现场只能靠序号认点。这里按屏幕间距去重：同侧且靠得太近的，只留序号小的那个；
 * **选中 / 悬停的点永远显示**，所以「点一下就知道是哪个」这条没丢。
 */
const hiddenLabels = computed(() => {
  const hidden = new Set<number>();
  const points = canvasPoints.value;
  for (let j = 0; j < points.length; j += 1) {
    for (let i = 0; i < j; i += 1) {
      if (hidden.has(i)) continue;
      const gap = screenGap(points[i], points[j]);
      const sameSide = i % 2 === j % 2;
      if (gap < LABEL_MIN_GAP_ANY || (sameSide && gap < LABEL_MIN_GAP)) {
        hidden.add(j);
        break;
      }
    }
  }
  if (selType.value === "point") hidden.delete(selIdx.value);
  if (hoverIdx.value !== null) hidden.delete(hoverIdx.value);
  return hidden;
});

function labelVisible(index: number) {
  return !hiddenLabels.value.has(index);
}

/** 起点 / 途经 / 终点的配色（图例同款） */
function pointColor(index: number) {
  const points = draft.value?.data.points ?? [];
  if (points[index]?.skip) return "#94a3b8";
  const last = (points.length || 1) - 1;
  if (index === 0) return "#0d9488";
  if (index === last) return "#0f172a";
  return "#0284c7";
}

/**
 * 屏幕位置命中的是哪个航点：**按屏幕距离取最近的一个**，不按 DOM 顺序。
 *
 * 窄路线上相邻两点常常只隔十几像素、点击区（r=14）互相重叠，按 DOM 顺序永远
 * 命中后画的那个 —— 想调前一个得先把后一个挪开，这就是「不好调整」的主因。
 */
function nearestPointIndex(event: MouseEvent | PointerEvent, limit = 18) {
  const view = viewBoxCoords(event);
  let best: number | null = null;
  let bestDistance = limit;
  const points = canvasPoints.value;
  for (let index = 0; index < points.length; index += 1) {
    const distance = Math.hypot(
      points[index].cx * zoom.value + panX.value - view.x,
      points[index].cy * zoom.value + panY.value - view.y
    );
    if (distance <= bestDistance) {
      bestDistance = distance;
      best = index;
    }
  }
  return best;
}

function clampAxis(position: number, size: number, view: number) {
  const span = size * view;
  // 缩小到装不满画布时居中，别把地图缩在左上角
  if (span <= size) return (size - span) / 2;
  return Math.min(0, Math.max(size - span, position));
}

function applyView(next: number, x: number, y: number) {
  const view = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, next));
  zoom.value = view;
  panX.value = clampAxis(x, CANVAS_WIDTH, view);
  panY.value = clampAxis(y, CANVAS_HEIGHT, view);
}

/** 以画布上的 [anchor]（viewBox 坐标，缺省画布中心）为不动点缩放 */
function zoomAt(next: number, anchor?: { x: number; y: number }) {
  const previous = zoom.value;
  const view = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, next));
  if (Math.abs(view - previous) < 1e-4) return;
  const at = anchor ?? { x: CANVAS_WIDTH / 2, y: CANVAS_HEIGHT / 2 };
  // 锚点在内容坐标系里的位置保持不变
  const contentX = (at.x - panX.value) / previous;
  const contentY = (at.y - panY.value) / previous;
  applyView(view, at.x - contentX * view, at.y - contentY * view);
}

function zoomBy(factor: number) {
  zoomAt(zoom.value * factor);
}

function tapSuppressed() {
  return performance.now() < tapSuppressUntil;
}

function suppressTaps() {
  tapSuppressUntil = performance.now() + 350;
}

/**
 * 双指手势开始：记下起点视图与两指中点下的内容锚点，并取消单指可能的平移 / 拖航点。
 * 拖航点到一半时第二根手指落下：已经移动过的算一次正常编辑（快照保留），
 * 还没动过的把刚压入的快照弹掉（避免「撤销」白退一步）。
 */
function beginPinch() {
  if (!draft.value || !canvasRef.value) {
    pinch.reset();
    return;
  }
  const startMid = pinch.startMid;
  const vb = viewBoxCoords({ clientX: startMid.x, clientY: startMid.y });
  pinchOrigin = {
    zoom: zoom.value,
    contentX: (vb.x - panX.value) / zoom.value,
    contentY: (vb.y - panY.value) / zoom.value
  };
  panning.value = false;
  if (dragIndex.value !== null) {
    if (!justDragged.value) history.value.pop();
    else justDragged.value = false;
    dragIndex.value = null;
  }
  swallowClick = true;
  suppressTaps();
  // 两根手指都抓在 svg 上：滑出画布也能继续算，不会中途断掉
  for (const id of pinch.ids()) {
    try {
      canvasRef.value?.setPointerCapture?.(id);
    } catch {
      // 指针已经抬起（极短的触摸）时 setPointerCapture 会抛错，忽略即可
    }
  }
}

/**
 * 双指缩放 / 平移（触屏）。
 *
 * 用捕获阶段挂在 `<svg>` 上：航点自己的 `onPointDown` 里有 `stopPropagation`，
 * 冒泡阶段收不到第二根手指，双指落在航点上就永远拼不成手势。
 * 与滚轮 / 按钮同一套锚点公式：两指中点（连位移一起算）下的内容不动。
 */
function onPinchDown(event: PointerEvent) {
  if (!draft.value) return;
  // 双指缩放只跟踪触摸 / 手写笔：鼠标按下松开在外面就可能留下脏指针
  if (event.pointerType === "mouse") return;
  const started = pinch.down(event.pointerId, { x: event.clientX, y: event.clientY });
  if (!started) return;
  beginPinch();
  event.preventDefault();
}

function onPinchMove(event: PointerEvent) {
  const frame = pinch.move(event.pointerId, { x: event.clientX, y: event.clientY });
  if (!frame || !pinchOrigin) return;
  const next = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, pinchOrigin.zoom * frame.ratio));
  const mid = viewBoxCoords({ clientX: frame.mid.x, clientY: frame.mid.y });
  applyView(
    next,
    mid.x - pinchOrigin.contentX * next,
    mid.y - pinchOrigin.contentY * next
  );
}

function onPinchUp(event: PointerEvent) {
  const ended = pinch.up(event.pointerId);
  if (!ended) return;
  pinchOrigin = null;
  // 双指拾起后浏览器可能还会补一条 click：吞掉它，别在添加模式里多落一个航点
  swallowClick = true;
  suppressTaps();
}

function resetView() {
  applyView(1, 0, 0);
}

function onWheel(event: WheelEvent) {
  if (!draft.value) return;
  zoomAt(
    event.deltaY < 0 ? zoom.value * ZOOM_WHEEL_STEP : zoom.value / ZOOM_WHEEL_STEP,
    viewBoxCoords(event)
  );
}

/** 屏幕 → viewBox（800×460 用户坐标，**未含**缩放平移） */
function viewBoxCoords(event: { clientX: number; clientY: number }) {
  const svg = canvasRef.value;
  if (!svg) return { x: 0, y: 0 };
  const ctm = svg.getScreenCTM?.();
  if (ctm) {
    const point = svg.createSVGPoint();
    point.x = event.clientX;
    point.y = event.clientY;
    const mapped = point.matrixTransform(ctm.inverse());
    return { x: mapped.x, y: mapped.y };
  }
  // 无 getScreenCTM 的兜底：svg 铺满 .rt-canvas，viewBox 按 meet 等比缩放并居中（letterbox）
  const rect = svg.getBoundingClientRect();
  if (!rect.width || !rect.height) return { x: 0, y: 0 };
  const scale = Math.min(rect.width / CANVAS_WIDTH, rect.height / CANVAS_HEIGHT);
  const offsetX = (rect.width - CANVAS_WIDTH * scale) / 2;
  const offsetY = (rect.height - CANVAS_HEIGHT * scale) / 2;
  return {
    x: ((event.clientX - rect.left - offsetX) / scale),
    y: ((event.clientY - rect.top - offsetY) / scale)
  };
}

/** 屏幕 → 内容坐标（已还原缩放平移），再夹到画布边框内 */
function svgCoords(event: MouseEvent | PointerEvent) {
  const view = viewBoxCoords(event);
  return {
    x: Math.max(24, Math.min(776, (view.x - panX.value) / zoom.value)),
    y: Math.max(22, Math.min(438, (view.y - panY.value) / zoom.value))
  };
}

function onCanvasDown(event: PointerEvent) {
  if (!draft.value || pinch.pinching) return;
  const target = event.target as Element | null;
  const onWaypoint = Boolean(target?.closest?.(".wp-hit"));
  // 航段命中带 / 「N 项」角标 / 返航角标同样是「可点选的目标」：在它们上面按下左键
  // **不能**起平移。一旦 `setPointerCapture` 挂在 `<svg>` 上，随后的 click 会按
  // 「mousedown 与 mouseup 的最近公共祖先」重定向到 `<svg>`，航段上的 `@click.stop`
  // 永远收不到 —— 表现就是选择模式下航段（含角标）怎么点都选不中，而航点正常。
  const onLeg = Boolean(target?.closest?.(".leg-hit, .leg-badge"));
  // 中键 / Shift+左键随时可平移；选择模式下空白处左键拖动也平移
  const panWithLeft = mode.value === "select" && !onWaypoint && !onLeg;
  const wantPan =
    event.button === 1 || (event.button === 0 && (event.shiftKey || panWithLeft));
  if (!wantPan) return;
  event.preventDefault();
  panning.value = true;
  swallowClick = false;
  const start = viewBoxCoords(event);
  panOrigin = {
    x: start.x,
    y: start.y,
    panX: panX.value,
    panY: panY.value,
    moved: false,
    button: event.button
  };
  (event.currentTarget as Element).setPointerCapture?.(event.pointerId);
}

/**
 * 落点量化 / 道路吸附。
 *
 * 两点都按**屏幕像素**取值，不再写死内容坐标：吸附范围以前是 ±30 内容像素，
 * 在 0.05 m/px 的地图上等于 ±1.5 m —— 窄路线整条都在「道路」吸引力范围内，
 * 想拖到路旁边一点会被反复拽回中线。量化同理，放大后 5 像素的网格在窄路线上
 * 就是 25 cm 一格，怎么拖都对不准。
 */
function snapPoint(point: { x: number; y: number }) {
  let { x, y } = point;
  if (snap.value) {
    if (Math.abs(y - 210) * zoom.value < 12) y = 210;
    if (Math.abs(x - 430) * zoom.value < 10) x = 430;
  }
  // 放大到 200% 以上按 1px 量化：窄路线才有落点精度
  const step = zoom.value >= 2 ? 1 : 5;
  return { x: Math.round(x / step) * step, y: Math.round(y / step) * step };
}

function onCanvasClick(event: MouseEvent) {
  // 刚平移 / 双指缩放结束：这一下 click 是手势的尾巴，不能当「新增航点」
  if (swallowClick || tapSuppressed()) {
    swallowClick = false;
    return;
  }
  if (mode.value !== "add" || !draft.value) return;
  // 点在画布留白（letterbox）区域时忽略，别夹到边缘误加一个航点
  const raw = viewBoxCoords(event);
  if (raw.x < 0 || raw.x > CANVAS_WIDTH || raw.y < 0 || raw.y > CANVAS_HEIGHT) return;
  const click = svgCoords(event);
  const hit = legAt(click);
  if (!hit) {
    appendPointAt(click);
    return;
  }
  if (hit.onReturn) {
    ElMessage.warning("返程段由本体自动规划，不能中间插点；请在前一段插入");
    return;
  }
  // 贴着已有航点：那是想选中它，不是想在这里插一个零长度航段
  const near = nearestPointIndex(event, 12);
  if (near !== null) {
    selectPoint(near, true);
    ElMessage.info(`这里已有航点 P${near + 1}，已选中它（要插点请点航段中间）`);
    return;
  }
  // 普通点击投到线段上（手抖不会让航线凭空拐个弯）；Alt 保留点击位置（绕障用）
  const position = snapPoint(event.altKey ? click : { x: hit.x, y: hit.y });
  const target = canvasToMap(mapFrame.value, position.x, position.y);
  insertPointAt(hit.index, round3(target.x), round3(target.y));
}

/* ---------------- 航段中间插入航点 ----------------
 * 老实现只有「追加到末尾」：在一条航段中间点一下，点确实落在鼠标位置，但序号排在
 * 最后 —— 画出来的航线与点序完全对不上（中间那个点变成绕路）。现在按**屏幕像素**
 * 判定：落点贴着某条航段就插进这条段（原航段的段任务留在前半段），否则仍是末尾追加。
 */
/** 「算点在段上」的判定半径：**屏幕**像素，缩放后手感一致 */
const INSERT_LEG_PX = 12;
/** 光标贴着航段时的落点提示（只影响显示，不落库） */
const insertPreview = ref<{ index: number; x: number; y: number; onReturn: boolean } | null>(
  null
);

/** 地图米制坐标下的点到线段投影：返回投影参数 t（0~1）与最短距离（实时打点判段用） */
function projectMapPoint(
  a: { x: number; y: number } | undefined,
  b: { x: number; y: number } | undefined,
  x: number,
  y: number
) {
  if (!a || !b) return null;
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lengthSq = dx * dx + dy * dy;
  if (lengthSq < 1e-9) return null;
  const t = Math.max(0, Math.min(1, ((x - a.x) * dx + (y - a.y) * dy) / lengthSq));
  const px = a.x + dx * t;
  const py = a.y + dy * t;
  return { t, distance: Math.hypot(x - px, y - py) };
}

/** 画布上一段（两点直连）的投影：线段上的最近点 + **屏幕**垂直距离 */
function projectOnSegment(
  a: { cx: number; cy: number } | undefined,
  b: { cx: number; cy: number } | undefined,
  position: { x: number; y: number }
) {
  if (!a || !b) return null;
  const dx = b.cx - a.cx;
  const dy = b.cy - a.cy;
  const lengthSq = dx * dx + dy * dy;
  if (lengthSq < 1e-9) return null;
  const t = Math.max(
    0,
    Math.min(1, ((position.x - a.cx) * dx + (position.y - a.cy) * dy) / lengthSq)
  );
  const x = a.cx + dx * t;
  const y = a.cy + dy * t;
  // 内容坐标 → 屏幕像素要乘 zoom（与 screenGap 同一套口径）
  return { x, y, screenDistance: Math.hypot(position.x - x, position.y - y) * zoom.value };
}

/**
 * 位置命中的航段。
 *
 * 用几何判定，不用 `.leg-hit` 的命中带：那条 `<line>` 只在「选择」模式渲染（添加模式
 * 下点线段是**插入航点**），而且它的宽度（18 屏幕像素）比这里的插入判定半径（12 px）
 * 宽，拿它判「点在段上」会把手抖也算成插点。闭环返航段（最后一点 → 起点）也会命中，
 * 但只用于提示（`onReturn`）：它只参与画布显示与里程估算，真正返航由本体按
 * `endTaskMode` 规划。
 */
function legAt(position: { x: number; y: number }, limit = INSERT_LEG_PX) {
  const data = draft.value?.data;
  const points = canvasPoints.value;
  if (!data || points.length < 2) return null;
  let best: { index: number; x: number; y: number; onReturn: boolean } | null = null;
  let bestDistance = limit;
  for (let index = 0; index < data.legs.length; index += 1) {
    const hit = projectOnSegment(points[index], points[index + 1], position);
    if (!hit || hit.screenDistance > bestDistance) continue;
    bestDistance = hit.screenDistance;
    best = { index, x: hit.x, y: hit.y, onReturn: false };
  }
  if (data.loop === "闭环" && points.length > 2) {
    const hit = projectOnSegment(points[points.length - 1], points[0], position);
    if (hit && hit.screenDistance <= bestDistance) {
      best = { index: data.legs.length, x: hit.x, y: hit.y, onReturn: true };
    }
  }
  return best;
}

/** 末尾追加航点（落库的始终是地图米制坐标） */
function appendPointAt(raw: { x: number; y: number }) {
  if (!draft.value) return;
  snapshot();
  const position = snapPoint(raw);
  const target = canvasToMap(mapFrame.value, position.x, position.y);
  const newIndex = draft.value.data.points.length + 1;
  draft.value.data.points.push(newPoint(newIndex, round3(target.x), round3(target.y)));
  if (draft.value.data.points.length > 1) {
    draft.value.data.legs.push(newLeg(draft.value.defaultSpeed));
  }
  selType.value = "point";
  activeTab.value = "point";
  selIdx.value = draft.value.data.points.length - 1;
  insertPreview.value = null;
  // 新增航点 / 航段都只建壳：采集动作（拍照 / 录像 / AI 识别 / 播报 …）由操作员
  // 在右侧「添加航点动作 / 添加行进任务」里自己配，平台不再预置
  ElMessage.success(`已添加航点 P${selIdx.value + 1}，并自动生成行进航段；点动作 / 段任务请手动添加`);
}

/**
 * 在 `legIndex` 段中间插入一个途经航点（坐标是**地图米**）。
 *
 * 口径（与 `utils/format.ts::insertPointInLeg` 一起看）：**原航段的段任务留在前半段** ——
 * AI 窗口 / 录像 / 播报都是从起点航点起步的，复制到两半会变成两段窗口、两份录像、
 * 播报重头再念一遍，数量核对还会各判一次。要覆盖整条原路线，在右侧「航段任务」里
 * 用「复制上一段任务」补一次。
 */
function insertPointAt(
  legIndex: number,
  x: number,
  y: number,
  origin = "",
  heading: number | null = null
) {
  const route = draft.value;
  if (!route) return;
  const kept = route.data.legs[legIndex]?.actions.length ?? 0;
  snapshot();
  const index = insertPointInLeg(route.data, legIndex, x, y, route.defaultSpeed);
  if (index === null) {
    // 快照没被消费：丢掉，别让「撤销」白退一步
    history.value.pop();
    ElMessage.error("插入失败：这条航段不存在");
    return;
  }
  const point = route.data.points[index];
  if (point && heading !== null) {
    // 实时打点带设备当前朝向：落成手动朝向（到点转头对准当时狗朝的方向）
    point.headingMode = "manual";
    point.heading = heading;
  }
  selType.value = "point";
  activeTab.value = "point";
  selIdx.value = index;
  // 落点提示是「点之前」的预览：已经插完就别再挂着，否则停留鼠标会看到一个错位的虚圆
  insertPreview.value = null;
  const span = `P${legIndex + 1}→P${index + 2}`;
  const head = origin ? `${origin} 在 ${span} 中间插入` : `已在 ${span} 中间插入`;
  const facing = heading === null ? "" : `，到点朝向 ${heading.toFixed(1)}°（设备当前朝向）`;
  ElMessage.success(
    kept
      ? `${head} P${index + 1}${facing}：原航段 ${kept} 项任务留在前半段（P${legIndex + 1}→P${index + 1}），后半段为空 —— 右侧「航段任务」可一键复制`
      : `${head} P${index + 1}${facing}（途经点，停留 0 s）`
  );
}

/** 工具栏「中间插点」：在选中航段的**正中**插一个途经点（窄路线缩得很小时只能靠它） */
function insertPointAtSelectedLegCenter() {
  const route = draft.value;
  if (!route) return;
  if (selType.value !== "leg") {
    ElMessage.warning("请先在画布上点选一条航段");
    return;
  }
  if (isReturnLeg.value) {
    ElMessage.warning("返程段由本体自动规划，不能中间插点；请选前一段");
    return;
  }
  const legIndex = selIdx.value;
  const a = route.data.points[legIndex];
  const b = route.data.points[legIndex + 1];
  if (!a || !b) {
    ElMessage.error("航段不完整，无法插入航点");
    return;
  }
  // 直接取地图米的中点：不经过画布像素，缩放 / 平移都不影响落点
  insertPointAt(legIndex, round3((a.x + b.x) / 2), round3((a.y + b.y) / 2));
}

/**
 * 把**上一段**的段任务整份复制到当前段。
 *
 * 用途：段的动作跟着「起点航点」走，中间插一个途经点后原任务留在前半段，后半段是空的
 * （见 [`insertPointAt`]）。要让它覆盖整条原路线，就在这里补一次。
 * **深拷贝**：直接引用会让「改一段等于改两段」。
 */
function copyPreviousLegActions() {
  const route = draft.value;
  if (!route || selType.value !== "leg" || isReturnLeg.value) return;
  const legIndex = selIdx.value;
  const previous = route.data.legs[legIndex - 1];
  const current = route.data.legs[legIndex];
  if (!previous || !current) return;
  if (!previous.actions.length) {
    ElMessage.info("上一段没有段任务可复制");
    return;
  }
  snapshot();
  current.actions = JSON.parse(JSON.stringify(previous.actions)) as typeof current.actions;
  autoSave("复制上一段航段任务");
  ElMessage.success(`已把上一段的 ${current.actions.length} 项任务复制到本段`);
}

/**
 * 把**上一个航点**的航点动作整份复制到当前航点。
 *
 * 用途：相邻航点要做同一套作业（AI 识别 / 可见光拍照 / 语音播报 / 补光 / 红外测温）时
 * 不用一个个重配。复制的是**航点动作**，不含「从这里出发那一段」的段任务——
 * 段任务要复制请用航段面板的「复制上一段任务」（两套动作表，别混）。
 * **深拷贝**：直接引用会让「改一个点等于改两个点」（与段任务复制同一口径）。
 */
function copyPreviousPointActions() {
  const route = draft.value;
  if (!route || selType.value !== "point") return;
  const pointIndex = selIdx.value;
  const previous = route.data.points[pointIndex - 1];
  const current = route.data.points[pointIndex];
  if (!previous || !current) return;
  if (!previous.actions.length) {
    ElMessage.info("上一个航点没有航点动作可复制");
    return;
  }
  snapshot();
  current.actions = JSON.parse(JSON.stringify(previous.actions)) as typeof current.actions;
  autoSave("复制上一航点动作");
  ElMessage.success(`已把 P${pointIndex} 的 ${current.actions.length} 项航点动作复制到 P${pointIndex + 1}`);
}

// 切回「选择」模式时把落点提示清掉，否则残影会留在画布上
watch(mode, () => {
  insertPreview.value = null;
});

function onPointDown(event: PointerEvent, index: number) {
  if (!draft.value) return;
  if (pinch.pinching) {
    // 第二根手指落在航点上：这时已经在做双指缩放了，不要再起一轮拖航点
    event.preventDefault();
    event.stopPropagation();
    return;
  }
  event.stopPropagation();
  event.preventDefault();
  snapshot();
  // 抓最近的那个点（见 nearestPointIndex）：窄路线上按 DOM 顺序抓永远抓错
  dragIndex.value = nearestPointIndex(event) ?? index;
  justDragged.value = false;
  // 开始拖航点就别再显示「插点」落点提示
  insertPreview.value = null;
  (event.currentTarget as Element).setPointerCapture?.(event.pointerId);
}

/** 放大到某个航点（双击航点 / 「定位」按钮）：窄路线上这是唯一能看清间距的办法 */
function focusPoint(index: number) {
  const point = canvasPoints.value[index];
  if (!point) return;
  const view = Math.max(2.5, Math.min(ZOOM_MAX, zoom.value));
  applyView(view, CANVAS_WIDTH / 2 - point.cx * view, CANVAS_HEIGHT / 2 - point.cy * view);
}

function focusSelected() {
  if (selType.value === "point") focusPoint(selIdx.value);
}

function onCanvasMove(event: PointerEvent) {
  if (pinch.pinching) return;
  if (panning.value) {
    const view = viewBoxCoords(event);
    const dx = view.x - panOrigin.x;
    const dy = view.y - panOrigin.y;
    if (Math.abs(dx) > 2 || Math.abs(dy) > 2) panOrigin.moved = true;
    applyView(zoom.value, panOrigin.panX + dx, panOrigin.panY + dy);
    return;
  }
  if (dragIndex.value === null) {
    // 添加模式：光标贴着航段时提示「点这里会插在这」（与点击同一份屏幕像素判定）；
    // 悬停在已有航点上时不提示 —— 那一下点的是「选中」不是「插入」
    insertPreview.value =
      mode.value === "add" && hoverIdx.value === null ? legAt(svgCoords(event)) : null;
    return;
  }
  if (!draft.value) return;
  const position = snapPoint(svgCoords(event));
  const point = draft.value.data.points[dragIndex.value];
  if (!point) return;
  // 拖拽也走「画布像素 → 地图米」，避免把像素写回米制字段
  const target = canvasToMap(mapFrame.value, position.x, position.y);
  point.x = round3(target.x);
  point.y = round3(target.y);
  justDragged.value = true;
}

function onCanvasUp(event?: PointerEvent) {
  if (pinch.pinching) return;
  if (panning.value) {
    panning.value = false;
    // 只有左键平移会跟着一个 click；中键平移不会，不能把标记留下吞下一次点选
    swallowClick = panOrigin.moved && panOrigin.button === 0;
    if (event && event.pointerId !== undefined) {
      const element = event.currentTarget as Element | null;
      if (element?.hasPointerCapture?.(event.pointerId)) {
        element.releasePointerCapture?.(event.pointerId);
      }
    }
    return;
  }
  if (dragIndex.value === null) return;
  const index = dragIndex.value;
  dragIndex.value = null;
  if (!justDragged.value) {
    history.value.pop();
    selectPoint(index, true);
  } else {
    justDragged.value = false;
  }
}

/**
 * 手机上从画布选中航点 / 航段后，把属性面板滚进视野（窄屏面板排在地图 / 时间线下面）。
 *
 * 不滚的话点完航点看起来「没反应」——属性在下面两屏外，还得自己往下翻。
 * 如果操作员之前把属性面板收起了，顺手展开；只影响窄屏，桌面端不滚动页面。
 */
function revealPropsOnMobile() {
  if (!window.matchMedia("(max-width: 900px)").matches) return;
  if (propCollapsed.value) {
    propCollapsed.value = false;
    writeLayoutFlag(PROP_STORE, false);
  }
  void nextTick(() => {
    const panel = document.querySelector<HTMLElement>(".rt-col-prop");
    if (!panel) return;
    const top = panel.getBoundingClientRect().top + window.scrollY - 64;
    window.scrollTo({ top: Math.max(0, top), behavior: "smooth" });
  });
}

/** 属性面板上的「地图」按钮（仅窄屏显示）：滚回编辑器画布，方便继续点选 / 拖航点 */
function scrollToMapOnMobile() {
  const canvas = document.querySelector<HTMLElement>(".rt-col-main");
  if (!canvas) return;
  const top = canvas.getBoundingClientRect().top + window.scrollY - 64;
  window.scrollTo({ top: Math.max(0, top), behavior: "smooth" });
}

function selectPoint(index: number, revealProps = false) {
  selType.value = "point";
  selIdx.value = index;
  activeTab.value = "point";
  if (revealProps) revealPropsOnMobile();
}

/**
 * 方向键微调选中航点（0.05 m，Shift 0.5 m）。
 *
 * 窄路线（相邻两点几十厘米）在画布上就几个像素，鼠标拖根本落不准，
 * 键盘微调 + 放大定位才是能落地的操作；拖动整条路线前先微调到位。
 * 连续按只记一次撤销快照（800 ms 静默后重新开一段）。
 */
let nudgeTimer = 0;
let nudging = false;

function onNudgeKey(event: KeyboardEvent) {
  if (!draft.value || selType.value !== "point") return;
  if (routeDialog.value || baseDialog.value || baselineDialog.value || actionDialog.value) return;
  const target = event.target as HTMLElement | null;
  const tag = target?.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target?.isContentEditable) return;
  // 带修饰键的是浏览器 / 系统快捷键（Ctrl+↑ 之类），不抢
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  const deltas: Record<string, [number, number]> = {
    ArrowLeft: [-1, 0],
    ArrowRight: [1, 0],
    ArrowUp: [0, 1],
    ArrowDown: [0, -1]
  };
  const delta = deltas[event.key];
  if (!delta) return;
  const point = draft.value.data.points[selIdx.value];
  if (!point) return;
  event.preventDefault();
  if (!nudging) {
    snapshot();
    nudging = true;
  }
  window.clearTimeout(nudgeTimer);
  nudgeTimer = window.setTimeout(() => {
    nudging = false;
  }, 800);
  const step = NUDGE_METERS * (event.shiftKey ? 10 : 1);
  // 画布 y 向下、地图 y 向上：ArrowUp 是地图 +y
  point.x = round3(point.x + delta[0] * step);
  point.y = round3(point.y + delta[1] * step);
}

function selectLeg(index: number) {
  selType.value = "leg";
  selIdx.value = index;
  activeTab.value = "leg";
  revealPropsOnMobile();
}

/**
 * 相邻航段切换（面板「上一段 / 下一段」、`[` `]` 快捷键）。
 * 从航点进段：往下选 = 该点出发的下一段（`P_i → P_{i+1}`），往上选 = 上一段；
 * 段内切换就是 index ± 1，到边界不动（不循环绕回去）。
 */
function selectAdjacentLeg(delta: number) {
  if (!draft.value) return;
  const total = legSlotCount.value;
  if (!total) return;
  const base =
    selType.value === "leg" ? selIdx.value : delta > 0 ? selIdx.value - 1 : selIdx.value;
  const next = Math.max(0, Math.min(total - 1, base + delta));
  selectLeg(next);
}

/** 执行时序里点「↓ 段 N：N 项行进任务」直接选中这一段（批选态下不抢勾选） */
function onTimelineLegClick(index: number) {
  if (batchMode.value) return;
  selectLeg(index);
}

/** `[` / `]` 切换航段：只在选择模式下、没有弹窗 / 输入框聚焦时生效 */
const LEG_NAV_KEYS: Record<string, number> = { "[": -1, "]": 1 };

function onLegNavKey(event: KeyboardEvent) {
  if (!draft.value || mode.value !== "select" || batchMode.value) return;
  if (routeDialog.value || baseDialog.value || baselineDialog.value || actionDialog.value) return;
  if (batchDialog.value || skipDialog.value) return;
  const target = event.target as HTMLElement | null;
  const tag = target?.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target?.isContentEditable) return;
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  const delta = LEG_NAV_KEYS[event.key];
  if (!delta) return;
  event.preventDefault();
  selectAdjacentLeg(delta);
}

/** 双指手势刚结束时浏览器可能补一条 click：吞掉它，不误选航点 / 航段 */
function onPointClick(event: MouseEvent, index: number) {
  if (tapSuppressed()) return;
  const target = nearestPointIndex(event) ?? index;
  if (batchMode.value) {
    toggleBatchPoint(target, event);
    return;
  }
  selectPoint(target, true);
}

function onLegClick(index: number) {
  if (tapSuppressed()) return;
  selectLeg(index);
}

function setTab(tab: "point" | "leg") {
  activeTab.value = tab;
  selType.value = tab;
  selIdx.value = 0;
}

function deletePoint() {
  if (!draft.value) return;
  if (selType.value !== "point") {
    ElMessage.warning("请先点选一个航点");
    return;
  }
  if (draft.value.data.points.length <= 2) {
    ElMessage.error("至少需保留 2 个航点");
    return;
  }
  snapshot();
  const index = selIdx.value;
  draft.value.data.points.splice(index, 1);
  if (draft.value.data.legs.length) {
    const legIndex = Math.max(0, Math.min(index, draft.value.data.legs.length - 1));
    draft.value.data.legs.splice(legIndex, 1);
  }
  const maxLegs = Math.max(0, draft.value.data.points.length - 1);
  if (draft.value.data.legs.length > maxLegs) {
    draft.value.data.legs.length = maxLegs;
  }
  selIdx.value = Math.max(0, index - 1);
  selType.value = "point";
  activeTab.value = "point";
  ElMessage.success("航点及关联航段已删除");
}

function round3(value: number) {
  return Math.round(value * 1000) / 1000;
}

/* ---------------- 实时打点 ----------------
 * 现场摆点 / 遥控走位时，直接在编辑器里拿机器狗当前上报的坐标（`devices.position`，
 * 心跳里的 1401 位姿，格式 `"x, y"`，单位地图米、与航点同一坐标系）和当前朝向
 * （`devices.heading`，度，地图系 0° = +X、逆时针为正）打一个航点：位置按原规则
 * 落在航线上 / 追加，朝向写成新航点的「到点朝向」（`headingMode = manual`）；
 * 设备没上报朝向（老客户端 / 还没收到可信位姿）时退回默认的自动朝向。几条门禁：
 * - 路线必须有真实地图基线（示意坐标和历史坐标对不上设备的米制坐标）；
 * - 设备必须在线、本体链路在线、定位就绪（100）且位置在当前地图范围内；
 * - 设备已上报当前载图时必须与路线地图一致：载着别的图时位姿不在同一坐标系，
 *   照着打点会整体偏移（载图未知 = 老客户端，不拦）。
 * 多个可用设备时优先同区域、再取心跳最新的那台，并在提示里写明用的哪台。 */
/** 实时打点：贴着最后一个航点这么近（地图米）= 接着录路线，仍追加到末尾 */
const LIVE_TAIL_APPEND_M = 0.5;
/** 实时打点：离最近航段超过这个距离（地图米）不算「在航线上」，仍追加到末尾 */
const LIVE_LEG_NEAR_M = 5;
const livePicking = ref(false);

function liveBlockReason(device: Device, mapIds: Set<string>): string | null {
  if (device.status === "离线") return "设备离线";
  if (device.status === "故障") return "设备故障";
  if (!device.bodyOnline && device.runMode !== "sim") return "本体链路离线";
  if (!isLocReady(device.locStatus)) {
    return `定位未就绪（${locStatusMeta(device.locStatus).label}）`;
  }
  const fix = parseMapPosition(device.position);
  if (!fix) return "还没有上报位置";
  if (mapIds.size && device.activeMapId && !mapIds.has(device.activeMapId)) {
    return `当前载入地图（${device.activeMapId}）与路线地图不一致`;
  }
  if (!frameContains(mapFrame.value, fix.x, fix.y)) {
    return `位置不在当前路线地图范围内（${fix.x.toFixed(2)}, ${fix.y.toFixed(2)}）`;
  }
  return null;
}

async function addLiveWaypoint() {
  const route = draft.value;
  if (!route || livePicking.value) return;
  if (mapFrame.value.schematic || route.data.coordFrame !== "map") {
    ElMessage.warning("当前路线还没有绑定真实地图基线，无法按设备实时位置打点");
    return;
  }
  const parkId = route.parkId;
  if (!parkId) {
    ElMessage.warning("路线未归属园区，找不到对应的机器狗");
    return;
  }
  livePicking.value = true;
  try {
    const parkDevices = (
      await deviceApi.list({ parkId }, { silent: true })
    ).filter(device => device.parkId === parkId);
    if (!parkDevices.length) {
      ElMessage.warning("该园区还没有绑定设备，无法实时打点");
      return;
    }
    const mapIds = new Set(
      [route.mapVersionId, draftMap.value?.sourceId].filter(
        (id): id is string => Boolean(id)
      )
    );
    const usable = parkDevices.flatMap(device => {
      if (liveBlockReason(device, mapIds)) return [];
      const fix = parseMapPosition(device.position);
      return fix ? [{ device, fix }] : [];
    });
    if (!usable.length) {
      const blocked = parkDevices.map(device => ({
        device,
        reason: liveBlockReason(device, mapIds)
      }));
      const pick =
        blocked.find(entry => entry.device.status !== "离线" && entry.reason) ?? blocked[0];
      ElMessage.warning(
        pick?.reason
          ? `无法实时打点：设备 ${pick.device.deviceId} ${pick.reason}`
          : "无法实时打点：园区设备都没有上报位置"
      );
      return;
    }
    // 明确载着路线地图的设备优先；载图未知（老客户端）的次之
    const explicitMap = usable.filter(
      ({ device }) => device.activeMapId && mapIds.has(device.activeMapId)
    );
    const pool = explicitMap.length ? explicitMap : usable;
    const stampOf = (value?: string | null) => {
      if (!value) return 0;
      const parsed = Date.parse(value.replace(" ", "T"));
      return Number.isFinite(parsed) ? parsed : 0;
    };
    pool.sort((a, b) => {
      const zoneDiff =
        Number(b.device.zoneId === route.zoneId) - Number(a.device.zoneId === route.zoneId);
      if (zoneDiff) return zoneDiff;
      return (
        stampOf(b.device.lastHeartbeat ?? b.device.updatedAt) -
        stampOf(a.device.lastHeartbeat ?? a.device.updatedAt)
      );
    });
    const { device, fix } = pool[0];
    // 等接口期间可能已经切了路线 / 离开页面：只写回发起时那条草稿
    if (draft.value !== route) return;
    const x = round3(fix.x);
    const y = round3(fix.y);
    // 设备当前朝向（度）：缺失 / 非有限 = 老客户端或还没收到可信位姿 → 新点保持自动朝向
    const heading =
      typeof device.heading === "number" && Number.isFinite(device.heading)
        ? normalizeHeadingDegrees(device.heading)
        : null;
    const data = route.data;
    const tail = data.points[data.points.length - 1];
    const tailDistance = tail ? Math.hypot(x - tail.x, y - tail.y) : Infinity;
    const nearTail = tailDistance <= LIVE_TAIL_APPEND_M;
    // 落点口径：贴在航线上（离某条段 ≤ LIVE_LEG_NEAR_M）就**插进离得最近的那条段**
    // （原段任务留在前半段、新点途经 dwell=0，与画布点航段一致）；贴着路线末尾
    // （≤ LIVE_TAIL_APPEND_M，边开边录下一点）或离航线太远时仍按原行为追加到末尾。
    // 闭环返航段由本体按 endTaskMode 规划，不参与插点。
    let nearestLeg: { index: number; distance: number } | null = null;
    for (let index = 0; index < data.legs.length; index += 1) {
      const hit = projectMapPoint(data.points[index], data.points[index + 1], x, y);
      if (hit && (!nearestLeg || hit.distance < nearestLeg.distance)) {
        nearestLeg = { index, distance: hit.distance };
      }
    }
    if (nearestLeg && nearestLeg.distance > LIVE_LEG_NEAR_M) nearestLeg = null;
    if (data.loop === "闭环" && data.returnLeg && data.points.length > 2) {
      const back = projectMapPoint(tail, data.points[0], x, y);
      if (
        back &&
        back.distance <= LIVE_LEG_NEAR_M &&
        back.distance + 0.05 < (nearestLeg?.distance ?? Infinity)
      ) {
        ElMessage.warning(
          "设备当前位置在闭环返航段上：返程段由本体自动规划，不能中间插点；请在前一段插入"
        );
        return;
      }
    }
    const origin = `已按设备 ${device.deviceId} 实时位置 (${fix.x.toFixed(2)}, ${fix.y.toFixed(2)})`;
    const appendAtTail = () => {
      snapshot();
      const pointIndex = route.data.points.length + 1;
      const point = newPoint(pointIndex, x, y);
      if (heading !== null) {
        point.headingMode = "manual";
        point.heading = heading;
      }
      route.data.points.push(point);
      if (route.data.points.length > 1) {
        route.data.legs.push(newLeg(route.defaultSpeed));
      }
      selType.value = "point";
      activeTab.value = "point";
      selIdx.value = route.data.points.length - 1;
      insertPreview.value = null;
      const facing =
        heading === null
          ? "（设备未上报朝向，按自动朝向）"
          : `，到点朝向 ${heading.toFixed(1)}°（设备当前朝向）`;
      ElMessage.success(`${origin} 添加航点 P${pointIndex}${facing}`);
    };
    // 既贴在航段中间、又贴着最后一个航点（典型：闭环路线首尾都在起点附近，
    // 点位落在起始航段上）：几何上分不清是插进这条段还是接在末尾，问一下操作员。
    if (nearestLeg && nearTail) {
      const span = `P${nearestLeg.index + 1}→P${nearestLeg.index + 2}`;
      let insertIntoLeg = true;
      try {
        await ElMessageBox.confirm(
          `设备位置落在航段 ${span} 中间（距该段 ${nearestLeg.distance.toFixed(2)} m），` +
            `同时距最后一个航点 P${data.points.length} 只有 ${tailDistance.toFixed(2)} m。` +
            `插进这条航段，还是追加到路线末尾？`,
          "实时打点：落点确认",
          {
            confirmButtonText: `插进 ${span}`,
            cancelButtonText: "追加到末尾",
            distinguishCancelAndClose: true,
            type: "warning"
          }
        );
      } catch (action) {
        if (action === "cancel") insertIntoLeg = false;
        else return; // 关闭 / ESC：不落点
      }
      // 确认框期间可能已经切了路线 / 离开页面
      if (draft.value !== route) return;
      if (insertIntoLeg) insertPointAt(nearestLeg.index, x, y, origin, heading);
      else appendAtTail();
      return;
    }
    if (nearestLeg) {
      insertPointAt(nearestLeg.index, x, y, origin, heading);
      return;
    }
    appendAtTail();
  } catch (error) {
    console.warn("实时打点失败", error);
    ElMessage.error("获取设备实时位置失败，请稍后重试");
  } finally {
    livePicking.value = false;
  }
}

/** 选中航点的朝向口径（缺省 = 手动，历史路线行为不变） */
function headingModeOf(point: RoutePoint | null): "auto" | "manual" {
  return point && isAutoHeading(point) ? "auto" : "manual";
}

/**
 * 切换选中航点的朝向口径。
 *
 * 切到「自动」时 `heading` 先不动（保存 / 下发前才写）；切回「手动」时**把当前
 * 生效角度抄进输入框**，否则会从一个看不出含义的旧值（历史数据里的 0）开始改。
 */
function setHeadingMode(value: "auto" | "manual") {
  const point = selectedPoint.value;
  if (!point || !draft.value) return;
  snapshot();
  if (value === "auto") {
    point.headingMode = "auto";
  } else {
    point.heading = headingOf(draft.value.data, selIdx.value);
    point.headingMode = "manual";
  }
}

/**
 * 全部航点改为自动朝向（把已有路线从「绝对角度」一次性切过来）。
 *
 * 整条路线的批量操作，**入口在画布工具栏**（与「顺序优化」同一类），不进单个航点的
 * 属性面板——以前挂在选中航点的面板里，看着像「只改这个点」。
 * 单个航点的口径仍是属性面板的「到点朝向」下拉。
 */
async function makeAllHeadingsAuto() {
  if (!draft.value) return;
  try {
    await ElMessageBox.confirm(
      "所有航点的到点朝向都会改成「朝向下一个航点」自动计算，手动填写的角度将被覆盖（可撤销）。继续？",
      "全部改为自动朝向",
      { type: "warning", confirmButtonText: "全部改为自动", cancelButtonText: "取消" }
    );
  } catch {
    return;
  }
  snapshot();
  draft.value.data.points.forEach(point => {
    point.headingMode = "auto";
  });
  resolveAutoHeadings(draft.value.data);
  ElMessage.success("已按航线走向重算全部航点朝向");
}

/** 选中航点的异常策略（缺省 / 认不出来 = 终止任务，历史行为不变） */
const selectedFailPolicy = computed(() => parseFailPolicy(selectedPoint.value?.onFail));

/** 异常策略说明（悬停在标签旁小图标上显示） */
const failPolicyTitle = computed(() => {
  const base = failPolicyHint(selectedPoint.value?.onFail);
  return selectedFailPolicy.value.mode !== "abort"
    ? `${base} 任务时间线会记下「自动重试 / 已跳过」，可在任务详情「取消」中止。`
    : base;
});

/**
 * 切换选中航点的异常策略。
 *
 * 直接写回 `onFail` 短句（`跳过继续` / `重试 N 次` / `终止任务`）——深度监听草稿会
 * 自动落库，和坐标 / 停留时长一样不需要再点保存。从「重试」切走时记住次数，
 * 切回来还是上次那个 N。
 */
function setFailMode(mode: FailMode) {
  const point = selectedPoint.value;
  if (!point) return;
  const current = selectedFailPolicy.value;
  const retries = current.mode === "retry" ? current.retries : 2;
  snapshot();
  point.onFail = formatFailPolicy(mode, retries);
}

/** 重试次数（仅 `retry`）：夹回 1~FAIL_MAX_RETRIES，不合法时退回 2 次 */
function setFailRetries(value: unknown) {
  const point = selectedPoint.value;
  if (!point) return;
  const number = Math.round(Number(value));
  snapshot();
  point.onFail = formatFailPolicy("retry", Number.isFinite(number) && number > 0 ? number : 2);
}

function legDistance(index: number) {
  const data = draft.value?.data;
  if (!data) return 0;
  const a = data.points[index];
  const b = data.points[index + 1] ?? (data.loop === "闭环" ? data.points[0] : null);
  if (!a || !b) return 0;
  // 航点已是米制：直接求平面距离
  return Math.round(Math.hypot(b.x - a.x, b.y - a.y));
}

function timelineSteps() {
  if (!draft.value) return [];
  const data = draft.value.data;
  return data.points.map((point, index) => ({
    point,
    index,
    // 自动朝向在拖点 / 改下一点后会变，执行时序要显示**实际生效**的角度
    heading: headingOf(data, index),
    auto: isAutoHeading(point),
    // 异常策略在时序里也标一下：现场对着一份路线讨论「这个点报错会怎样」时最直接
    fail: failPolicyLabel(point.onFail),
    skip: Boolean(point.skip),
    legActions: data.legs[index]?.actions.length ?? 0,
    isLast: index === data.points.length - 1
  }));
}

/* ---------------- 批量设置 AI 识别 ----------------
 * 入口在执行时序：多选航点（支持 Shift 连选 / 全选 / 清空），弹窗里用同一份 AI 配置表单
 * 批量新增 / 修改 / 替换 / 删除。只改 `draft.data`（一次 snapshot + 一次 autoSave），
 * 不改后端下发协议；航点 / 航段都支持多个 AI 识别动作。
 */
const batchMode = ref(false);
const batchSelected = ref<number[]>([]);
const batchAnchor = ref<number | null>(null);
const batchDialog = ref(false);
const batchKind = ref<"point" | "leg">("point");
const batchOp = ref<"addMissing" | "append" | "update" | "replaceAll" | "delete">("update");
const batchMatchMode = ref<"all" | "scene">("all");
const batchMatchScene = ref("");
const batchIncludeReturn = ref(false);
const batchAiForm = reactive(createAiActionFormState());
const batchPatchGroups = reactive<AiPatchGroups>({
  scene: true,
  labels: true,
  conf: true,
  cameras: true,
  task: true,
  notify: true,
  legInterval: true,
  legNear: true,
  legBoxRatio: true
});
const batchPrefill = ref<{ kind: "point" | "leg"; action: RoutePointAction } | null>(null);
const skipDialog = ref(false);
const batchSkipMode = ref<"skip" | "unskip">("skip");

const BATCH_PATCH_GROUP_OPTIONS: {
  key: keyof AiPatchGroups;
  label: string;
  hint: string;
}[] = [
  {
    key: "scene",
    label: "模型场景（含引擎 / 云模型）",
    hint: "模型包与推理引擎、云端模型名；同时会按新场景重算执行参数"
  },
  {
    key: "labels",
    label: "识别类别与标签说明",
    hint: "勾选的类别（labels）与云端自定义标签说明；保留未勾选的原值"
  },
  {
    key: "conf",
    label: "置信度阈值",
    hint: "对应的告警阈值文案（置信度 ≥ 0.xx）"
  },
  {
    key: "cameras",
    label: "识别相机",
    hint: "aiCameras（最多 5 路）；不勾选相机 = 沿用各点原来的相机配置"
  },
  {
    key: "task",
    label: "检测类型与告警条件",
    hint: "检测是否存在 / 数量是否正确、检查数量、告警条件（含老字段别名）"
  },
  {
    key: "notify",
    label: "未触发告警也通知",
    hint: "notifyWhenOk（只推企业微信，不落告警、不建工单）"
  },
  {
    key: "legInterval",
    label: "航段采集间隔",
    hint: "仅航段动作：同一类别近距离目标的采集 / 上报间隔（秒）"
  },
  {
    key: "legNear",
    label: "航段近距离判定",
    hint: "仅航段动作：近距离判定方位（上方 / 下方 / 左方 / 右方）与范围（占画面该轴比例，默认 1/3）"
  },
  {
    key: "legBoxRatio",
    label: "航段目标占比过滤",
    hint: "仅航段动作：开关 + 最小 / 最大占比（画框面积占整帧面积百分比，默认 2% ~ 100%）"
  }
];

const batchPatchGroupOptions = computed(() =>
  BATCH_PATCH_GROUP_OPTIONS.filter(
    item =>
      (item.key !== "legInterval" && item.key !== "legNear" && item.key !== "legBoxRatio") ||
      batchKind.value === "leg"
  )
);

const batchSelectedSet = computed(() => new Set(batchSelected.value));
function isBatchSelected(index: number) {
  return batchSelectedSet.value.has(index);
}

function enterBatchMode() {
  const points = draft.value?.data.points ?? [];
  if (!points.length) {
    ElMessage.info("还没有航点，先添加航点再批量设置");
    return;
  }
  batchMode.value = true;
  // 批量入口在执行时序里（勾选 / 全选 / 批量设置 AI）：收起态下必须自动展开，否则操作员找不到勾选框
  if (!timelineOpen.value) toggleTimeline();
  const start =
    selType.value === "point" && selIdx.value < points.length ? selIdx.value : 0;
  batchSelected.value = [start];
  batchAnchor.value = start;
}

function exitBatchMode() {
  batchMode.value = false;
  batchSelected.value = [];
  batchAnchor.value = null;
}

function toggleBatchPoint(index: number, event?: MouseEvent) {
  const points = draft.value?.data.points ?? [];
  if (index < 0 || index >= points.length) return;
  if (event?.shiftKey && batchAnchor.value !== null) {
    const from = Math.min(batchAnchor.value, index);
    const to = Math.max(batchAnchor.value, index);
    const set = new Set(batchSelected.value);
    for (let i = from; i <= to; i += 1) set.add(i);
    batchSelected.value = [...set].sort((a, b) => a - b);
    return;
  }
  const set = new Set(batchSelected.value);
  if (set.has(index)) set.delete(index);
  else set.add(index);
  batchSelected.value = [...set].sort((a, b) => a - b);
  batchAnchor.value = index;
}

function setBatchPointSelected(index: number, checked: boolean) {
  const points = draft.value?.data.points ?? [];
  if (index < 0 || index >= points.length) return;
  const set = new Set(batchSelected.value);
  if (checked) set.add(index);
  else set.delete(index);
  batchSelected.value = [...set].sort((a, b) => a - b);
  batchAnchor.value = index;
}

function selectAllBatch() {
  batchSelected.value = (draft.value?.data.points ?? []).map((_, index) => index);
}

function clearBatchSelection() {
  batchSelected.value = [];
  batchAnchor.value = null;
}

function onTimelineStepClick(index: number, event: MouseEvent) {
  if (batchMode.value) toggleBatchPoint(index, event);
  else selectPoint(index);
}

interface BatchTarget {
  kind: "point" | "leg";
  index: number;
  label: string;
  actions: RoutePointAction[];
}

interface BatchTargetPlan {
  addAction: boolean;
  updateIndexes: number[];
  removeIndexes: number[];
  skip: boolean;
  conflict: boolean;
  duplicate: boolean;
}

function emptyBatchTargetPlan(): BatchTargetPlan {
  return {
    addAction: false,
    updateIndexes: [],
    removeIndexes: [],
    skip: false,
    conflict: false,
    duplicate: false
  };
}

function batchTargets(): BatchTarget[] {
  const data = draft.value?.data;
  if (!data) return [];
  const selected = [...batchSelected.value].sort((a, b) => a - b);
  if (batchKind.value === "point") {
    const out: BatchTarget[] = [];
    selected.forEach(index => {
      const point = data.points[index];
      if (!point) return;
      out.push({
        kind: "point",
        index,
        label: `P${index + 1}「${point.name || "未命名"}」`,
        actions: point.actions
      });
    });
    return out;
  }
  const out: BatchTarget[] = [];
  selected.forEach(index => {
    const leg = data.legs[index];
    if (!leg) return;
    const from = data.points[index]?.name || `P${index + 1}`;
    const to = data.points[index + 1]?.name || `P${index + 2}`;
    out.push({
      kind: "leg",
      index,
      label: `S${index + 1}（${from}→${to}）`,
      actions: leg.actions
    });
  });
  if (batchIncludeReturn.value && data.returnLeg) {
    const last = Math.max(0, data.points.length - 1);
    out.push({
      kind: "leg",
      index: data.legs.length,
      label: `返航段（P${last + 1}→P1）`,
      actions: data.returnLeg.actions
    });
  }
  return out;
}

/** 当前选中目标里已有的 AI 模型场景（用于「修改 / 删除」按场景匹配） */
const batchExistingScenes = computed(() => {
  const scenes = new Set<string>();
  batchTargets().forEach(target => {
    target.actions.forEach(action => {
      if (!isAiActionKind(action.type)) return;
      const scene = (action.scene ?? "").trim();
      if (scene) scenes.add(scene);
    });
  });
  return [...scenes].sort();
});

function batchSceneLabel(scene: string) {
  const task = aiCatalog.taskOf(scene);
  return task ? `${scene}（${task.name}）` : scene;
}

/** 单个目标（一个航点 / 一段航段）的批量计划：预览与实际应用共用同一份判定 */
function planBatchForActions(actions: RoutePointAction[]): BatchTargetPlan {
  const plan = emptyBatchTargetPlan();
  const aiIndexes: number[] = [];
  actions.forEach((action, index) => {
    if (isAiActionKind(action.type)) aiIndexes.push(index);
  });
  const matched =
    batchMatchMode.value === "scene"
      ? aiIndexes.filter(index => (actions[index].scene ?? "").trim() === batchMatchScene.value)
      : aiIndexes;
  const newScene = batchAiForm.scene.trim();
  switch (batchOp.value) {
    case "addMissing":
      if (aiIndexes.length === 0) plan.addAction = true;
      else plan.skip = true;
      return plan;
    case "append":
      if (newScene && aiIndexes.some(index => (actions[index].scene ?? "").trim() === newScene)) {
        plan.skip = true;
        plan.duplicate = true;
        return plan;
      }
      plan.addAction = true;
      return plan;
    case "update":
      if (!matched.length) {
        plan.skip = true;
        return plan;
      }
      // 同一个航点配了多个模型时，按「全部 AI 动作」同时改模型场景会改成重复模型
      if (
        batchPatchGroups.scene &&
        batchMatchMode.value === "all" &&
        matched.length > 1
      ) {
        plan.skip = true;
        plan.conflict = true;
        return plan;
      }
      plan.updateIndexes = matched;
      return plan;
    case "replaceAll":
      plan.addAction = true;
      plan.removeIndexes = aiIndexes;
      return plan;
    case "delete":
      if (!matched.length) {
        plan.skip = true;
        return plan;
      }
      plan.removeIndexes = matched;
      return plan;
  }
}

const batchPlan = computed(() => {
  const targets = batchTargets();
  let affected = 0;
  let add = 0;
  let update = 0;
  let remove = 0;
  let skip = 0;
  let conflicts = 0;
  let duplicateSkip = 0;
  targets.forEach(target => {
    const plan = planBatchForActions(target.actions);
    if (plan.addAction) add += 1;
    if (plan.updateIndexes.length) update += plan.updateIndexes.length;
    if (plan.removeIndexes.length) remove += plan.removeIndexes.length;
    if (plan.skip) skip += 1;
    if (plan.conflict) conflicts += 1;
    if (plan.duplicate) duplicateSkip += 1;
    if (plan.addAction || plan.updateIndexes.length || plan.removeIndexes.length) {
      affected += 1;
    }
  });
  return {
    targets: targets.length,
    affected,
    add,
    update,
    remove,
    skip,
    conflicts,
    duplicateSkip
  };
});

const batchPlanText = computed(() => {
  const plan = batchPlan.value;
  const unit = batchKind.value === "point" ? "个航点" : "个航段";
  if (!plan.targets) {
    return batchKind.value === "leg"
      ? "当前选择里没有可作用的航段（航段跟着起点航点：选中的航点后面要有下一段）"
      : "当前没有可作用的目标";
  }
  if (batchOp.value === "delete") {
    return `将删除 ${plan.remove} 个 AI 识别动作（影响 ${plan.affected} ${unit}${
      plan.skip ? `，跳过 ${plan.skip} 个` : ""
    }）`;
  }
  if (!plan.affected) {
    return `没有可应用的目标（会跳过 ${plan.skip} 个：无匹配项 / 已有 AI 动作）`;
  }
  return `将影响 ${plan.affected} ${unit}：新增 ${plan.add} 个、修改 ${plan.update} 个、删除 ${plan.remove} 个${
    plan.skip ? `，跳过 ${plan.skip} 个` : ""
  }`;
});

const batchPlanWarnings = computed(() => {
  const plan = batchPlan.value;
  const out: string[] = [];
  if (plan.conflicts) {
    out.push(
      `${plan.conflicts} 个目标含多个 AI 识别动作：按「全部 AI 动作」且勾选「模型场景」会把多个模型改成同一个，已跳过；请改为按「指定模型场景」匹配，或取消勾选「模型场景」只改其它字段`
    );
  }
  if (plan.duplicateSkip) {
    out.push(`${plan.duplicateSkip} 个目标已有同场景 AI 识别动作，追加时已跳过（避免同点重复模型）`);
  }
  return out;
});

const batchCatalogUnavailable = computed(
  () => !aiCatalog.loading.value && (!aiCatalog.tasks.value.length || !!aiCatalog.error.value)
);
const batchNeedsCatalog = computed(
  () => batchOp.value !== "delete" && (batchOp.value !== "update" || batchPatchGroups.scene)
);

const batchValidationError = computed<string | null>(() => {
  const op = batchOp.value;
  if (op === "update" || op === "delete") {
    if (batchMatchMode.value === "scene" && !batchMatchScene.value) {
      return "请选择要匹配的原模型场景";
    }
  }
  if (op === "delete") return null;
  const needsCatalog = op === "update" ? batchPatchGroups.scene : true;
  if (needsCatalog) {
    if (aiCatalog.loading.value && !aiCatalog.tasks.value.length) {
      return "正在读取平台 AI 模型库，请稍候…";
    }
    if (batchCatalogUnavailable.value) {
      return "平台 AI 模型库不可用，无法批量添加 / 更换模型场景；请先让设备上报目录，或在「修改」模式下取消勾选「模型场景」只改其它字段";
    }
    const scene = batchAiForm.scene.trim();
    if (!scene) return "请选择要设置的识别场景（模型包）";
    if (!aiCatalog.taskOf(scene)) {
      return `模型包「${scene}」不在平台 AI 模型库（可能已被删除或改名），请重新选择识别场景`;
    }
  }
  if (op === "update" && !Object.values(batchPatchGroups).some(Boolean)) {
    return "请至少勾选一个要修改的字段";
  }
  if (
    (op !== "update" || batchPatchGroups.task) &&
    batchAiForm.checkType === "count" &&
    !(Number(batchAiForm.expectCount) > 0)
  ) {
    return "「检测数量是否正确」必须填写检查目标数量（1~999）";
  }
  return null;
});

const batchParamPreview = computed(
  () =>
    composeAiParamValuesFor(
      batchAiForm.scene,
      batchAiForm.labels,
      batchAiForm.aiEngine
    ) ?? ""
);

function resetBatchPatchGroups() {
  Object.assign(batchPatchGroups, {
    scene: true,
    labels: true,
    conf: true,
    cameras: true,
    task: true,
    notify: true,
    legInterval: true,
    legNear: true,
    legBoxRatio: true
  });
}

/** 批量目标里第一条已配好的 AI 动作：用来回填批量表单，避免「只改相机 / 类别」时
 * 用默认的 `checkType: exist` 把原有的检测类型 / 检查数量 / 告警条件静默覆盖
 * （2026-12-29 现场：航段动作配过计数，批量修改后被存成 exist）。 */
function firstAiActionOfTargets(targets: BatchTarget[]): RoutePointAction | null {
  for (const target of targets) {
    const action = target.actions.find(item => isAiActionKind(item.type));
    if (action) return action;
  }
  return null;
}

/** 按当前批量目标回填批量表单（找不到已有动作时回默认值） */
function prefillBatchFormFromTargets() {
  Object.assign(batchAiForm, aiActionFormFromExisting(firstAiActionOfTargets(batchTargets())));
  if (batchAiForm.aiEngine !== "local") {
    batchAiForm.aiLabelNotes =
      fillLabelNoteDefaults(batchAiForm.labels, batchAiForm.aiLabelNotes) ??
      batchAiForm.aiLabelNotes;
  }
}

/** 批量弹窗里切换「航点动作 / 航段任务」：目标表换了，表单要按新目标重新回填，
 * 否则拿航点动作的配置（通常是 exist）去改航段动作会把航段的计数覆盖掉。 */
function onBatchKindChange(event: Event) {
  const next = (event.target as HTMLSelectElement | null)?.value === "leg" ? "leg" : "point";
  if (next === batchKind.value) return;
  batchKind.value = next;
  if (batchMatchMode.value === "scene") {
    batchMatchScene.value = batchExistingScenes.value[0] ?? "";
  }
  if (batchDialog.value) prefillBatchFormFromTargets();
}

function openBatchDialog(prefill?: RoutePointAction | null) {
  if (!draft.value) return;
  if (!batchSelected.value.length) {
    ElMessage.warning("请先在执行时序勾选目标航点");
    return;
  }
  const pending = batchPrefill.value;
  batchPrefill.value = null;
  // 先定「作用对象」再取目标：航段目标按起点航点下标映射到 legs[i]
  batchKind.value = pending?.kind ?? "point";
  const picked = prefill ?? pending?.action ?? firstAiActionOfTargets(batchTargets());
  // 打开弹窗时顺手刷新一次共享标签记忆（别让别的操作员刚写的说明看不到）
  void ensureAiLabelMemory(true);
  Object.assign(batchAiForm, aiActionFormFromExisting(picked));
  if (batchAiForm.aiEngine !== "local") {
    batchAiForm.aiLabelNotes =
      fillLabelNoteDefaults(batchAiForm.labels, batchAiForm.aiLabelNotes) ??
      batchAiForm.aiLabelNotes;
  }
  resetBatchPatchGroups();
  batchIncludeReturn.value = false;
  batchMatchMode.value = "all";
  batchMatchScene.value = "";
  const hasAi = batchTargets().some(target =>
    target.actions.some(action => isAiActionKind(action.type))
  );
  batchOp.value = hasAi ? "update" : "addMissing";
  batchDialog.value = true;
  void aiCatalog.load();
}

function openBatchFromAction(kind: "point" | "leg", action: RoutePointAction) {
  if (!draft.value) return;
  if (!batchMode.value) enterBatchMode();
  batchPrefill.value = {
    kind,
    action: JSON.parse(JSON.stringify(action)) as RoutePointAction
  };
  ElMessage.info(
    "已带入这套 AI 识别配置：继续在执行时序勾选目标航点，再点「批量设置 AI」应用"
  );
}

const batchSkipPlan = computed(() => {
  const points = (draft.value?.data.points ?? []).filter((_, index) =>
    batchSelectedSet.value.has(index)
  );
  const willChange = points.filter(point =>
    batchSkipMode.value === "skip" ? !point.skip : Boolean(point.skip)
  );
  return {
    total: points.length,
    willChange: willChange.length,
    already: points.length - willChange.length
  };
});

const batchSkipText = computed(() => {
  const plan = batchSkipPlan.value;
  if (!plan.total) return "请先在执行时序勾选航点";
  if (!plan.willChange) return `已选 ${plan.total} 个航点都已是目标状态，无需改动`;
  const action = batchSkipMode.value === "skip" ? "设为跳过（不下发）" : "取消跳过（恢复下发）";
  return `将把 ${plan.willChange} 个航点${action}，${plan.already} 个保持不动`;
});

function openSkipDialog() {
  if (!draft.value) return;
  const points = draft.value.data.points.filter((_, index) =>
    batchSelectedSet.value.has(index)
  );
  if (!points.length) {
    ElMessage.warning("请先在执行时序勾选目标航点");
    return;
  }
  // 默认值：全已跳过时给「取消跳过」，否则给「设为跳过」
  batchSkipMode.value = points.every(point => point.skip) ? "unskip" : "skip";
  skipDialog.value = true;
}

function applyBatchSkip() {
  const points = (draft.value?.data.points ?? []).filter((_, index) =>
    batchSelectedSet.value.has(index)
  );
  const willChange = points.filter(point =>
    batchSkipMode.value === "skip" ? !point.skip : Boolean(point.skip)
  );
  if (!willChange.length) {
    skipDialog.value = false;
    return;
  }
  snapshot();
  withoutAutoSave(() => {
    willChange.forEach(point => {
      point.skip = batchSkipMode.value === "skip";
    });
  });
  autoSave("批量设置跳过航点");
  ElMessage.success(
    `已${batchSkipMode.value === "skip" ? "标记跳过" : "取消跳过"} ${willChange.length} 个航点`
  );
  skipDialog.value = false;
}

watch(batchExistingScenes, list => {
  if (
    batchMatchMode.value === "scene" &&
    (!batchMatchScene.value || !list.includes(batchMatchScene.value))
  ) {
    batchMatchScene.value = list[0] ?? "";
  }
});
watch(batchMatchMode, mode => {
  if (mode === "scene" && !batchExistingScenes.value.includes(batchMatchScene.value)) {
    batchMatchScene.value = batchExistingScenes.value[0] ?? "";
  }
});
watch(batchKind, () => {
  if (batchMatchMode.value === "scene") {
    batchMatchScene.value = batchExistingScenes.value[0] ?? "";
  }
});
watch(
  () => draft.value?.id,
  () => {
    if (batchMode.value) exitBatchMode();
  }
);
watch(
  () => draft.value?.data.points.length,
  len => {
    if (!batchMode.value) return;
    if (!len) {
      exitBatchMode();
      return;
    }
    batchSelected.value = batchSelected.value.filter(index => index < len);
    if (!batchSelected.value.length) batchAnchor.value = null;
  }
);
watch(batchDialog, open => {
  if (open) void aiCatalog.load();
});

async function applyBatch() {
  const data = draft.value?.data;
  if (!data) return;
  if (batchValidationError.value) {
    ElMessage.error(batchValidationError.value);
    return;
  }
  const targets = batchTargets();
  const plans = targets.map(target => ({
    target,
    plan: planBatchForActions(target.actions)
  }));
  const affected = plans.filter(
    item =>
      item.plan.addAction ||
      item.plan.updateIndexes.length > 0 ||
      item.plan.removeIndexes.length > 0
  );
  if (!affected.length) {
    ElMessage.info("没有匹配到需要改动的目标（检查操作方式 / 匹配条件）");
    return;
  }
  const op = batchOp.value;
  if (op === "replaceAll" || op === "delete") {
    try {
      await ElMessageBox.confirm(
        `${batchPlanText.value}。${op === "delete" ? "删除后不可恢复（可撤销）。" : "会先删除目标上原有 AI 动作，再写入这套配置。"}确认继续？`,
        op === "delete" ? "批量删除 AI 识别" : "批量替换 AI 识别",
        { type: "warning", confirmButtonText: "确认应用", cancelButtonText: "取消" }
      );
    } catch {
      return;
    }
  }
  const formSnapshot = JSON.parse(JSON.stringify(batchAiForm)) as AiActionFormState;
  const groupsSnapshot = { ...batchPatchGroups };
  const paramPreview =
    composeAiParamValuesFor(
      formSnapshot.scene,
      formSnapshot.labels,
      formSnapshot.aiEngine
    ) ?? "";
  const newAction: RoutePointAction | null =
    op === "delete"
      ? null
      : {
          type: "AI 识别",
          param: paramPreview,
          ...(batchKind.value === "point"
            ? { trigger: "到达即执行", retry: 1 }
            : {}),
          ...buildAiActionFields(formSnapshot, batchKind.value)
        };
  snapshot();
  withoutAutoSave(() => {
    affected.forEach(({ target, plan }) => {
      const actions = target.actions;
      if (op === "update") {
        plan.updateIndexes.forEach(index => {
          const existing = actions[index];
          if (!existing) return;
          actions[index] = mergeAiAction(
            existing,
            formSnapshot,
            target.kind,
            groupsSnapshot,
            (scene, labels, engine) =>
              composeAiParamValuesFor(scene, labels, engine) ?? ""
          );
        });
        return;
      }
      [...plan.removeIndexes]
        .sort((a, b) => b - a)
        .forEach(index => actions.splice(index, 1));
      if (plan.addAction && newAction) {
        actions.push(JSON.parse(JSON.stringify(newAction)) as RoutePointAction);
      }
    });
  });
  autoSave("批量设置 AI 识别");
  if (
    op !== "delete" &&
    formSnapshot.aiEngine !== "local" &&
    (op !== "update" || groupsSnapshot.labels)
  ) {
    const notes = cleanAiLabelNotes(formSnapshot);
    if (Object.keys(notes).length) rememberLabelNotes(formSnapshot.labels, notes);
  }
  ElMessage.success(`批量设置已完成：${batchPlanText.value}`);
  batchDialog.value = false;
}

async function persist(silent = true) {
  if (!draft.value) return null;
  // 下面两段是服务端要求的规范化（闭环必须有返航段）：属于「补数据」不是用户改动，
  // 不能让它再触发一次自动保存。返航段只补壳（速度为默认值、动作留空），
  // 不要预置「静默通行」之类的东西——动作一律等操作员在右侧自己加。
  withoutAutoSave(() => {
    if (!draft.value) return;
    // 自动朝向（`headingMode = auto`）落库前按几何写回 `heading`：服务端保存 / 下发时
    // 还会再算一次（`geo::apply_auto_headings`），这里只是为了草稿与落库值一致。
    resolveAutoHeadings(draft.value.data);
    if (draft.value.data.loop === "闭环" && !draft.value.data.returnLeg) {
      draft.value.data.returnLeg = {
        speed: draft.value.defaultSpeed,
        actions: []
      };
    }
    if (draft.value.data.loop !== "闭环") {
      draft.value.data.returnLeg = null;
    }
  });
  if (!draft.value) return null;
  // 停留 < 航点录像：实际停留是 max(dwell, recordSeconds)，配 10s 停留 / 300s 录像会
  // 让狗在点上停 5 分钟。保存（含自动保存 / 发布 / 校验前的补存）先拦下并说明改法。
  const conflicts = pointHoldConflicts(draft.value.data);
  if (conflicts.length) {
    const message = pointHoldConflictMessage(conflicts);
    ElMessage.error(message);
    throw new Error(message);
  }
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
    // 乐观锁：旧标签页拿的是旧 `updatedAt`，服务端 409 拦下，不再静默覆盖新改动
    expectedUpdatedAt: draft.value.updatedAt
  });
  // 回写只回给「请求发出去时的那条草稿」：发出后用户可能已经切到别的路线了，
  // 无脑写 draft 会把 A 的版本号/状态写到 B 头上
  if (draft.value?.id === updated.id) {
    draft.value.status = updated.status;
    draft.value.version = updated.version;
    draft.value.usedTaskCount = updated.usedTaskCount;
    // 下一次自动保存要带新的版本号，否则连续两次保存第二次会被自己的旧值拦成 409
    draft.value.updatedAt = updated.updatedAt;
  }
  const index = routes.value.findIndex(item => item.id === updated.id);
  if (index >= 0) routes.value[index] = updated;
  stampSaved();
  if (!silent) ElMessage.success("路线已保存");
  return updated;
}

/** 记下「刚刚写过库」的时刻（保存按钮旁的小字） */
function stampSaved() {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  lastSavedAt.value = `${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`;
}

/**
 * 动作改完就自己存盘，不用再记得点「保存」。
 *
 * 只给「新增 / 修改 / 删除航点动作」用：动作是任务的实质内容（AI 识别配的场景、
 * 类别、检查数量都写在这里），配完忘了点「保存」就等于白配 —— 任务下发时用的
 * 还是老口径，站到航点上才发现识别跑的是上一版的参数。
 *
 * 400 ms 合并 + 串行：连点几下「添加」「删除」只会发一次 PUT，也不会出现
 * 后发的请求先到、把新改动覆盖回旧数据的静默丢改。失败不重试也不自己弹 toast
 * （`src/api/http.ts` 已经弹过原因了），「已保存 HH:mm:ss」小字不会跟着说谎。
 */
function autoSave(reason: string) {
  window.clearTimeout(autoSaveTimer);
  autoSaveTimer = window.setTimeout(() => {
    autoSaveTimer = 0;
    autoSaveChain = autoSaveChain.then(async () => {
      if (!draft.value) return;
      try {
        await persist(true);
      } catch (error) {
        console.warn(`自动保存失败（${reason}）`, error);
      }
    });
  }, 400);
}

/** 程序自己改 draft（加载路线 / 顺序优化 / 规范化补字段）时，别把这次改动当成用户编辑去存 */
function withoutAutoSave(run: () => void) {
  const previous = autoSaveSuppressed;
  autoSaveSuppressed = true;
  try {
    run();
  } finally {
    autoSaveSuppressed = previous;
  }
}

/**
 * 属性面板（航点 / 航段属性）是直接 `v-model` 到 `draft.data` 上的，没有统一入口，
 * 所以靠**深度监听草稿数据**兜住：名字、坐标、停留时长、机身偏航、半径、容错、
 * 航段方式/速度/避障……改完就自动落库（含画布拖点、新增/删除航点）。
 *
 * `flush: "sync"` 是必须的：回调要跟着这次改动**同步**执行，[`withoutAutoSave`]
 * 的抑制标记才盖得住；默认的异步 flush 会拖到标记复位之后才跑到。
 */
watch(
  () => draft.value?.data,
  () => {
    if (autoSaveSuppressed) return;
    autoSave("属性修改");
  },
  { deep: true, flush: "sync" }
);

async function saveRoute() {
  // 正等着自动保存的改动就一起在这次里写，不必再补一次 PUT
  window.clearTimeout(autoSaveTimer);
  autoSaveTimer = 0;
  await persist(false);
}

async function optimizeRoute() {
  if (!draft.value) return;
  if (draft.value.data.points.length < 3) {
    ElMessage.info("航点不足 3 个，无需优化");
    return;
  }
  await persist(true);
  if (!draft.value) return;
  let updated: Route;
  try {
    updated = await routeApi.optimize(draft.value.id);
  } catch (error) {
    console.warn("顺序优化失败", error);
    return;
  }
  // 等接口期间可能已经切了路线：只写回发起时那条草稿，别把 A 的顺序写到 B 上
  if (draft.value?.id !== updated.id) return;
  // 顺序优化在服务端直接改写了 route_data：先记一份重排前的快照（成功后再压，失败
  // 不会在撤销栈里留空位）；撤销时走 autoSave 把旧顺序 PUT 回服务端，update 会
  // 顺带把里程 / 时长等指标重算回来。
  snapshot();
  // 服务端回来的重排结果是「结果渲染」，不是用户编辑：不再自动存一趟
  withoutAutoSave(() => {
    if (!draft.value) return;
    draft.value.data = parseRouteData(updated.routeData);
  });
  if (!draft.value) return;
  draft.value.status = updated.status;
  draft.value.version = updated.version;
  draft.value.updatedAt = updated.updatedAt;
  const index = routes.value.findIndex(item => item.id === updated.id);
  if (index >= 0) routes.value[index] = updated;
  ElMessage.success("已按最近邻算法重排航点，缩短总里程（可撤销）");
}

async function validateRoute() {
  if (!draft.value) return;
  await persist(true);
  validation.value = await routeApi.validate(draft.value.id);
  validateVisible.value = true;
}

async function publishRoute() {
  if (!draft.value) return;
  await persist(true);
  if (draft.value.data.points.length < 2) {
    ElMessage.error("航点不足，无法发布");
    return;
  }
  const updated = await routeApi.publish(draft.value.id);
  draft.value.status = updated.status;
  draft.value.version = updated.version;
  draft.value.updatedAt = updated.updatedAt;
  const index = routes.value.findIndex(item => item.id === updated.id);
  if (index >= 0) routes.value[index] = updated;
  ElMessage.success(`${updated.routeCode} 已发布为 ${updated.version}，可被任务引用`);
}

/** 把源路线的基础信息与航点 / 动作深拷贝进新建表单（换图 / 换园区后坐标不能沿用） */
function applyCopySource(source: Route) {
  const parkId = source.parkId ?? preferredPark()?.id ?? 1;
  const requestedMapId = source.mapVersionId ?? "";
  editingMapId.value = requestedMapId || null;
  const availableMaps = mapsOfPark(parkId, requestedMapId || null);
  const mapId = availableMaps.some(map => map.id === requestedMapId)
    ? requestedMapId
    : availableMaps[0]?.id ?? "";
  const sameMap = Boolean(requestedMapId) && mapId === requestedMapId;
  Object.assign(routeForm, {
    routeName: `${source.routeName} 副本`,
    parkId,
    // 区域必须属于所选园区，否则选中的是别的园区的区域
    zoneId:
      source.zoneId ?? zones.value.find(zone => zone.parkId === parkId)?.id ?? null,
    defaultSpeed: source.defaultSpeed || 1.2,
    // 复制出来的是新路线：默认草稿，避免误把未核对的副本当成已发布模板
    status: "草稿",
    routeDescription: source.routeDescription ?? "",
    mapVersionId: mapId
  });
  copyFromId.value = source.id;
  copyRouteData.value = sameMap ? cloneRouteData(parseRouteData(source.routeData)) : null;
  copySourceMapId.value = sameMap ? mapId : null;
}

function onCopySourceChange(raw: string) {
  const id = raw ? Number(raw) : null;
  copyFromId.value = id;
  if (!id) {
    copyRouteData.value = null;
    copySourceMapId.value = null;
    return;
  }
  const source = routes.value.find(item => item.id === id);
  if (source) applyCopySource(source);
}

function openNewRoute(source?: Route) {
  const park = preferredPark();
  const parkId = park?.id ?? 1;
  editingMapId.value = null;
  copyFromId.value = null;
  copyRouteData.value = null;
  copySourceMapId.value = null;
  Object.assign(routeForm, {
    routeName: "",
    parkId,
    // 区域必须属于所选园区，否则选中的是别的园区的区域
    zoneId: zones.value.find(zone => zone.parkId === parkId)?.id ?? null,
    defaultSpeed: 1.2,
    status: "草稿",
    routeDescription: "",
    mapVersionId: mapsOfPark(parkId)[0]?.id ?? ""
  });
  if (source) applyCopySource(source);
  routeDialog.value = true;
}

async function createRoute() {
  if (!routeForm.routeName.trim()) {
    ElMessage.warning("请填写路线名称");
    return;
  }
  if (!routeForm.mapVersionId) {
    ElMessage.warning("请选择地图基线版本；未绑定基线的园区不能编排路线");
    return;
  }
  const copiedData =
    copyRouteData.value && copySourceMapId.value === routeForm.mapVersionId
      ? cloneRouteData(copyRouteData.value)
      : null;
  // 闭环方式不再让用户选（路线模板固定「闭环」：跑完返航回起点）。
  // 要「原地待命」在巡检计划的「结束动作」里选，那里优先级更高。
  const routeData = copiedData ?? newRouteData();
  const created = await routeApi.create({
    ...routeForm,
    loopMode: routeData.loop,
    routeData
  });
  routeDialog.value = false;
  currentId.value = created.id;
  await load();
  const copiedPoints = copiedData?.points.length ?? 0;
  mode.value = copiedPoints ? "select" : "add";
  ElMessage.success(
    copiedPoints
      ? `路线 ${created.routeCode} 已创建，已复制 ${copiedPoints} 个航点及其动作`
      : `路线 ${created.routeCode} 已创建，请点击画布添加航点`
  );
}

/**
 * 删除「没人引用」的路线模板。
 *
 * 被巡检计划引用的模板不许删（后端也会拦）：以前删掉会把那些计划的 `route_id`
 * 置空，计划名字还在、点开却没有航点，等下发了才发现。要删先把计划换绑。
 */
async function deleteRoute(route: Route) {
  if (route.usedTaskCount > 0) {
    ElMessage.warning(
      `「${route.routeName}」被 ${route.usedTaskCount} 个巡检计划引用，请先在计划里换绑路线再删除`
    );
    return;
  }
  try {
    await ElMessageBox.confirm(
      `确定删除路线模板「${route.routeName}」吗？删除后不可恢复。`,
      "删除路线模板",
      { type: "warning", confirmButtonText: "删除", cancelButtonText: "取消" }
    );
  } catch {
    return; // 点了取消
  }
  const deletingCurrent = currentId.value === route.id;
  // 等在防抖窗口里的自动保存先停掉：否则那次 PUT 会打到刚删掉的行上（404）
  window.clearTimeout(autoSaveTimer);
  autoSaveTimer = 0;
  await routeApi.remove(route.id);
  ElMessage.success(`路线模板「${route.routeName}」已删除`);
  if (deletingCurrent) {
    stopSimulation();
    currentId.value = null;
    draft.value = null;
  }
  // 重新拉列表：删的是当前路线时 load() 会自动选中第一条，一条都不剩就回到空状态
  await load();
}

function openBaseDialog() {
  if (!draft.value) return;
  // 记住路线当前用的地图：它可能已经不在园区绑定里（老园区 / 绑定被改过）
  editingMapId.value = draft.value.mapVersionId ?? null;
  Object.assign(routeForm, {
    routeName: draft.value.routeName,
    parkId: draft.value.parkId ?? parks.value[0]?.id ?? 1,
    zoneId: draft.value.zoneId ?? zones.value[0]?.id ?? 1,
    defaultSpeed: draft.value.defaultSpeed,
    status: draft.value.status,
    routeDescription: draft.value.routeDescription,
    mapVersionId: draft.value.mapVersionId ?? ""
  });
  baseDialog.value = true;
}

/**
 * 换地图基线前的确认：航点存的是**旧地图**的米制坐标（resolution / origin 都变了），
 * 换图后无法沿用 —— 保存时会清空航点与全部动作，现场要明确知道「换完得重新编排」。
 */
async function confirmMapBaselineSwap(mapId: string) {
  if (!draft.value) return false;
  const map = maps.value.find(item => item.id === mapId) ?? null;
  const data = draft.value.data;
  const actionCount =
    data.points.reduce((sum, point) => sum + (point.actions?.length ?? 0), 0) +
    data.legs.reduce((sum, leg) => sum + (leg.actions?.length ?? 0), 0) +
    (data.returnLeg?.actions?.length ?? 0);
  const detail = data.points.length
    ? `当前 ${data.points.length} 个航点${actionCount ? `、${actionCount} 个动作` : ""}（含各航段 / 返航段任务）`
    : "当前路线还没有航点";
  try {
    await ElMessageBox.confirm(
      `换成「${map?.mapName ?? mapId}」后坐标系整体变了（分辨率 / 原点都来自地图），` +
        `${detail}会全部清空，需要在新地图上重新编排。` +
        (draft.value.usedTaskCount > 0
          ? `还有 ${draft.value.usedTaskCount} 个计划引用这条路线，清空后它们下发会缺航点。`
          : "") +
        `确定换基线吗？`,
      "修改地图基线",
      { type: "warning", confirmButtonText: "清空并换基线", cancelButtonText: "取消" }
    );
    return true;
  } catch {
    return false; // 点了取消 / 关了弹窗
  }
}

/**
 * 真正换上新的地图基线：航点 / 航段任务 / 返航段任务全部作废（确认框里已说明）。
 *
 * 撤销栈也一起清掉 —— 里面存的是**旧地图**的坐标，按 Ctrl+Z 回退就又把错位的航点写回来了。
 */
function applyMapBaseline(mapId: string | null) {
  if (!draft.value) return;
  const map = maps.value.find(item => item.id === mapId) ?? null;
  withoutAutoSave(() => {
    if (!draft.value) return;
    stopSimulation();
    history.value = [];
    draft.value.mapVersionId = map?.id ?? null;
    draft.value.mapStatus = map?.status ?? null;
    draft.value.data = newRouteData(draft.value.data.loop);
    selType.value = "point";
    selIdx.value = 0;
    activeTab.value = "point";
    insertPreview.value = null;
    hoverIdx.value = null;
    resetView();
    rasterVisible.value = Boolean(map?.filePath);
    void loadRaster(map?.id ?? null);
    // 换完就是一张空白图：直接切到「添加航点」，与新建路线后的行为一致
    mode.value = "add";
  });
}

async function saveBaseInfo() {
  if (!draft.value) return;
  const previousMap = draft.value.mapVersionId ?? "";
  const nextMap = routeForm.mapVersionId ?? "";
  const mapChanged = nextMap !== previousMap;
  if (mapChanged) {
    // 已发布时这个下拉根本不渲染（见 `baseMapEditable`），这里再兜一道，
    // 免得以后改模板时把冻结的引用悄悄换掉
    if (!baseMapEditable.value || !(await confirmMapBaselineSwap(nextMap))) {
      routeForm.mapVersionId = previousMap; // 取消：下拉回滚，弹窗不关，让人改回去
      return;
    }
  }
  // 换图那一下不记快照（旧坐标进撤销栈只会把人坑回去）
  if (!mapChanged) snapshot();
  draft.value.routeName = routeForm.routeName || draft.value.routeName;
  draft.value.parkId = routeForm.parkId;
  draft.value.zoneId = routeForm.zoneId;
  draft.value.defaultSpeed = Number(routeForm.defaultSpeed) || 1.2;
  draft.value.status = routeForm.status;
  draft.value.routeDescription = routeForm.routeDescription;
  if (mapChanged) applyMapBaseline(nextMap || null);
  baseDialog.value = false;
  await persist(false);
  if (mapChanged) {
    ElMessage.success("地图基线已切换，航点与动作已清空，请在新地图上重新添加航点");
  }
}

/** 打开动作对话框：`index` 有值 = 修改已配置的那条，就地覆盖；否则新建 */
function openActionDialog(kind: "point" | "leg", index: number | null = null) {
  if (kind === "point" && !selectedPoint.value) {
    ElMessage.warning("请先点选一个航点");
    return;
  }
  if (kind === "leg" && !selectedLeg.value) {
    ElMessage.warning("请先点选一段航段");
    return;
  }
  actionKind.value = kind;
  const existing =
    index === null
      ? null
      : (kind === "point" ? selectedPoint.value : selectedLeg.value)?.actions[index] ?? null;
  if (existing) {
    // 修改：把已存的参数整套回填，参数 / 场景 / 类别 / 数量都能在原值上改。
    // 已下线但**有替代动作**的（老「全程录像」）直接按替代动作打开：
    // 下拉里没有老名字，参数两边同一份字段，保存即换成新动作名。
    Object.assign(actionForm, {
      type: RETIRED_ACTION_REPLACEMENTS[existing.type] ?? existing.type,
      param: existing.param ?? "",
      threshold: existing.threshold ?? "—",
      retry: existing.retry ?? 1,
      // AI 识别字段：与批量弹窗共用同一份归一化（含老字段别名 / 识别相机兜底）
      ...aiActionFormFromExisting(existing),
      lightFill: existing.lightFill === true,
      lightLed: existing.lightLed === true,
      recordSeconds: Number(existing.recordSeconds) || 15,
      recordSegmentSeconds: Number(existing.recordSegmentSeconds) || 300,
      // 老数据没有 recordCameras：留空 = 板端默认源（历史路线行为不变）
      recordCameras: Array.isArray(existing.recordCameras)
        ? existing.recordCameras.filter((camera: string) =>
            RECORD_CAMERAS.some(item => item.value === camera)
          )
        : [],
      // 老数据只有动作库占位 `param`（「安全提示语音 01」），别把它当成话术回填
      speakText: existing.speakText ?? "",
      speakSeconds: Number(existing.speakSeconds) || 0,
      photoCamera: existing.photoCamera ?? "dogcam",
      photoFrames: Number(existing.photoFrames) || 1,
      // 红外测温：老数据可能只有 `threshold` 文案（`> 65℃ 生成告警`），从里面抠回数字
      thermalThreshold: thermalThresholdOf(existing),
      thermalRegion: thermalRegionOf(existing)
    });
    // 自定义标签的说明：已写的原样保留；空的带出该标签最近一次保存的默认说明
    void ensureAiLabelMemory(true);
    if (isAiActionKind(actionForm.type) && actionForm.aiEngine !== "local") {
      actionForm.aiLabelNotes =
        fillLabelNoteDefaults(actionForm.labels, actionForm.aiLabelNotes) ??
        actionForm.aiLabelNotes;
    }
    actionEditIndex.value = index;
    if (actionForm.type === "AI 识别") void aiCatalog.load();
    actionDialog.value = true;
    return;
  }
  // 新建：按动作类型带默认参数（默认类型见 DEFAULT_ACTION，不要用列表第一个）
  const options = actionOptions(kind);
  const type = options.includes(DEFAULT_ACTION[kind]) ? DEFAULT_ACTION[kind] : options[0];
  const meta = actionMeta(type);
  Object.assign(actionForm, {
    type,
    param: meta.param,
    threshold: meta.threshold ?? "—",
    retry: 1,
    ...aiActionFormFromExisting(null),
    lightFill: false,
    lightLed: false,
    recordSeconds: 15,
    recordSegmentSeconds: 300,
    recordCameras: ["dogcam"],
    speakText: "",
    // 行进任务本来就是「行进中持续执行」：默认循环播一段，离开航段会提前停；
    // 航点动作默认只播一次（操作员要循环就自己填时长）
    speakSeconds: kind === "leg" ? SPEAK_LEG_DEFAULT_SECS : 0,
    photoCamera: "dogcam",
    photoFrames: 1,
    thermalThreshold: THERMAL_DEFAULT_THRESHOLD,
    thermalRegion: null
  });
  actionEditIndex.value = null;
  actionDialog.value = true;
}

function syncActionDefaults() {
  const meta = actionMeta(actionForm.type);
  actionForm.param = meta.param;
  actionForm.threshold = meta.threshold ?? "—";
  Object.assign(actionForm, aiActionFormFromExisting(null));
  actionForm.lightFill = false;
  actionForm.lightLed = false;
  actionForm.recordSeconds = 15;
  actionForm.recordSegmentSeconds = 300;
  actionForm.recordCameras = ["dogcam"];
  actionForm.speakText = "";
  actionForm.speakSeconds = actionKind.value === "leg" ? SPEAK_LEG_DEFAULT_SECS : 0;
  actionForm.photoCamera = "dogcam";
  actionForm.photoFrames = 1;
  actionForm.thermalThreshold = THERMAL_DEFAULT_THRESHOLD;
  actionForm.thermalRegion = null;
  if (actionForm.type === "AI 识别") void aiCatalog.load();
}

/** 场景 + 类别 + 引擎 → 可读的执行参数（后端仍按 `param` 展示 / 关键词兜底） */
function composeAiParamValuesFor(
  scene: string,
  labels: string[],
  engine: string
): string | null {
  const task = aiCatalog.taskOf(scene);
  if (!task) return null;
  return composeAiParamValues(scene, labels, engine, task.name, (sceneId, name) => {
    const label = aiCatalog.labelsOf(sceneId).find(item => item.name === name);
    return label?.zh ?? null;
  });
}

function composeAiParam() {
  return composeAiParamValuesFor(actionForm.scene, actionForm.labels, actionForm.aiEngine) ??
    actionForm.param;
}

// 选了模型包 / 改了类别或阈值：执行参数自动跟着变（目录不可用时保留手填的关键词）
watch(
  [
    () => actionForm.scene,
    () => actionForm.labels,
    () => actionForm.aiConf,
    () => actionForm.aiEngine
  ],
  () => {
    if (!isAiAction.value || !aiCatalog.taskOf(actionForm.scene)) return;
    actionForm.param = composeAiParam();
  },
  { deep: true }
);

// 打开对话框默认是「可见光拍照」：用户切到 AI 识别时才去读模型目录，不拖慢首屏
watch(
  () => actionForm.type,
  type => {
    // 航点 / 航段都用同一份模型目录（航段是「行进中识别」，目录完全一样）
    if (type === "AI 识别") void aiCatalog.load();
  }
);

/**
 * 对话框里「执行参数」那一栏是**只读展示**，不能手填。
 *
 * 文案由表单里的结构化字段生成，与 `saveAction` 写进动作 `param` 的是同一份（动作卡片 /
 * 列表都读 `param`）：语音播报 = 话术本身（有专门的「播报内容」输入框，这一栏不显示）、
 * 拍照 = 相机 + 张数、AI 识别 = 场景 + 类别、录像 / 补光 = 时长与相机 / 开了哪几盏灯。
 * 读不到模型目录时沿用已存的关键词（老动作编辑时不会把它抹掉）。
 */
const actionParamPreview = computed(() => {
  if (isSpeakAction.value) return normalizeSpeakText(actionForm.speakText).text;
  if (isPhotoAction.value) {
    return photoParamLabel(actionForm.photoCamera, actionForm.photoFrames);
  }
  if (isAiAction.value) {
    return aiParamAuto.value ? composeAiParam() : actionForm.param;
  }
  if (isRecordAction.value) {
    return actionRecordLabel(
      {
        type: actionForm.type,
        recordSeconds: actionForm.recordSeconds,
        recordSegmentSeconds: actionForm.recordSegmentSeconds,
        recordCameras: actionForm.recordCameras
      },
      actionKind.value
    );
  }
  if (isLightAction.value) {
    const lights = [
      actionForm.lightFill ? "补光灯" : "",
      actionForm.lightLed ? "LED 灯带" : ""
    ].filter(Boolean);
    return `${actionKind.value === "leg" ? "整段开" : "到点开"}${
      lights.length ? lights.join(" + ") : "（未选灯光）"
    }`;
  }
  // 红外测温：区域 + 告警阈值（阈值是数字输入框，不再手写文案）
  if (isThermalAction.value) {
    return thermalParamLabel(actionForm.thermalThreshold, actionForm.thermalRegion);
  }
  // 其它动作（二维码扫码 …）：动作库里那句统一的说明
  return actionForm.param;
});

function saveAction() {
  const target =
    actionKind.value === "point" ? selectedPoint.value?.actions : selectedLeg.value?.actions;
  if (!target) return;
  // 数量任务必须填检查数量，否则板端只能按存在性判定（等于白配）
  const countTask = isAiAction.value && actionForm.checkType === "count";
  const expectCount = Math.max(1, Math.min(999, Number(actionForm.expectCount) || 0));
  if (countTask && !expectCount) {
    ElMessage.error("「检测数量是否正确」必须填写检查目标数量");
    return;
  }
  // 同一航段两个「AI 识别」动作共用同一个场景（模型包）时，板端 `_plan_set` 按场景名
  // 去重，而航段没有可均分的停留时长做切片，只会跑第 1 个 —— 第 2 个的计数 / 告警永远
  // 不会执行（现场会以为「航段上配置计数不生效」）。这里直接拦住，让合并类别或换场景。
  if (isAiAction.value && actionKind.value === "leg") {
    const scene = actionForm.scene.trim();
    if (scene) {
      const duplicate = target.some(
        (item, index) =>
          index !== actionEditIndex.value &&
          isAiActionKind(item.type) &&
          (item.scene ?? "").trim() === scene
      );
      if (duplicate) {
        ElMessage.error(
          "同一航段已有使用该模型包的「AI 识别」动作：航段没有可切片的停留时长，共用场景只会跑第 1 个；请合并识别类别或改选其它模型包"
        );
        return;
      }
    }
  }
  // AI 识别：选的模型包必须还在板端模型目录里 —— 板端删了 / 改名了还照存，任务跑起来
  // 要么这个点什么都不识别、要么（老平台）悄悄换一个模型跑，现场根本看不出来。
  // 目录读不到时（`tasks` 为空）不拦：不知道 ≠ 不存在。
  if (isAiAction.value && aiCatalog.tasks.value.length) {
    const scene = actionForm.scene.trim();
    if (scene && !aiCatalog.taskOf(scene)) {
      ElMessage.error(
        `模型包「${scene}」不在平台 AI 模型库（各设备上报的板端目录汇总）里（可能已被删除或改名），` +
          `请重新选择识别场景；如果确实要用新模型包，先让装有它的设备上线并上报一次目录`
      );
      return;
    }
  }
  // 航点录像时长不能超过这个点的停留时长：客户端实际停留取 max(dwell, recordSeconds)，
  // 不拦的话「停留 10s + 录像 300s」会悄悄停满 5 分钟，现场看着像卡住。
  const pointRecord = clampSeconds(actionForm.recordSeconds, 3, 300, 15);
  if (isRecordAction.value && actionKind.value === "point" && selectedPoint.value) {
    const dwell = Math.max(0, Number(selectedPoint.value.dwell) || 0);
    if (pointRecord > dwell) {
      ElMessage.error(
        `航点 P${selIdx.value + 1}「${selectedPoint.value.name || "未命名"}」停留时长 ${dwell}s 小于录像时长 ${pointRecord}s：` +
          `请先把停留时长调到 ≥${pointRecord}s，或把录像时长调小到 ≤${dwell}s`
      );
      return;
    }
  }
  // 可见光拍照：参数就是「哪一路 + 几张」（列表 / 卡片都读 param）
  const photo = isPhotoAction.value && actionKind.value === "point";
  // 补光：两盏灯一个都没勾就是空动作（板端什么都不做），保存时直接拦住
  if (isLightAction.value && !actionForm.lightFill && !actionForm.lightLed) {
    ElMessage.error("「补光」动作至少要勾一盏灯（补光灯 / LED 灯带）");
    return;
  }
  // AI 识别：航点 / 航段都可以配多个（新板端一个模型一个推理进程、同一帧同时识别）。
  // 航段的段级窗口跟着「这一路」走，老板端（单模型）只会跑第一个并在任务时间线里
  // 留痕，所以这里不再拦第二个动作。
  // 语音播报：内容必须能过板端 TTS 的白名单（越界字被板端丢掉就成了半句话）
  const speak = isSpeakAction.value;
  const speakText = speak ? normalizeSpeakText(actionForm.speakText) : null;
  if (speakText?.error) {
    ElMessage.error(speakText.error);
    return;
  }
  snapshot();
  // 红外测温：告警阈值是数字输入框（`thermalThreshold`），展示文案由它生成——
  // 动作卡片 / 列表读 `threshold`，别让人再手写「> 65℃ 生成告警」这种字符串。
  const thermal = isThermalAction.value && actionKind.value === "point";
  if (thermal) {
    actionForm.threshold = thermalThresholdText(actionForm.thermalThreshold);
  }
  // AI 识别：场景 / 类别来自实时视频模型目录，阈值走滑杆（后端按 `threshold` 解析置信度）。
  // 结构化字段与「批量设置 AI 识别」共用 `buildAiActionFields`，口径只维护一份。
  const ai = isAiAction.value;
  const aiFields = ai ? buildAiActionFields(actionForm, actionKind.value) : null;
  const action = {
    type: actionForm.type,
    // 执行参数只是给人看的摘要：与对话框里只读展示的是同一份文案
    param: actionParamPreview.value,
    ...(actionKind.value === "point"
      ? {
          // 触发时机固定：客户端收到 5009 到点就按序执行（表单已不再提供选择，
          // 原来那四项「到达即执行 / 停留后执行 / 条件触发 / 定时执行」没人读）
          trigger: "到达即执行",
          retry: Number(actionForm.retry) || 1
        }
      : {}),
    // 阈值：AI 识别两边都要（航段窗口在起步开窗时把置信度一起下发），
    // 其它动作只有航点动作才存（与历史数据一致）
    ...(ai || actionKind.value === "point"
      ? { threshold: ai ? aiFields!.threshold : actionForm.threshold }
      : {}),
    ...(ai ? aiFields! : {}),
    // 灯光：航点动作 = 到点开 / 离开航点关；航段动作 = 起步开（离开起点航点）/ 走完这一段关
    // （客户端的灯怎么收口见 `client/src/actions/lights.rs` 的 `leave_point` / `keep_alive`）
    ...(actionForm.lightFill ? { lightFill: true } : {}),
    ...(actionForm.lightLed ? { lightLed: true } : {}),
    // 录像：航点录像写时长秒数，航段录像写切片长度（板端同样有上下限，这里是入口校验）
    ...(actionKind.value === "point" && isRecordAction.value
      ? { recordSeconds: pointRecord }
      : {}),
    ...(actionKind.value === "leg" && isTaskRecordAction.value
      ? { recordSegmentSeconds: clampSeconds(actionForm.recordSegmentSeconds, 30, 1800, 300) }
      : {}),
    // 录像源：可多选（选几路板端起几个 ffmpeg）。空 = 板端默认源 dogcam
    ...(isRecordAction.value && actionForm.recordCameras.length
      ? { recordCameras: [...actionForm.recordCameras].slice(0, RECORD_MAX_CAMERAS) }
      : {}),
    // 可见光拍照：抓拍源 + 张数（老数据没有这两个字段 → 板端按 dogcam / 1 张）
    ...(photo
      ? {
          photoCamera: actionForm.photoCamera || "dogcam",
          photoFrames: Math.min(
            PHOTO_MAX_FRAMES,
            Math.max(1, Math.round(Number(actionForm.photoFrames) || 1))
          )
        }
      : {}),
    // 红外测温：读数 ≥ 阈值就上报；区域空 = 全屏最高温（模组上已配好的区域才按编号读）
    ...(thermal
      ? {
          thermalThreshold: clampThermalThreshold(actionForm.thermalThreshold),
          thermalRegion: actionForm.thermalRegion
        }
      : {}),
    // 语音播报：内容 + 循环时长（0 = 单次）。没有这个字段的旧动作不会念出任何东西
    ...(speak ? { speakText: speakText?.text ?? "" } : {}),
    ...(speak && actionForm.speakSeconds > 0
      ? { speakSeconds: Math.min(SPEAK_MAX_SECS, Math.round(Number(actionForm.speakSeconds))) }
      : speak
        ? { speakSeconds: 0 }
        : {})
  };
  // 修改：整条替换回原位置（顺序不变，撤销栈里是一条快照）
  const editIndex = actionEditIndex.value;
  if (editIndex !== null && target[editIndex]) {
    target[editIndex] = action as (typeof target)[number];
  } else {
    target.push(action as (typeof target)[number]);
  }
  // 保存后记住说明（置顶 = 后续其它航点默认带出的那份；不改动其它已保存航点）
  if (ai && aiFields?.aiLabelNotes) {
    rememberLabelNotes(actionForm.labels, aiFields.aiLabelNotes);
  }
  actionDialog.value = false;
  actionEditIndex.value = null;
  ElMessage.success(`${editIndex !== null ? "已更新" : "已添加"}动作：${actionForm.type}`);
  // 动作是任务的实质内容：配完直接落库，不要求操作员再记得点「保存」
  autoSave(`${editIndex !== null ? "修改" : "新增"}动作 ${actionForm.type}`);
}

function removeAction(kind: "point" | "leg", index: number) {
  const target = kind === "point" ? selectedPoint.value?.actions : selectedLeg.value?.actions;
  if (!target) return;
  snapshot();
  const [removed] = target.splice(index, 1);
  ElMessage.success("动作已删除");
  autoSave(`删除动作 ${removed?.type ?? ""}`.trim());
}

function startSimulation() {
  if (simActive.value) {
    stopSimulation();
    ElMessage.info("已停止模拟");
    return;
  }
  const points = draft.value?.data.points ?? [];
  if (points.length < 2) {
    ElMessage.error("至少需要 2 个航点才能模拟");
    return;
  }
  simActive.value = true;
  simIndex.value = 0;
  simTimer = window.setInterval(() => {
    const total = draft.value?.data.points.length ?? 0;
    if (simIndex.value >= total - 1) {
      stopSimulation();
      ElMessage.success(`${draft.value?.routeCode} 模拟执行完成，共 ${total} 个航点`);
      return;
    }
    simIndex.value += 1;
  }, 900);
}

function stopSimulation() {
  window.clearInterval(simTimer);
  simActive.value = false;
  simIndex.value = 0;
}

async function planFromZone(zoneId: number) {
  const target = routes.value.find(item => item.zoneId === zoneId);
  if (!target) {
    ElMessage.info("该区域暂未关联巡检路线");
    return;
  }
  selectRoute(target);
}

watch(
  () => vueRoute.query.zoneId,
  value => {
    const zoneId = Number(value);
    if (zoneId) planFromZone(zoneId);
  }
);

watch(
  () => vueRoute.query.routeId,
  value => {
    const routeId = Number(value);
    if (!routeId) return;
    currentId.value = routeId;
    load();
  }
);

watch(
  () => routeForm.parkId,
  () => {
    if (!zonesOfForm.value.some(zone => zone.id === routeForm.zoneId)) {
      routeForm.zoneId = zonesOfForm.value[0]?.id ?? null;
    }
    const options = mapsOfForm.value;
    if (!options.some(map => map.id === routeForm.mapVersionId)) {
      routeForm.mapVersionId = options[0]?.id ?? "";
    }
  }
);

// 换地图基线 = 换坐标系：复制来的航点 / 动作不能沿用（静默清空，避免错位下发）
watch(
  () => routeForm.mapVersionId,
  mapId => {
    if (!copyRouteData.value) return;
    if ((mapId || null) === copySourceMapId.value) return;
    copyRouteData.value = null;
    copyFromId.value = null;
    copySourceMapId.value = null;
  }
);

/* 工具条只在有 draft 时才渲染，而 draft 是异步加载的 —— onMounted 那一刻 toolbarRef 还是
   null，挂不上观察器（第一版就踩在这儿：窄屏下 dense 一直是 0，图标照样折行）。
   所以盯模板 ref：它一出现就挂 ResizeObserver 并立刻量一次；收起属性栏 / 展开左栏
   会改中间列宽度，观察器负责重量。 */
watch(
  toolbarRef,
  el => {
    toolbarObserver?.disconnect();
    toolbarObserver = null;
    toolbarSeenWidth = -1;
    if (!el || typeof ResizeObserver === "undefined") return;
    toolbarObserver = new ResizeObserver(() => {
      void syncToolbarDensity();
    });
    toolbarObserver.observe(el);
    void syncToolbarDensity(true);
  },
  { flush: "post" }
);

/* 工具条上的按钮是「按数据出现」的（真实地图 / 标注 N / 全部自动朝向）：
   它们一出现就可能把图标挤到第二行，而工具条宽度不变、ResizeObserver 不会触发，
   所以这一组信号的任何变化都强制重量一次。 */
watch(
  () => [hasRaster.value, Boolean(raster.value), mapMarkers.value.length, hasManualHeading.value],
  () => {
    void syncToolbarDensity(true);
  }
);

/* 中间列的最大高度（px）：列本身 sticky 到视口高度，执行时序卡就停在列底、不用滚。
 * 不能写成纯 CSS 的 `calc(100vh - 166px)` —— 那是侧栏用的数（它们 sticky 在 150px），
 * 而中间列的**自然位置**在 PageHeader + 概要栏之下（1440×900 实测 245px），
 * 按 150 算出来的高度会把列底（时序卡）顶到视口外 79px —— 现场看到的就是「还得往下滑」。
 * 这里按实际位置量；页面滚动时列仍 sticky 在 150px（概要栏下面），不会钻到栏后面。 */
const layoutRef = ref<HTMLElement>();
const colMaxH = ref(0);
const colMaxStyle = computed(() =>
  colMaxH.value ? ({ "--rt-col-max": `${colMaxH.value}px` } as Record<string, string>) : {}
);
let summaryObserver: ResizeObserver | null = null;

function syncColMaxH() {
  const el = layoutRef.value;
  if (!el) return;
  // .route-layout 自己不是 sticky，所以「top + scrollY」就是它的固定文档位置
  const top = el.getBoundingClientRect().top + window.scrollY;
  colMaxH.value = Math.max(260, Math.round(window.innerHeight - top - 16));
}

watch(
  layoutRef,
  el => {
    summaryObserver?.disconnect();
    summaryObserver = null;
    if (!el) return;
    syncColMaxH();
    if (typeof ResizeObserver === "undefined") return;
    // 概要栏换行 / 页头变高都会改中间列的起点，得重量（它自己也变了才重算，不会自激）
    const summary = el.parentElement?.querySelector(".route-summary");
    if (!summary) return;
    summaryObserver = new ResizeObserver(() => syncColMaxH());
    summaryObserver.observe(summary);
  },
  { flush: "post" }
);

onMounted(() => {
  const routeId = Number(vueRoute.query.routeId);
  if (routeId) currentId.value = routeId;
  const zoneId = Number(vueRoute.query.zoneId);
  load(zoneId || undefined);
  window.addEventListener("resize", syncColMaxH);
  window.addEventListener("keydown", onNudgeKey);
  window.addEventListener("keydown", onLegNavKey);
  skeletonTimer = window.setTimeout(() => {
    if (!draft.value) showSkeleton.value = true;
  }, 120);
});

onBeforeUnmount(() => {
  toolbarObserver?.disconnect();
  toolbarObserver = null;
  summaryObserver?.disconnect();
  summaryObserver = null;
  window.removeEventListener("resize", syncColMaxH);
  window.clearInterval(simTimer);
  window.clearTimeout(skeletonTimer);
  window.clearTimeout(nudgeTimer);
  window.removeEventListener("keydown", onNudgeKey);
  window.removeEventListener("keydown", onLegNavKey);
  pinch.reset();
  // 还在 400ms 防抖窗口里就离开页面：立刻补一次写库，别把最后一次动作改动丢掉
  if (autoSaveTimer) {
    window.clearTimeout(autoSaveTimer);
    autoSaveTimer = 0;
    void persist(true).catch(error => console.warn("离开页面时补存失败", error));
  }
});
</script>

<template>
  <div>
    <PageHeader title="巡检任务规划" subtitle="可视化编排航点、行进航段与每一点/段执行的采集动作">
      <template #actions>
        <button
          class="btn"
          :disabled="!draft?.mapVersionId"
          @click="draft && openBaseline(draft.mapVersionId)"
        >
          <AppIcon name="layers" />地图基线
        </button>
        <button class="btn" :disabled="!draft" @click="validateRoute"><AppIcon name="shield" />校验路线</button>
        <!-- 保存放页头：它是整页动作（和校验 / 发布同一类），不占概要栏和工具条的横向空间；
             自动保存仍然在跑，这里只是「立刻写库」的显式入口 -->
        <button
          class="btn primary"
          :disabled="!draft"
          title="保存任务规划（动作 / 属性的改动都会自动保存）"
          @click="saveRoute"
        >
          <AppIcon name="check" />保存
        </button>
        <button class="btn" :disabled="!draft" @click="publishRoute"><AppIcon name="send" />发布路线</button>
        <button class="btn" @click="openNewRoute()"><AppIcon name="plus" />新建路线</button>
        <span v-if="lastSavedAt" class="rs-save-hint">已保存 {{ lastSavedAt }}</span>
      </template>
    </PageHeader>

    <div v-if="!draft && loading" class="route-skeleton" :class="{ visible: showSkeleton }">
      <div class="route-skeleton-bar" />
      <div class="route-skeleton-grid">
        <div class="route-skeleton-card" style="height: 520px" />
        <div class="route-skeleton-card" style="height: 640px" />
        <div class="route-skeleton-card" style="height: 520px" />
      </div>
    </div>

    <!-- 加载完但一条路线都没有：不能只留空白/无限骨架屏，要给空状态 + 下一步 -->
    <div v-else-if="!draft" class="card route-empty">
      <div class="route-empty-icon"><AppIcon name="route" /></div>
      <b>还没有巡检路线</b>
      <p>
        巡检路线把航点、航段与每点/段执行的采集动作编排成可下发的任务模板；<br />
        任务下发时必须引用一条已发布路线（或走“临时路径”）。
      </p>
      <p v-if="!parksWithBaseline.length" class="rt-hint" style="margin: 0 0 4px">
        当前没有可用地图基线的园区，无法编排路线：请先到「园区管理」新增园区并绑定地图
        （设备建图回传 / 中台同步后即可在园区表单里选到）。
      </p>
      <p v-else class="rt-hint" style="margin: 0 0 4px">
        可编排园区：
        <span v-for="park in parksWithBaseline" :key="park.id" class="tag" style="margin-left: 4px">
          {{ park.parkName }}
        </span>
      </p>
      <div class="actions" style="justify-content: center; margin-top: 10px">
        <button class="btn primary" @click="openNewRoute()">
          <AppIcon name="plus" />新建路线
        </button>
        <button class="btn" @click="goParks">
          <AppIcon name="park" />去园区管理
        </button>
      </div>
    </div>

    <template v-if="draft">

    <div class="route-summary">
      <div class="rs-main">
        <div class="rs-title">
          <b>{{ draft.routeName }}</b>
          <span class="mono muted">{{ draft.routeCode }}</span>
          <StatusBadge :status="draft.status" />
          <span class="tag">{{ draft.version }}</span>
        </div>
        <div class="rs-meta">
          <span><AppIcon name="park" />{{ draftParkName }} · {{ draftZoneName }}</span>
          <span><AppIcon name="route" />{{ draft.data.loop }}</span>
          <span><AppIcon name="clock" />{{ draft.defaultSpeed }} m/s</span>
          <span class="rs-map">
            <MapChip
              :map-id="draft.mapVersionId"
              :status="draftMap?.status"
              :fallback="draft.mapStatus"
            />
          </span>
          <span v-if="draftMap" class="mono muted rs-map-name" style="font-size: 11px">
            {{ draftMap.mapName }}{{ draftMap.sourceId ? ` · 中台 #${draftMap.sourceId}` : "" }}
          </span>
        </div>
      </div>
      <div class="rs-side">
        <!-- 指标一律放在概要栏：原来地图下面还有一条 5 格的指标条，那 58px 竖高直接从画布上刮，
             而且和这里的三个数字重复。 -->
        <div v-if="metrics" class="rs-metrics">
          <span><b>{{ metrics.pointCount }}</b> 航点</span>
          <span><b>{{ (metrics.distanceM / 1000).toFixed(2) }}</b> km</span>
          <span><b>{{ Math.ceil(metrics.durationS / 60) }}</b> min</span>
          <span><b>{{ metrics.actionCount }}</b> 动作</span>
          <span><b>{{ metrics.batteryPct }}</b> % 电量</span>
        </div>
        <span v-if="lastSavedAt" class="rs-save-hint">已保存 {{ lastSavedAt }}</span>
        <button class="btn sm" @click="openBaseDialog">
          <AppIcon name="edit" />编辑基础信息
        </button>
      </div>
    </div>

    <div
      ref="layoutRef"
      class="route-layout"
      :class="{ rail: listRail, 'no-prop': propCollapsed }"
      :style="colMaxStyle"
    >
      <div class="rt-col-list">
        <!-- 路线模板：搜索 + 「新建」按钮固定在面板上下，中间那条列表自己滚动
             （列表一长整页都被撑高，下面的地图和时间线要被顶出去很远）。
             笔记本上默认收成 58px 图标轨：选一次路线要干半天活，没必要常驻吃掉 246px，
             省下来的宽度全归中间地图（画布锁 800:460 比例，宽度多出来会 1:1 换成高度）。 -->
        <div v-if="listRail" class="rp rt-rail">
          <button class="rt-rail-btn" title="展开路线模板列表" @click="toggleRail(false)">
            <AppIcon name="list" />
          </button>
          <span class="rt-rail-count" title="路线模板数量">{{ routes.length }}</span>
          <span v-if="draft" class="rt-rail-name" :title="draft.routeName">{{ draft.routeName }}</span>
          <button class="rt-rail-btn" title="新建路线模板" @click="openNewRoute()">
            <AppIcon name="plus" />
          </button>
        </div>
        <div v-else class="rp rt-list-panel">
          <div class="rp-head">
            <b><AppIcon name="route" />路线模板</b>
            <div class="rp-head-actions">
              <span class="tag blue">{{ routes.length }} 条</span>
              <button class="rt-rail-btn" title="收起列表，把宽度让给地图" @click="toggleRail(true)">
                <AppIcon name="chevron-left" />
              </button>
            </div>
          </div>
          <div class="rp-tools">
            <div class="rt-search">
              <AppIcon name="search" />
              <input v-model="routeQuery" class="input" placeholder="搜索路线 / 园区" />
            </div>
          </div>
          <div class="rp-body">
            <div
              v-for="route in filteredRoutes"
              :key="route.id"
              class="rt-item"
              :class="{ on: route.id === currentId }"
              @click="selectRoute(route)"
            >
              <b>{{ route.routeName }}</b>
              <div class="rt-sub">{{ route.parkName }} · {{ route.zoneName }}</div>
              <div style="display: flex; align-items: center; gap: 6px; margin-top: 8px">
                <StatusBadge :status="route.status" />
                <span class="tag">{{ route.version }}</span>
                <button
                  class="rt-copy"
                  title="复制为新路线（带出航点、航段与动作）"
                  @click.stop="openNewRoute(route)"
                >
                  <AppIcon name="copy" />
                </button>
                <button
                  class="rt-del"
                  :class="{ blocked: route.usedTaskCount > 0 }"
                  :title="
                    route.usedTaskCount > 0
                      ? `被 ${route.usedTaskCount} 个巡检计划引用，不能删除`
                      : '删除路线模板'
                  "
                  @click.stop="deleteRoute(route)"
                >
                  <AppIcon name="trash" />
                </button>
              </div>
              <div class="rt-meta">
                <span><AppIcon name="waypoint" />{{ route.pointCount }} 点</span>
                <span><AppIcon name="route" />{{ (route.distanceM / 1000).toFixed(2) }} km</span>
                <span><AppIcon name="clock" />{{ Math.ceil(route.durationS / 60) }} min</span>
              </div>
              <div class="rt-sub" style="margin-top: 7px">
                {{ route.usedTaskCount ? `被 ${route.usedTaskCount} 个任务引用` : "暂无任务引用" }}
                · {{ route.updatedAt.slice(5, 16) }} 更新
              </div>
            </div>
            <div v-if="!filteredRoutes.length" class="empty-box" style="padding: 24px 0">
              未找到路线
            </div>
          </div>
          <div class="rp-foot">
            <button class="rt-new" @click="openNewRoute()">
              <AppIcon name="plus" />新建路线模板
            </button>
          </div>
        </div>
      </div>

      <!-- 密度是**累加**的：dense-2 也要带 dense-1 的规则（收「模拟执行」、图标 26px），
           只挂 dense-2 会把这些全丢掉 —— 那样第二档反而比第一档更挤。 -->
      <div
        class="rt-col-main"
        :class="{ 'dense-1': toolbarDensity >= 1, 'dense-2': toolbarDensity >= 2 }"
      >
        <div class="rp">
          <!-- 工具条：模式（分段控件）+ 图标工具 + 右侧「模拟执行 / 属性」。
               以前是一排同权重的文字按钮，其中 4~5 个会同时变实心蓝（模式、吸附、底图、标注），
               一眼看过去不知道哪个是「当前状态」、哪个是「一个动作」；折行后还会前后错位。
               现在只有「模式」是实心的，开关型图标用浅底蓝字，动作类全是图标 + 悬停气泡。 -->
          <div ref="toolbarRef" class="rt-toolbar">
            <div class="rt-seg" role="group" aria-label="编辑模式">
              <!-- 「选择」排在前面（与进页面默认模式一致）：默认状态下高亮的那一档
                   在左端，操作员一眼就知道现在点画布不会加点。 -->
              <button
                :class="{ on: mode === 'select' }"
                data-tip="选择：点航点 / 航段编辑属性 · 拖空白平移"
                aria-label="选择"
                @click="mode = 'select'"
              >
                <AppIcon name="eye" /><span class="rt-btn-label">选择</span>
              </button>
              <button
                :class="{ on: mode === 'add' }"
                data-tip="添加航点：点空白追加 · 点航段中间插点 · 拖拽移动"
                aria-label="添加航点"
                @click="mode = 'add'"
              >
                <AppIcon name="plus" /><span class="rt-btn-label">添加航点</span>
              </button>
            </div>

            <div class="rt-tool-group">
              <div class="rt-tool-sep" />

              <button class="rt-tool rt-ico" data-tip="撤销上一步" aria-label="撤销" @click="undo">
                <AppIcon name="undo" />
              </button>
              <button
                class="rt-tool rt-ico"
                :class="{ on: snap }"
                :data-tip="snap ? '道路吸附：开（点击关闭）' : '道路吸附：关（点击开启）'"
                aria-label="道路吸附"
                @click="snap = !snap"
              >
                <AppIcon name="magnet" />
              </button>
              <button
                v-if="hasRaster"
                class="rt-tool rt-ico"
                :class="{ on: rasterVisible }"
                :disabled="!raster"
                data-tip="真实地图（ROS 栅格底图）"
                aria-label="真实地图"
                @click="rasterVisible = !rasterVisible"
              >
                <AppIcon name="layers" />
              </button>
              <!-- 中台「标注」点位：只读展示（垃圾桶 / 消防栓 / 灭火器 / 其他）。
                   按钮不藏在「真实地图」开关后面：标了点的图一进来就能看到有 N 个标注，
                   点一下同时把底图打开（标注是画在底图上的，光有点没有图没意义）。 -->
              <button
                v-if="raster && mapMarkers.length"
                class="rt-tool rt-ico"
                :class="{ on: rasterVisible && markersVisible }"
                :data-tip="`中台标注点位 ${mapMarkers.length} 个（垃圾桶 / 消防栓 / 灭火器 / 其他）：点击显示 / 隐藏，会同时打开真实地图`"
                aria-label="中台标注点位"
                @click="toggleMarkers"
              >
                <AppIcon name="pin" />
                <span class="rt-badge">{{ mapMarkers.length }}</span>
              </button>

              <div class="rt-tool-sep" />

              <button
                class="rt-tool rt-ico"
                data-tip="顺序优化：按最近邻重排航点（可撤销）"
                aria-label="顺序优化"
                @click="optimizeRoute"
              >
                <AppIcon name="shuffle" />
              </button>
              <button
                v-if="hasManualHeading"
                class="rt-tool rt-ico"
                :data-tip="`全部自动朝向：把 ${manualHeadingCount} 个手动角度的航点改成朝向下一个航点（可撤销）`"
                aria-label="全部自动朝向"
                @click="makeAllHeadingsAuto"
              >
                <AppIcon name="compass" />
              </button>
              <button
                class="rt-tool rt-ico"
                :disabled="selType !== 'leg' || isReturnLeg"
                data-tip="中间插点：在选中航段中间插入一个途经航点（原段任务留在前半段）"
                aria-label="中间插点"
                @click="insertPointAtSelectedLegCenter"
              >
                <AppIcon name="waypoint" />
              </button>
              <button
                class="rt-tool rt-ico"
                :disabled="livePicking"
                data-tip="实时打点：按设备当前上报的实时位置与朝向打点（新点「到点朝向」取设备当前朝向），贴在航线上就插进最近的航段（靠近末尾或离航线太远则追加到末尾；两者都贴上时会让你选）"
                aria-label="实时打点"
                @click="addLiveWaypoint"
              >
                <AppIcon name="locate" />
              </button>
              <button
                class="rt-tool rt-ico danger"
                data-tip="删除选中航点"
                aria-label="删除航点"
                @click="deletePoint"
              >
                <AppIcon name="trash" />
              </button>
            </div>

            <div class="rt-toolbar-end">
              <button
                class="rt-tool"
                :class="{ on: simActive }"
                :data-tip="simActive ? '停止执行模拟' : '在地图上按顺序走一遍这条路线'"
                :aria-label="simActive ? '停止模拟' : '模拟执行'"
                @click="startSimulation"
              >
                <AppIcon :name="simActive ? 'pause' : 'play'" />
                <span class="rt-btn-label">{{ simActive ? "停止模拟" : "模拟执行" }}</span>
              </button>
              <button
                class="rt-tool rt-ico"
                :class="{ on: !propCollapsed }"
                :data-tip="propCollapsed ? '展开右侧属性面板' : '收起右侧属性面板，把宽度让给地图'"
                aria-label="属性面板"
                @click="toggleProp"
              >
                <AppIcon name="settings" />
              </button>
            </div>
          </div>

          <div class="rt-canvas">
            <svg
              ref="canvasRef"
              viewBox="0 0 800 460"
              :class="{ 'select-mode': mode === 'select', panning }"
              role="img"
              aria-label="巡检路线编辑画布"
              @click="onCanvasClick"
              @pointerdown.capture="onPinchDown"
              @pointermove.capture="onPinchMove"
              @pointerup.capture="onPinchUp"
              @pointercancel.capture="onPinchUp"
              @pointerdown="onCanvasDown"
              @pointermove="onCanvasMove"
              @pointerup="onCanvasUp"
              @pointercancel="onCanvasUp"
              @pointerleave="insertPreview = null"
              @wheel.prevent="onWheel"
            >
              <!-- 缩放 / 平移只作用在这层：内部一律是 800×460 的内容坐标 -->
              <g class="rt-view" :transform="viewTransform">
                <RouteBaseMap />
                <template v-if="rasterVisible && raster && rasterRect">
                  <rect width="800" height="460" fill="#0b1220" />
                  <image
                    :href="raster.image"
                    :x="rasterRect.x"
                    :y="rasterRect.y"
                    :width="rasterRect.width"
                    :height="rasterRect.height"
                    preserveAspectRatio="none"
                  />
                </template>
                <!-- 中台「标注」点位：栅格像素 → 画布坐标（与底图同一个 rasterRect 比例）。
                     尺寸走 markerScale 反向缩放 ≈ 屏幕上恒定大小，放大后不会变成大圆盖住航段；
                     pointer-events 关掉：添加模式下点画布是加航点，别被图标吃掉。 -->
                <g v-if="rasterVisible && markersVisible" id="mapMarkerLayer" pointer-events="none">
                  <g
                    v-for="marker in markerPoints"
                    :key="`map-marker-${marker.id}`"
                    :transform="`translate(${marker.cx},${marker.cy}) scale(${markerScale})`"
                  >
                    <title>{{ markerLabel(marker) }}</title>
                    <circle r="7.5" fill="#fff" :stroke="markerMeta(marker.markerType).color" stroke-width="1.6" />
                    <text
                      y="2.6"
                      font-size="8"
                      text-anchor="middle"
                      font-weight="700"
                      :fill="markerMeta(marker.markerType).color"
                    >
                      {{ markerMeta(marker.markerType).glyph }}
                    </text>
                  </g>
                </g>
                <g id="routeLayer">
                  <template v-for="(leg, index) in draft.data.legs" :key="`leg-${index}`">
                    <template v-if="draft.data.points[index] && draft.data.points[index + 1]">
                      <line
                        :x1="canvasPoints[index].cx"
                        :y1="canvasPoints[index].cy"
                        :x2="canvasPoints[index + 1].cx"
                        :y2="canvasPoints[index + 1].cy"
                        :stroke="selType === 'leg' && selIdx === index ? '#f59e0b' : '#0284c7'"
                        :stroke-width="
                          selType === 'leg' && selIdx === index
                            ? 5
                            : insertPreview?.index === index
                              ? 4
                              : 3
                        "
                        stroke-dasharray="9 7"
                        :opacity="
                          selType === 'leg' && selIdx === index
                            ? 1
                            : insertPreview?.index === index
                              ? 1
                              : 0.85
                        "
                        vector-effect="non-scaling-stroke"
                      />
                      <!-- 箭头单独画：marker 会跟着画布放大，这里按屏幕尺寸反向缩放 -->
                      <path
                        :d="legArrowPath(canvasPoints[index], canvasPoints[index + 1])"
                        fill="none"
                        :stroke="selType === 'leg' && selIdx === index ? '#f59e0b' : '#0284c7'"
                        :stroke-width="selType === 'leg' && selIdx === index ? 2.6 : 2"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        :opacity="selType === 'leg' && selIdx === index ? 1 : 0.85"
                        vector-effect="non-scaling-stroke"
                        pointer-events="none"
                      />
                      <!-- 命中带只在「选择」模式存在：添加模式下点线段是**插入航点**
                           （几何判定见 `legAt`），留着这条 18 内容像素宽的透明带会把
                           远处的点击也吃掉，而且它跟着缩放变宽 -->
                      <line
                        v-if="mode === 'select'"
                        class="leg-hit"
                        :x1="canvasPoints[index].cx"
                        :y1="canvasPoints[index].cy"
                        :x2="canvasPoints[index + 1].cx"
                        :y2="canvasPoints[index + 1].cy"
                        vector-effect="non-scaling-stroke"
                        @click.stop="onLegClick(index)"
                      />
                      <g
                        v-if="screenGap(canvasPoints[index], canvasPoints[index + 1]) >= LEG_BADGE_MIN_GAP"
                        class="leg-badge"
                        style="cursor: pointer"
                        :transform="`translate(${(canvasPoints[index].cx + canvasPoints[index + 1].cx) / 2},${(canvasPoints[index].cy + canvasPoints[index + 1].cy) / 2 - 17}) scale(${labelScale})`"
                        @click.stop="onLegClick(index)"
                      >
                        <rect
                          x="-20"
                          y="-8"
                          width="40"
                          height="16"
                          rx="5"
                          :fill="selType === 'leg' && selIdx === index ? '#f59e0b' : '#fff'"
                          :stroke="selType === 'leg' && selIdx === index ? '#f59e0b' : '#cfe3f2'"
                        />
                        <text
                          x="0"
                          y="3"
                          font-size="9.5"
                          :fill="selType === 'leg' && selIdx === index ? '#fff' : '#0369a1'"
                          text-anchor="middle"
                          font-weight="700"
                        >
                          {{ leg.actions.length }} 项
                        </text>
                      </g>
                    </template>
                  </template>

                  <template
                    v-if="
                      draft.data.loop === '闭环' &&
                      draft.data.returnLeg &&
                      draft.data.points.length > 2
                    "
                  >
                    <line
                      :x1="canvasPoints[draft.data.points.length - 1].cx"
                      :y1="canvasPoints[draft.data.points.length - 1].cy"
                      :x2="canvasPoints[0].cx"
                      :y2="canvasPoints[0].cy"
                      :stroke="selType === 'leg' && isReturnLeg ? '#f59e0b' : '#94a3b8'"
                      stroke-width="2.4"
                      stroke-dasharray="4 7"
                      opacity=".85"
                    />
                    <line
                      v-if="mode === 'select'"
                      class="leg-hit"
                      :x1="canvasPoints[draft.data.points.length - 1].cx"
                      :y1="canvasPoints[draft.data.points.length - 1].cy"
                      :x2="canvasPoints[0].cx"
                      :y2="canvasPoints[0].cy"
                      vector-effect="non-scaling-stroke"
                      @click.stop="onLegClick(draft.data.legs.length)"
                    />
                    <g
                      v-if="
                        screenGap(
                          canvasPoints[draft.data.points.length - 1],
                          canvasPoints[0]
                        ) >= LEG_BADGE_MIN_GAP
                      "
                      class="leg-badge"
                      style="cursor: pointer"
                      :transform="`translate(${(canvasPoints[draft.data.points.length - 1].cx + canvasPoints[0].cx) / 2},${(canvasPoints[draft.data.points.length - 1].cy + canvasPoints[0].cy) / 2 - 2}) scale(${labelScale})`"
                      @click.stop="onLegClick(draft.data.legs.length)"
                    >
                      <rect
                        x="-18"
                        y="-8"
                        width="36"
                        height="16"
                        rx="5"
                        fill="#fff"
                        stroke="#cbd5e1"
                      />
                      <text
                        x="0"
                        y="3"
                        font-size="9.5"
                        fill="#64748b"
                        text-anchor="middle"
                        font-weight="700"
                      >
                        返航
                      </text>
                    </g>
                  </template>

                  <!-- 添加模式：光标贴着航段时提示「点这里会插在这」。只影响显示，不落库；
                       半径按屏幕像素（markerScale 反向缩放），放大后不会变成大圆盖住航段 -->
                  <g
                    v-if="insertPreview && !insertPreview.onReturn"
                    pointer-events="none"
                    :transform="`translate(${insertPreview.x},${insertPreview.y}) scale(${markerScale})`"
                  >
                    <circle
                      r="10"
                      fill="#fff"
                      stroke="#0ea5e9"
                      stroke-width="2"
                      stroke-dasharray="4 3"
                    />
                    <path
                      d="M-4.5 0H4.5M0-4.5V4.5"
                      stroke="#0ea5e9"
                      stroke-width="2"
                      stroke-linecap="round"
                    />
                  </g>

                  <!-- 航点标记：半径按**屏幕像素**取值（外层 markerScale 反向缩放）。
                       放大只拉开间距，圆点不跟着变成 40px 的大圆盖住相邻点；名称牌按
                       屏幕密度自动隐藏（labelVisible），否则窄路线上全是白块互相盖住。 -->
                  <g
                    v-for="(point, index) in draft.data.points"
                    :key="`point-${index}`"
                    class="wp-hit"
                    style="cursor: pointer"
                    :opacity="point.skip ? 0.45 : 1"
                    :transform="`translate(${canvasPoints[index].cx},${canvasPoints[index].cy}) scale(${markerScale})`"
                    @pointerenter="hoverIdx = index"
                    @pointerleave="hoverIdx = null"
                    @pointerdown="onPointDown($event, index)"
                    @click.stop="onPointClick($event, index)"
                    @dblclick.stop="focusPoint(index)"
                  >
                    <!-- 隐形的点击区：18px 屏幕半径，两个点叠得很近时由「取最近」定夺 -->
                    <circle r="14" fill="transparent" pointer-events="all" />
                    <!-- 到点朝向：地图 +X 为 0°、逆时针为正；画布 y 轴向下，所以 SVG
                         里的旋转角取负。只转显示，不影响保存 / 下发的坐标与角度。 -->
                    <g :transform="`rotate(${-headingOf(draft.data, index)})`" opacity="0.9">
                      <line
                        x1="11"
                        y1="0"
                        x2="20"
                        y2="0"
                        :stroke="!batchMode && selType === 'point' && selIdx === index ? '#f59e0b' : '#0ea5e9'"
                        stroke-width="2"
                        stroke-linecap="round"
                      />
                      <path
                        d="M20 0 l-5 -3 v6 z"
                        :fill="!batchMode && selType === 'point' && selIdx === index ? '#f59e0b' : '#0ea5e9'"
                      />
                    </g>
                    <circle
                      v-if="!batchMode && selType === 'point' && selIdx === index"
                      r="16"
                      fill="none"
                      stroke="#f59e0b"
                      stroke-width="1.8"
                      stroke-dasharray="3.5 2.5"
                    />
                    <circle
                      v-if="batchMode && isBatchSelected(index)"
                      r="16"
                      fill="none"
                      stroke="#0d9488"
                      stroke-width="2"
                      stroke-dasharray="3 2.5"
                    />
                    <circle r="10" fill="#fff" :stroke="pointColor(index)" stroke-width="2" />
                    <circle r="5" :fill="pointColor(index)" />
                    <text
                      y="2.5"
                      font-size="7"
                      fill="#fff"
                      text-anchor="middle"
                      font-weight="700"
                    >
                      {{ index + 1 }}
                    </text>
                    <g
                      v-if="labelVisible(index)"
                      :transform="`translate(0,${index % 2 ? -24 : 22}) scale(${labelScale / markerScale})`"
                    >
                      <rect
                        x="-46"
                        y="-9"
                        width="92"
                        height="18"
                        rx="5"
                        fill="#fff"
                        :stroke="
                          batchMode
                            ? isBatchSelected(index)
                              ? '#0d9488'
                              : '#e2e8f0'
                            : selType === 'point' && selIdx === index
                              ? '#f59e0b'
                              : '#e2e8f0'
                        "
                      />
                      <text
                        y="3.5"
                        font-size="9.5"
                        fill="#334155"
                        text-anchor="middle"
                        font-weight="600"
                      >
                        {{ point.name.length > 9 ? `${point.name.slice(0, 9)}…` : point.name }}
                      </text>
                    </g>
                  </g>

                  <text
                    v-if="!draft.data.points.length"
                    x="400"
                    y="230"
                    font-size="14"
                    fill="#94a3b8"
                    text-anchor="middle"
                  >
                    {{ mode === 'add' ? '点击画布添加第一个航点' : '还没有航点：先切到「添加航点」再点画布' }}
                  </text>

                  <g v-if="simActive && simDog" :transform="`translate(${simDog.x},${simDog.y})`" class="sim-dog">
                    <circle r="15" fill="#06b6d4" opacity=".22" />
                    <circle r="9" fill="#fff" stroke="#0284c7" stroke-width="2.5" />
                    <circle r="4" fill="#0284c7" />
                  </g>
                </g>
              </g>
            </svg>
            <!-- 画布上只留「坐标不可用」这条警告：图例 / 缩放原来压在地图右上、右下角，
                 那正是航点常落的位置（添加模式下直接盖住要点的点）。图例收进底栏的悬停
                 气泡，缩放条也搬到底栏，画布四角彻底干净。 -->
            <div v-if="draft && !coordReady" class="rt-canvas-warn">
              <AppIcon name="warn" />
              示意坐标系（该地图没有真实 ROS 地图包）：可编排但不能下发，请先发布真实地图基线
            </div>
          </div>

          <!-- 操作提示放在画布外面：原来那块白底浮层压在画布左上角，地图一打开就盖住
               航点（添加模式还常常正好盖住要点的位置），现在挪成画布下面的一行说明。
               一行三块：提示（可省略号截断）· 缩放 · 底图状态 + 图例气泡。 -->
          <div class="rt-canvas-foot">
            <span class="cf-hint">
              <AppIcon name="info" />
              <span class="cf-hint-text">
                <template v-if="mode === 'add'">
                  点空白追加航点 · 点航段中间插点 · 拖拽航点移动 · 滚轮 / 双指缩放 · 拖空白平移
                </template>
                <template v-else>
                  点航点 / 航段编辑属性 · [ / ] 切换航段 · 双击航点放大定位 · 滚轮 / 双指缩放 ·
                  拖空白平移
                </template>
              </span>
            </span>
            <div class="cf-tools">
              <div class="rt-zoom">
                <button title="缩小" :disabled="zoom <= ZOOM_MIN" @click="zoomBy(0.8)">−</button>
                <span class="lv">{{ zoomPct }}%</span>
                <button title="放大" :disabled="zoom >= ZOOM_MAX" @click="zoomBy(1.25)">+</button>
                <button class="fit" title="恢复 100% 并居中" @click="resetView">
                  <AppIcon name="maximize" />适配
                </button>
                <button
                  class="fit"
                  :disabled="selType !== 'point'"
                  title="放大到选中的航点（也可双击航点）"
                  @click="focusSelected"
                >
                  <AppIcon name="pin" />定位
                </button>
              </div>
              <span class="cf-state" :class="{ raster: rasterVisible && raster }">
                {{ rasterVisible && raster ? "ROS 栅格底图" : "示意图底图" }}
              </span>
              <div class="cf-legend">
                <button class="cf-legend-btn" title="图例：起点 / 途经航点 / 终点 / 当前选中">
                  <AppIcon name="info" />图例
                </button>
                <div class="cf-legend-pop">
                  <span><i style="background: #0d9488" />起点</span>
                  <span><i style="background: #0284c7" />途经航点</span>
                  <span><i style="background: #0f172a" />终点</span>
                  <span><i style="background: #f59e0b" />当前选中</span>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div class="rp rt-tl-card">
          <div class="rp-head">
            <!-- 标题栏整块可点：收起态只露这一行，点它展开（箭头按钮同样可切） -->
            <button
              type="button"
              class="rt-tl-head"
              :aria-expanded="timelineOpen"
              :title="timelineOpen ? '收起执行时序' : '展开执行时序'"
              @click="toggleTimeline"
            >
              <b><AppIcon name="activity" />执行时序</b>
              <span v-if="timelineOpen && !batchMode" class="card-sub">
                到达航点 → 执行点动作 → 行进段持续任务 → 下一航点
              </span>
              <span v-else-if="!timelineOpen" class="rt-tl-count">
                {{ timelineSteps().length }} 步
              </span>
            </button>
            <div class="rp-head-actions rt-batch-actions">
              <template v-if="batchMode">
                <span class="rt-batch-count">已选 {{ batchSelected.length }}</span>
                <button
                  class="rt-mini-btn"
                  title="全选所有航点"
                  @click="selectAllBatch"
                >
                  全选
                </button>
                <button
                  class="rt-mini-btn"
                  title="清空当前选择"
                  @click="clearBatchSelection"
                >
                  清空
                </button>
                <button
                  class="rt-mini-btn"
                  :disabled="!batchSelected.length"
                  title="批量设置跳过航点：标记不下发 / 取消跳过（编辑器里仍保留点位）"
                  @click="openSkipDialog"
                >
                  跳过
                </button>
                <button
                  class="rt-mini-btn primary"
                  :disabled="!batchSelected.length"
                  title="按已选航点批量设置 AI 识别（可补缺 / 修改 / 替换 / 删除）"
                  @click="openBatchDialog()"
                >
                  <AppIcon name="scan" />批量设置 AI
                </button>
                <button class="rt-mini-btn" title="退出批量选择" @click="exitBatchMode">
                  退出
                </button>
              </template>
              <button
                v-else
                class="rt-card-toggle"
                title="批量设置 AI 识别：进入多选，在执行时序里勾选目标航点"
                aria-label="批量设置 AI 识别"
                @click="enterBatchMode"
              >
                <AppIcon name="list" />
              </button>
              <button
                class="rt-card-toggle"
                :title="timelineOpen ? '收起执行时序' : '展开执行时序'"
                @click="toggleTimeline"
              >
                <AppIcon :name="timelineOpen ? 'chevron-down' : 'chevron-right'" />
              </button>
            </div>
          </div>
          <div v-show="timelineOpen" class="rt-timeline">
            <div
              v-for="step in timelineSteps()"
              :key="step.index"
              class="rt-step"
              :class="{
                active:
                  !batchMode &&
                  ((simActive && simIndex === step.index) ||
                    (!simActive && selType === 'point' && selIdx === step.index)),
                'batch-on': batchMode && isBatchSelected(step.index)
              }"
              style="cursor: pointer"
              @click="onTimelineStepClick(step.index, $event)"
            >
              <div class="rt-step-top">
                <input
                  v-if="batchMode"
                  class="rt-step-chk"
                  type="checkbox"
                  :checked="isBatchSelected(step.index)"
                  :aria-label="`选择航点 P${step.index + 1}`"
                  @click.stop
                  @change="setBatchPointSelected(step.index, ($event.target as HTMLInputElement).checked)"
                />
                <div class="dot">{{ step.index + 1 }}</div>
              </div>
              <b>{{ step.point.name }}</b>
              <span
                >{{ step.point.actions.length }} 项点动作 · 停留 {{ step.point.dwell }}s · 机身
                {{ step.heading }}°{{ step.auto ? "（自动朝向）" : "" }} · 异常：{{ step.fail
                }}{{ step.skip ? " · 已跳过（不下发）" : "" }}</span
              >
              <button
                v-if="!step.isLast"
                type="button"
                class="rt-step-leg"
                :class="{ on: selType === 'leg' && selIdx === step.index }"
                :disabled="batchMode"
                style="color: #0284c7"
                :title="`选中航段 S${step.index + 1}（P${step.index + 1} → P${step.index + 2}）：窄路线上画布点不中段时从这里进`"
                @click.stop="onTimelineLegClick(step.index)"
              >
                ↓ 段 {{ step.index + 1 }}：{{ step.legActions }} 项行进任务
              </button>
              <button
                v-else-if="draft.data.loop === '闭环'"
                type="button"
                class="rt-step-leg"
                :class="{ on: selType === 'leg' && isReturnLeg }"
                :disabled="batchMode"
                style="color: #64748b"
                title="选中闭环返航段（只参与显示与里程估算）"
                @click.stop="onTimelineLegClick(draft.data.legs.length)"
              >
                ↓ 闭环返航
              </button>
              <span v-else style="color: #64748b">↓ 闭环返航</span>
            </div>
            <div v-if="!draft.data.points.length" class="empty-box" style="padding: 18px 0">
              暂无航点，请在画布上添加
            </div>
          </div>
        </div>
      </div>

      <div class="rt-col-prop">
        <div class="rp rt-prop-panel">
          <div class="rp-head">
            <b><AppIcon name="settings" />属性配置</b>
            <div class="rp-head-actions">
              <span class="tag blue">{{ draft.routeCode }}</span>
              <button
                type="button"
                class="rt-back-map"
                title="回到编辑器地图（继续点选 / 拖航点）"
                @click="scrollToMapOnMobile"
              >
                <AppIcon name="route" />地图
              </button>
            </div>
          </div>
          <div class="rt-tabs">
            <button class="rt-tab" :class="{ on: activeTab === 'point' }" @click="setTab('point')">
              <AppIcon name="waypoint" />航点属性
            </button>
            <button class="rt-tab" :class="{ on: activeTab === 'leg' }" @click="setTab('leg')">
              <AppIcon name="route" />航段任务
            </button>
          </div>

          <!-- 模型包被删 / 改名：板端不会跑这个动作（老平台甚至会换一个模型跑），
               所以必须在这里就说清楚是哪几个点，不能等任务跑完才发现。 -->
          <div v-if="staleAiActions.length" class="rt-hint bad">
            <b><AppIcon name="warn" />本路线有 {{ staleAiActions.length }} 个「AI 识别」动作
              引用了板端已不存在的模型包</b>
            <div style="margin-top: 4px">
              按<b>平台 AI 模型库</b>（各设备上报的板端目录汇总）检查；多狗各有各的模型包，
              执行时按实际下发那只狗的目录解析，缺的会跳过并写任务时间线。
            </div>
            <div style="margin-top: 4px">
              <div v-for="(item, index) in staleAiActions" :key="`stale-${index}`">
                {{ item.label }} · {{ item.scene }}
              </div>
            </div>
            <div style="margin-top: 4px">
              这些动作<b>不会执行</b>（平台不会再拿别的模型顶替），请逐条「修改」重选识别场景。
            </div>
          </div>

          <!-- 停留时长 < 航点录像时长：客户端实际停留取两者较长的，保存前会拦下来。 -->
          <div v-if="holdConflicts.length" class="rt-hint bad">
            <b><AppIcon name="warn" />本路线有 {{ holdConflicts.length }} 个航点的停留时长短于航点录像时长</b>
            <div style="margin-top: 4px">
              <div v-for="item in holdConflicts" :key="`hold-${item.index}`">
                P{{ item.index + 1 }}「{{ item.name || "未命名" }}」停留 {{ item.dwell }}s &lt; 录像 {{ item.record }}s
              </div>
            </div>
            <div style="margin-top: 4px">
              客户端实际停留按两者较长的算（会一直等到录完）；请把停留时长调到 ≥ 录像时长，
              或把录像时长调小到 ≤ 停留时长（否则保存会被拦截）。
            </div>
          </div>

          <div class="rt-prop">
            <template v-if="activeTab === 'point'">
              <template v-if="selectedPoint">
                <FoldSection
                  :open="pointFoldOpen.prop"
                  :title="`航点 P${selIdx + 1} · 导航参数`"
                  icon="waypoint"
                  @update:open="setPointFoldOpen('prop', $event)"
                >
                  <button
                    v-if="selIdx < legSlotCount"
                    type="button"
                    class="rt-mini-btn"
                    style="margin-bottom: 10px"
                    :title="
                      selIdx === draft.data.legs.length
                        ? '选中本点之后的闭环返航段'
                        : `选中本点之后的航段 S${selIdx + 1}（P${selIdx + 1} → P${selIdx + 2}）`
                    "
                    @click="selectLeg(selIdx)"
                  >
                    <AppIcon name="route" />
                    {{ selIdx === draft.data.legs.length ? "选中闭环返航段" : `选中此点之后的航段 S${selIdx + 1} ›` }}
                  </button>
                  <div class="rt-field">
                    <label>航点名称</label>
                    <input v-model="selectedPoint.name" class="input" />
                  </div>
                  <div class="rt-field">
                    <label>航点坐标</label>
                    <input v-model.number="selectedPoint.x" class="input mono" type="number" step="0.05" />
                    <input v-model.number="selectedPoint.y" class="input mono" type="number" step="0.05" />
                  </div>
                  <div class="rt-field">
                    <label>坐标系</label>
                    <span class="muted" style="font-size: 11px">
                      {{ mapFrame.schematic ? "示意坐标（无真实地图包，不可下发）" : `地图米 · ${mapFrame.resolution} m/px` }}
                    </span>
                  </div>
                  <div class="rt-field">
                    <label>
                      跳过航点
                      <span
                        style="display: inline-flex; align-items: center; margin-left: 4px; color: var(--muted); cursor: help; vertical-align: -2px"
                        title="勾选后，任务下发时这个航点（连同到点动作与它出发的航段任务）会被剔除，前一个航点直接前往下一个航点；编辑器里仍保留它，方便临时停用 / 启用。与「异常策略：跳过继续」不同，那是运行期失败后的兜底。"
                        aria-label="跳过该航点说明"
                      >
                        <AppIcon name="info" :size="13" />
                      </span>
                    </label>
                    <label class="chk" title="勾选后任务下发时不下发这个航点">
                      <input v-model="selectedPoint.skip" type="checkbox" />
                      不下发这个航点
                    </label>
                  </div>
                  <div class="rt-field">
                    <label>
                      停留时长
                      <span
                        style="display: inline-flex; align-items: center; margin-left: 4px; color: var(--muted); cursor: help; vertical-align: -2px"
                        title="到点停留秒数。本体「等待」动作固定 2 s，平台按 2 s 粒度重复下发（6 s → 3 次等待），单点上限 300 s；配了航点录像时必须 ≥ 录像时长，否则保存会被拦截"
                        aria-label="停留时长说明"
                      >
                        <AppIcon name="info" :size="13" />
                      </span>
                    </label>
                    <input
                      v-model.number="selectedPoint.dwell"
                      class="input"
                      type="number"
                      min="0"
                      step="2"
                    />
                    <span class="muted" style="font-size: 11px">s（2 s 粒度）</span>
                  </div>
                  <div
                    v-if="selectedPointHoldConflict"
                    class="rt-hint bad"
                    style="margin: 2px 0 0"
                  >
                    本点有 {{ selectedPointHoldConflict.record }}s 航点录像，停留时长需
                    ≥ {{ selectedPointHoldConflict.record }}s（否则保存会被拦截）
                  </div>
                  <div class="rt-field">
                    <label>到点朝向</label>
                    <select
                      class="input"
                      :value="headingModeOf(selectedPoint)"
                      @change="
                        setHeadingMode(
                          ($event.target as HTMLSelectElement).value === 'auto' ? 'auto' : 'manual'
                        )
                      "
                    >
                      <option value="auto">自动（朝向下一个航点）</option>
                      <option value="manual">手动指定角度</option>
                    </select>
                  </div>
                  <div v-if="headingModeOf(selectedPoint) === 'auto'" class="rt-field">
                    <label>生效偏航角</label>
                    <span class="mono">{{ selectedHeading }}°</span>
                    <span class="muted" style="font-size: 11px">
                      {{
                        selIdx === draft.data.points.length - 1 && draft.data.loop !== "闭环"
                          ? "最后一个航点：保持进站方向"
                          : "朝向下一个航点，随航点位置自动变"
                      }}
                    </span>
                  </div>
                  <div v-else class="rt-field">
                    <label>
                      机身偏航角
                      <span
                        style="display: inline-flex; align-items: center; margin-left: 4px; color: var(--muted); cursor: help; vertical-align: -2px"
                        title="到点后机身转头对准的偏航角（度），0° = 地图 +X 方向（建图出发时的朝向）；下发为本体路径点的 orientation 四元数。整条路线改回自动朝向可用画布工具栏「全部自动朝向」。"
                        aria-label="机身偏航角说明"
                      >
                        <AppIcon name="info" :size="13" />
                      </span>
                    </label>
                    <input
                      v-model.number="selectedPoint.heading"
                      class="input"
                      type="number"
                      min="0"
                      max="360"
                    />
                    <span class="muted" style="font-size: 11px">° 到点转头</span>
                  </div>
                  <div class="rt-field">
                    <label>
                      异常策略
                      <span
                        style="display: inline-flex; align-items: center; margin-left: 4px; color: var(--muted); cursor: help; vertical-align: -2px"
                        :title="failPolicyTitle"
                        aria-label="异常策略说明"
                      >
                        <AppIcon name="info" :size="13" />
                      </span>
                    </label>
                    <select
                      class="input"
                      :value="selectedFailPolicy.mode"
                      @change="setFailMode(($event.target as HTMLSelectElement).value as FailMode)"
                    >
                      <option v-for="item in FAIL_POLICY_OPTIONS" :key="item.value" :value="item.value">
                        {{ item.label }}
                      </option>
                    </select>
                  </div>
                  <div v-if="selectedFailPolicy.mode === 'retry'" class="rt-field">
                    <label>重试次数</label>
                    <input
                      class="input"
                      type="number"
                      min="1"
                      :max="FAIL_MAX_RETRIES"
                      :value="selectedFailPolicy.retries"
                      title="这个航点最多重跑几次（含前往它的那一段）；用完了按「终止任务」处理"
                      @change="setFailRetries(($event.target as HTMLInputElement).value)"
                    />
                    <span class="muted" style="font-size: 11px">次（1~{{ FAIL_MAX_RETRIES }}）</span>
                  </div>
                </FoldSection>

                <FoldSection
                  :open="pointFoldOpen.action"
                  :title="`该点执行动作（${pointActions.length}）`"
                  icon="task"
                  @update:open="setPointFoldOpen('action', $event)"
                >
                  <template #actions>
                    <button
                      type="button"
                      class="rt-mini-btn"
                      title="添加航点动作"
                      @click="openActionDialog('point')"
                    >
                      <AppIcon name="plus" />添加
                    </button>
                  </template>
                  <div v-for="(action, index) in pointActions" :key="`pa-${index}`" class="act-card">
                    <div class="act-top">
                      <span class="act-ico" :class="actionMeta(action.type).tone">
                        <AppIcon :name="actionMeta(action.type).icon" />
                      </span>
                      <b>{{ action.type }}</b>
                      <button
                        v-if="isAiActionOf(action)"
                        class="btn sm ghost icon"
                        title="批量应用：把这套 AI 配置带入批量设置（在执行时序多选目标航点后应用）"
                        @click="openBatchFromAction('point', action)"
                      >
                        <AppIcon name="layers" />
                      </button>
                      <button
                        class="btn sm ghost icon"
                        title="修改"
                        @click="openActionDialog('point', index)"
                      >
                        <AppIcon name="edit" />
                      </button>
                      <button class="btn sm ghost icon" title="删除" @click="removeAction('point', index)">
                        <AppIcon name="trash" />
                      </button>
                    </div>
                    <div class="act-kv">
                      <div>参数：<b>{{ action.param || "—" }}</b></div>
                      <div>
                        触发：<b>{{ action.trigger || "到达即执行" }}</b> · 阈值：<b>{{ action.threshold || "—" }}</b>
                      </div>
                      <div>失败：<b>重试 {{ action.retry || 1 }} 次</b></div>
                      <div v-if="isAiActionOf(action)">
                        检测类型：<b>{{ actionCheckTypeLabel(action) }}</b>
                      </div>
                      <div v-if="staleSceneOf(action)" style="color: #b45309">
                        模型包：<b>{{ staleSceneOf(action) }}</b>（板端已不存在，本动作不会执行）
                      </div>
                      <div v-if="actionAiCameraLabel(action)">
                        识别相机：<b>{{ actionAiCameraLabel(action) }}</b>
                      </div>
                      <div v-if="actionLightLabel(action)">
                        灯光：<b>{{ actionLightLabel(action) }}</b>
                      </div>
                      <div v-if="isRecordActionOf(action)">
                        录像：<b>{{ actionRecordLabel(action, "point") }}</b>
                      </div>
                      <div v-if="actionSpeakLabel(action)">
                        语音：<b>{{ actionSpeakLabel(action) }}</b>
                      </div>
                      <div v-if="actionPhotoLabel(action)">
                        拍照：<b>{{ actionPhotoLabel(action) }}</b>
                      </div>
                    </div>
                  </div>
                  <div v-if="!pointActions.length" class="empty-box" style="padding: 16px 0">
                    尚未配置动作
                  </div>
                  <button class="act-add" @click="openActionDialog('point')">
                    <AppIcon name="plus" />添加航点动作
                  </button>
                  <button
                    v-if="selIdx > 0 && (draft.data.points[selIdx - 1]?.actions.length ?? 0) > 0"
                    class="act-add"
                    style="margin-top: 8px; border-style: solid"
                    title="把上一个航点的航点动作（AI 识别 / 拍照 / 语音播报 / 补光 / 红外测温）整份复制到本点"
                    @click="copyPreviousPointActions"
                  >
                    <AppIcon name="file" />复制上一点任务（{{ draft.data.points[selIdx - 1].actions.length }} 项）
                  </button>
                </FoldSection>
              </template>
              <div v-else class="empty-box">请在画布中点选一个航点</div>
            </template>

            <template v-else>
              <template v-if="selectedLeg">
                <div class="rt-sec-title">
                  <span>{{ isReturnLeg ? "闭环返航段" : `航段 S${selIdx + 1} · P${selIdx + 1} → P${selIdx + 2}` }}</span>
                  <span class="leg-switch">
                    <button
                      type="button"
                      class="rt-mini-btn"
                      :disabled="selIdx <= 0"
                      title="上一段（快捷键 [）：航点密集点不中段时用它逐段选"
                      @click="selectAdjacentLeg(-1)"
                    >
                      ‹ 上一段
                    </button>
                    <button
                      type="button"
                      class="rt-mini-btn"
                      :disabled="selIdx >= legSlotCount - 1"
                      title="下一段（快捷键 ]）"
                      @click="selectAdjacentLeg(1)"
                    >
                      下一段 ›
                    </button>
                    <AppIcon name="route" />
                  </span>
                </div>
                <div class="rt-field">
                  <label>段长</label>
                  <input class="input mono" :value="`${isReturnLeg ? legDistance(draft.data.points.length - 1) : legDistance(selIdx)} m`" readonly />
                </div>
                <div class="rt-field">
                  <label>段内速度</label>
                  <input v-model.number="selectedLeg.speed" class="input" type="number" step="0.1" min="0.2" />
                  <span class="muted" style="font-size: 11px">m/s</span>
                </div>

                <div class="rt-sec-title">
                  <span>
                    行进中持续任务（{{ legActions.length }}）
                    <span
                      style="display: inline-flex; align-items: center; margin-left: 4px; color: var(--muted); cursor: help; vertical-align: -2px"
                      title="段任务在两点之间移动期间持续执行（如 AI 识别、录像采集、语音播报），与航点瞬时动作互补。AI 识别在起步（离开起点航点）时开始、到达下一个航点停止；数量核对 / 未检出的结论在窗口关闭时给出。在航段中间插入途经点后，原段任务留在前半段（它跟着起点航点走），要让后半段也跑同一套任务，用上面的「复制上一段任务」。"
                      aria-label="行进中持续任务说明"
                    >
                      <AppIcon name="info" :size="13" />
                    </span>
                  </span><AppIcon name="activity" />
                </div>
                <div v-for="(action, index) in legActions" :key="`la-${index}`" class="act-card">
                  <div class="act-top">
                    <span class="act-ico" :class="actionMeta(action.type).tone">
                      <AppIcon :name="actionMeta(action.type).icon" />
                    </span>
                    <b>{{ action.type }}</b>
                    <button
                      v-if="isAiActionOf(action)"
                      class="btn sm ghost icon"
                      title="批量应用：把这套 AI 配置带入批量设置（在执行时序多选目标航点后应用）"
                      @click="openBatchFromAction('leg', action)"
                    >
                      <AppIcon name="layers" />
                    </button>
                    <button
                      class="btn sm ghost icon"
                      title="修改"
                      @click="openActionDialog('leg', index)"
                    >
                      <AppIcon name="edit" />
                    </button>
                    <button class="btn sm ghost icon" title="删除" @click="removeAction('leg', index)">
                      <AppIcon name="trash" />
                    </button>
                  </div>
                  <div class="act-kv">
                    <div>参数：<b>{{ action.param || "—" }}</b></div>
                    <div>类型：<b>行进过程中持续执行</b></div>
                    <div v-if="isAiActionOf(action)">
                      识别：<b>整段识别 · {{ actionCheckTypeLabel(action) }}</b>
                    </div>
                    <div v-if="staleSceneOf(action)" style="color: #b45309">
                      模型包：<b>{{ staleSceneOf(action) }}</b>（板端已不存在，本动作不会执行）
                    </div>
                    <div v-if="actionAiCameraLabel(action)">
                      识别相机：<b>{{ actionAiCameraLabel(action) }}</b>
                    </div>
                    <div v-if="isRecordActionOf(action)">
                      录像：<b>{{ actionRecordLabel(action, "leg") }}</b>
                    </div>
                    <div v-if="actionLightLabel(action, 'leg')">
                      灯光：<b>{{ actionLightLabel(action, 'leg') }}</b>
                    </div>
                    <div v-if="actionSpeakLabel(action)">
                      语音：<b>{{ actionSpeakLabel(action) }}</b>
                    </div>
                  </div>
                </div>
                <div v-if="!legActions.length" class="empty-box" style="padding: 16px 0">
                  该航段静默通行
                </div>
                <button class="act-add" @click="openActionDialog('leg')">
                  <AppIcon name="plus" />添加行进任务
                </button>
                <button
                  v-if="!isReturnLeg && selIdx > 0 && (draft.data.legs[selIdx - 1]?.actions.length ?? 0) > 0"
                  class="act-add"
                  style="margin-top: 8px; border-style: solid"
                  title="把上一段的段任务（AI 识别 / 录像采集 / 语音播报 / 补光）整份复制到本段"
                  @click="copyPreviousLegActions"
                >
                  <AppIcon name="file" />复制上一段任务（{{ draft.data.legs[selIdx - 1].actions.length }} 项）
                </button>
              </template>
              <div v-else class="empty-box">请在画布中点选一段航段</div>
            </template>
          </div>
        </div>
      </div>
    </div>
    </template>

    <el-dialog v-model="routeDialog" title="新建巡检路线" width="600px">
      <div class="form-grid">
        <div class="field" style="grid-column: 1 / -1">
          <label>
            复制自现有路线（可选）
            <span
              class="rt-info"
              title="选择后带出该路线的航点、航段与动作（深拷贝，之后互不影响），路线名自动加「副本」；换地图基线会清空复制来的航点，需要按新地图重新编排。"
            >
              <AppIcon name="info" :size="13" />
            </span>
            <span
              v-if="copyFromId && !copyRouteData"
              class="rt-info"
              style="color: #b45309"
              title="原路线的地图基线已不可用，只能复制基础信息，航点与动作需重新编排。"
            >
              <AppIcon name="warn" :size="13" />
            </span>
          </label>
          <select
            class="select"
            :value="copyFromId ?? ''"
            @change="onCopySourceChange(($event.target as HTMLSelectElement).value)"
          >
            <option value="">— 空白新建 —</option>
            <option v-for="route in routes" :key="route.id" :value="route.id">
              {{ route.routeName }} · {{ route.routeCode }} · {{ route.parkName }} ·
              {{ route.pointCount }} 点
            </option>
          </select>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>路线名称 <em>*</em></label>
          <input v-model="routeForm.routeName" class="input" placeholder="例如：B区立体仓库巡检" />
        </div>
        <div class="field">
          <label>所属园区</label>
          <select v-model.number="routeForm.parkId" class="select">
            <option v-for="park in parks" :key="park.id" :value="park.id">{{ park.parkName }}</option>
          </select>
        </div>
        <div class="field">
          <label>巡检区域</label>
          <select v-model="routeForm.zoneId" class="select">
            <option :value="null">— 不指定区域</option>
            <option v-for="zone in zonesOfForm" :key="zone.id" :value="zone.id">{{ zone.zoneName }}</option>
          </select>
          <div v-if="!zonesOfForm.length" class="rt-hint" style="margin: 4px 0 0">
            该园区还未划分巡检区域，可直接编排路线
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>地图版本 <em>*</em> · 创建后冻结引用</label>
          <select v-model="routeForm.mapVersionId" class="select">
            <option value="">该园区无可用基线 · 需先完成建图标定</option>
            <option v-for="map in mapsOfForm" :key="map.id" :value="map.id">
              {{ map.mapName }} · {{ map.id }} · {{ map.status }}
              {{ map.sourceId ? ` · 中台 #${map.sourceId}` : "" }}
            </option>
          </select>
          <div class="rt-hint" style="margin: 6px 0 0">
            候选 = 这个园区**绑定**的地图（含共用别园区的）+ 默认基线；
            要把其它图也放进来，去「园区管理 → 编辑园区 → 地图基线绑定（可多选）」勾上。
          </div>
          <div v-if="!mapsOfForm.length" class="rt-hint" style="margin: 6px 0 0">
            该园区还没有绑定任何地图，创建后无法编排路线：请先到「园区管理」给园区绑定地图。
          </div>
        </div>
        <div class="field">
          <label>默认速度 (m/s)</label>
          <input v-model.number="routeForm.defaultSpeed" class="input" type="number" step="0.1" min="0.2" />
        </div>
        <div class="field">
          <label>初始状态</label>
          <select v-model="routeForm.status" class="select">
            <option>草稿</option>
            <option>已发布</option>
          </select>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>路线说明</label>
          <textarea v-model="routeForm.routeDescription" class="textarea" rows="3" placeholder="描述覆盖点位与巡检目标" />
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="routeDialog = false"><AppIcon name="close" />取消</button>
        <button class="btn primary" @click="createRoute"><AppIcon name="check" />创建路线</button>
      </template>
    </el-dialog>

    <el-dialog v-model="baseDialog" title="编辑路线基础信息" width="600px">
      <div class="form-grid">
        <div class="field" style="grid-column: 1 / -1">
          <label>路线名称</label>
          <input v-model="routeForm.routeName" class="input" />
        </div>
        <div class="field">
          <label>所属园区</label>
          <select v-model.number="routeForm.parkId" class="select">
            <option v-for="park in parks" :key="park.id" :value="park.id">{{ park.parkName }}</option>
          </select>
        </div>
        <div class="field">
          <label>巡检区域</label>
          <select v-model="routeForm.zoneId" class="select">
            <option :value="null">— 不指定区域</option>
            <option v-for="zone in zonesOfForm" :key="zone.id" :value="zone.id">{{ zone.zoneName }}</option>
          </select>
          <div v-if="!zonesOfForm.length" class="rt-hint" style="margin: 4px 0 0">
            该园区还未划分巡检区域，可直接编排路线
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>
            地图基线
            <em v-if="baseMapEditable">*</em>
            <span v-else class="muted">（冻结引用）</span>
          </label>
          <!-- 只有草稿能换基线：换图 = 换坐标系，旧航点不能沿用，保存时会确认后清空重排。
               已发布（以及其它非草稿状态）只显示冻结的那张，要换先把状态改回草稿。 -->
          <template v-if="baseMapEditable">
            <select v-model="routeForm.mapVersionId" class="select">
              <option value="">该园区无可用基线 · 需先完成建图标定</option>
              <option v-if="staleBaselineId" :value="staleBaselineId">
                {{ draftMap?.mapName ?? staleBaselineId }} · {{ staleBaselineId }} · 已不在园区候选里
              </option>
              <option v-for="map in mapsOfForm" :key="map.id" :value="map.id">
                {{ map.mapName }} · {{ map.id }} · {{ map.status }}
                {{ map.sourceId ? ` · 中台 #${map.sourceId}` : "" }}
              </option>
            </select>
            <div class="rt-hint" style="margin: 6px 0 0">
              <b>只有草稿能换基线</b>：换图等于换坐标系，保存时会先确认、再<b>清空航点与全部动作</b>，
              然后在新地图上重新编排；发布后引用冻结。
            </div>
            <div v-if="!mapsOfForm.length" class="rt-hint" style="margin: 6px 0 0">
              该园区还没有绑定任何地图，换不了基线：请先到「园区管理 → 编辑园区 → 地图基线绑定」勾上。
            </div>
          </template>
          <div v-else style="display: flex; align-items: center; gap: 10px; min-height: 34px">
            <MapChip
              :map-id="draft?.mapVersionId ?? null"
              :status="draftMap?.status"
              :fallback="draft?.mapStatus ?? null"
            />
            <span class="muted" style="font-size: 11px">
              已发布后引用冻结，不随园区当前基线变化；要换基线请先把下方状态改回「草稿」保存，
              再回来修改（会清空航点重排）。
            </span>
          </div>
        </div>
        <div class="field">
          <label>默认速度 (m/s)</label>
          <input v-model.number="routeForm.defaultSpeed" class="input" type="number" step="0.1" min="0.2" />
        </div>
        <div class="field">
          <label>状态</label>
          <select v-model="routeForm.status" class="select">
            <option>草稿</option>
            <option>已发布</option>
          </select>
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>路线说明</label>
          <textarea v-model="routeForm.routeDescription" class="textarea" rows="3" />
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="baseDialog = false"><AppIcon name="close" />取消</button>
        <button class="btn primary" @click="saveBaseInfo"><AppIcon name="check" />保存</button>
      </template>
    </el-dialog>

    <el-dialog v-model="skipDialog" title="批量设置跳过航点" width="480px">
      <div class="batch-head">
        <span>已选 {{ batchSelected.length }} 个航点</span>
      </div>
      <div class="form-grid">
        <div class="field" style="grid-column: 1 / -1">
          <label>
            操作方式
            <span
              class="rt-info"
              title="跳过 = 标记为不下发：平台下发任务时剔除这个航点（连同到点动作与出发航段），编辑器里仍保留，方便临时停用 / 启用；取消跳过 = 恢复正常下发。与异常策略「跳过继续」不同，那是运行期失败后的兜底。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div style="display: flex; gap: 18px; flex-wrap: wrap">
            <label class="chk" title="下发时剔除这些航点，编辑器里保留">
              <input v-model="batchSkipMode" type="radio" value="skip" />
              标记为跳过（不下发）
            </label>
            <label class="chk" title="恢复这些航点的正常下发">
              <input v-model="batchSkipMode" type="radio" value="unskip" />
              取消跳过（恢复下发）
            </label>
          </div>
        </div>
        <div class="field" style="grid-column: 1 / -1; margin-bottom: 0">
          <div
            class="rt-hint"
            :class="{ bad: batchSkipPlan.total > 0 && !batchSkipPlan.willChange }"
            style="margin-top: 0; width: 100%"
          >
            <b>预览：</b>{{ batchSkipText }}
          </div>
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="skipDialog = false"><AppIcon name="close" />取消</button>
        <button class="btn primary" :disabled="!batchSkipPlan.willChange" @click="applyBatchSkip">
          <AppIcon name="check" />{{ batchSkipMode === "skip" ? "批量跳过" : "取消跳过" }}
        </button>
      </template>
    </el-dialog>

    <el-dialog
      v-model="batchDialog"
      title="批量设置 AI 识别"
      width="680px"
      class="dialog-scroll dialog-compact"
    >
      <div class="batch-head">
        <span>已选 {{ batchSelected.length }} 个航点</span>
        <label>
          作用对象
          <select :value="batchKind" class="select" style="width: 190px" @change="onBatchKindChange">
            <option value="point">航点动作（到点执行）</option>
            <option value="leg">航段任务（起步到下一个航点）</option>
          </select>
        </label>
        <label
          v-if="batchKind === 'leg' && draft?.data.loop === '闭环' && draft.data.returnLeg"
          class="chk"
          title="闭环路线的返航段也会按同样规则处理"
        >
          <input v-model="batchIncludeReturn" type="checkbox" />含闭环返航段
        </label>
      </div>
      <div class="form-grid">
        <div class="field" style="grid-column: 1 / -1">
          <label>
            操作方式
            <span
              class="rt-info"
              title="「修改」只改已有 AI 动作（可只改勾选字段）；「补缺」只给没有 AI 动作的目标添加；「追加」保留其它模型、同场景已存在则跳过（航点 / 航段都可以配多个模型）；「替换」先删掉目标上全部 AI 动作再加这一套；「删除」按匹配范围移除。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <select v-model="batchOp" class="select">
            <option value="update">修改已有 AI 识别（按匹配条件逐条改）</option>
            <option value="addMissing">仅补缺（没有 AI 识别的目标才添加）</option>
            <option value="append">追加识别模型（同场景已存在则跳过）</option>
            <option value="replaceAll">替换目标上的全部 AI 识别</option>
            <option value="delete">删除匹配的 AI 识别动作</option>
          </select>
        </div>
        <template v-if="batchOp === 'update' || batchOp === 'delete'">
          <div class="field">
            <label>匹配范围</label>
            <select v-model="batchMatchMode" class="select">
              <option value="all">全部 AI 动作</option>
              <option value="scene">指定原模型场景</option>
            </select>
          </div>
          <div v-if="batchMatchMode === 'scene'" class="field">
            <label>原模型场景</label>
            <select v-model="batchMatchScene" class="select">
              <option v-if="!batchExistingScenes.length" value="">
                （所选目标没有配置模型）
              </option>
              <option v-for="scene in batchExistingScenes" :key="scene" :value="scene">
                {{ batchSceneLabel(scene) }}
              </option>
            </select>
          </div>
        </template>
        <div v-if="batchOp === 'update'" class="field" style="grid-column: 1 / -1">
          <label>
            要修改的字段
            <span
              class="rt-info"
              title="只写入勾选的分组；未勾选的字段保留各目标原值。例如只改识别相机时，保持原来的模型 / 类别 / 数量策略。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div class="batch-groups">
            <label
              v-for="group in batchPatchGroupOptions"
              :key="group.key"
              class="chk"
              :title="group.hint"
            >
              <input v-model="batchPatchGroups[group.key]" type="checkbox" />
              {{ group.label }}
            </label>
          </div>
        </div>
        <template v-if="batchOp !== 'delete'">
          <div
            v-if="batchNeedsCatalog && batchCatalogUnavailable"
            class="rt-hint bad"
            style="grid-column: 1 / -1; margin-top: 0"
          >
            <b><AppIcon name="warn" />平台 AI 模型库暂时不可用</b>
            <div style="margin-top: 4px">
              当前无法批量添加 / 更换模型场景；可改用「修改」并取消勾选「模型场景」只改相机、任务策略等，或先让设备上线并上报目录后在模型选择器里点「重新读取」。
            </div>
          </div>
          <div class="field" style="grid-column: 1 / -1">
            <label>
              识别模型
              <span
                class="rt-info"
                title="模型目录来自平台 AI 模型库（各设备上报的板端目录汇总）；执行时按实际下发到的那只狗解析，缺模型包会跳过并写任务时间线，不会换成别的模型跑。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <AiActionPicker
              v-model:scene="batchAiForm.scene"
              v-model:engine="batchAiForm.aiEngine"
              v-model:cloud-model="batchAiForm.aiCloudModel"
              v-model:label-notes="batchAiForm.aiLabelNotes"
              v-model:labels="batchAiForm.labels"
              v-model:conf="batchAiForm.aiConf"
              :tasks="aiCatalog.tasks.value"
              :loading="aiCatalog.loading.value"
              :error="aiCatalog.error.value"
              :live="aiCatalog.live.value"
              :cloud="aiCatalog.cloud.value"
              :device-count="aiCatalog.devices.value.length"
              @retry="aiCatalog.load(true)"
            />
          </div>
          <AiActionFields :form="batchAiForm" :kind="batchKind" />
          <div class="field" style="grid-column: 1 / -1">
            <label>执行参数</label>
            <div class="param-readonly batch-param">{{ batchParamPreview || "—" }}</div>
          </div>
        </template>
        <div class="field" style="grid-column: 1 / -1; margin-bottom: 0">
          <div
            class="rt-hint"
            :class="{ bad: !!batchValidationError || !batchPlan.affected }"
            style="margin-top: 0; width: 100%"
          >
            <b>预览：</b>{{ batchPlanText }}
            <div v-if="batchValidationError" style="margin-top: 4px">
              {{ batchValidationError }}
            </div>
            <div v-for="warning in batchPlanWarnings" :key="warning" style="margin-top: 4px">
              {{ warning }}
            </div>
          </div>
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="batchDialog = false"><AppIcon name="close" />取消</button>
        <button
          class="btn primary"
          :disabled="!!batchValidationError || !batchPlan.affected"
          @click="applyBatch"
        >
          <AppIcon name="check" />{{ batchOp === "delete" ? "批量删除" : "应用到已选目标" }}
        </button>
      </template>
    </el-dialog>

    <el-dialog
      v-model="actionDialog"
      :title="
        actionEditIndex !== null
          ? actionKind === 'point'
            ? '修改航点动作'
            : '修改行进任务'
          : actionKind === 'point'
            ? '添加航点动作'
            : '添加行进任务'
      "
      width="760px"
      class="dialog-scroll dialog-compact"
    >
      <div class="form-grid">
        <div class="field">
          <label>动作类型 <em>*</em></label>
          <select v-model="actionForm.type" class="select" @change="syncActionDefaults">
            <option v-for="type in actionOptions(actionKind)" :key="type">{{ type }}</option>
          </select>
        </div>

        <!--
          执行参数 = 配置结果的摘要，只读（与写进动作 `param` 的同一份文案），摆在动作类型旁边。
          唯一的例外：AI 识别读不到模型目录时，后端只能按 `param` 里的关键词兜底，
          那时候需要能填（选到场景后会被场景 + 类别覆盖）。
        -->
        <div
          v-if="!isSpeakAction"
          class="field"
          :class="{ 'field-inline': !(isAiAction && !aiParamAuto) }"
          :style="isAiAction && !aiParamAuto ? { gridColumn: '1 / -1' } : undefined"
        >
          <template v-if="isAiAction && !aiParamAuto">
            <label>
              执行参数
              <span class="muted">（读不到模型目录时才用：填模型场景关键词，如「烟火 / 人员」）</span>
            </label>
            <input v-model="actionForm.param" class="input" placeholder="烟火检测 · 火焰 / 烟雾" />
          </template>
          <template v-else>
            <label>执行参数 <span class="muted">（只读，自动生成）</span></label>
            <div
              class="param-readonly"
              :title="`${actionParamPreview || '—'}（只读：要改请改表单里对应的项，如场景 / 拍照 / 时长 / 灯光）`"
              style="
                display: flex;
                align-items: center;
                min-height: 32px;
                padding: 5px 12px;
                font-size: 12.5px;
                color: var(--text-2);
                background: #f7f9fc;
                border: 1px dashed var(--line);
                border-radius: var(--r-sm);
                white-space: nowrap;
                overflow: hidden;
                text-overflow: ellipsis;
              "
            >
              {{ actionParamPreview || "—" }}
            </div>
          </template>
        </div>

        <!-- AI 识别：场景 + 类别 + 阈值直接复用「实时视频」的 AI 模型目录 -->
        <div v-if="isAiAction" class="field" style="grid-column: 1 / -1">
          <AiActionPicker
            v-model:scene="actionForm.scene"
            v-model:engine="actionForm.aiEngine"
            v-model:cloud-model="actionForm.aiCloudModel"
            v-model:label-notes="actionForm.aiLabelNotes"
            v-model:labels="actionForm.labels"
            v-model:conf="actionForm.aiConf"
            :tasks="aiCatalog.tasks.value"
            :loading="aiCatalog.loading.value"
            :error="aiCatalog.error.value"
            :live="aiCatalog.live.value"
            :cloud="aiCatalog.cloud.value"
            :device-count="aiCatalog.devices.value.length"
            @retry="aiCatalog.load(true)"
          />
        </div>

        <!--
          AI 识别（航点 / 航段共用）：场景 / 类别 / 置信度在上面那个选择器里，
          这里只放「识别相机 + 两类任务」。时机不同：
          航点 = 到点开窗、离开航点关；航段 = 起步开窗、到达下一个航点关。
        -->
        <AiActionFields v-if="isAiAction" :form="actionForm" :kind="actionKind" />
        <template v-if="actionKind === 'point'">
          <div v-if="!isAiAction && showThresholdField" class="field">
            <label>告警阈值</label>
            <input v-model="actionForm.threshold" class="input" />
          </div>
          <!-- 红外测温：告警阈值是数字输入框（℃，读数 ≥ 阈值就上报），区域可选 -->
          <div v-if="isThermalAction" class="field">
            <label>
              告警阈值（℃）
              <span
                class="rt-info"
                :title="`板端读到的温度 ≥ 这个值就上报（平台落告警 + 推企业微信）。默认 ${THERMAL_DEFAULT_THRESHOLD}℃：按被测物正常温度的 1.2~1.5 倍取；超过 ${THERMAL_LOW_RANGE_MAX}℃ 时板端会把热成像模组自动切到高量程（0~400℃）；范围 ${THERMAL_MIN_THRESHOLD}~${THERMAL_MAX_THRESHOLD}℃。`"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <input
              v-model.number="actionForm.thermalThreshold"
              class="input mono"
              type="number"
              :min="THERMAL_MIN_THRESHOLD"
              :max="THERMAL_MAX_THRESHOLD"
              step="0.5"
              placeholder="如 65"
            />
          </div>
          <div v-if="isThermalAction" class="field">
            <label>
              测温区域
              <span
                class="rt-info"
                title="全屏最高温不需要在模组上配区域；指定区域要先在热成像模组自己的页面上画好，平台只按编号读。到点由板端读热成像模组的区域温度（模组不在线只记日志，巡检继续）。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <select v-model="actionForm.thermalRegion" class="select">
              <option :value="null">全屏最高温（推荐）</option>
              <option
                v-for="index in THERMAL_REGION_MAX + 1"
                :key="index"
                :value="index - 1"
              >
                测温区域 {{ index }}
              </option>
            </select>
          </div>
          <!-- 录像：航点录多久 / 航段切多长（板端 ffmpeg，客户端到点 / 起步起停） -->
          <div v-if="isRecordAction && actionKind === 'point'" class="field">
            <label>
              录制时长（秒）
              <span
                class="rt-info"
                title="到达航点后录这么久（3~300 秒，默认 15 秒）。需 ≤ 当前航点停留时长：客户端实际停留取「停留时长 / 录像时长」里较长的一个，录像比停留长时保存会被拦截。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <input
              v-model.number="actionForm.recordSeconds"
              class="input mono"
              type="number"
              min="3"
              max="300"
              step="1"
            />
          </div>
          <!-- 录像源：可多选（每选一路板端起一个 ffmpeg），正前 = 机器狗前置 -->
          <div
            v-if="isRecordAction && actionKind === 'point'"
            class="field"
            style="grid-column: 1 / -1"
          >
            <label>
              录像相机
              <span class="muted">（可多选，最多 {{ RECORD_MAX_CAMERAS }} 路）</span>
              <span
                class="rt-info"
                title="每选一路板端就多起一个 ffmpeg（互不影响），回传后在任务详情「任务录像」里按相机区分。不选 = 板端默认源（正前）；4G 上多一路就多占一份上行。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <div style="display: flex; gap: 16px; flex-wrap: wrap">
              <label v-for="camera in RECORD_CAMERAS" :key="camera.value" class="chk">
                <input
                  type="checkbox"
                  :checked="actionForm.recordCameras.includes(camera.value)"
                  @change="onRecordCameraChange(camera.value, $event)"
                />
                {{ camera.label }}
              </label>
            </div>
          </div>

          <!-- 可见光拍照：抓拍源 + 张数（板端 Agent 从本机 mediamtx 抓 JPEG） -->
          <div v-if="isPhotoAction" class="field">
            <label>
              抓拍相机
              <span class="rt-info" title="到点由板端从本机 mediamtx 抓一张 JPEG（不经本体，也不占 NPU）。">
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <select v-model="actionForm.photoCamera" class="select">
              <option v-for="camera in PHOTO_CAMERAS" :key="camera.value" :value="camera.value">
                {{ camera.label }}
              </option>
            </select>
          </div>
          <div v-if="isPhotoAction" class="field">
            <label>
              抓拍张数
              <span
                class="rt-info"
                :title="`1~${PHOTO_MAX_FRAMES} 张（默认 1）；多帧按板端 2fps 拉开，用来避开运动模糊。照片在任务结束后回传到平台「任务照片」。`"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <input
              v-model.number="actionForm.photoFrames"
              class="input mono"
              type="number"
              min="1"
              :max="PHOTO_MAX_FRAMES"
              step="1"
            />
          </div>

          <!-- 语音播报：话术 + 循环时长（板端聆思 TTS，客户端到点调 /api/speak） -->
          <div v-if="isSpeakAction" class="field" style="grid-column: 1 / -1">
            <label>
              播报内容 <em>*</em>
              <span
                class="rt-info"
                :title="`到达航点时由板端 TTS 念出来（需要背包联网）。不能有空格，只支持中文汉字、中文标点与数字，中文 ≤${SPEAK_MAX_CHARS} 字；没填内容就不播报。`"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <div style="display: flex; gap: 8px; flex-wrap: wrap">
              <select
                class="select"
                style="max-width: 220px"
                title="常用话术；选完可以在下面的输入框里改"
                @change="pickSpeakPreset"
              >
                <option value="">选择常用话术…</option>
                <option v-for="preset in SPEAK_PRESETS" :key="preset" :value="preset">
                  {{ preset }}
                </option>
              </select>
              <input
                v-model="actionForm.speakText"
                class="input"
                style="flex: 1; min-width: 220px"
                :placeholder="SPEAK_PRESETS[0]"
                maxlength="40"
              />
            </div>
          </div>
          <div v-if="isSpeakAction" class="field">
            <label>
              循环播报时长（秒）
              <span
                class="rt-info"
                :title="`0 = 只说一次；填秒数 = 循环播报（板端到点自动停，离开航点会提前停，上限 ${SPEAK_MAX_SECS} 秒）。`"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <input
              v-model.number="actionForm.speakSeconds"
              class="input mono"
              type="number"
              min="0"
              :max="SPEAK_MAX_SECS"
              step="10"
            />
          </div>

          <!-- 航点灯光：只有动作类型「补光」才显示（老数据里其它类型上已配的灯也放出来，能改掉） -->
          <div v-if="showLightFields" class="field" style="grid-column: 1 / -1">
            <label>
              到点开灯
              <span class="muted">（背包板上的补光灯 / LED 灯带，离开航点与任务结束时自动关）</span>
              <span
                class="rt-info"
                title="只有动作类型选「补光」才显示这两个勾；老路线里其它类型动作上已经配的灯仍会生效，在这里可以取消。计划里配了「自动开灯」时以计划为准：这里的到点开灯 / 离开关灯都不生效，灯从任务开始一直亮到结束。计划里没配才按这里走——而计划勾了「仅夜间」时，只有夜间时段（板端默认 18:00-06:00）到达该航点才真的开灯，白天到达由板端直接跳过；补光灯与 LED 各自独立配置。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </label>
            <div style="display: flex; gap: 18px; flex-wrap: wrap">
              <label class="chk" title="板端拉高补光灯 GPIO；与摄像头触发脚同号或 FILL_LIGHT_GPIO=-1 时板端会拒绝，日志里有原因">
                <input v-model="actionForm.lightFill" type="checkbox" />
                开补光灯
              </label>
              <label class="chk" title="板端拉起厂商 LED 程序（循环闪烁，没有常亮接口）">
                <input v-model="actionForm.lightLed" type="checkbox" />
                开 LED 灯带
              </label>
            </div>
          </div>
          <div class="field">
            <label>失败重试次数</label>
            <input v-model.number="actionForm.retry" class="input" type="number" min="0" max="5" />
          </div>
        </template>
        <div v-else-if="isTaskRecordAction" class="field" style="grid-column: 1 / -1">
          <label>
            切片长度（秒）
            <span
              class="rt-info"
              title="只录这一段：狗离开起点航点（航点任务跑完、真正起步）开始录，到达下一个航点（这一段走完）就停——一段路一个（或几路）mp4，按这个长度切片回传（30~1800 秒，默认 300 秒；4G 上一段越短越不怕断网）。想在中间某段也录，就在那一段上也配一条「录像采集」。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <input
            v-model.number="actionForm.recordSegmentSeconds"
            class="input mono"
            type="number"
            min="30"
            max="1800"
            step="30"
          />
          <!-- 录像源（航段录像）：与航点录像共用同一份 `recordCameras` 字段 -->
          <label style="margin-top: 12px">
            录像相机
            <span class="muted">（可多选，最多 {{ RECORD_MAX_CAMERAS }} 路）</span>
            <span
              class="rt-info"
              title="这一段按这几路同时录（每路自己切片、自己回传）。不选 = 板端默认源（正前）；路数越多板端占用越大，4G 专线上建议先只录正前。"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div style="display: flex; gap: 16px; flex-wrap: wrap">
            <label v-for="camera in RECORD_CAMERAS" :key="camera.value" class="chk">
              <input
                type="checkbox"
                :checked="actionForm.recordCameras.includes(camera.value)"
                @change="onRecordCameraChange(camera.value, $event)"
              />
              {{ camera.label }}
            </label>
          </div>
        </div>
        <div v-else-if="isSpeakAction" class="field" style="grid-column: 1 / -1">
          <label>
            播报内容 <em>*</em>
            <span
              class="rt-info"
              :title="`狗离开起点航点（航点任务跑完、真正起步）时开始播，走完这一段（到达下一个航点）/ 任务终态 / 取消时停——到点那一刻不播（那时还要跑 AI 识别 / 拍照 / 停留，循环时长会被停留先吃掉）。板端 TTS 需联网，不能有空格，只支持中文汉字、中文标点与数字，中文 ≤${SPEAK_MAX_CHARS} 字。`"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <div style="display: flex; gap: 8px; flex-wrap: wrap">
            <select
              class="select"
              style="max-width: 220px"
              title="常用话术；选完可以在下面的输入框里改"
              @change="pickSpeakPreset"
            >
              <option value="">选择常用话术…</option>
              <option v-for="preset in SPEAK_PRESETS" :key="preset" :value="preset">
                {{ preset }}
              </option>
            </select>
            <input
              v-model="actionForm.speakText"
              class="input"
              style="flex: 1; min-width: 220px"
              :placeholder="SPEAK_PRESETS[0]"
              maxlength="40"
            />
          </div>
          <div class="field" style="margin-top: 10px">
            <label>循环播报时长（秒）</label>
            <input
              v-model.number="actionForm.speakSeconds"
              class="input mono"
              style="max-width: 140px"
              type="number"
              min="0"
              :max="SPEAK_MAX_SECS"
              step="30"
              title="0 = 起步时说一次；>0 = 行进中循环播这么久"
            />
          </div>
        </div>
        <!-- 航段灯光：与航点动作同一对开关，但时机是「起步开 / 走完这一段关」；同样只有「补光」动作才显示 -->
        <div
          v-if="actionKind === 'leg' && showLightFields"
          class="field"
          style="grid-column: 1 / -1"
        >
          <label>
            航段开灯
            <span class="muted">（背包板上的补光灯 / LED 灯带，起步离开这个航点时开，走完这一段才关）</span>
          </label>
          <div style="display: flex; gap: 18px; flex-wrap: wrap">
            <label class="chk" title="板端拉高补光灯 GPIO；与摄像头触发脚同号或 FILL_LIGHT_GPIO=-1 时板端会拒绝，日志里有原因">
              <input v-model="actionForm.lightFill" type="checkbox" />
              开补光灯
            </label>
            <label class="chk" title="板端拉起厂商 LED 程序（循环闪烁，没有常亮接口）">
              <input v-model="actionForm.lightLed" type="checkbox" />
              开 LED 灯带
            </label>
          </div>
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="actionDialog = false"><AppIcon name="close" />取消</button>
        <button class="btn primary" @click="saveAction">
          <AppIcon name="check" />{{ actionEditIndex !== null ? "保存修改" : "添加" }}
        </button>
      </template>
    </el-dialog>

    <el-dialog v-model="validateVisible" title="路线校验结果" width="680px">
      <template v-if="validation">
        <div class="rt-val-item" style="border: 0; padding-bottom: 12px">
          <AppIcon name="info" />
          <span class="muted">
            {{ validation.routeCode }} · {{ validation.routeName }} ·
            {{ validation.passed }}/{{ validation.total }} 项通过 · 预计里程
            {{ (validation.metrics.distanceM / 1000).toFixed(2) }} km · 预计耗时
            {{ formatDuration(validation.metrics.durationS) }} · 动作
            {{ validation.metrics.actionCount }} 项 · 预估耗电
            {{ validation.metrics.batteryPct }}%
          </span>
        </div>
        <div v-for="item in validation.items" :key="item.title" class="rt-val-item">
          <AppIcon :name="item.ok ? 'check-circle' : 'warn'" />
          <span :style="{ flex: 1, color: item.ok ? '#059669' : '#d97706' }">{{ item.title }}</span>
          <span class="muted" style="text-align: right">{{ item.description }}</span>
        </div>
        <div class="rt-hint">
          校验通过后即可发布为正式版本；已发布的路线模板可被「计划管理」引用，下发时会自动展开为航点序列与动作指令集。
        </div>
      </template>
      <template #footer>
        <button class="btn primary" @click="validateVisible = false">知道了</button>
      </template>
    </el-dialog>

    <MapBaselineDialog
      v-if="baselineDialog"
      v-model="baselineDialog"
      :map-id="baselineMapId"
    />
  </div>
</template>
