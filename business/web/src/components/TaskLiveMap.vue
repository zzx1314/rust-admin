<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import type { BodyPath, BodyPathTrack, Device, MapRaster, MapVersion, Route } from "@/api/types";
import {
  CANVAS_HEIGHT,
  CANVAS_WIDTH,
  frameOf,
  mapToCanvas,
  mapYawToCanvas,
  parseMapPosition
} from "@/utils/coords";
import { parseRouteData } from "@/utils/format";
import { PinchTracker } from "@/utils/pinch";
import RouteBaseMap from "./RouteBaseMap.vue";
import AppIcon from "./AppIcon.vue";

/**
 * 任务执行实时地图
 *
 * 用「路线地图版本」的米制坐标系把三样东西画在同一张图上：
 * 1. ROS 栅格底图（有地图包时）；
 * 2. 路线航点 / 航段（已走过 = 绿色实线，待执行 = 蓝色虚线；本体上报的规划路径**盖住
 *    整条路线**时直连航段默认不画 —— 那是计划的连线，不是狗实际走的路，见
 *    `showPlanLegs`；导航模式是**按段**规划，规划只到本段目标，剩下的航段照常画）；
 * 3. **本体自己规划的路径**（`1405` 局部 / `1407` 全局）：我们下发的航点只是计划，
 *    狗实际绕开墙 / 走廊障碍怎么走，只有它的规划器知道；全局常显（靛蓝细实线），
 *    局部只在「显示局部路径（调试）」打开时画（它每帧都在重算，常显是一团毛刺）；
 * 4. 机器狗实时位置：优先用任务执行期的 `body_pose`（1Hz），没有就退回心跳
 *    （默认 10s）的 `devices.position`，靠相邻两帧算朝向。
 *
 * 位置 / 路径都是地图米制坐标，与下发到本体的 `goals[].position` 同一坐标系，
 * 所以只要本体载的就是这张图，点位就不会偏。
 *
 * **缩放 / 拖动**：滚轮 / 双指捏合以光标（两指中点）为中心放大（1x~8x），
 * 左键 / 单指拖动平移，右下角有 ＋ / － / 全图 / 定位到狗；放大后可以勾「跟随狗」，
 * 狗走到哪地图跟到哪。
 * 与路线编辑器（`views/routes/index.vue`）同一个交互习惯，但它那边还要点选航点，
 * 这里的图层全是只读的，所以左键拖动是安全的（没有可点元素会被吞掉）。
 */
const props = withDefaults(
  defineProps<{
    device?: Device | null;
    route?: Route | null;
    map?: MapVersion | null;
    raster?: MapRaster | null;
    /** 任务进度 0~100：用来区分「已走过 / 待执行」航段并高亮下一个目标点 */
    progress?: number;
    /** 角标文字，默认用设备编号 */
    label?: string;
    /** 本体自己规划的路径 + 执行期位姿（`GET /devices/{id}/path`） */
    path?: BodyPath | null;
    /** 是否叠加局部规划路径（排障用，默认关：它每帧都在重画） */
    showLocalPath?: boolean;
    /**
     * 是否叠加「计划直连」航段（相邻航点之间的直线）。
     *
     * 默认关：本体上报了全局规划路径时，那条线才是狗实际怎么走，计划的直线只是
     * 下发的目标点连线，两条叠在一起既看不清、也容易被读成「狗要走直线」。
     * 本体没上报规划路径时**不受这个开关影响**（否则地图上只剩几个孤立航点）。
     */
    showPlanLegs?: boolean;
    /**
     * 本轮按异常策略「跳过继续」跳过的航点下标（0 基，= `routeData.points` 下标）。
     *
     * 这些点**作业没做**：进度按比例算（`doneCount`）会把它当成「已走过」，地图上
     * 和正常完成的点一样是绿的。现场 2026-12-04 的问法是「地图上能看到没有执行的
     * 航点吗」——所以单独标出来（红圈 + 斜杠 + 图例），别让人对着绿点以为做了。
     */
    skippedIndexes?: number[];
  }>(),
  {
    device: null,
    route: null,
    map: null,
    raster: null,
    progress: 0,
    label: "",
    path: null,
    showLocalPath: false,
    showPlanLegs: false,
    skippedIndexes: () => []
  }
);

/** 当前任务的坐标几何（地图版本 → 米/像素 + 原点） */
const frame = computed(() => frameOf(props.map));

/** 航点（地图米）→ 画布像素；历史画布像素数据不可用时不画，避免点位张冠李戴 */
const points = computed(() => {
  const data = parseRouteData(props.route?.routeData);
  if (!props.route || data.coordFrame !== "map") return [];
  return data.points.map((point, index) => {
    const { x, y } = mapToCanvas(frame.value, point.x, point.y);
    return { index, name: point.name, cx: x, cy: y };
  });
});

/** 本轮被跳过的航点（0 基下标）：作业没做，不能和「已走过」一个颜色 */
const skippedSet = computed(() => new Set(props.skippedIndexes ?? []));

const loopClosed = computed(() => {
  const data = parseRouteData(props.route?.routeData);
  return data.loop === "闭环" && Boolean(data.returnLeg) && points.value.length > 2;
});

/** 已完成的航点数（进度百分比 × 航点数） */
const doneCount = computed(() => {
  const total = points.value.length;
  if (!total) return 0;
  const ratio = Math.min(100, Math.max(0, props.progress ?? 0)) / 100;
  return Math.min(total, Math.round(ratio * total));
});

/** 下一个目标航点下标；全部走完为 -1 */
const nextIndex = computed(() =>
  doneCount.value >= points.value.length ? -1 : doneCount.value
);

function legDone(index: number) {
  // 第 index 段 = 第 index → index+1 个航点：下一个目标点之前的那一段才是走完的
  return index + 1 < doneCount.value;
}

/**
 * 航段方向箭头：待执行航段的中点各放一个（按屏幕尺寸反向缩放）。
 *
 * 只画「还没走过」的段：已走过的段已经有绿色实线 + 绿色航点，再叠箭头纯属噪声；
 * 屏幕距离太短的段也不画（箭头会盖住两端的圆点）。
 */
const legArrows = computed(() => {
  const list = points.value;
  const arrows: { x: number; y: number; angle: number }[] = [];
  for (let index = 0; index < list.length - 1; index += 1) {
    if (legDone(index)) continue;
    // 起点被跳过 = 狗没从这个点继续走，别给这一段画「待执行」箭头
    if (skippedSet.value.has(index)) continue;
    const from = list[index];
    const to = list[index + 1];
    const dx = to.cx - from.cx;
    const dy = to.cy - from.cy;
    // 屏幕上短于 ~14px 的段不要箭头（会盖住两端的圆点）
    if (Math.hypot(dx, dy) * pxPerUnit.value < 14) continue;
    arrows.push({
      x: from.cx + dx / 2,
      y: from.cy + dy / 2,
      // 画布 y 轴向下，SVG rotate 也是顺时针，直接用 atan2(dy, dx)
      angle: (Math.atan2(dy, dx) * 180) / Math.PI
    });
  }
  return arrows;
});

/** 栅格底图（只对真实地图包生效；示意坐标系没有图） */
const rasterRect = computed(() => {
  const item = props.raster;
  if (!item || !item.width || !item.height || frame.value.schematic) return null;
  const scale = Math.min(CANVAS_WIDTH / item.width, CANVAS_HEIGHT / item.height);
  const width = item.width * scale;
  const height = item.height * scale;
  return {
    href: item.image,
    x: (CANVAS_WIDTH - width) / 2,
    y: (CANVAS_HEIGHT - height) / 2,
    width,
    height
  };
});

/**
 * 一条本体规划路径 → SVG `polyline` 的 `points`；不该画时返回 `""`。
 *
 * 只画 `frame === "map"` 的：nav2 的局部代价地图常在 `odom` 系，把它套进地图米制
 * 会整体偏掉（还随累计里程漂），宁可少画一条线也不能画错的线。
 */
function polylineOf(track?: BodyPathTrack | null): string {
  if (!track || track.frame !== "map" || track.points.length < 2) return "";
  return track.points
    .map(([x, y]) => {
      const point = mapToCanvas(frame.value, x, y);
      return `${point.x.toFixed(1)},${point.y.toFixed(1)}`;
    })
    .join(" ");
}

/** 全局规划路径（常显） */
const globalPlan = computed(() => polylineOf(props.path?.global));
/** 局部规划路径（排障时打开） */
const localPlan = computed(() => (props.showLocalPath ? polylineOf(props.path?.local) : ""));

/** 规划终点离一个航点多近才算「就是去这个航点」（米）：航点点位本身有围栏 / 容差，放宽一些 */
const PLAN_END_MATCH_M = 2;

/**
 * 本体的全局规划终点落在路线的哪个航点上（下标）；认不出来返回 `-1`。
 *
 * 为什么按航点距离而不是直接比较坐标：导航模式一段一个目标，`1407` 的末点就是
 * **本段目标**（P1 / P2 / P3），拿它和「最后一点」比坐标永远差几米，判不准；
 * 先找它最接近哪个航点，再看那个航点是不是最后一个。
 */
const planEndIndex = computed(() => {
  const track = props.path?.global;
  if (!track || track.frame !== "map" || track.points.length < 2) return -1;
  const data = parseRouteData(props.route?.routeData);
  if (data.coordFrame !== "map" || data.points.length < 2) return -1;
  const [px, py] = track.points[track.points.length - 1];
  let best = -1;
  let bestDistance = Number.POSITIVE_INFINITY;
  data.points.forEach((point, index) => {
    const distance = Math.hypot(px - point.x, py - point.y);
    if (distance < bestDistance) {
      bestDistance = distance;
      best = index;
    }
  });
  return bestDistance <= PLAN_END_MATCH_M ? best : -1;
});

/** 本体的全局规划是不是一直规划到路线最后一点（巡检 `kind=4` / 导航模式的最后一段） */
const planEndsAtLastPoint = computed(() => {
  const data = parseRouteData(props.route?.routeData);
  return planEndIndex.value >= 0 && planEndIndex.value === data.points.length - 1;
});

/**
 * 计划直连航段（航点 → 航点直线）要不要画。
 *
 * 默认「本体规划路径盖住了整条路线就不画」：全局规划才是它打算怎么走，两条线叠在
 * 地图上时运维分不清哪条是真的。勾上「计划直连」才两条都画；本体没上报规划路径时
 * 必须画（那是唯一能说明任务去哪的线）。
 *
 * ⚠️ **导航模式是按段下发的**（`5000 kind=2`，一段一个目标），本体的 `1407`
 * 也就只从当前位置规划到**本段目标**——一条 3 点路线在「前往 P1」时，靛蓝线止于
 * P1。以前只要 `globalPlan` 存在就整组直连航段不画，地图上就成了一条停在半路的
 * 线、P1 之后的航段全没了（2026-12-14 现场反馈「规划只到半路」）。现在只有规划**真
 * 的到路线最后一点**时才让位：按「规划终点离哪个航点最近」判（米制，容差 2 m），
 * 不是最后一点就照常把剩下的航段画成蓝色虚线。
 */
const planLegs = computed(
  () => props.showPlanLegs || !globalPlan.value || !planEndsAtLastPoint.value
);

/**
 * 直连航段画的是「当前规划没覆盖到的部分」时压暗一档。
 *
 * 有靛蓝规划线时，它才是本体此刻的打算；后面那些蓝色虚线只是「这条路线还要去」。
 * 两条都不压暗的话，图上分不清哪条是本体真在走的（就是当初「有规划就不画直连」的初衷）。
 */
const planLegsFaded = computed(() => Boolean(globalPlan.value) && !props.showPlanLegs);

/** 本体规划路径给的坐标系不是地图：那一条画不了，得说清楚原因 */
const foreignFrame = computed(() => {
  const tracks = [props.path?.global, props.showLocalPath ? props.path?.local : null];
  return tracks.find(
    track => track && track.frame && track.frame !== "map" && track.points.length > 1
  )?.frame;
});

/** 上一帧位置：用来推朝向（心跳只有 x/y，没有朝向字段） */
const lastFix = ref<{ x: number; y: number } | null>(null);
const bearing = ref(0);

watch(
  () => [props.device?.id, props.device?.position],
  () => {
    const fix = parseMapPosition(props.device?.position);
    if (!fix) {
      lastFix.value = null;
      return;
    }
    const prev = lastFix.value;
    if (!prev) {
      lastFix.value = fix;
      return;
    }
    const dx = fix.x - prev.x;
    const dy = fix.y - prev.y;
    // 抖动 / 定位跳变不更新朝向：移动超过 0.15m 才认为是真的在走
    if (Math.hypot(dx, dy) > 0.15) {
      // 地图 y 向上、画布 y 向下：屏幕角度取反
      bearing.value = (Math.atan2(-dy, dx) * 180) / Math.PI;
      lastFix.value = fix;
    }
  },
  { immediate: true }
);

/**
 * 当前用来画狗的点位：任务执行期的 `body_pose`（1Hz，还带朝向）优先，
 * 否则退回心跳里的 `devices.position`（10s 一次，朝向靠相邻两帧推）。
 *
 * `screenAngle` 是**画布坐标系**的旋转角（度，SVG `rotate()` 直接吃：顺时针为正），
 * 两条来源必须换算到同一个口径，否则「有 body_pose 时朝南、退回心跳时朝北」。
 *
 * ⚠️ `body_pose` 的 `yaw` 是**地图系**的（+X 为 0°、逆时针为正，栅格 y 轴向上），
 * 必须经 [`mapYawToCanvas`] 翻符号（与路线编辑器 `rotate(-heading)` 同一套口径）。
 * 以前直接 `rotate(pose.yaw)`，等于把狗画成镜像方向：朝北（yaw = +90°）显示成朝南、
 * 往前走显示成往后退 —— 现场看到的就是「狗在动的时候朝向有时候不对」
 * （往 ±X 方向走时又碰巧是对的，所以看着像“有时候”）。
 */
const liveFix = computed(() => {
  const pose = props.path?.pose;
  if (pose) {
    return { x: pose.x, y: pose.y, screenAngle: mapYawToCanvas(pose.yaw) };
  }
  const fix = parseMapPosition(props.device?.position);
  return fix ? { x: fix.x, y: fix.y, screenAngle: null } : null;
});

const dog = computed(() => {
  const fix = liveFix.value;
  if (!fix) return null;
  const { x, y } = mapToCanvas(frame.value, fix.x, fix.y);
  return {
    x,
    y,
    // 心跳那条 `bearing` 已经是画布角度（`atan2(-dy, dx)`），这里只补 body_pose 转换后的
    bearing: fix.screenAngle ?? bearing.value,
    label: props.label || props.device?.deviceId || "",
    // 留 8px 容差：贴在边缘的点位仍然画出来
    offMap:
      x < -8 || y < -8 || x > CANVAS_WIDTH + 8 || y > CANVAS_HEIGHT + 8
  };
});

// ─── 缩放 / 平移 ────────────────────────────────────────────
//
// 整张图（底图 + 航点 + 路径 + 狗）都画在一个 `<g transform>` 里，这里只维护
// 三个数：`scale` / `tx` / `ty`（viewBox 单位，默认 800×460 的坐标系）。
// 不引入第三方手势库：滚轮 + 指针拖动一共三十行，反而不用处理「库里自己也会平移」
// 那种双重变换。

/** 最小 1x（整图铺满）、最大 8x（看清单个航点与门洞） */
const MIN_SCALE = 1;
const MAX_SCALE = 8;
/** 平移后地图至少留这么多在视口里，避免「一把拖飞了找不回来」 */
const PAN_KEEP = 90;

const svgRef = ref<SVGSVGElement | null>(null);
const view = reactive({ scale: 1, tx: 0, ty: 0 });
const dragging = ref(false);
/** 放大后是否自动把狗放在画面中心（盯一只在远处跑的狗时很有用） */
const followDog = ref(false);
let dragOrigin: { x: number; y: number; tx: number; ty: number } | null = null;
/** 双指缩放手势（触屏）：第二根手指落下后接管，避免和单指拖动 / 跟随互相打架 */
const pinch = new PinchTracker();
/** 双指手势开始时，两指中点下面的内容坐标（手不动时它必须一直待在两指中点下） */
let pinchOrigin: { scale: number; contentX: number; contentY: number } | null = null;

const contentTransform = computed(
  () => `translate(${view.tx.toFixed(2)} ${view.ty.toFixed(2)}) scale(${view.scale.toFixed(3)})`
);

const zoomLabel = computed(() => `${Math.round(view.scale * 100)}%`);

/**
 * 航点 / 狗标记的反向缩放：**放大只拉开间距，不把圆点一起吹大**。
 *
 * 与路线编辑器（`views/routes/index.vue::markerScale`）同一套口径：
 * 标记按屏幕像素取值，缩到 100% 以下时仍随图一起缩小（不至于糊成一团）。
 * 以前半径写在内容坐标里，放大到 800% 屏幕上就是 88px 的实心大圆，窄路线上
 * 相邻两个航点互相盖住，既看不清也认不出序号。
 */
const markerScale = computed(() => Math.min(1, 1 / view.scale));

/**
 * 标记的「屏幕尺寸基准」：viewBox 是固定的 800×460，但面板可能只有 500px 宽，
 * 同一个 `r=10` 在一屏能放下的大地图上是 14px 的圆、在监控弹窗里只有 6px。
 * 所以按当前渲染宽度反推「1 个屏幕像素等于多少 viewBox 单位」，标记尺寸全部乘它 ——
 * 换窗口大小 / 换设备看起来都一样大。
 */
const svgWidth = ref(0);
let svgObserver: ResizeObserver | null = null;

onMounted(() => {
  const measure = () => {
    svgWidth.value = svgRef.value?.clientWidth ?? 0;
  };
  measure();
  if (typeof ResizeObserver !== "undefined" && svgRef.value) {
    svgObserver = new ResizeObserver(measure);
    svgObserver.observe(svgRef.value);
  }
});

onBeforeUnmount(() => {
  svgObserver?.disconnect();
  svgObserver = null;
});

/** 1 个 viewBox 单位 = 多少屏幕像素（测不到宽度时按 800px 算，即 1:1） */
const pxPerUnit = computed(() => (svgWidth.value > 0 ? svgWidth.value / CANVAS_WIDTH : 1));

/**
 * 标记各部位的尺寸（viewBox 单位），统一由「屏幕像素」换算：
 * 圆点半径 8px、序号 6px 左右 —— 与路线编辑器在宽画布上的观感一致，
 * 缩小到手机/窄弹窗也不会变成看不清的小点。
 */
const mark = computed(() => {
  const unit = (px: number) => px / pxPerUnit.value;
  const radius = unit(8);
  return {
    wp: radius,
    wpInner: radius * 0.5,
    wpRing: radius * 1.7,
    wpFont: radius * 0.9,
    wpStroke: Math.max(1.2, radius * 0.22),
    dog: radius * 1.15,
    dogInner: radius * 0.47,
    dogPulse: radius * 1.6,
    dogArrow: (radius * 1.55) / 16,
    dogStroke: Math.max(1.2, radius * 0.24),
    labelWidth: radius * 6.2,
    labelHeight: radius * 1.85,
    labelFont: radius * 0.95,
    labelOffset: -radius * 3.9,
    /** 航段方向箭头：屏幕上约 9px 长 */
    legArrowScale: unit(4.5) / 4.2,
    legArrowStroke: Math.max(1.1, unit(1.3))
  };
});

/**
 * 把视图拉回可视范围。
 *
 * - 没放大（内容不大于视口）：钉在全图（偏移归零），否则会露出一条空白边；
 * - 放大后：允许拖到任意位置，但两侧各至少留 `PAN_KEEP` 的内容在画面里，
 *   避免「一把拖飞了，怎么拖都找不到地图」。
 */
function clampView() {
  view.tx = axisClamp(view.tx, CANVAS_WIDTH * view.scale, CANVAS_WIDTH);
  view.ty = axisClamp(view.ty, CANVAS_HEIGHT * view.scale, CANVAS_HEIGHT);
}

function axisClamp(offset: number, size: number, viewport: number) {
  if (size <= viewport + 0.5) return 0;
  return Math.min(viewport - PAN_KEEP, Math.max(PAN_KEEP - size, offset));
}

/** 以 viewBox 坐标 `(cx, cy)` 为中心缩放到 `scale`（滚轮 / 按钮共用） */
function zoomAt(scale: number, cx = CANVAS_WIDTH / 2, cy = CANVAS_HEIGHT / 2) {
  const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale));
  if (Math.abs(next - view.scale) < 0.001) return;
  const ratio = next / view.scale;
  view.tx = cx - (cx - view.tx) * ratio;
  view.ty = cy - (cy - view.ty) * ratio;
  view.scale = next;
  clampView();
}

/** 屏幕坐标 → viewBox 坐标（SVG 用的是 `preserveAspectRatio` 默认的等比缩放） */
function toViewBox(event: { clientX: number; clientY: number }) {
  const rect = svgRef.value?.getBoundingClientRect();
  if (!rect || !rect.width) return { x: CANVAS_WIDTH / 2, y: CANVAS_HEIGHT / 2 };
  return {
    x: ((event.clientX - rect.left) / rect.width) * CANVAS_WIDTH,
    y: ((event.clientY - rect.top) / rect.height) * CANVAS_HEIGHT
  };
}

function onWheel(event: WheelEvent) {
  const point = toViewBox(event);
  // deltaY 正 = 向下滚 = 缩小；每一格按 15% 递进，触控板的细碎 delta 也能用
  zoomAt(view.scale * (event.deltaY < 0 ? 1.15 : 1 / 1.15), point.x, point.y);
}

/** 双击放大（同样以光标为中心），再双击继续放大到上限 */
function onDoubleClick(event: MouseEvent) {
  const point = toViewBox(event);
  zoomAt(view.scale * 1.6, point.x, point.y);
}

/** 双指手势开始：记下起点视图与两指中点下的内容锚点，并取消单指拖动 */
function beginPinch() {
  const startMid = pinch.startMid;
  const vb = toViewBox({ clientX: startMid.x, clientY: startMid.y });
  pinchOrigin = {
    scale: view.scale,
    contentX: (vb.x - view.tx) / view.scale,
    contentY: (vb.y - view.ty) / view.scale
  };
  dragOrigin = null;
  dragging.value = false;
  followDog.value = false;
}

function onPointerDown(event: PointerEvent) {
  // 只接主键 / 触摸：右键留给浏览器菜单，中键滚动条在弹窗里也用不到
  if (event.pointerType === "mouse" && event.button !== 0) return;
  // 双指缩放只跟踪触摸 / 手写笔：鼠标按下松开在外面就可能留下脏指针
  if (event.pointerType !== "mouse") {
    pinch.down(event.pointerId, { x: event.clientX, y: event.clientY });
    if (pinch.pinching) {
      beginPinch();
      // 两根手指都抓在 svg 上：滑出画布也能继续算，不会中途断掉
      for (const id of pinch.ids()) {
        try {
          svgRef.value?.setPointerCapture(id);
        } catch {
          // 指针已经抬起（极短的触摸）时 setPointerCapture 会抛错，忽略即可
        }
      }
      return;
    }
  }
  if (event.button !== 0) return;
  // 1x 时整图已铺满，拖也没得拖（clampView 会把它拉回原位），直接不进入拖动
  if (view.scale <= MIN_SCALE + 0.001) return;
  dragOrigin = { x: event.clientX, y: event.clientY, tx: view.tx, ty: view.ty };
  dragging.value = true;
  // 手动挪地图 = 不跟了；否则下一次位姿上报会把画面又拽回狗身上（看着像拖不动）
  followDog.value = false;
  // 指针捕获挂在 svg 自身：图层全是只读的（没有可点元素），不会被吃掉点击
  svgRef.value?.setPointerCapture(event.pointerId);
}

function onPointerMove(event: PointerEvent) {
  const frame = pinch.move(event.pointerId, { x: event.clientX, y: event.clientY });
  if (frame && pinchOrigin) {
    // 双指捏合：按距离比例缩放，并让起点中点下的内容一直跟着现在两指的中点走
    const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, pinchOrigin.scale * frame.ratio));
    const vb = toViewBox({ clientX: frame.mid.x, clientY: frame.mid.y });
    view.scale = next;
    view.tx = vb.x - pinchOrigin.contentX * next;
    view.ty = vb.y - pinchOrigin.contentY * next;
    clampView();
    return;
  }
  if (pinch.pinching || !dragOrigin) return;
  const rect = svgRef.value?.getBoundingClientRect();
  if (!rect || !rect.width) return;
  // 屏幕像素 → viewBox 单位（地图容器是自适应的，不能直接加减像素）
  const ratio = CANVAS_WIDTH / rect.width;
  view.tx = dragOrigin.tx + (event.clientX - dragOrigin.x) * ratio;
  view.ty = dragOrigin.ty + (event.clientY - dragOrigin.y) * ratio;
  clampView();
}

function onPointerUp(event: PointerEvent) {
  const ended = pinch.up(event.pointerId);
  if (ended) pinchOrigin = null;
  // 双指手势结束后剩下的那根手指也不接着拖（dragOrigin 在 beginPinch 已清空）
  dragOrigin = null;
  dragging.value = false;
}

/** 回到全图（1x、居中、关跟随） */
function resetView() {
  view.scale = 1;
  view.tx = 0;
  view.ty = 0;
  followDog.value = false;
}

/** 把某个 viewBox 坐标点放到画面中心（跟随 / 「定位到狗」用） */
function centerOn(x: number, y: number) {
  view.tx = CANVAS_WIDTH / 2 - x * view.scale;
  view.ty = CANVAS_HEIGHT / 2 - y * view.scale;
  clampView();
}

/** 「定位到狗」：没放大就顺带放大到 2.5x，否则点了看不出变化 */
function focusDog() {
  const target = dog.value;
  if (!target) return;
  if (view.scale < 2) zoomAt(2.5);
  centerOn(target.x, target.y);
  followDog.value = true;
}

watch(
  () => [followDog.value, dog.value?.x, dog.value?.y] as const,
  () => {
    if (!followDog.value || !dog.value) return;
    centerOn(dog.value.x, dog.value.y);
  }
);

/**
 * 地图与本体当前载图是否一致：不一致时坐标再准也画不到同一张图上。
 *
 * 判据要比字符串宽松一点，否则会误报「点位可能对不上」：
 * 1. **同一张本体图可能有多条已发布记录**（`2026_11_27_09_54_17` v1.0 与改名后的 v1.1
 *    各是一个业务 ID，`source_ref` 指向同一个本体目录）——路线用 v1.1、设备报 v1.0
 *    是正常的（2026-12-02 现场就是这条提示）；
 * 2. 设备上报的可能是**本体目录名**（老客户端 / 按目录载图）。
 * 所以只要对得上「本体目录」就算同一张图；真的不同地图才提示。
 */
const mapMismatch = computed(() => {
  const active = props.device?.activeMapId?.trim();
  const map = props.map;
  if (!active || !map?.id) return false;
  if (active === map.id) return false;
  const dir = map.sourceRef?.split("/").filter(Boolean).pop()?.trim();
  return !(dir && active === dir);
});

/** 画不出点位时给一句可读原因（运维最常踩的三个坑都在这里） */
const note = computed(() => {
  if (!props.device) return "任务未关联执行设备，无法显示实时位置";
  if (mapMismatch.value) {
    return `本体当前载图 ${props.device?.activeMapId} 与路线地图 ${props.map?.id} 不一致，点位可能对不上`;
  }
  if (!dog.value) return "设备尚未上报位置（定位未收敛或设备客户端离线）";
  if (dog.value.offMap) return "设备位置不在这张地图的范围内（可能被搬动或载错图）";
  if (!points.value.length) {
    if (props.route) return "该路线航点不是地图米制坐标（历史数据），地图只显示设备实时位置";
    return "任务使用临时路径，地图只显示设备实时位置";
  }
  if (!frame.value.schematic && !rasterRect.value) {
    return "地图栅格底图未加载，仅显示坐标系内的相对位置";
  }
  if (foreignFrame.value) {
    return `本体规划路径在 ${foreignFrame.value} 坐标系，不能叠在这张地图上（只画计划航点）`;
  }
  return "";
});
</script>

<template>
  <div class="tlm" title="滚轮 / 双指捏合缩放；放大后按住左键 / 单指拖动（右下角可回到全图 / 定位到狗）">
    <svg
      ref="svgRef"
      viewBox="0 0 800 460"
      role="img"
      aria-label="任务执行实时地图（滚轮 / 双指捏合缩放，按住拖动）"
      :class="{ 'tlm-panning': dragging, 'tlm-zoomable': view.scale > 1.05 }"
      @wheel.prevent="onWheel"
      @pointerdown="onPointerDown"
      @pointermove="onPointerMove"
      @pointerup="onPointerUp"
      @pointercancel="onPointerUp"
      @dblclick="onDoubleClick"
    >
      <defs>
        <!-- 注意：航段箭头**不用** SVG `<marker>`。marker 挂在缩放组里，放大 8 倍就是
             8 倍大的箭头（路线编辑器 2026-11 就为此改成自己画）；这里按屏幕尺寸画 chevron。 -->
        <pattern id="tlm-grid" width="32" height="32" patternUnits="userSpaceOnUse">
          <path d="M32 0H0V32" fill="none" stroke="#e9eff6" stroke-width="1" />
        </pattern>
      </defs>

      <!-- 整张图共用一个变换：缩放 / 拖动只改这一个 `transform`，
           底图、航点、规划路径、狗都跟着走（图例 / 提示是 HTML 覆盖层，不跟着缩放） -->
      <g :transform="contentTransform">
        <!-- 底图：真实栅格 > 示意底图（无地图包时的相对位置参考） -->
        <template v-if="rasterRect">
          <rect width="800" height="460" fill="#0b1220" />
          <image
            :href="rasterRect.href"
            :x="rasterRect.x"
            :y="rasterRect.y"
            :width="rasterRect.width"
            :height="rasterRect.height"
            preserveAspectRatio="none"
          />
        </template>
        <template v-else-if="frame.schematic">
          <RouteBaseMap />
        </template>
        <template v-else>
          <rect width="800" height="460" fill="#f8fafc" />
          <rect width="800" height="460" fill="url(#tlm-grid)" />
        </template>

        <!-- 本体自己规划的路径：我们下发的航点只是计划，这条才是它打算怎么走。
             画在路线下面，航点 / 航段仍然在最上层，不会被盖住。 -->
        <g v-if="globalPlan || localPlan" class="tlm-plan">
          <polyline
            v-if="localPlan"
            :points="localPlan"
            fill="none"
            stroke="#a855f7"
            stroke-width="2"
            stroke-dasharray="5 5"
            stroke-linecap="round"
            stroke-linejoin="round"
            vector-effect="non-scaling-stroke"
            opacity=".65"
          >
            <title>局部规划路径（本体下一步怎么迈腿，排障用）</title>
          </polyline>
          <polyline
            v-if="globalPlan"
            :points="globalPlan"
            fill="none"
            stroke="#6366f1"
            stroke-width="2.6"
            stroke-linecap="round"
            stroke-linejoin="round"
            vector-effect="non-scaling-stroke"
            opacity=".8"
          >
            <title>
              {{
                planEndsAtLastPoint
                  ? "全局规划路径（本体绕障后打算走的路线）"
                  : "全局规划路径：导航模式按段规划，靛蓝线到本段目标为止；其余航段是蓝色虚线的计划直连"
              }}
            </title>
          </polyline>
        </g>

        <!-- 路线：已走过 = 绿色实线，待执行 = 蓝色虚线。
             `planLegs` = 假时（本体规划已盖住整条路线、且没勾「计划直连」）整组直连航段
             连箭头一起不画，只留航点圆点 —— 规划路径才是狗实际怎么走。
             导航模式一段一规划（靛蓝线到本段目标为止）时，剩下没被盖住的航段照常画，
             但压暗一档：此刻的打算是那条靛蓝线，蓝色虚线只是「后面还要去」。 -->
        <g v-if="points.length">
          <template v-if="planLegs">
            <template v-for="(point, index) in points" :key="`leg-${index}`">
              <line
                v-if="points[index + 1]"
                :x1="point.cx"
                :y1="point.cy"
                :x2="points[index + 1].cx"
                :y2="points[index + 1].cy"
                :stroke="legDone(index) ? '#10b981' : '#0284c7'"
                :stroke-width="legDone(index) ? 3.4 : 3"
                :stroke-dasharray="legDone(index) ? '' : '9 7'"
                :opacity="planLegsFaded ? 0.45 : legDone(index) ? 0.95 : 0.85"
                vector-effect="non-scaling-stroke"
              />
            </template>

            <!-- 航段方向箭头：按**屏幕尺寸**画（缩放组里的 `<marker>` 会跟着放大 8 倍），
                 位置固定在该段中点，已走过 / 太短的段不画（否则箭头盖住航点） -->
            <path
              v-for="(arrow, index) in legArrows"
              :key="`arrow-${index}`"
              d="M-4.2 -4 L1.8 0 L-4.2 4"
              fill="none"
              stroke="#0284c7"
              :stroke-width="mark.legArrowStroke"
              stroke-linecap="round"
              stroke-linejoin="round"
              :opacity="planLegsFaded ? 0.4 : 0.8"
              :transform="`translate(${arrow.x},${arrow.y}) rotate(${arrow.angle}) scale(${markerScale * mark.legArrowScale})`"
            />
            <line
              v-if="loopClosed"
              :x1="points[points.length - 1].cx"
              :y1="points[points.length - 1].cy"
              :x2="points[0].cx"
              :y2="points[0].cy"
              :stroke="doneCount >= points.length ? '#10b981' : '#94a3b8'"
              stroke-width="2.4"
              stroke-dasharray="4 7"
              vector-effect="non-scaling-stroke"
              :opacity="planLegsFaded ? 0.45 : 0.85"
            />
          </template>

          <!-- 航点标记：与路线编辑器（`views/routes/index.vue`）同一套口径 ——
               半径按**屏幕像素**取值（外层 `scale(markerScale)` 反向缩放），
               放大只拉开航点间距，圆点不跟着变成一颗盖住邻点的大球。 -->
          <g
            v-for="point in points"
            :key="`wp-${point.index}`"
            :transform="`translate(${point.cx},${point.cy}) scale(${markerScale})`"
          >
            <title>
              P{{ point.index + 1 }} {{ point.name
              }}{{ skippedSet.has(point.index) ? "（本轮跳过：作业未执行）" : "" }}
            </title>
            <circle
              v-if="point.index === nextIndex"
              :r="mark.wpRing"
              fill="none"
              stroke="#f59e0b"
              stroke-width="1.6"
              :stroke-dasharray="`${mark.wp * 0.36} ${mark.wp * 0.26}`"
              class="tlm-next"
            />
            <circle
              v-if="skippedSet.has(point.index)"
              :r="mark.wpRing"
              fill="none"
              stroke="#ef4444"
              stroke-width="1.4"
              :stroke-dasharray="`${mark.wp * 0.34} ${mark.wp * 0.26}`"
            />
            <circle
              :r="mark.wp"
              fill="#fff"
              :stroke="
                skippedSet.has(point.index)
                  ? '#ef4444'
                  : point.index === nextIndex
                    ? '#f59e0b'
                    : point.index < doneCount
                      ? '#10b981'
                      : '#0284c7'
              "
              :stroke-width="mark.wpStroke"
            />
            <circle
              :r="mark.wpInner"
              :fill="
                skippedSet.has(point.index)
                  ? '#ef4444'
                  : point.index === nextIndex
                    ? '#f59e0b'
                    : point.index < doneCount
                      ? '#10b981'
                      : '#0284c7'
              "
            />
            <!-- 跳过 = 作业没做：一道斜杠，光看颜色容易被当成「已完成」 -->
            <line
              v-if="skippedSet.has(point.index)"
              :x1="-mark.wp * 0.62"
              :y1="-mark.wp * 0.62"
              :x2="mark.wp * 0.62"
              :y2="mark.wp * 0.62"
              stroke="#fff"
              :stroke-width="mark.wpStroke"
              stroke-linecap="round"
            />
            <text
              :y="mark.wpFont * 0.36"
              :font-size="mark.wpFont"
              fill="#fff"
              text-anchor="middle"
              font-weight="700"
            >
              {{ point.index + 1 }}
            </text>
          </g>
        </g>

        <!-- 机器狗实时位置 -->
        <g
          v-if="dog && !dog.offMap"
          :transform="`translate(${dog.x},${dog.y}) scale(${markerScale})`"
          class="tlm-dog"
        >
          <title>{{ dog.label }} · 实时位置</title>
          <circle :r="mark.dogPulse" fill="#0284c7" opacity=".18" class="tlm-dog-pulse" />
          <g :transform="`rotate(${dog.bearing}) scale(${mark.dogArrow})`">
            <path d="M16 0 L2 6.8 L5 0 L2 -6.8 Z" fill="#0284c7" opacity=".9" />
          </g>
          <circle :r="mark.dog" fill="#fff" stroke="#0284c7" :stroke-width="mark.dogStroke" />
          <circle :r="mark.dogInner" fill="#0284c7" />
          <g :transform="`translate(${-mark.labelWidth / 2},${mark.labelOffset})`">
            <rect
              :width="mark.labelWidth"
              :height="mark.labelHeight"
              rx="4"
              fill="#0f172a"
              opacity=".88"
            />
            <text
              :x="mark.labelWidth / 2"
              :y="mark.labelHeight * 0.7"
              :font-size="mark.labelFont"
              fill="#fff"
              text-anchor="middle"
              font-weight="600"
            >
              {{ dog.label }}
            </text>
          </g>
        </g>

      </g>

      <text
        v-if="!points.length && !dog"
        x="400"
        y="230"
        font-size="12"
        fill="#94a3b8"
        text-anchor="middle"
      >
        暂无可展示的航点与设备位置
      </text>
    </svg>

    <!-- 缩放 / 平移工具条（HTML 覆盖层：不跟着地图缩放，永远在同一位置） -->
    <div class="tlm-zoom">
      <button type="button" class="tlm-zoom-icon" title="缩小" aria-label="缩小" @click="zoomAt(view.scale / 1.4)">
        <AppIcon name="minus" :size="12" />
      </button>
      <span class="tlm-zoom-label">{{ zoomLabel }}</span>
      <button type="button" class="tlm-zoom-icon" title="放大" aria-label="放大" @click="zoomAt(view.scale * 1.4)">
        <AppIcon name="plus" :size="12" />
      </button>
      <button type="button" title="回到全图" aria-label="回到全图" @click="resetView">
        <AppIcon name="maximize" :size="12" />全图
      </button>
      <button
        type="button"
        :disabled="!dog"
        :class="{ on: followDog }"
        title="放大并跟住机器狗（狗走到哪地图跟到哪）"
        aria-label="定位到机器狗"
        @click="focusDog"
      >
        <AppIcon name="compass" :size="12" />定位
      </button>
      <label v-if="view.scale > 1.05" class="tlm-zoom-follow" title="狗移动时自动把画面中心跟过去">
        <input v-model="followDog" type="checkbox" />跟随
      </label>
    </div>

    <div class="tlm-legend" aria-label="地图图例">
      <span title="已经走过的航点 / 航段（绿色实线）"><i class="lg-line lg-done" />走过</span>
      <span title="还没走到的航点 / 航段（蓝色虚线）"><i class="lg-line lg-pending" />待执行</span>
      <span title="下一个要去的航点（橙色高亮）"><i class="lg-dot lg-next" />下一目标</span>
      <span v-if="skippedSet.size" title="按异常策略「跳过继续」的航点：作业没有执行">
        <i class="lg-dot lg-skip" />已跳过
      </span>
      <span
        :class="{ dim: !globalPlan }"
        :title="
          globalPlan
            ? '本体自己规划的绕障路径（绕墙 / 绕走廊，靛蓝实线）'
            : '本体还没上报规划路径（老客户端 / 固件不推 1405/1407）'
        "
      >
        <i class="lg-line lg-plan" />本体规划
      </span>
      <span v-if="localPlan" title="本体局部规划（每帧重算，排障用）">
        <i class="lg-line lg-local" />局部规划
      </span>
      <span title="机器狗实时位置（箭头是朝向）"><i class="lg-dot lg-dog" />机器狗</span>
    </div>

    <div v-if="note" class="tlm-note">
      <AppIcon name="warn" />
      <span>{{ note }}</span>
    </div>
  </div>
</template>

<style scoped>
.tlm {
  position: relative;
  border-radius: 10px;
  overflow: hidden;
  border: 1px solid var(--line);
  background: #f8fafc;
  line-height: 0;
}

.tlm svg {
  display: block;
  width: 100%;
  height: auto;
  aspect-ratio: 800 / 460;
  /* 拖动时不要选中文字 / 触发浏览器的手势滚动（触屏） */
  user-select: none;
  touch-action: none;
}

/* 放大之后才提示「可以拖」：1x 时整图已铺满，拖也拖不动 */
.tlm-zoomable {
  cursor: grab;
}

.tlm-panning {
  cursor: grabbing;
}

/* 缩放 / 平移工具条：右下角，压在图上但不吃拖动（按钮自己吃点击） */
.tlm-zoom {
  position: absolute;
  right: 8px;
  bottom: 8px;
  display: flex;
  align-items: center;
  gap: 3px;
  padding: 3px 5px;
  border-radius: 6px;
  background: rgb(255 255 255 / 92%);
  border: 1px solid var(--line-2, #e2e8f0);
  box-shadow: 0 1px 3px rgb(15 23 42 / 8%);
  font-size: 10px;
  line-height: 1.4;
}

.tlm-zoom button {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 3px;
  min-width: 20px;
  height: 19px;
  padding: 0 5px;
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 4px;
  background: #fff;
  color: var(--text, #0f172a);
  font-size: 10px;
  line-height: 1;
  cursor: pointer;
}

.tlm-zoom button.tlm-zoom-icon {
  padding: 0;
  width: 20px;
}

.tlm-zoom button:hover:not(:disabled) {
  background: #f1f5f9;
}

.tlm-zoom button:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

/* 「定位」在跟随时高亮，一眼看出地图现在跟着狗跑 */
.tlm-zoom button.on {
  border-color: #6366f1;
  color: #4338ca;
  background: #eef2ff;
}

.tlm-zoom-label {
  min-width: 34px;
  text-align: center;
  font-weight: 600;
  color: var(--muted);
}

.tlm-zoom-follow {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  cursor: pointer;
  user-select: none;
  color: var(--muted);
}

.tlm-zoom-follow input {
  width: 11px;
  height: 11px;
  margin: 0;
  accent-color: #6366f1;
}

.tlm-legend {
  position: absolute;
  left: 8px;
  bottom: 8px;
  /* 右下角是缩放工具条：图例让出那条宽度，条目多了换行而不是压到按钮上 */
  max-width: calc(100% - 232px);
  display: flex;
  flex-wrap: wrap;
  gap: 4px 10px;
  padding: 4px 8px;
  border-radius: 6px;
  background: rgb(255 255 255 / 88%);
  border: 1px solid var(--line-2, #e2e8f0);
  font-size: 10px;
  line-height: 1.4;
  color: var(--muted);
}

.tlm-legend span {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.tlm-legend i {
  width: 8px;
  height: 8px;
  border-radius: 2px;
  display: inline-block;
  flex: none;
}

.tlm-legend .lg-line {
  width: 14px;
  height: 0;
  border-radius: 0;
  background: none;
  border-top: 2.5px solid transparent;
}

.tlm-legend .lg-line.lg-done {
  border-top-color: #10b981;
}

.tlm-legend .lg-line.lg-pending {
  border-top-color: #0284c7;
  border-top-style: dashed;
}

.tlm-legend .lg-line.lg-plan {
  border-top-color: #6366f1;
}

.tlm-legend .lg-line.lg-local {
  border-top-color: #a855f7;
  border-top-style: dashed;
}

.tlm-legend .lg-dot {
  border-radius: 50%;
}

.tlm-legend .lg-dot.lg-next {
  background: #f59e0b;
  box-shadow: 0 0 0 1.5px #fff, 0 0 0 2.5px #f59e0b;
}

.tlm-legend .lg-dot.lg-skip {
  background: #ef4444;
}

.tlm-legend .lg-dot.lg-dog {
  background: #0284c7;
}

.tlm-legend span.dim {
  opacity: 0.55;
}

.tlm-note {
  position: absolute;
  top: 8px;
  left: 8px;
  right: 8px;
  display: flex;
  align-items: flex-start;
  gap: 6px;
  padding: 5px 8px;
  border-radius: 6px;
  background: rgb(255 251 235 / 94%);
  border: 1px solid #fde68a;
  color: #92400e;
  font-size: 11px;
  line-height: 1.5;
}

.tlm-note .ic {
  width: 13px;
  height: 13px;
  flex: none;
  margin-top: 1px;
}

@media (max-width: 640px) {
  /* 手机端地图只有 200px 高左右：图例和缩放条不再压在图上（会把地图挡住一半），
     改成排在地图下面（同一个卡片内），地图完整露出。 */
  .tlm {
    display: flex;
    flex-direction: column;
    line-height: 1.4;
  }

  .tlm svg {
    order: 1;
  }

  .tlm-zoom {
    position: static;
    order: 2;
    align-self: stretch;
    justify-content: flex-end;
    margin: 6px 8px 0;
    padding: 0;
    gap: 4px;
    border: 0;
    border-radius: 0;
    background: transparent;
    box-shadow: none;
  }

  .tlm-zoom button {
    min-width: 30px;
    height: 30px;
    font-size: 12px;
  }

  .tlm-zoom button.tlm-zoom-icon {
    width: 30px;
    padding: 0;
  }

  .tlm-zoom-follow {
    min-height: 30px;
    padding: 0 2px;
  }

  .tlm-legend {
    position: static;
    order: 3;
    max-width: none;
    margin: 6px 8px 8px;
    padding: 0;
    gap: 4px 10px;
    border: 0;
    border-radius: 0;
    background: transparent;
    font-size: 11px;
  }
}

.tlm-dog-pulse {
  animation: tlmPulse 2.2s ease-out infinite;
  transform-origin: center;
  transform-box: fill-box;
}

.tlm-next {
  animation: tlmSpin 9s linear infinite;
  transform-origin: center;
  transform-box: fill-box;
}

@keyframes tlmPulse {
  0% {
    opacity: 0.28;
    transform: scale(0.9);
  }
  70% {
    opacity: 0;
    transform: scale(1.8);
  }
  100% {
    opacity: 0;
    transform: scale(0.9);
  }
}

@keyframes tlmSpin {
  to {
    transform: rotate(360deg);
  }
}
</style>
