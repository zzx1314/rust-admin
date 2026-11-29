<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { mapApi } from "@/api/ops";
import type { MapMarker, MapRaster, MapRefs } from "@/api/types";
import AppIcon from "@/components/AppIcon.vue";
import MapChip from "@/components/MapChip.vue";
import { zentaiMapId } from "@/utils/zentai";

const props = withDefaults(
  defineProps<{ modelValue: boolean; mapId?: string | null }>(),
  { mapId: null }
);
const emit = defineEmits<{ "update:modelValue": [value: boolean] }>();

const loading = ref(false);
const refsData = ref<MapRefs | null>(null);
const raster = ref<MapRaster | null>(null);
/// 中台「标注」点位（只读透传）：画在栅格预览上，点位置 = 栅格像素比例
const markers = ref<MapMarker[]>([]);

/** 标注图标（与中台编辑器同一套单字，不依赖图片资源） */
const MARKER_GLYPH: Record<string, { glyph: string; label: string }> = {
  trash: { glyph: "桶", label: "垃圾桶" },
  hydrant: { glyph: "栓", label: "消防栓" },
  extinguisher: { glyph: "灭", label: "灭火器" },
  other: { glyph: "标", label: "标注" }
};

function markerGlyph(type: string) {
  return (MARKER_GLYPH[type] ?? MARKER_GLYPH.other).glyph;
}

function markerTitle(marker: MapMarker) {
  const meta = MARKER_GLYPH[marker.markerType] ?? MARKER_GLYPH.other;
  return [`中台标注：${meta.label}`, marker.markerName, marker.remarks]
    .filter(Boolean)
    .join(" · ");
}

const map = computed(() => refsData.value?.map ?? null);

/**
 * 标注定位用的**原始栅格尺寸**：中台标注是原始栅格像素，而 `/raster` 会把图缩到最长边
 * 1600px（3947×5973 → 1057×1600）。拿缩放后的宽高当分母，点位会偏到 3.7 倍远
 * （2026-11-29 现场）。优先 `mapWidth/mapHeight`，缺了才退回栅格尺寸（未缩放时等价）。
 */
const markerSpace = computed(() => {
  const width = map.value?.mapWidth || raster.value?.width || 0;
  const height = map.value?.mapHeight || raster.value?.height || 0;
  return width > 0 && height > 0 ? { width, height } : null;
});
const routes = computed(() => refsData.value?.routes ?? []);

/** 中台地图编号：业务库 `source_id` → 中台 `dog_map.id` */
const zentaiMapNumber = computed(() => zentaiMapId(map.value?.sourceId));

/** 业务编号里的数字是首次入库时的中台 id，跟中台当前编号可能不一致 */
const idHint = computed(() => {
  const item = map.value;
  if (!item) return "";
  const zid = zentaiMapNumber.value;
  if (!zid) {
    return "这张地图没有中台记录（本地 / 演示基线），只存在于业务库。";
  }
  const embedded = item.id.match(/^ROS-MAP-(\d+)@/)?.[1] ?? null;
  if (embedded && embedded !== zid) {
    return `业务编号里的 ${embedded} 是首次入库时的中台 id（中台删图重传后业务编号保持不变），中台当前编号是 ${zid}；两边用「中台地图编号 / 地图名称」对照。`;
  }
  return `中台地图管理里按地图名称「${item.mapName}」或编号 ${zid} 即可找到同一张图。`;
});

const sourceRows = computed(() => {
  const item = map.value;
  if (!item) return [];
  /** 本体地图目录名：`/ota/.../history_map/<目录名>` → `<目录名>`（下发时用它） */
  const robotDir = (sourceRef: string | null) => {
    const trimmed = (sourceRef ?? "").trim().replace(/\/+$/, "");
    const name = trimmed.split("/").pop() ?? "";
    return name || "未登记";
  };
  const zentaiMap = zentaiMapId(item.sourceId);
  return [
    ["所属园区", item.parkName ?? "未归属园区", "园区建档时认领", "orange"],
    [
      "采集设备",
      item.deviceCode ?? "未登记",
      "设备回传时写入",
      item.deviceCode ? "teal" : "orange"
    ],
    ["地图名称", item.mapName, "中台 dog_map.map_name 同名", "blue"],
    [
      "中台地图编号",
      zentaiMap ?? "无（本地 / 演示地图）",
      "map_versions.source_id → dog_map.id",
      zentaiMap ? "teal" : "orange"
    ],
    [
      "地图来源",
      item.source === "backend" ? "backend 地图库导入" : "本业务库",
      item.source === "backend" ? "根 backend dog_map" : "业务库",
      item.source === "backend" ? "teal" : "gray"
    ],
    [
      "地图包",
      item.fileName
        ? `${item.fileName}${item.fileSize ? ` · ${(item.fileSize / 1024).toFixed(0)} KB` : ""}`
        : "—",
      "backend 上传",
      "orange"
    ],
    [
      "本体目录名",
      robotDir(item.sourceRef),
      item.sourceRef ? "4013 回传" : "未登记（下发前会用 4013 核对）",
      item.sourceRef ? "teal" : "orange"
    ],
    ["CRS", item.crs ?? "—", "系统配置 + RTK 打点", "teal"],
    ["原点锚点", item.origin ?? "—", "RTK / 人工标定", "teal"],
    ["分辨率", item.resolution ?? "—", "SLAM 栅格参数", "purple"],
    ["覆盖楼层", item.floors ?? "—", "楼层元数据", "blue"],
    [
      "语义图层",
      `${item.roadCount} 条道路 / ${item.noGoCount} 个禁行区`,
      "GIS/CAD + 人工标注",
      "orange"
    ],
    ["map_hash", item.mapHash || "缺失（禁止下发）", "地图服务", "purple"],
    ["版本 / 状态", `${item.version} · ${item.status}`, "版本库", "blue"],
    ["发布时间", item.publishedAt ?? "—", "版本库", "blue"],
    [
      "引用情况",
      `${item.routeCount} 条路线 · ${item.taskCount} 个任务`,
      "业务库聚合",
      "blue"
    ]
  ] as const;
});

async function load() {
  if (!props.mapId) {
    refsData.value = null;
    raster.value = null;
    markers.value = [];
    return;
  }
  loading.value = true;
  raster.value = null;
  markers.value = [];
  try {
    refsData.value = await mapApi.refs(props.mapId);
    const item = refsData.value.map;
    // 只要有地图包就渲染栅格：机器人建图回传的地图（robot-mapping）也有包
    if (item.filePath) {
      try {
        raster.value = await mapApi.raster(item.id);
      } catch {
        raster.value = null;
      }
    }
    // 中台标注点位：中台不可达 / 老中台没有标注表时静默为空（不影响基线详情）
    try {
      markers.value = await mapApi.markers(item.id);
    } catch {
      markers.value = [];
    }
  } catch {
    refsData.value = null;
  } finally {
    loading.value = false;
  }
}

watch(
  () => props.modelValue,
  visible => {
    if (visible) void load();
  },
  { immediate: true }
);

watch(
  () => props.mapId,
  () => {
    if (props.modelValue) void load();
  }
);
</script>

<template>
  <el-dialog
    :model-value="modelValue"
    title="地图基线详情"
    width="900px"
    @update:model-value="emit('update:modelValue', $event)"
  >
    <div v-loading="loading" class="map-baseline">
      <template v-if="map">
        <div class="map-baseline-head">
          <MapChip :map-id="map.id" :status="map.status" />
          <span class="muted">{{ map.parkName || "未归属园区" }} · {{ map.note }}</span>
        </div>

        <div class="rt-hint" style="margin: 10px 0 12px">
          本页为<b>只读</b>，所有值来自后端地图服务已发布的版本。「数据来源」标明每个字段由谁产生，前端不生产地图数据。
        </div>
        <div class="table-wrap">
          <table class="table">
            <thead>
              <tr><th>字段</th><th>当前值</th><th>数据来源</th></tr>
            </thead>
            <tbody>
              <tr v-for="row in sourceRows" :key="row[0]">
                <td>{{ row[0] }}</td>
                <td><span :class="{ mono: row[0] !== '所属园区' }">{{ row[1] }}</span></td>
                <td><span class="tag" :class="row[3]">{{ row[2] }}</span></td>
              </tr>
            </tbody>
          </table>
        </div>

        <div v-if="raster" class="map-raster-preview">
          <div class="map-raster-head">
            <b><AppIcon name="layers" />ROS 栅格地图</b>
            <span class="muted mono">
              {{ raster.width }} × {{ raster.height }} px · {{ raster.resolution }} · origin
              {{ raster.origin }}
            </span>
          </div>
          <div class="map-raster-canvas">
            <div class="map-raster-holder">
              <img :src="raster.image" alt="ROS model.pgm 栅格地图" />
              <!-- 中台标注点位：按栅格像素比例定位（与中台编辑器同一坐标） -->
              <span
                v-for="marker in markerSpace ? markers : []"
                :key="`marker-${marker.id}`"
                class="map-marker-dot"
                :class="marker.markerType"
                :style="{
                  left: `${(marker.x / markerSpace!.width) * 100}%`,
                  top: `${(marker.y / markerSpace!.height) * 100}%`
                }"
                :title="markerTitle(marker)"
                >{{ markerGlyph(marker.markerType) }}</span
              >
            </div>
          </div>
        </div>

        <div v-if="idHint" class="rt-hint" style="margin-top: 12px">
          <b>中台对照：</b>{{ idHint }}
        </div>

        <div class="card-head" style="margin-top: 16px">
          <div class="card-title">
            <AppIcon name="route" />引用该基线的路线
            <span class="card-sub">版本不可变，发布新版不会自动迁移这些路线</span>
          </div>
        </div>
        <div class="table-wrap">
          <table class="table">
            <thead>
              <tr><th>路线编号</th><th>路线名称</th><th>状态</th><th>版本</th><th>航点</th></tr>
            </thead>
            <tbody>
              <tr v-for="route in routes" :key="route.id">
                <td class="mono">{{ route.routeCode }}</td>
                <td>{{ route.routeName }}</td>
                <td>{{ route.status }}</td>
                <td class="mono">{{ route.version }}</td>
                <td>{{ route.pointCount }} 个</td>
              </tr>
              <tr v-if="!routes.length">
                <td colspan="5"><div class="empty-box">暂无路线引用该版本</div></td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>
      <div v-else-if="!loading" class="empty-box">该园区尚未绑定地图基线</div>
    </div>
  </el-dialog>
</template>
