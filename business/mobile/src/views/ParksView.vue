<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue";
import AppIcon from "@/components/AppIcon.vue";
import EmptyState from "@/components/EmptyState.vue";
import MobileShell from "@/components/MobileShell.vue";
import SheetModal from "@/components/SheetModal.vue";
import StatusTag from "@/components/StatusTag.vue";
import { mapApi, parkApi, zoneApi } from "@/api/ops";
import type { MapVersion, Park, Zone } from "@/api/types";
import { showToast } from "@/api/http";
import { confirmAction } from "@/utils/confirm";
import { PARK_STATUSES, PARK_TYPES, ZONE_TYPES } from "@/utils/constants";

const parks = ref<Park[]>([]);
const zones = ref<Zone[]>([]);
const maps = ref<MapVersion[]>([]);
const loading = ref(true);
const error = ref("");
const refreshing = ref(false);
const search = ref("");
const statusFilter = ref("全部");

async function load(options: { silent?: boolean } = {}) {
  if (refreshing.value) return;
  refreshing.value = true;
  if (!options.silent) {
    loading.value = true;
    error.value = "";
  }
  try {
    const reqOptions = options.silent ? { silent: true } : undefined;
    const [parkList, zoneList, mapList] = await Promise.all([
      parkApi.list(),
      zoneApi.list(),
      mapApi.list(undefined, reqOptions)
    ]);
    parks.value = parkList;
    zones.value = zoneList;
    maps.value = mapList;
    if (zonePark.value) {
      zonePark.value = parkList.find(item => item.id === zonePark.value?.id) ?? null;
      if (!zonePark.value) zoneSheet.value = false;
    }
    error.value = "";
  } catch {
    if (!options.silent) error.value = "园区数据加载失败，请重试";
  } finally {
    loading.value = false;
    refreshing.value = false;
  }
}

const filteredParks = computed(() => {
  const keyword = search.value.trim().toLowerCase();
  return parks.value.filter(park => {
    const text = `${park.parkName}${park.parkCode}${park.ownerName ?? ""}${park.parkAddress ?? ""}`.toLowerCase();
    const matchKeyword = !keyword || text.includes(keyword);
    const matchStatus = statusFilter.value === "全部" || park.status === statusFilter.value;
    return matchKeyword && matchStatus;
  });
});

const totalArea = computed(() => parks.value.reduce((sum, park) => sum + (park.area || 0), 0));
const totalDevices = computed(() => parks.value.reduce((sum, park) => sum + park.deviceCount, 0));
const boundParkCount = computed(
  () => parks.value.filter(park => Boolean(park.mapVersionId)).length
);

function parkStatusTone(status: string) {
  if (status === "运行中") return "ok";
  if (status === "部分维护") return "warn";
  if (status === "停用") return "muted";
  return "muted";
}

function zoneStatusTone(status: string) {
  if (status === "正常") return "ok";
  if (status === "告警") return "danger";
  if (status === "维护中") return "warn";
  return "muted";
}

function rateOf(park: Park) {
  return park.taskCount ? Math.round((park.doneCount / park.taskCount) * 100) : 0;
}

function mapOf(mapId?: string | null) {
  if (!mapId) return null;
  return maps.value.find(item => item.id === mapId) ?? null;
}

function baselineText(park: Park) {
  const map = mapOf(park.mapVersionId);
  if (map) return `${map.mapName} · ${map.status}`;
  if (park.mapVersionId) return park.mapVersionId;
  return park.mapStatus || "未绑定地图";
}

function boundIdsOf(park: Park | null): string[] {
  if (!park) return [];
  if (park.mapVersionIds?.length) return [...park.mapVersionIds];
  return park.mapVersionId ? [park.mapVersionId] : [];
}

function usableMapCount(park: Park) {
  const bound = new Set(boundIdsOf(park));
  if (park.mapVersionId) bound.add(park.mapVersionId);
  return [...bound].filter(id => {
    const map = mapOf(id);
    return map ? map.status !== "已归档" : false;
  }).length;
}

/* ── 园区新增 / 编辑 ───────────────────── */
const parkSheet = ref(false);
const editingPark = ref<Park | null>(null);
const saving = ref(false);
const parkForm = reactive({
  parkCode: "",
  parkName: "",
  parkDescription: "",
  parkAddress: "",
  area: 0,
  ownerName: "",
  parkType: "生产制造",
  status: "运行中",
  color: "#0369a1",
  mapVersionId: "",
  mapVersionIds: [] as string[]
});

function openCreatePark() {
  editingPark.value = null;
  Object.assign(parkForm, {
    parkCode: "",
    parkName: "",
    parkDescription: "",
    parkAddress: "",
    area: 0,
    ownerName: "",
    parkType: "生产制造",
    status: "运行中",
    color: "#0369a1",
    mapVersionId: "",
    mapVersionIds: []
  });
  parkSheet.value = true;
}

function openEditPark(park: Park) {
  editingPark.value = park;
  Object.assign(parkForm, {
    parkCode: park.parkCode ?? "",
    parkName: park.parkName,
    parkDescription: park.parkDescription ?? "",
    parkAddress: park.parkAddress ?? "",
    area: park.area,
    ownerName: park.ownerName ?? "",
    parkType: park.parkType ?? "生产制造",
    status: park.status,
    color: park.color || "#0369a1",
    mapVersionId: park.mapVersionId ?? "",
    mapVersionIds: boundIdsOf(park)
  });
  parkSheet.value = true;
}

function isBound(mapId: string) {
  return parkForm.mapVersionIds.includes(mapId);
}

const bindingCandidates = computed(() => {
  const list = maps.value.filter(
    map =>
      map.status === "已发布" ||
      isBound(map.id) ||
      map.id === parkForm.mapVersionId ||
      map.parkId === editingPark.value?.id
  );
  return [...list].sort((a, b) => {
    if (a.status === "已发布" && b.status !== "已发布") return -1;
    if (a.status !== "已发布" && b.status === "已发布") return 1;
    return (b.version || "").localeCompare(a.version || "");
  });
});

function toggleMapBinding(map: MapVersion) {
  if (isBound(map.id)) {
    parkForm.mapVersionIds = parkForm.mapVersionIds.filter(id => id !== map.id);
    if (parkForm.mapVersionId === map.id) {
      parkForm.mapVersionId = parkForm.mapVersionIds[0] ?? "";
    }
    return;
  }
  if (map.status !== "已发布") {
    showToast("只有中台「已发布」的地图才能绑定", "warn");
    return;
  }
  parkForm.mapVersionIds = [...parkForm.mapVersionIds, map.id];
  if (!parkForm.mapVersionId) parkForm.mapVersionId = map.id;
}

function setBaseline(map: MapVersion) {
  if (!isBound(map.id)) {
    if (map.status !== "已发布") {
      showToast("只有中台「已发布」的地图才能设为默认基线", "warn");
      return;
    }
    parkForm.mapVersionIds = [map.id, ...parkForm.mapVersionIds];
  }
  parkForm.mapVersionId = map.id;
}

async function savePark() {
  if (!parkForm.parkName.trim()) {
    showToast("请填写园区名称", "warn");
    return;
  }
  if (!parkForm.area || parkForm.area <= 0) {
    showToast("请填写大于 0 的占地面积", "warn");
    return;
  }
  let mapVersionIds = [...parkForm.mapVersionIds];
  let baseline = parkForm.mapVersionId;
  if (baseline && !mapVersionIds.includes(baseline)) {
    mapVersionIds = [baseline, ...mapVersionIds];
  }
  if (!baseline && mapVersionIds.length) baseline = mapVersionIds[0];
  const payload = {
    parkCode: parkForm.parkCode.trim(),
    parkName: parkForm.parkName.trim(),
    parkDescription: parkForm.parkDescription.trim(),
    parkAddress: parkForm.parkAddress.trim(),
    area: Number(parkForm.area),
    ownerName: parkForm.ownerName.trim(),
    parkType: parkForm.parkType,
    status: parkForm.status,
    color: parkForm.color,
    // 空串 = 清空默认基线（后端 resolve_park_map 认空串；传 null 会保留旧基线）
    mapVersionId: baseline,
    mapVersionIds
  };
  saving.value = true;
  try {
    if (editingPark.value) {
      await parkApi.update(editingPark.value.id, payload);
      showToast("园区信息已更新", "success");
    } else {
      await parkApi.create(payload);
      showToast(`园区「${parkForm.parkName.trim()}」已创建`, "success");
    }
    parkSheet.value = false;
    await load();
  } catch {
    /* 拦截器已提示 */
  } finally {
    saving.value = false;
  }
}

async function removePark(park: Park) {
  const ok = await confirmAction(
    `确定删除园区「${park.parkName}」及其巡检区域吗？园区下还有设备 / 路线 / 未结束任务 / 排班 / 绑定地图时不能删除，请先把它们改到其它园区，并在编辑里取消地图绑定。`,
    { title: "删除园区", confirmText: "删除", danger: true }
  );
  if (!ok) return;
  try {
    await parkApi.remove(park.id);
    showToast("园区已删除", "success");
    await load();
  } catch {
    /* 拦截器已提示 */
  }
}

/* ── 区域管理 ─────────────────────────── */
const zoneSheet = ref(false);
const zonePark = ref<Park | null>(null);
const parkZones = computed(() =>
  zonePark.value ? zones.value.filter(zone => zone.parkId === zonePark.value?.id) : []
);

function openZones(park: Park) {
  zonePark.value = park;
  zoneSheet.value = true;
}

const zoneEditSheet = ref(false);
const editingZone = ref<Zone | null>(null);
const zoneSaving = ref(false);
const zoneForm = reactive({
  zoneName: "",
  zoneType: "生产区",
  frequency: "每 2 小时",
  status: "正常"
});

const zoneFrequencies = ["每 1 小时", "每 2 小时", "每 3 小时", "每 4 小时", "每 6 小时", "维护中"];

function openCreateZone() {
  if (!zonePark.value) return;
  editingZone.value = null;
  Object.assign(zoneForm, {
    zoneName: "",
    zoneType: "生产区",
    frequency: "每 2 小时",
    status: "正常"
  });
  zoneEditSheet.value = true;
}

function openEditZone(zone: Zone) {
  editingZone.value = zone;
  Object.assign(zoneForm, {
    zoneName: zone.zoneName,
    zoneType: zone.zoneType ?? "生产区",
    frequency: zone.frequency ?? "每 2 小时",
    status: zone.status
  });
  zoneEditSheet.value = true;
}

async function saveZone() {
  if (!zonePark.value) return;
  if (!zoneForm.zoneName.trim()) {
    showToast("请填写区域名称", "warn");
    return;
  }
  zoneSaving.value = true;
  try {
    const payload = {
      parkId: editingZone.value?.parkId ?? zonePark.value.id,
      zoneName: zoneForm.zoneName.trim(),
      zoneType: zoneForm.zoneType,
      frequency: zoneForm.frequency,
      status: zoneForm.status
    };
    if (editingZone.value) {
      await zoneApi.update(editingZone.value.id, payload);
      showToast("巡检区域已更新", "success");
    } else {
      await zoneApi.create(payload);
      showToast("巡检区域已创建", "success");
    }
    zoneEditSheet.value = false;
    await load();
  } catch {
    /* 拦截器已提示 */
  } finally {
    zoneSaving.value = false;
  }
}

async function removeZone(zone: Zone) {
  const ok = await confirmAction(`确定删除区域「${zone.zoneName}」吗？`, {
    title: "删除区域",
    confirmText: "删除",
    danger: true
  });
  if (!ok) return;
  try {
    await zoneApi.remove(zone.id);
    showToast("巡检区域已删除", "success");
    await load();
  } catch {
    /* 拦截器已提示 */
  }
}

onMounted(() => {
  void load();
});
</script>

<template>
  <MobileShell title="园区管理" tab="" :back="true">
    <div class="page-head">
      <h1>园区管理</h1>
      <p>维护园区基础信息、巡检区域与地图基线绑定</p>
    </div>

    <div class="action-row">
      <button class="btn sm" :disabled="refreshing" @click="load()">
        <AppIcon name="refresh" :size="15" />刷新
      </button>
      <button class="btn sm primary" @click="openCreatePark">
        <AppIcon name="plus" :size="15" />新增园区
      </button>
    </div>

    <div v-if="loading && !parks.length" class="stat-grid cols-4">
      <div v-for="n in 4" :key="n" class="stat-card">
        <div class="skeleton" style="width: 55%; height: 18px; margin: 2px auto" />
        <div class="skeleton" style="width: 70%; height: 10px; margin: 8px auto 2px" />
      </div>
    </div>
    <div v-else class="stat-grid cols-4">
      <div class="stat-card">
        <div class="val">{{ parks.length }}</div>
        <div class="lbl">在管园区</div>
      </div>
      <div class="stat-card">
        <div class="val">{{ totalArea.toFixed(1) }}</div>
        <div class="lbl">面积(万㎡)</div>
      </div>
      <div class="stat-card">
        <div class="val">{{ zones.length }}</div>
        <div class="lbl">巡检区域</div>
      </div>
      <div class="stat-card">
        <div class="val">{{ totalDevices }}</div>
        <div class="lbl">接入设备</div>
      </div>
    </div>

    <div class="filter-row">
      <div class="search-box">
        <AppIcon name="search" :size="16" />
        <input v-model="search" placeholder="搜索园区 / 编号 / 负责人" />
      </div>
      <select v-model="statusFilter">
        <option value="全部">全部状态</option>
        <option v-for="status in PARK_STATUSES" :key="status">{{ status }}</option>
      </select>
    </div>

    <div class="live-hint">
      <i class="live-dot" />
      已标定地图基线 {{ boundParkCount }} / {{ parks.length }} 个园区 · 未绑定地图仅作资产台账
    </div>

    <div v-if="error" class="error-box">
      <span>{{ error }}</span>
      <button class="btn sm" @click="load()">重试</button>
    </div>

    <template v-if="loading && !parks.length">
      <div v-for="n in 2" :key="n" class="card">
        <div class="skeleton" style="width: 45%; height: 16px" />
        <div class="skeleton" style="margin-top: 10px; width: 75%; height: 12px" />
        <div class="skeleton" style="margin-top: 12px; width: 100%; height: 48px" />
      </div>
    </template>

    <div v-else-if="!filteredParks.length" class="card">
      <EmptyState
        :text="parks.length ? '没有符合条件的园区' : '暂无园区，请先新增'"
        icon="park"
        :action-text="parks.length ? '' : '新增园区'"
        @action="openCreatePark"
      />
    </div>

    <template v-else>
      <article
        v-for="park in filteredParks"
        :key="park.id"
        class="park-card"
        :style="{ borderLeftColor: park.color || '#0369a1' }"
      >
        <div class="park-head">
          <div style="min-width: 0">
            <div class="park-name line-1">{{ park.parkName }}</div>
            <div class="small muted" style="margin-top: 2px">
              {{ park.parkCode }} · {{ park.parkType || "未分类" }}
            </div>
          </div>
          <StatusTag :tone="parkStatusTone(park.status)">{{ park.status }}</StatusTag>
        </div>

        <div v-if="park.parkAddress || park.parkDescription" class="small muted park-desc line-2">
          {{ park.parkDescription || park.parkAddress }}
        </div>

        <div class="field-row-inline">
          <span><AppIcon name="park" :size="14" />{{ park.area }} 万㎡</span>
          <span><AppIcon name="user" :size="14" />{{ park.ownerName || "待分配" }}</span>
          <span><AppIcon name="layers" :size="14" />绑定地图 {{ usableMapCount(park) }} 张</span>
        </div>

        <div class="park-stats">
          <div>
            <b>{{ park.zoneCount }}</b>
            <span>巡检区域</span>
          </div>
          <div>
            <b>{{ park.deviceCount }}</b>
            <span>接入设备</span>
          </div>
          <div>
            <b>{{ park.doneCount }}/{{ park.taskCount }}</b>
            <span>今日任务</span>
          </div>
        </div>

        <div class="park-progress">
          <div class="small muted">
            <span>今日巡检完成率</span>
            <b>{{ rateOf(park) }}%</b>
          </div>
          <div class="progress" style="margin-top: 4px">
            <i :style="{ width: `${rateOf(park)}%` }" />
          </div>
        </div>

        <div class="park-map-line">
          <AppIcon name="layers" :size="14" />
          <span class="line-1">{{ baselineText(park) }}</span>
        </div>

        <div class="park-actions">
          <button class="btn sm primary" @click="openZones(park)">
            <AppIcon name="zone" :size="14" />区域管理
          </button>
          <button class="btn sm" @click="openEditPark(park)">
            <AppIcon name="edit" :size="14" />编辑
          </button>
          <button class="btn sm danger" @click="removePark(park)">
            <AppIcon name="trash" :size="14" />删除
          </button>
        </div>
      </article>
    </template>

    <!-- 新增 / 编辑园区 -->
    <SheetModal
      v-if="parkSheet"
      :title="editingPark ? `编辑园区 · ${editingPark.parkName}` : '新增园区'"
      @close="parkSheet = false"
    >
      <div class="field">
        <label>园区名称 <em>*</em></label>
        <input v-model="parkForm.parkName" placeholder="如：松江智造园区" />
      </div>
      <div class="field-row">
        <div class="field">
          <label>园区编号</label>
          <input
            v-model="parkForm.parkCode"
            placeholder="留空自动生成"
            :disabled="Boolean(editingPark)"
          />
        </div>
        <div class="field">
          <label>占地面积（万㎡）<em>*</em></label>
          <input v-model.number="parkForm.area" type="number" min="0" step="0.1" />
        </div>
      </div>
      <div class="field-row">
        <div class="field">
          <label>园区类型</label>
          <select v-model="parkForm.parkType">
            <option v-for="type in PARK_TYPES" :key="type">{{ type }}</option>
          </select>
        </div>
        <div class="field">
          <label>运行状态</label>
          <select v-model="parkForm.status">
            <option v-for="status in PARK_STATUSES" :key="status">{{ status }}</option>
          </select>
        </div>
      </div>
      <div class="field-row">
        <div class="field">
          <label>负责人</label>
          <input v-model="parkForm.ownerName" placeholder="选填" />
        </div>
        <div class="field">
          <label>主题色</label>
          <input v-model="parkForm.color" type="color" style="padding: 4px" />
        </div>
      </div>

      <div class="field">
        <label>
          地图基线绑定（可多选）
          <span class="small muted">
            已绑定 {{ parkForm.mapVersionIds.length }} 张
            <template v-if="parkForm.mapVersionId">
              · 默认：{{ mapOf(parkForm.mapVersionId)?.mapName || parkForm.mapVersionId }}
            </template>
          </span>
        </label>
        <div v-if="bindingCandidates.length" class="map-bind-list">
          <div
            v-for="map in bindingCandidates"
            :key="map.id"
            class="map-bind-row"
            :class="{ on: isBound(map.id), disabled: !isBound(map.id) && map.status !== '已发布' }"
            @click="toggleMapBinding(map)"
          >
            <span class="map-bind-check">{{ isBound(map.id) ? "✓" : "" }}</span>
            <div class="grow" style="min-width: 0">
              <div class="line-1" style="font-size: 13px; font-weight: 600">{{ map.mapName }}</div>
              <div class="small muted line-1">
                {{ map.version }} · {{ map.status }} · {{ map.deviceCode || "设备未登记" }}
              </div>
            </div>
            <button
              v-if="isBound(map.id) && parkForm.mapVersionId !== map.id"
              class="btn plain sm"
              style="flex: none"
              @click.stop="setBaseline(map)"
            >
              设为默认
            </button>
            <StatusTag v-else-if="parkForm.mapVersionId === map.id" tone="brand">默认</StatusTag>
          </div>
        </div>
        <div v-else class="small muted" style="padding: 8px 0">
          还没有可选地图：请先在设备管理里同步地图并等中台发布。
        </div>
      </div>

      <div class="field">
        <label>园区地址</label>
        <input v-model="parkForm.parkAddress" placeholder="选填" />
      </div>
      <div class="field">
        <label>备注说明</label>
        <textarea v-model="parkForm.parkDescription" rows="2" placeholder="选填" />
      </div>

      <template #footer>
        <button class="btn" @click="parkSheet = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="savePark">
          {{ saving ? "保存中…" : editingPark ? "保存修改" : "创建园区" }}
        </button>
      </template>
    </SheetModal>

    <!-- 区域管理 -->
    <SheetModal
      v-if="zoneSheet && zonePark"
      :title="`区域管理 · ${zonePark.parkName}`"
      @close="zoneSheet = false"
    >
      <div class="zone-summary">
        <span>共 {{ parkZones.length }} 个区域</span>
        <button class="btn sm primary" @click="openCreateZone">
          <AppIcon name="plus" :size="14" />新增区域
        </button>
      </div>
      <template v-if="parkZones.length">
        <div v-for="zone in parkZones" :key="zone.id" class="zone-row">
          <div class="grow" style="min-width: 0">
            <div class="line-1" style="font-size: 14px; font-weight: 600">{{ zone.zoneName }}</div>
            <div class="small muted">
              {{ zone.zoneType || "—" }} · {{ zone.frequency || "—" }} · {{ zone.deviceCount }} 台设备
            </div>
          </div>
          <StatusTag :tone="zoneStatusTone(zone.status)">{{ zone.status }}</StatusTag>
          <button class="zone-icon-btn" aria-label="编辑区域" @click="openEditZone(zone)">
            <AppIcon name="edit" :size="16" />
          </button>
          <button
            class="zone-icon-btn"
            style="color: var(--danger)"
            aria-label="删除区域"
            @click="removeZone(zone)"
          >
            <AppIcon name="trash" :size="16" />
          </button>
        </div>
      </template>
      <div v-else class="empty-state">暂无巡检区域</div>
    </SheetModal>

    <!-- 新增 / 编辑区域 -->
    <SheetModal
      v-if="zoneEditSheet && zonePark"
      :title="editingZone ? `编辑区域 · ${editingZone.zoneName}` : `新增区域 · ${zonePark.parkName}`"
      @close="zoneEditSheet = false"
    >
      <div class="field">
        <label>区域名称 <em>*</em></label>
        <input v-model="zoneForm.zoneName" placeholder="如：I区 · 新车间" />
      </div>
      <div class="field-row">
        <div class="field">
          <label>区域类型</label>
          <select v-model="zoneForm.zoneType">
            <option v-for="type in ZONE_TYPES" :key="type">{{ type }}</option>
          </select>
        </div>
        <div class="field">
          <label>状态</label>
          <select v-model="zoneForm.status">
            <option>正常</option>
            <option>告警</option>
            <option>维护中</option>
          </select>
        </div>
      </div>
      <div class="field">
        <label>巡检频次</label>
        <select v-model="zoneForm.frequency">
          <option v-for="freq in zoneFrequencies" :key="freq">{{ freq }}</option>
        </select>
      </div>
      <template #footer>
        <button class="btn" @click="zoneEditSheet = false">取消</button>
        <button class="btn primary" :disabled="zoneSaving" @click="saveZone">
          {{ zoneSaving ? "保存中…" : editingZone ? "保存修改" : "创建区域" }}
        </button>
      </template>
    </SheetModal>
  </MobileShell>
</template>

<style scoped>
.park-card {
  background: var(--surface);
  border-radius: var(--r-m);
  border-left: 4px solid var(--primary);
  box-shadow: var(--shadow);
  padding: 12px;
  margin-top: 10px;
}

.park-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}

.park-name {
  font-size: 16px;
  font-weight: 600;
}

.park-desc {
  margin-top: 6px;
  line-height: 1.5;
}

.park-stats {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 6px;
  margin-top: 10px;
  padding: 8px 0;
  border-top: 1px solid var(--line-2);
  border-bottom: 1px solid var(--line-2);
}

.park-stats > div {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
}

.park-stats b {
  font-size: 15px;
  color: var(--text);
}

.park-stats span {
  font-size: 11px;
  color: var(--muted);
}

.park-progress {
  margin-top: 8px;
}

.park-progress > div:first-child {
  display: flex;
  justify-content: space-between;
  gap: 8px;
}

.park-map-line {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 8px;
  padding: 6px 8px;
  border-radius: var(--r-m);
  background: var(--muted-bg);
  color: var(--text-2);
  font-size: 12px;
  min-width: 0;
}

.park-actions {
  display: grid;
  grid-template-columns: 1.15fr 1fr 1fr;
  gap: 6px;
  margin-top: 10px;
}

.park-actions .btn {
  width: 100%;
  min-width: 0;
  height: 36px;
  padding: 0 6px;
  font-size: 12px;
  border-radius: 18px;
  gap: 3px;
}

.map-bind-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 4px;
}

.map-bind-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-radius: var(--r-m);
  border: 1px solid var(--line);
  background: var(--surface);
}

.map-bind-row.on {
  border-color: var(--primary);
  background: var(--brand-soft);
}

.map-bind-row.disabled {
  opacity: 0.5;
}

.map-bind-check {
  width: 18px;
  height: 18px;
  flex: none;
  border-radius: 5px;
  border: 1px solid var(--primary);
  color: #fff;
  background: var(--surface);
  display: grid;
  place-items: center;
  font-size: 12px;
  font-weight: 700;
}

.map-bind-row.on .map-bind-check {
  background: var(--primary);
}

.zone-summary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 13px;
  color: var(--text-2);
  padding-bottom: 6px;
}

.zone-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 0;
  border-bottom: 1px solid var(--line-2);
}

.zone-row:last-child {
  border-bottom: none;
}

.zone-icon-btn {
  width: 34px;
  height: 34px;
  flex: none;
  display: grid;
  place-items: center;
  border-radius: 50%;
  color: var(--text-2);
  background: var(--muted-bg);
}
</style>
