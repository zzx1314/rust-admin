<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import AppIcon from "@/components/AppIcon.vue";
import MobileShell from "@/components/MobileShell.vue";
import StatusTag from "@/components/StatusTag.vue";
import { dashboardApi, mapApi } from "@/api/ops";
import type { DashboardSummary, Device, MapRaster, MapVersion } from "@/api/types";
import { showToast } from "@/api/http";
import { frameOf, mapToCanvas, parseMapPosition, rasterRectOf } from "@/utils/coords";
import { alertLevelTone, shortTime } from "@/utils/format";

const router = useRouter();
const summary = ref<DashboardSummary | null>(null);
const loading = ref(true);
const error = ref("");
const selectedParkId = ref<number | null>(null);
const mapStage = ref<HTMLElement | null>(null);
const maps = ref<MapVersion[]>([]);
const raster = ref<MapRaster | null>(null);
const rasterLoading = ref(false);
const rasterError = ref("");
const rasterCache = new Map<string, MapRaster>();
let rasterToken = 0;
let refreshTimer: number | null = null;
let refreshing = false;

const DEVICE_COLORS: Record<string, string> = {
  在线待命: "#047857",
  执行任务: "#1d4ed8",
  充电中: "#b45309",
  待绑定: "#7c3aed",
  离线: "#94a3b8",
  故障: "#b91c1c"
};

async function load(silent = false) {
  if (refreshing) return;
  refreshing = true;
  if (!silent) {
    loading.value = true;
    error.value = "";
  }
  try {
    const options = silent ? { silent: true } : undefined;
    const data = await dashboardApi.summary(options);
    summary.value = data;
    try {
      maps.value = await mapApi.list(undefined, options);
    } catch {
      // 地图列表只用于态势图底图，失败时保留上一次结果，不影响驾驶舱主数据
    }
    if (selectedParkId.value == null && data.parks.length > 0) {
      selectedParkId.value = data.parks[0].id;
    }
    if (selectedParkId.value != null && !data.parks.some(p => p.id === selectedParkId.value)) {
      selectedParkId.value = data.parks[0]?.id ?? null;
    }
    error.value = "";
  } catch (err) {
    if (!silent) error.value = "驾驶舱数据加载失败，请重试";
    if (!summary.value) console.warn("dashboard load failed", err);
  } finally {
    loading.value = false;
    refreshing = false;
  }
}

const kpis = computed(() => {
  const k = summary.value?.kpis;
  if (!k) return [];
  return [
    {
      key: "online",
      label: "在线设备",
      icon: "dog",
      color: "#047857",
      bg: "#ecfdf5",
      value: String(k.onlineDevices.value),
      unit: `/ ${k.onlineDevices.total} 台`,
      foot: k.onlineDevices.foot
    },
    {
      key: "tasks",
      label: "今日巡检任务",
      icon: "task",
      color: "#1d4ed8",
      bg: "#eff6ff",
      value: String(k.todayTasks.value),
      unit: `完成 ${k.todayTasks.completed}`,
      foot: `完成率 ${k.todayTasks.rate}%`
    },
    {
      key: "parks",
      label: "在管园区",
      icon: "park",
      color: "#0369a1",
      bg: "#e3f4fd",
      value: String(k.parks.value),
      unit: `${k.parks.zones} 区域`,
      foot: `面积 ${k.parks.area} ㎡`
    },
    {
      key: "alerts",
      label: "待处理告警",
      icon: "bell",
      color: "#b91c1c",
      bg: "#fef2f2",
      value: String(k.pendingAlerts.value),
      unit: "/ 条",
      foot: k.pendingAlerts.foot
    }
  ];
});

const parks = computed(() => summary.value?.parks ?? []);

const selectedPark = computed(() => parks.value.find(park => park.id === selectedParkId.value) ?? null);

const selectedMap = computed(() => {
  const park = selectedPark.value;
  if (!park) return null;
  return (
    maps.value.find(item => item.id === park.mapVersionId) ??
    maps.value.find(item => item.parkId === park.id && item.status !== "已归档") ??
    null
  );
});

const mapFrame = computed(() => frameOf(selectedMap.value));

const rasterBox = computed(() => rasterRectOf(mapFrame.value, raster.value));

const visibleDevices = computed<Device[]>(() => {
  const list = summary.value?.mapDevices ?? [];
  if (selectedParkId.value == null) return list;
  return list.filter(device => device.parkId === selectedParkId.value);
});

async function loadRaster(map: MapVersion | null) {
  const token = ++rasterToken;
  rasterError.value = "";
  if (!map || !map.filePath) {
    raster.value = null;
    rasterLoading.value = false;
    return;
  }
  const cached = rasterCache.get(map.id);
  if (cached) {
    raster.value = cached;
    rasterLoading.value = false;
    return;
  }
  rasterLoading.value = true;
  try {
    const data = await mapApi.raster(map.id);
    rasterCache.set(map.id, data);
    if (token === rasterToken) raster.value = data;
  } catch {
    if (token === rasterToken) {
      raster.value = null;
      rasterError.value = "地图底图加载失败，已回退示意底图";
    }
  } finally {
    if (token === rasterToken) rasterLoading.value = false;
  }
}

watch(
  () => selectedMap.value?.id ?? null,
  () => void loadRaster(selectedMap.value),
  { immediate: true }
);

const mapPoints = computed(() => {
  const items = visibleDevices.value
    .map(device => {
      const pos = parseMapPosition(device.position);
      return pos ? { device, ...pos } : null;
    })
    .filter((item): item is { device: Device; x: number; y: number } => item !== null);
  if (!items.length) return [] as Array<{ device: Device; cx: number; cy: number }>;
  // 绑定真实地图时按地图米制坐标直接投影，位置与原图严格对齐
  if (!mapFrame.value.schematic) {
    return items.map(item => {
      const pos = mapToCanvas(mapFrame.value, item.x, item.y);
      return { device: item.device, cx: pos.x, cy: pos.y };
    });
  }
  // 没绑地图 / 地图包缺失：按设备坐标范围归一化，至少能看出相对位置
  const xs = items.map(i => i.x);
  const ys = items.map(i => i.y);
  const minX = Math.min(...xs);
  const maxX = Math.max(...xs);
  const minY = Math.min(...ys);
  const maxY = Math.max(...ys);
  const spanX = Math.max(1, maxX - minX);
  const spanY = Math.max(1, maxY - minY);
  const pad = 0.12;
  return items.map(item => ({
    device: item.device,
    cx: 60 + ((item.x - minX) / spanX) * (800 - 120 + spanX * pad),
    cy: 380 - ((item.y - minY) / spanY) * 300
  }));
});

const deviceStatusTotal = computed(() =>
  (summary.value?.deviceStatus ?? []).reduce((sum, item) => sum + item.value, 0)
);

const donutSegments = computed(() => {
  const data = summary.value?.deviceStatus ?? [];
  const total = deviceStatusTotal.value || 1;
  const radius = 42;
  const circumference = 2 * Math.PI * radius;
  let offset = 0;
  return data.map(item => {
    const fraction = item.value / total;
    const length = fraction * circumference;
    const segment = {
      ...item,
      color: DEVICE_COLORS[item.name] ?? item.color ?? "#0284c7",
      dasharray: `${Math.max(0, length - 2)} ${circumference - Math.max(0, length - 2)}`,
      dashoffset: -offset,
      percent: Math.round(fraction * 100)
    };
    offset += length;
    return segment;
  });
});

const trendMax = computed(() => {
  const t = summary.value?.trend;
  if (!t) return 1;
  return Math.max(1, ...t.plan, ...t.done);
});

const trendDays = computed(() => {
  const t = summary.value?.trend;
  if (!t) return [];
  return t.days.map((day, index) => ({
    day,
    plan: t.plan[index] ?? 0,
    done: t.done[index] ?? 0
  }));
});

function exportReport() {
  const data = summary.value;
  if (!data) return;
  const rows: (string | number)[][] = [
    ["指标", "数值"],
    ["在线设备", `${data.kpis.onlineDevices.value}/${data.kpis.onlineDevices.total}`],
    ["任务总数", data.kpis.todayTasks.value],
    ["任务完成率", `${data.kpis.todayTasks.rate}%`],
    ["在管园区", data.kpis.parks.value],
    ["巡检区域", data.kpis.parks.zones],
    ["待处理告警", data.kpis.pendingAlerts.value],
    [],
    ["日期", ...data.trend.days],
    ["计划", ...data.trend.plan],
    ["完成", ...data.trend.done]
  ];
  const csv = rows.map(row => row.map(cell => `"${String(cell ?? "").replace(/"/g, '""')}"`).join(",")).join("\n");
  const blob = new Blob([`\ufeff${csv}`], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = "robodog-daily-report.csv";
  link.click();
  URL.revokeObjectURL(url);
  showToast("运行日报已导出", "success");
}

async function toggleFullscreen() {
  const el = mapStage.value;
  if (!el) return;
  try {
    if (document.fullscreenElement) await document.exitFullscreen();
    else await el.requestFullscreen();
  } catch {
    showToast("当前容器不支持全屏", "warn");
  }
}

onMounted(() => {
  void load();
  refreshTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") void load(true);
  }, 15000);
});

onBeforeUnmount(() => {
  if (refreshTimer) clearInterval(refreshTimer);
});
</script>

<template>
  <MobileShell title="总览驾驶舱" tab="dashboard">
    <div class="page-head">
      <h1>总览驾驶舱</h1>
      <p>实时掌握园区、设备与巡检任务的运行态势</p>
    </div>

    <div class="action-row">
      <button class="btn sm" @click="router.push('/parks')">
        <AppIcon name="park" :size="16" />园区管理
      </button>
      <button class="btn sm" :disabled="!summary" @click="exportReport">
        <AppIcon name="download" :size="16" />导出日报
      </button>
      <button class="btn sm icon-only" aria-label="全屏" @click="toggleFullscreen">
        <AppIcon name="maximize" :size="16" />
      </button>
    </div>

    <template v-if="loading && !summary">
      <div class="kpi-grid">
        <div v-for="n in 4" :key="n" class="kpi-card">
          <div class="skeleton" style="width: 60%; height: 12px" />
          <div class="skeleton" style="margin-top: 14px; width: 45%; height: 26px" />
          <div class="skeleton" style="margin-top: 10px; width: 70%; height: 10px" />
        </div>
      </div>
      <div class="card">
        <div class="skeleton" style="width: 40%; height: 14px" />
        <div class="skeleton" style="margin-top: 12px; height: 180px" />
      </div>
    </template>

    <div v-else-if="error && !summary" class="error-box">
      <span>{{ error }}</span>
      <button class="btn sm" @click="load()">重试</button>
    </div>

    <template v-else-if="summary">
      <!-- KPI -->
      <div class="kpi-grid">
        <div v-for="item in kpis" :key="item.key" class="kpi-card">
          <div class="kpi-top">
            <span class="kpi-icon" :style="{ background: item.bg, color: item.color }">
              <AppIcon :name="item.icon" :size="14" />
            </span>
            <span class="kpi-label">{{ item.label }}</span>
          </div>
          <div class="kpi-value" :class="{ shrink: item.value.length >= 4 }">
            {{ item.value }}<span class="kpi-unit">{{ item.unit }}</span>
          </div>
          <div class="kpi-foot">{{ item.foot }}</div>
        </div>
      </div>

      <!-- 园区态势 -->
      <section ref="mapStage" class="card">
        <div class="card-head">
          <div class="card-title">
            <AppIcon name="pin" :size="16" />园区态势
            <span class="card-sub">{{ visibleDevices.length }} 台设备</span>
          </div>
          <button class="btn sm icon-only" aria-label="全屏" @click="toggleFullscreen">
            <AppIcon name="maximize" :size="14" />
          </button>
        </div>

        <div v-if="parks.length" class="chip-row">
          <button
            v-for="park in parks"
            :key="park.id"
            class="chip"
            :class="{ on: selectedParkId === park.id }"
            @click="selectedParkId = park.id"
          >
            {{ park.parkName }}
          </button>
        </div>

        <div class="map-stage" style="margin-top: 8px; aspect-ratio: 800 / 460">
          <svg viewBox="0 0 800 460" preserveAspectRatio="xMidYMid meet">
            <defs>
              <pattern id="dash-grid" width="40" height="40" patternUnits="userSpaceOnUse">
                <path d="M 40 0 L 0 0 0 40" fill="none" stroke="#dbe8f3" stroke-width="1" />
              </pattern>
            </defs>
            <rect x="0" y="0" width="800" height="460" fill="#eaf4fb" />
            <image
              v-if="rasterBox"
              :href="rasterBox.href"
              :x="rasterBox.x"
              :y="rasterBox.y"
              :width="rasterBox.width"
              :height="rasterBox.height"
              preserveAspectRatio="none"
            />
            <template v-else>
              <rect x="0" y="0" width="800" height="460" fill="url(#dash-grid)" />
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
            <g v-for="point in mapPoints" :key="point.device.id">
              <circle
                :cx="point.cx"
                :cy="point.cy"
                r="16"
                :fill="DEVICE_COLORS[point.device.status] ?? '#0369a1'"
                opacity="0.18"
              />
              <circle
                :cx="point.cx"
                :cy="point.cy"
                r="8"
                :fill="DEVICE_COLORS[point.device.status] ?? '#0369a1'"
                stroke="#fff"
                stroke-width="2"
              />
              <text
                :x="point.cx"
                :y="point.cy - 18"
                text-anchor="middle"
                font-size="18"
                fill="#0f172a"
              >
                {{ point.device.deviceId }}
              </text>
            </g>
          </svg>
          <div
            v-if="selectedMap"
            style="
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
            "
          >
            {{ selectedMap.mapName
            }}{{ rasterLoading ? " · 地图加载中…" : rasterError ? ` · ${rasterError}` : "" }}
          </div>
          <div v-if="!mapPoints.length" class="empty-state" style="position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; pointer-events: none">
            <AppIcon name="pin" :size="28" />
            <div style="margin-top: 6px">暂无设备定位坐标</div>
          </div>
        </div>

        <div class="map-legend">
          <span v-for="(color, name) in DEVICE_COLORS" :key="name">
            <i :style="{ background: color }" />{{ name }}
          </span>
        </div>

        <div v-if="visibleDevices.length" class="chip-row">
          <span v-for="device in visibleDevices" :key="device.id" class="chip">
            <i :style="{ background: DEVICE_COLORS[device.status] ?? '#94a3b8' }" />
            {{ device.deviceId }} · {{ device.status }}
          </span>
        </div>
        <div v-else class="empty-state" style="padding: 12px 0">当前园区暂无设备</div>
      </section>

      <!-- 设备状态分布 -->
      <section class="card">
        <div class="card-head">
          <div class="card-title">
            <AppIcon name="activity" :size="16" />设备状态分布
            <span class="card-sub">共 {{ deviceStatusTotal }} 台</span>
          </div>
          <button class="btn plain sm" @click="router.push('/devices')">
            查看<AppIcon name="chevron-right" :size="14" />
          </button>
        </div>

        <div v-if="deviceStatusTotal" style="display: flex; align-items: center; gap: 16px">
          <svg viewBox="0 0 120 120" style="width: 112px; height: 112px; flex: none">
            <circle cx="60" cy="60" r="42" fill="none" stroke="#eef3f9" stroke-width="14" />
            <circle
              v-for="seg in donutSegments"
              :key="seg.name"
              cx="60"
              cy="60"
              r="42"
              fill="none"
              :stroke="seg.color"
              stroke-width="14"
              :stroke-dasharray="seg.dasharray"
              :stroke-dashoffset="seg.dashoffset"
              transform="rotate(-90 60 60)"
            />
            <text x="60" y="58" text-anchor="middle" font-size="22" font-weight="700" fill="#0f172a">
              {{ deviceStatusTotal }}
            </text>
            <text x="60" y="76" text-anchor="middle" font-size="12" fill="#475569">设备总数</text>
          </svg>
          <div style="flex: 1; min-width: 0">
            <div v-for="seg in donutSegments" :key="seg.name" class="kv">
              <span class="k" style="display: inline-flex; align-items: center; gap: 6px">
                <i
                  :style="{
                    width: '8px',
                    height: '8px',
                    borderRadius: '50%',
                    background: seg.color,
                    display: 'inline-block'
                  }"
                />
                {{ seg.name }}
              </span>
              <span class="v">{{ seg.value }} 台 · {{ seg.percent }}%</span>
            </div>
          </div>
        </div>
        <div v-else class="empty-state" style="padding: 16px 0">暂无设备状态数据</div>
      </section>

      <!-- 实时告警 -->
      <section class="card">
        <div class="card-head">
          <div class="card-title">
            <AppIcon name="bell" :size="16" />实时告警
            <span class="card-sub">{{ summary.kpis.pendingAlerts.value }} 条待处理</span>
          </div>
          <button class="btn plain sm" @click="router.push('/alerts')">
            全部<AppIcon name="chevron-right" :size="14" />
          </button>
        </div>
        <template v-if="summary.alerts.length">
          <div v-for="alert in summary.alerts.slice(0, 5)" :key="alert.id" class="list-row" @click="router.push('/alerts')">
            <StatusTag :tone="alertLevelTone(alert.level)">{{ alert.level }}</StatusTag>
            <div class="grow">
              <div class="line-2" style="font-size: 14px">{{ alert.content }}</div>
              <div class="small muted" style="margin-top: 2px">
                {{ shortTime(alert.occurredAt) }} · {{ alert.parkName || "—" }}
              </div>
            </div>
            <AppIcon name="chevron-right" :size="16" />
          </div>
        </template>
        <div v-else class="empty-state" style="padding: 16px 0">
          <AppIcon name="check-circle" :size="26" />
          <div style="margin-top: 6px">暂无告警</div>
        </div>
      </section>

      <!-- 巡检趋势 -->
      <section class="card">
        <div class="card-head">
          <div class="card-title">
            <AppIcon name="trend-up" :size="16" />巡检趋势
            <span class="card-sub">计划 vs 完成</span>
          </div>
        </div>
        <div v-if="trendDays.length" style="margin-top: 8px">
          <svg :viewBox="`0 0 ${trendDays.length * 64} 180`" style="width: 100%; height: 150px">
            <line x1="0" y1="150" x2="100%" y2="150" stroke="#e6ebf2" stroke-width="1" />
            <g v-for="(item, index) in trendDays" :key="item.day">
              <rect
                :x="index * 64 + 12"
                :y="150 - (item.plan / trendMax) * 120"
                width="16"
                :height="Math.max(2, (item.plan / trendMax) * 120)"
                rx="3"
                fill="#0284c7"
              />
              <rect
                :x="index * 64 + 32"
                :y="150 - (item.done / trendMax) * 120"
                width="16"
                :height="Math.max(2, (item.done / trendMax) * 120)"
                rx="3"
                fill="#06b6d4"
              />
              <text
                :x="index * 64 + 30"
                y="168"
                text-anchor="middle"
                font-size="12"
                fill="#475569"
              >
                {{ item.day }}
              </text>
            </g>
          </svg>
          <div class="map-legend">
            <span><i style="background: #0284c7; border-radius: 2px" />计划</span>
            <span><i style="background: #06b6d4; border-radius: 2px" />完成</span>
          </div>
        </div>
        <div v-else class="empty-state" style="padding: 16px 0">暂无趋势数据</div>
      </section>

      <!-- 实时事件流 -->
      <section class="card">
        <div class="card-head">
          <div class="card-title"><AppIcon name="clock" :size="16" />实时事件流</div>
        </div>
        <template v-if="summary.timeline.length">
          <div v-for="event in summary.timeline.slice(0, 10)" :key="event.id" class="list-row">
            <span
              style="
                width: 8px;
                height: 8px;
                border-radius: 50%;
                background: var(--brand);
                flex: none;
                margin-top: 6px;
              "
            />
            <div class="grow">
              <div class="line-1" style="font-size: 14px">{{ event.title }}</div>
              <div class="small muted" style="margin-top: 2px">
                {{ shortTime(event.createdAt) }}{{ event.actor ? ` · ${event.actor}` : "" }}
              </div>
            </div>
          </div>
        </template>
        <div v-else class="empty-state" style="padding: 16px 0">暂无事件</div>
      </section>
    </template>
  </MobileShell>
</template>
