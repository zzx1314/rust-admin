<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from "vue";
import type { Device, MapRaster, MapVersion } from "@/api/types";
import { frameOf, type MapFrame } from "@/utils/coords";
import AppIcon from "./AppIcon.vue";

/**
 * 首页「园区实时态势」地图
 *
 * 只读：设备点位 + ROS 栅格底图（没有底图时画示意底图），点设备跳设备页。
 *
 * **移动朝向**：心跳只带 `x, y`（`1401` 的偏航角没进心跳，见 `client/task/state.rs`），
 * 所以朝向由**相邻两帧位置**推（`atan2(-dy, dx)`，地图 y 向上、画布 y 向下要翻符号）。
 * 两条口径：位移 ≥ 0.25 m 才更新（定位抖动 10s 一次也能差出几十厘米）；
 * 90s 没动过 / 离线就不画箭头——“车停着”不该有个方向。
 * 想要更准的朝向（本体真偏航，含原地转身）得让心跳带上 yaw 或改用
 * `GET /devices/{id}/path` 的 `body_pose`，那是另一件事。
 *
 * **缩放 / 拖动**（2026-12 起，与任务监控（`TaskLiveMap`）、路线编辑器同一套交互）：
 * 滚轮以光标为中心放大（1x~8x）、双击放大、放大后左键拖动平移，右下角有
 * ＋ / － / 100% / 全图。首页卡片本身不高（430 内容高），园区一大设备就挤在一起，
 * 不给缩放的话“哪台车在哪个楼旁边”根本看不出来。
 *
 * 三条口径（别改坏，都是现场踩过的）：
 * 1. 底图 / 点位全画在**一个** `<g :transform>` 里，不搞第二套变换（两套叠加必然错位）；
 * 2. 设备点位反向缩放（`scale(markerScale)`）：放大只拉开间距，圆点恒定屏幕大小，
 *    否则 800% 时就是几十像素的大球，相邻点位互相盖住；
 * 3. 缩放 / 全图按钮是 **HTML 覆盖层**，不塞进 SVG（塞进去会跟着放大、还挡点位）。
 */
const props = withDefaults(
  defineProps<{
    devices?: Device[];
    map?: MapVersion | null;
    raster?: MapRaster | null;
  }>(),
  { devices: () => [], map: null, raster: null }
);

const emit = defineEmits<{ select: [device: Device] }>();

/** 画布尺寸（与模板 viewBox 保持一致） */
const VIEW_W = 860;
const VIEW_H = 430;
/** 底图四周留白，避免设备点位贴在边框上 */
const PAD = 40;

/** 把设备上报的 `"x, y"`（地图米）解析成坐标 */
function parsePosition(raw?: string | null): { x: number; y: number } | null {
  if (!raw) return null;
  const numbers = raw.match(/-?\d+(?:\.\d+)?/g);
  if (!numbers || numbers.length < 2) return null;
  const x = Number.parseFloat(numbers[0]);
  const y = Number.parseFloat(numbers[1]);
  return Number.isFinite(x) && Number.isFinite(y) ? { x, y } : null;
}

/** 画布内的绘图区 */
const area = computed(() => ({
  x: PAD,
  y: PAD,
  width: VIEW_W - PAD * 2,
  height: VIEW_H - PAD * 2
}));

/** 真实地图坐标 → 画布像素（与 utils/coords 的公式一致，只是画布尺寸不同） */
function frameLayout(frame: MapFrame) {
  const worldW = Math.max(frame.width * frame.resolution, 0.001);
  const worldH = Math.max(frame.height * frame.resolution, 0.001);
  const scale = Math.min(area.value.width / worldW, area.value.height / worldH);
  const drawW = worldW * scale;
  const drawH = worldH * scale;
  return {
    scale,
    drawW,
    drawH,
    rectX: area.value.x + (area.value.width - drawW) / 2,
    rectY: area.value.y + (area.value.height - drawH) / 2,
    worldW,
    worldH
  };
}

function projectMeters(
  frame: MapFrame,
  layout: ReturnType<typeof frameLayout>,
  point: { x: number; y: number }
) {
  const left = layout.rectX + (point.x - frame.originX) * layout.scale;
  const bottom = layout.rectY + layout.drawH - (point.y - frame.originY) * layout.scale;
  return {
    x: Math.min(VIEW_W - 16, Math.max(16, left)),
    y: Math.min(VIEW_H - 16, Math.max(16, bottom))
  };
}

/** 没有绑定时按设备坐标范围归一化，至少能看出相对位置 */
function normalizedProjector(points: Array<{ x: number; y: number }>) {
  if (points.length < 2) {
    return () => ({ x: VIEW_W / 2, y: VIEW_H / 2 });
  }
  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const point of points) {
    minX = Math.min(minX, point.x);
    maxX = Math.max(maxX, point.x);
    minY = Math.min(minY, point.y);
    maxY = Math.max(maxY, point.y);
  }
  const spanX = maxX - minX;
  const spanY = maxY - minY;
  return (point: { x: number; y: number }) => {
    const fx = spanX > 0.001 ? (point.x - minX) / spanX : 0.5;
    // 地图 y 向上、画布 y 向下
    const fy = spanY > 0.001 ? 1 - (point.y - minY) / spanY : 0.5;
    return {
      x: area.value.x + 24 + fx * (area.value.width - 48),
      y: area.value.y + 24 + fy * (area.value.height - 48)
    };
  };
}

// ─── 移动朝向 ──────────────────────────────────────────────
//
// 心跳只有 `"x, y"`（`1401` 的偏航没进心跳），朝向只能靠**相邻两帧位置**推。
// 10s 一次心跳下这套东西只有两个前提：位移够大才算真的在走、停了就别再指方向。

/** 位移超过这个（米）才更新朝向：定位抖动 10s 也能差几十厘米 */
const HEADING_MIN_MOVE_M = 0.25;
/** 这么久没动过就不画箭头（车停着 / 充电中不该有个方向） */
const HEADING_STALE_MS = 90_000;

interface Heading {
  x: number;
  y: number;
  /** 画布坐标系的角度（度，顺时针为正，SVG `rotate()` 直接吃） */
  angle: number;
  /** 最近一次「真的移动过」的时刻；0 = 还没移动过 */
  movedAt: number;
}

const headings = new Map<number, Heading>();
/** 每次收到新的设备列表就跳一下，让 `markers` 重算「箭头是否过期」 */
const nowMs = ref(Date.now());

const markers = computed(() => {
  const frame = frameOf(props.map);
  const layout = frameLayout(frame);
  // 挂一下 `nowMs`：没有新位移的设备也需要在每次心跳轮询后重算「箭头是否过期」
  const stamp = nowMs.value;
  const parsed = props.devices
    .map(device => ({ device, point: parsePosition(device.position) }))
    .filter((item): item is { device: Device; point: { x: number; y: number } } =>
      Boolean(item.point)
    );

  const project = frame.schematic
    ? normalizedProjector(parsed.map(item => item.point))
    : (point: { x: number; y: number }) => projectMeters(frame, layout, point);

  // 没有上报坐标的设备按圆周均匀摆放，避免全部叠在一个点上
  const missing = props.devices.length - parsed.length;
  let missingIndex = 0;
  return props.devices.map(device => {
    const point = parsePosition(device.position);
    let position: { x: number; y: number };
    if (point) {
      position = project(point);
    } else {
      const angle = missing > 1 ? (missingIndex / missing) * Math.PI * 2 : Math.PI / 2;
      missingIndex += 1;
      position = {
        x: VIEW_W / 2 + Math.cos(angle) * 150,
        y: VIEW_H / 2 + Math.sin(angle) * 80
      };
    }
    return { ...device, ...position, heading: headingOf(device, stamp) };
  });
});

// 每收到一帧设备列表就推进一次朝向状态：位移够大才改角度，否则只挪位置
watch(
  () => props.devices,
  devices => {
    const stamp = Date.now();
    nowMs.value = stamp;
    const alive = new Set<number>();
    for (const device of devices) {
      const point = parsePosition(device.position);
      if (!point) continue;
      alive.add(device.id);
      const prev = headings.get(device.id);
      if (!prev) {
        headings.set(device.id, { x: point.x, y: point.y, angle: 0, movedAt: 0 });
        continue;
      }
      const dx = point.x - prev.x;
      const dy = point.y - prev.y;
      if (Math.hypot(dx, dy) >= HEADING_MIN_MOVE_M) {
        // 地图 y 向上、画布 y 向下：屏幕角度取反（与 TaskLiveMap / 路线编辑器同一口径）
        headings.set(device.id, {
          x: point.x,
          y: point.y,
          angle: (Math.atan2(-dy, dx) * 180) / Math.PI,
          movedAt: stamp
        });
      } else {
        // 没动（或只是定位抖）：位置跟着更新，角度和「最后移动时刻」保留
        headings.set(device.id, { ...prev, x: point.x, y: point.y });
      }
    }
    // 设备被删 / 换了园区：不要攒没用的记录
    for (const id of [...headings.keys()]) {
      if (!alive.has(id)) headings.delete(id);
    }
  },
  { immediate: true }
);

/** 这台设备此刻该不该画朝向箭头：离线 / 没动过 / 停了 90s 以上都不画 */
function headingOf(device: Device, stamp: number): number | null {
  if (device.status === "离线") return null;
  const heading = headings.get(device.id);
  if (!heading || !heading.movedAt) return null;
  if (stamp - heading.movedAt > HEADING_STALE_MS) return null;
  return heading.angle;
}

const rasterRect = computed(() => {
  const raster = props.raster;
  if (!raster || !raster.width || !raster.height) return null;
  const frame = frameOf(props.map);
  if (frame.schematic) return null;
  const layout = frameLayout(frame);
  return {
    href: raster.image,
    x: layout.rectX,
    y: layout.rectY,
    width: layout.drawW,
    height: layout.drawH
  };
});

const hasRaster = computed(() => Boolean(rasterRect.value));

function toneOf(device: Device): string {
  if (device.status === "故障") return "#ef4444";
  if (device.status === "执行任务") return "#0284c7";
  if (device.status === "充电中") return "#f59e0b";
  if (device.status === "在线待命") return "#10b981";
  return "#94a3b8";
}

function labelColor(device: Device): string {
  if (device.status === "故障") return "#dc2626";
  return "#0f172a";
}

function tooltip(device: Device): string {
  const parts = [device.deviceId, device.status];
  if (device.zoneName) parts.push(device.zoneName);
  if (device.bodyOnline) parts.push(`电量 ${device.battery}%`);
  if (device.position) parts.push(`坐标 ${device.position}`);
  return parts.join(" · ");
}

// ─── 缩放 / 平移 ────────────────────────────────────────────
//
// 只维护三个数：`scale` / `tx` / `ty`（viewBox 单位）。不引第三方手势库：
// 滚轮 + 指针拖动一共三十行，还不用处理「库里自己也会平移」那种双重变换。

const MIN_SCALE = 1;
const MAX_SCALE = 8;
/** 平移后地图至少留这么多在视口里，避免「一把拖飞了，怎么拖都找不回来」 */
const PAN_KEEP = 70;

const svgRef = ref<SVGSVGElement | null>(null);
const view = reactive({ scale: 1, tx: 0, ty: 0 });
const dragging = ref(false);
let dragOrigin: { x: number; y: number; tx: number; ty: number } | null = null;
/** 拖动过（哪怕几像素）= 这一下 pointerup 后的 click 不能当成「点设备」 */
let dragged = false;

const contentTransform = computed(
  () => `translate(${view.tx.toFixed(2)} ${view.ty.toFixed(2)}) scale(${view.scale.toFixed(3)})`
);

const zoomLabel = computed(() => `${Math.round(view.scale * 100)}%`);

/** 点位反向缩放：放大只拉开间距，圆点 / 标签恒定屏幕大小 */
const markerScale = computed(() => Math.min(1, 1 / view.scale));

/**
 * 把视图拉回可视范围：
 * 没放大 → 偏移强制归零（否则会露白边）；放大后 → 两侧各留 `PAN_KEEP` 内容。
 */
function clampView() {
  view.tx = axisClamp(view.tx, VIEW_W * view.scale, VIEW_W);
  view.ty = axisClamp(view.ty, VIEW_H * view.scale, VIEW_H);
}

function axisClamp(offset: number, size: number, viewport: number) {
  if (size <= viewport + 0.5) return 0;
  return Math.min(viewport - PAN_KEEP, Math.max(PAN_KEEP - size, offset));
}

/** 以 viewBox 坐标 `(cx, cy)` 为中心缩放到 `scale`（滚轮 / 按钮共用） */
function zoomAt(scale: number, cx = VIEW_W / 2, cy = VIEW_H / 2) {
  const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale));
  if (Math.abs(next - view.scale) < 0.001) return;
  const ratio = next / view.scale;
  view.tx = cx - (cx - view.tx) * ratio;
  view.ty = cy - (cy - view.ty) * ratio;
  view.scale = next;
  clampView();
}

/** 屏幕坐标 → viewBox 坐标（SVG 默认 `preserveAspectRatio` 等比缩放） */
function toViewBox(event: { clientX: number; clientY: number }) {
  const rect = svgRef.value?.getBoundingClientRect();
  if (!rect || !rect.width) return { x: VIEW_W / 2, y: VIEW_H / 2 };
  return {
    x: ((event.clientX - rect.left) / rect.width) * VIEW_W,
    y: ((event.clientY - rect.top) / rect.height) * VIEW_H
  };
}

function onWheel(event: WheelEvent) {
  const point = toViewBox(event);
  // deltaY 正 = 向下滚 = 缩小；每格 15%，触控板的细碎 delta 也能用
  zoomAt(view.scale * (event.deltaY < 0 ? 1.15 : 1 / 1.15), point.x, point.y);
}

/** 双击放大（同样以光标为中心），到上限后不再变 */
function onDoubleClick(event: MouseEvent) {
  const point = toViewBox(event);
  zoomAt(view.scale * 1.6, point.x, point.y);
}

function onPointerDown(event: PointerEvent) {
  // 只接左键：右键留给浏览器菜单
  if (event.button !== 0) return;
  dragged = false;
  // 1x 时整图已铺满，拖也没得拖（clampView 会把它拉回原位），不必进入拖动
  if (view.scale <= MIN_SCALE + 0.001) return;
  dragOrigin = { x: event.clientX, y: event.clientY, tx: view.tx, ty: view.ty };
  dragging.value = true;
  // 指针捕获挂在 svg 自身；点位上的 click 靠 `dragged` 让位（见 onDeviceClick）
  svgRef.value?.setPointerCapture(event.pointerId);
}

function onPointerMove(event: PointerEvent) {
  if (!dragOrigin) return;
  const rect = svgRef.value?.getBoundingClientRect();
  if (!rect || !rect.width) return;
  const dx = event.clientX - dragOrigin.x;
  const dy = event.clientY - dragOrigin.y;
  if (Math.abs(dx) + Math.abs(dy) > 4) dragged = true;
  // 屏幕像素 → viewBox 单位（容器是自适应的，不能直接加减像素）
  const ratio = VIEW_W / rect.width;
  view.tx = dragOrigin.tx + dx * ratio;
  view.ty = dragOrigin.ty + dy * ratio;
  clampView();
}

function onPointerUp() {
  dragOrigin = null;
  dragging.value = false;
}

/** 回到全图（1x、居中） */
function resetView() {
  view.scale = 1;
  view.tx = 0;
  view.ty = 0;
}

function onDeviceClick(device: Device) {
  // 拖着地图经过设备、松手：这一下是拖拽的尾巴，不能跳页
  if (dragged) {
    dragged = false;
    return;
  }
  emit("select", device);
}

// 换园区 / 换底图：缩放与偏移回到全图（上一张图的视野对新图没有意义）
watch(
  () => props.map?.id ?? null,
  () => resetView()
);

onBeforeUnmount(() => {
  dragOrigin = null;
});
</script>

<template>
  <div class="psm-wrap">
    <svg
      ref="svgRef"
      viewBox="0 0 860 430"
      role="img"
      aria-label="园区实时态势地图"
      :class="{ 'psm-zoomable': view.scale > 1.05, 'psm-panning': dragging }"
      :style="{ touchAction: view.scale > 1.05 ? 'none' : 'auto' }"
      @wheel.prevent="onWheel"
      @dblclick="onDoubleClick"
      @pointerdown="onPointerDown"
      @pointermove="onPointerMove"
      @pointerup="onPointerUp"
      @pointercancel="onPointerUp"
    >
      <defs>
        <pattern id="grid" width="34" height="34" patternUnits="userSpaceOnUse">
          <path d="M34 0H0V34" fill="none" stroke="#e8eef5" stroke-width="1" />
        </pattern>
        <linearGradient id="situation-bg" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stop-color="#f8fbfe" />
          <stop offset="1" stop-color="#eef4f9" />
        </linearGradient>
      </defs>

      <!-- 整张图（底图 + 点位）共用一个变换：不要在这里再套第二套 translate -->
      <g :transform="contentTransform">
        <rect width="860" height="430" fill="url(#situation-bg)" />
        <rect width="860" height="430" fill="url(#grid)" />

        <!-- 真实 ROS 地图底图：设备点位与底图共用同一套米制坐标 -->
        <image
          v-if="rasterRect"
          :href="rasterRect.href"
          :x="rasterRect.x"
          :y="rasterRect.y"
          :width="rasterRect.width"
          :height="rasterRect.height"
          preserveAspectRatio="none"
          style="image-rendering: pixelated"
        />

        <!-- 没有地图包时的示意底图（不标具体建筑名，避免把示意当真实园区） -->
        <g v-else>
          <rect
            x="24"
            y="22"
            width="812"
            height="386"
            rx="14"
            fill="none"
            stroke="#cbd5e1"
            stroke-width="2"
            stroke-dasharray="9 7"
          />
          <path d="M40 210 H820" stroke="#e6edf5" stroke-width="28" stroke-linecap="round" />
          <path d="M430 32 V398" stroke="#e6edf5" stroke-width="24" stroke-linecap="round" />
          <g fill="#e4ebf3" stroke="#d3dfea" stroke-width="1.2" opacity=".85">
            <rect x="76" y="62" width="150" height="86" rx="6" />
            <rect x="268" y="58" width="120" height="96" rx="6" />
            <rect x="92" y="262" width="132" height="94" rx="6" />
            <rect x="268" y="268" width="122" height="88" rx="6" />
            <rect x="478" y="58" width="140" height="92" rx="6" />
            <rect x="482" y="262" width="96" height="94" rx="6" />
            <rect x="626" y="276" width="120" height="76" rx="6" />
          </g>
          <text
            x="430"
            y="412"
            font-size="10.5"
            fill="#94a3b8"
            text-anchor="middle"
            letter-spacing=".5"
          >
            示意底图 · 园区地图包未绑定或不可用
          </text>
        </g>

        <g
          v-for="device in markers"
          :key="device.id"
          :transform="`translate(${device.x},${device.y}) scale(${markerScale})`"
          style="cursor: pointer"
          @click="onDeviceClick(device)"
        >
          <title>{{ tooltip(device) }}</title>
          <!-- 移动朝向：贴在点位外侧的箭头，跟着「最近一次真的移动」的方向转。
               画在 `markerScale` 里面，所以放大只拉开间距、箭头大小不变。 -->
          <g v-if="device.heading !== null" :transform="`rotate(${device.heading})`">
            <path
              d="M19 0 L12.8 -5 L12.8 5 Z"
              :fill="toneOf(device)"
              stroke="#fff"
              stroke-width="1.1"
              stroke-linejoin="round"
            />
          </g>
          <circle
            r="14"
            :fill="toneOf(device)"
            opacity=".25"
            :class="{ 'map-pulse': device.status === '执行任务' }"
          />
          <circle r="11" fill="#fff" :stroke="toneOf(device)" stroke-width="2" />
          <circle r="5" :fill="toneOf(device)" />
          <!-- 编号标签抬高 6 个单位：给朝上的箭头（tip 在 -19）留出空隙，
               否则箭头会被标签框盖住一半 -->
          <g transform="translate(-23,-44)">
            <rect width="48" height="17" rx="5" :fill="labelColor(device)" opacity=".9" />
            <text x="24" y="12" font-size="9.5" fill="#fff" text-anchor="middle" font-weight="600">
              {{ device.deviceId }}
            </text>
          </g>
        </g>
      </g>

      <!-- 空态放在缩放组外面：放大后文字不会偏出画面 -->
      <text
        v-if="!markers.length"
        x="430"
        y="220"
        font-size="12"
        fill="#94a3b8"
        text-anchor="middle"
      >
        该园区暂无可展示设备
      </text>
    </svg>

    <!-- 缩放控件是 HTML 覆盖层：不跟着 SVG 缩放，也不挡点位 -->
    <div class="psm-zoom">
      <button type="button" title="缩小" @click="zoomAt(view.scale / 1.4)">－</button>
      <span class="psm-zoom-label">{{ zoomLabel }}</span>
      <button type="button" title="放大" @click="zoomAt(view.scale * 1.4)">＋</button>
      <button type="button" class="psm-fit" title="回到全图" @click="resetView">
        <AppIcon name="maximize" />全图
      </button>
    </div>
  </div>
</template>

<style scoped>
.psm-wrap {
  position: relative;
}

.psm-wrap > svg {
  display: block;
  width: 100%;
  height: auto;
}

.psm-zoomable {
  cursor: grab;
}

.psm-panning {
  cursor: grabbing;
}

/* 拖动地图时不要选中设备编号之类的文字 */
.psm-panning,
.psm-panning * {
  user-select: none;
}

.map-pulse {
  animation: mapPulse 2s infinite;
}

@keyframes mapPulse {
  0% {
    opacity: 0.35;
    transform: scale(1);
  }
  70% {
    opacity: 0;
    transform: scale(1.8);
  }
  100% {
    opacity: 0.35;
    transform: scale(1);
  }
}

.psm-zoom {
  position: absolute;
  right: 12px;
  bottom: 12px;
  display: flex;
  align-items: center;
  gap: 2px;
  background: rgba(255, 255, 255, 0.92);
  border: 1px solid var(--line, #e2e8f0);
  border-radius: 9px;
  padding: 3px;
  box-shadow: var(--shadow, 0 2px 8px rgba(15, 23, 42, 0.08));
}

.psm-zoom button {
  border: none;
  background: transparent;
  color: var(--text-2, #475569);
  font-size: 13px;
  line-height: 1;
  min-width: 24px;
  height: 24px;
  border-radius: 6px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 3px;
  padding: 0 6px;
}

.psm-zoom button:hover {
  background: #f1f5f9;
  color: var(--brand, #0284c7);
}

.psm-zoom-label {
  font-size: 10.5px;
  color: var(--muted, #94a3b8);
  min-width: 34px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}

.psm-fit {
  font-size: 10.5px !important;
}

.psm-fit :deep(.ic),
.psm-fit .ic {
  width: 12px;
  height: 12px;
}
</style>
