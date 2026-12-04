<script setup lang="ts">
import { computed, ref, watch } from "vue";
import type { BodyPath, Device, MapRaster, MapVersion, Route, Task } from "@/api/types";
import { mapApi } from "@/api/ops";
import AppIcon from "./AppIcon.vue";
import FrontCameraVideo from "./FrontCameraVideo.vue";
import TaskLiveMap from "./TaskLiveMap.vue";
import { locStatusMeta, robotStageLabel, timeOnly } from "@/utils/format";

/**
 * 任务执行实时监控：左边本体视频、右边地图上的实时位置。
 *
 * 数据都由父级轮询驱动（任务 5s 一次 + 设备心跳 10s 一次 + 本体规划路径 / 位姿 1~2s
 * 一次），这里只负责渲染，不做请求（除了按地图版本拉一次栅格底图，带进程内缓存）。
 */
const props = withDefaults(
  defineProps<{
    task?: Task | null;
    device?: Device | null;
    route?: Route | null;
    /** 任务所用地图版本（路线地图 → 本体载图 → 园区基线） */
    map?: MapVersion | null;
    /** 上次轮询时间，用于体现「实时」 */
    refreshedAt?: string;
    /** 本体自己规划的路径 + 执行期位姿（见 `TaskLiveMap`） */
    path?: BodyPath | null;
  }>(),
  { task: null, device: null, route: null, map: null, refreshedAt: "", path: null }
);

/** 局部规划路径：只做排障（它每个控制周期都重画，常显是一团抖动的毛刺） */
const showLocalPath = ref(false);
/** 计划直连航段：本体已上报规划路径时默认不画（两条线叠在一起分不清），要对照才勾上 */
const showPlanLegs = ref(false);

/** 本体规划路径的点数（两个图层分开算，给运维一个「到底有没有收到」的判据） */
const planPoints = computed(() => props.path?.global.points.length ?? 0);
const localPoints = computed(() => props.path?.local.points.length ?? 0);

/** 任务正在跑（执行中 / 已暂停）：只有这时才谈得上「实时规划路径」 */
const isLive = computed(
  () => props.task?.taskStatus === "执行中" || props.task?.taskStatus === "已暂停"
);

/** 栅格底图缓存：同一地图版本只拉一次，地图切换时换图 */
const rasterCache = new Map<string, MapRaster>();
const raster = ref<MapRaster | null>(null);
let rasterToken = 0;

async function loadRaster(mapId?: string | null) {
  const seq = ++rasterToken;
  raster.value = null;
  if (!mapId || !props.map?.filePath) return;
  const cached = rasterCache.get(mapId);
  if (cached) {
    raster.value = cached;
    return;
  }
  try {
    const data = await mapApi.raster(mapId);
    rasterCache.set(mapId, data);
    if (seq === rasterToken) raster.value = data;
  } catch {
    // 栅格拉不到不影响点位：地图会退回坐标网格
    if (seq === rasterToken) raster.value = null;
  }
}

watch(
  () => [props.map?.id, props.map?.filePath],
  () => void loadRaster(props.map?.id),
  { immediate: true }
);

const locMeta = computed(() => locStatusMeta(props.device?.locStatus));

const positionText = computed(() => {
  // 执行期位姿（1Hz）比心跳（10s）新得多，有就显示它
  const pose = props.path?.pose;
  if (pose) return `${pose.x.toFixed(2)}, ${pose.y.toFixed(2)}`;
  return props.device?.position || "未上报";
});
const stageText = computed(() => robotStageLabel(props.task?.robotStage));

/** 本体定位 / 链路异常：执行中看不见图上点位时最常见的原因 */
const healthNote = computed(() => {
  if (!props.device) return "";
  if (props.device.status === "离线") return "设备离线：视频与位置都已停止更新";
  if (!props.device.bodyOnline) return "本体链路已断：位置与电量是最后一次上报的值";
  if (props.device.locStatus !== 100) {
    return `定位状态「${locMeta.value.label}」：地图上的点位可能不动或跳动`;
  }
  return "";
});

/**
 * 本体规划路径有没有上来：现场最常见的两个原因各给一句（都不是故障）。
 *
 * - 老客户端 / 不推 `1405`、`1407` 的固件：地图上只有计划航点直连；
 * - 本体当前不是 nav2 在跑（巡检 `kind=4` 由本体 ALG 自己执行）。
 */
const pathNote = computed(() => {
  if (!props.device || !isLive.value) return "";
  if (planPoints.value > 0) return "";
  return "本体还没上报规划路径（老客户端或不推 1405/1407 的固件），地图上只有计划航点直连";
});
</script>

<template>
  <div class="tlmon">
    <div class="tlmon-media">
      <div class="tlmon-video">
        <!-- 与「实时视频」页的前置摄像头同源同路（背包 dogcam） -->
        <FrontCameraVideo
          v-if="device"
          :title="`${device.deviceId} · 前置摄像头`"
          :device="device.deviceId"
        />
        <div v-else class="tlmon-empty">
          <AppIcon name="video" />
          <p>任务未关联执行设备</p>
        </div>
      </div>

      <div class="tlmon-map">
        <TaskLiveMap
          :device="device"
          :route="route"
          :map="map"
          :raster="raster"
          :progress="task?.progress ?? 0"
          :path="path"
          :show-local-path="showLocalPath"
          :show-plan-legs="showPlanLegs"
          :skipped-indexes="task?.skippedWaypointIndexes ?? []"
        />
      </div>
    </div>

    <div class="tlmon-strip">
      <span class="tlmon-chip" :class="{ warn: !device?.position }">
        <AppIcon name="pin" /><b class="mono">{{ positionText }}</b>
        <small v-if="device?.position">地图米</small>
      </span>
      <span class="tlmon-chip">
        <AppIcon name="battery" />{{ device?.bodyOnline ? `${device?.battery}%` : "—" }}
      </span>
      <span class="tlmon-chip" :class="{ warn: device && device.locStatus !== 100 }">
        <AppIcon name="waypoint" />{{ locMeta.label }}
      </span>
      <span class="tlmon-chip">
        <AppIcon name="activity" />{{ stageText }}
      </span>
      <span class="tlmon-chip">
        <AppIcon name="task" />进度 {{ task?.progress ?? 0 }}%
      </span>
      <span class="tlmon-chip" :title="`地图：${map?.id ?? '未绑定'} · 本体载图：${device?.activeMapId ?? '未上报'}`">
        <AppIcon name="layers" />{{ map?.mapName ?? "未绑定地图" }}
      </span>
      <span
        class="tlmon-chip"
        :class="{ warn: isLive && planPoints === 0 }"
        :title="`本体自己规划的路径（全局 ${planPoints} 点 / 局部 ${localPoints} 点）`"
      >
        <AppIcon name="route" />规划 {{ planPoints ? `${planPoints} 点` : "未上报" }}
      </span>
      <label
        class="tlmon-chip tlmon-toggle"
        title="计划的航点直连（相邻航点之间的直线）：本体上报了规划路径时默认不画，勾上才两条一起看"
      >
        <input v-model="showPlanLegs" type="checkbox" />
        计划直连
      </label>
      <label
        class="tlmon-chip tlmon-toggle"
        title="局部规划路径只覆盖狗前面几米、每帧都在重画：只在排查「它为什么不走」时打开"
      >
        <input v-model="showLocalPath" type="checkbox" />
        局部路径（调试）
      </label>
      <span class="tlmon-chip muted-chip">
        <AppIcon name="clock" />心跳 {{ timeOnly(device?.lastHeartbeat) }}
        <template v-if="refreshedAt"> · 刷新 {{ refreshedAt }}</template>
      </span>
    </div>

    <p v-if="healthNote" class="tlmon-note">
      <AppIcon name="warn" />{{ healthNote }}
    </p>
    <p v-else-if="pathNote" class="tlmon-note">
      <AppIcon name="info" />{{ pathNote }}
    </p>
  </div>
</template>

<style scoped>
.tlmon {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.tlmon-media {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.15fr);
  gap: 10px;
  align-items: start;
}

.tlmon-video {
  min-width: 0;
}

.tlmon-map {
  min-width: 0;
}

.tlmon-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  aspect-ratio: 16 / 9;
  border-radius: 10px;
  border: 1px dashed var(--line);
  background: #0b1220;
  color: #94a3b8;
  text-align: center;
  padding: 12px;
}

.tlmon-empty p {
  margin: 0;
  font-size: 11.5px;
  line-height: 1.6;
  max-width: 82%;
}

.tlmon-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

/* 局部路径开关：长得和别的 chip 一样，但它是可点的 */
.tlmon-toggle {
  cursor: pointer;
  user-select: none;
}

.tlmon-toggle input {
  width: 11px;
  height: 11px;
  margin: 0;
  accent-color: #6366f1;
}

.tlmon-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 8px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: #f8fafc;
  font-size: 11px;
  font-weight: 600;
  color: var(--text);
  white-space: nowrap;
}

.tlmon-chip b {
  font-weight: 700;
}

.tlmon-chip small {
  font-weight: 400;
  color: var(--muted);
  font-size: 10px;
}

.tlmon-chip.warn {
  border-color: #fbbf24;
  background: #fffbeb;
  color: #b45309;
}

.tlmon-chip.muted-chip {
  color: var(--muted);
  font-weight: 400;
}

.tlmon-note {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  margin: 0;
  padding: 6px 9px;
  border-radius: 7px;
  border: 1px solid #fde68a;
  background: #fffbeb;
  color: #92400e;
  font-size: 11px;
  line-height: 1.55;
}

.tlmon-note .ic {
  width: 13px;
  height: 13px;
  flex: none;
  margin-top: 1px;
}

@media (max-width: 900px) {
  .tlmon-media {
    grid-template-columns: 1fr;
  }
}
</style>
