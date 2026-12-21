<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import AppIcon from "@/components/AppIcon.vue";
import EmptyState from "@/components/EmptyState.vue";
import MobileShell from "@/components/MobileShell.vue";
import SheetModal from "@/components/SheetModal.vue";
import StatusTag from "@/components/StatusTag.vue";
import MobileFrontCamera from "@/components/MobileFrontCamera.vue";
import DeviceTeleop from "@/components/DeviceTeleop.vue";
import { deviceApi, parkApi, zoneApi } from "@/api/ops";
import type { Device, Park, TaskEvent, Zone } from "@/api/types";
import { showToast } from "@/api/http";
import { confirmAction } from "@/utils/confirm";
import {
  batteryTone,
  dateTime,
  deviceStatusTone,
  shortTime,
  signalMeta
} from "@/utils/format";
import { DEVICE_STATUSES } from "@/utils/constants";

const devices = ref<Device[]>([]);
const parks = ref<Park[]>([]);
const zones = ref<Zone[]>([]);
const stats = ref<{ total: number; online: number; unbound: number; counts: Record<string, number> }>({
  total: 0,
  online: 0,
  unbound: 0,
  counts: {}
});
const search = ref("");
const parkFilter = ref<number | "">("");
const statusFilter = ref("全部");
const loading = ref(true);
const error = ref("");
const refreshing = ref(false);

const statusTabs = [
  { key: "全部", label: "全部" },
  { key: "在线", label: "在线" },
  { key: "执行中", label: "执行中" },
  { key: "充电中", label: "充电中" },
  { key: "离线", label: "离线" },
  { key: "故障", label: "故障" }
];

function countOf(key: string) {
  if (key === "全部") return stats.value.total;
  if (key === "在线") return stats.value.online;
  if (key === "执行中") return stats.value.counts["执行任务"] ?? 0;
  return stats.value.counts[key] ?? 0;
}

const filteredDevices = computed(() => {
  const keyword = search.value.trim().toLowerCase();
  return devices.value.filter(device => {
    const text = `${device.deviceId}${device.model ?? ""}${device.parkName ?? ""}${device.zoneName ?? ""}${device.currentTaskName ?? ""}`.toLowerCase();
    const matchKeyword = !keyword || text.includes(keyword);
    const matchPark = !parkFilter.value || device.parkId === parkFilter.value;
    const matchStatus =
      statusFilter.value === "全部"
        ? true
        : statusFilter.value === "在线"
          ? ["在线待命", "执行任务"].includes(device.status)
          : statusFilter.value === "执行中"
            ? device.status === "执行任务"
            : device.status === statusFilter.value;
    return matchKeyword && matchPark && matchStatus;
  });
});

async function load(options: { silent?: boolean } = {}) {
  if (refreshing.value) return;
  refreshing.value = true;
  if (!options.silent) {
    loading.value = true;
    error.value = "";
  }
  try {
    const reqOptions = options.silent ? { silent: true } : undefined;
    const [list, statsData, parkList, zoneList] = await Promise.all([
      deviceApi.list(undefined, reqOptions),
      deviceApi.stats(reqOptions),
      parkApi.list(),
      zoneApi.list()
    ]);
    devices.value = list;
    stats.value = statsData;
    parks.value = parkList;
    zones.value = zoneList;
    if (activeDevice.value) {
      activeDevice.value = list.find(item => item.id === activeDevice.value?.id) ?? activeDevice.value;
    }
    if (teleopDevice.value) {
      teleopDevice.value = list.find(item => item.id === teleopDevice.value?.id) ?? teleopDevice.value;
    }
    error.value = "";
  } catch {
    if (!options.silent) error.value = "设备列表加载失败，请重试";
  } finally {
    loading.value = false;
    refreshing.value = false;
  }
}

async function refreshStatus() {
  try {
    await deviceApi.refresh();
    await load({ silent: true });
    showToast("已刷新设备状态", "success");
  } catch {
    /* 已提示 */
  }
}

/* ── 详情抽屉 ─────────────────────────── */
const activeDevice = ref<Device | null>(null);
const deviceEvents = ref<TaskEvent[]>([]);
const eventsLoading = ref(false);

async function openDetail(device: Device) {
  activeDevice.value = device;
  deviceEvents.value = [];
  eventsLoading.value = true;
  try {
    deviceEvents.value = await deviceApi.events(device.id);
  } catch {
    deviceEvents.value = [];
  } finally {
    eventsLoading.value = false;
  }
}

async function runAction(device: Device, action: string, label: string) {
  const ok = await confirmAction(`确定向 ${device.deviceId} 下发「${label}」吗？`, {
    title: "下发控制指令",
    danger: action === "emergency_stop"
  });
  if (!ok) return;
  try {
    const result = await deviceApi.action(device.id, action);
    showToast(
      result.wsDelivered ? `${label} 已下发` : `${label} 已记录，但设备未在线（未送达）`,
      result.wsDelivered ? "success" : "warn"
    );
  } catch {
    /* 已提示 */
  }
}

async function locateDevice(device: Device) {
  const ok = await confirmAction(`将向 ${device.deviceId} 下发重新定位（载图 + 定位），是否继续？`, {
    title: "重新定位"
  });
  if (!ok) return;
  try {
    const result = await deviceApi.locate(device.id);
    showToast(result.wsDelivered ? "重新定位指令已下发" : "设备未在线，指令未送达", result.wsDelivered ? "success" : "warn");
    await load({ silent: true });
  } catch {
    /* 已提示 */
  }
}

/* ── 手动遥控（全屏触屏遥控） ───────────── */
const teleopOpen = ref(false);
const teleopDevice = ref<Device | null>(null);

function openTeleop(device: Device) {
  activeDevice.value = null;
  teleopDevice.value = device;
  teleopOpen.value = true;
}

function closeTeleop() {
  teleopOpen.value = false;
  teleopDevice.value = null;
  void load({ silent: true });
}

/* ── 表单类弹层 ───────────────────────── */
const deviceSheet = ref(false);
const editing = ref<Device | null>(null);
const saving = ref(false);
const deviceForm = reactive({
  deviceId: "",
  model: "X30-Pro",
  parkId: null as number | null,
  zoneId: null as number | null,
  status: "待绑定",
  firmware: "v2.6.1",
  deviceIp: ""
});

const formZones = computed(() => zones.value.filter(zone => zone.parkId === deviceForm.parkId));

function openCreate() {
  editing.value = null;
  Object.assign(deviceForm, {
    deviceId: "",
    model: "X30-Pro",
    parkId: null,
    zoneId: null,
    status: "待绑定",
    firmware: "v2.6.1",
    deviceIp: ""
  });
  deviceSheet.value = true;
}

function openEdit(device: Device) {
  editing.value = device;
  Object.assign(deviceForm, {
    deviceId: device.deviceId,
    model: device.model ?? "X30-Pro",
    parkId: device.parkId,
    zoneId: device.zoneId,
    status: device.status,
    firmware: device.firmware ?? "",
    deviceIp: device.deviceIp ?? ""
  });
  deviceSheet.value = true;
}

async function submitDevice() {
  if (!deviceForm.deviceId.trim()) {
    showToast("请填写设备编号", "warn");
    return;
  }
  saving.value = true;
  try {
    if (editing.value) {
      await deviceApi.update(editing.value.id, {
        deviceId: deviceForm.deviceId.trim(),
        model: deviceForm.model || null,
        parkId: deviceForm.parkId,
        zoneId: deviceForm.zoneId,
        status: deviceForm.status,
        firmware: deviceForm.firmware || null,
        deviceIp: deviceForm.deviceIp || null
      });
      showToast("设备已更新", "success");
    } else {
      await deviceApi.create({
        deviceId: deviceForm.deviceId.trim(),
        model: deviceForm.model || null,
        parkId: deviceForm.parkId,
        zoneId: deviceForm.zoneId,
        status: deviceForm.status,
        firmware: deviceForm.firmware || null,
        deviceIp: deviceForm.deviceIp || null
      });
      showToast("设备已添加", "success");
    }
    deviceSheet.value = false;
    await load();
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

/* 绑定园区 */
const bindSheet = ref(false);
const bindTarget = ref<Device | null>(null);
const bindForm = reactive({ parkId: null as number | null, zoneId: null as number | null });
const bindZones = computed(() => zones.value.filter(zone => zone.parkId === bindForm.parkId));

function openBind(device: Device) {
  bindTarget.value = device;
  bindForm.parkId = device.parkId;
  bindForm.zoneId = device.zoneId;
  bindSheet.value = true;
}

async function submitBind() {
  if (!bindTarget.value || !bindForm.parkId) {
    showToast("请选择园区", "warn");
    return;
  }
  saving.value = true;
  try {
    await deviceApi.bind(bindTarget.value.id, bindForm.parkId, bindForm.zoneId);
    showToast("已绑定园区", "success");
    bindSheet.value = false;
    await load();
  } catch {
    /* 已提示 */
  } finally {
    saving.value = false;
  }
}

async function unbindDevice() {
  if (!bindTarget.value) return;
  const ok = await confirmAction("解除绑定后设备回到「待绑定」，是否继续？", {
    title: "解除园区绑定",
    danger: true
  });
  if (!ok) return;
  try {
    await deviceApi.unbind(bindTarget.value.id);
    showToast("已解除绑定", "success");
    bindSheet.value = false;
    await load();
  } catch {
    /* 已提示 */
  }
}

/* 批量指令 */
const batchSheet = ref(false);
const batchCommand = ref("开始巡检");
const batchOptions = ["开始巡检", "暂停任务", "召回充电", "远程接管"];
const onlineCount = computed(() => devices.value.filter(d => d.status !== "离线").length);

async function batchDispatch() {
  const ok = await confirmAction(`将向 ${onlineCount.value} 台非离线设备下发「${batchCommand.value}」，是否继续？`, {
    title: "批量指令下发"
  });
  if (!ok) return;
  saving.value = true;
  try {
    const targets = devices.value.filter(d => d.status !== "离线");
    const results = await Promise.allSettled(
      targets.map(device => deviceApi.command(device.id, batchCommand.value))
    );
    const okCount = results.filter(r => r.status === "fulfilled").length;
    showToast(`已向 ${okCount} 台设备下发：${batchCommand.value}`, okCount ? "success" : "warn");
    batchSheet.value = false;
    await load({ silent: true });
  } finally {
    saving.value = false;
  }
}

function robotModeLabel(mode: string | null) {
  if (!mode) return "—";
  const map: Record<string, string> = {
    remote: "遥控",
    auto: "自动",
    manual: "手动",
    idle: "待机",
    standby: "待机",
    mapping: "建图",
    charging: "充电",
    estop: "急停"
  };
  return map[mode.toLowerCase()] ?? mode;
}

let autoTimer: number | null = null;
onMounted(() => {
  void load();
  autoTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") void load({ silent: true });
  }, 10000);
});

onBeforeUnmount(() => {
  if (autoTimer) clearInterval(autoTimer);
});
</script>

<template>
  <MobileShell title="设备管理" tab="devices">
    <div class="page-head">
      <h1>设备管理</h1>
      <p>设备档案、实时状态监控与远程控制</p>
    </div>

    <div class="action-row">
      <button class="btn sm" @click="batchSheet = true">
        <AppIcon name="send" :size="15" />批量指令
      </button>
      <button class="btn sm primary" @click="openCreate">
        <AppIcon name="plus" :size="15" />添加设备
      </button>
    </div>

    <div v-if="loading && !devices.length" class="stat-grid cols-6">
      <div v-for="n in 6" :key="n" class="stat-card">
        <div class="skeleton" style="margin: 4px auto; width: 60%; height: 18px" />
        <div class="skeleton" style="margin: 8px auto 2px; width: 70%; height: 10px" />
      </div>
    </div>
    <div v-else class="stat-grid cols-6">
      <button
        v-for="tab in statusTabs"
        :key="tab.key"
        class="stat-card"
        :class="{ on: statusFilter === tab.key }"
        @click="statusFilter = tab.key"
      >
        <div class="val">{{ countOf(tab.key) }}</div>
        <div class="lbl">{{ tab.label }}</div>
      </button>
    </div>

    <div class="filter-row">
      <div class="search-box">
        <AppIcon name="search" :size="16" />
        <input v-model="search" placeholder="搜索设备编号 / 名称" />
      </div>
      <select v-model="parkFilter">
        <option value="">全部园区</option>
        <option v-for="park in parks" :key="park.id" :value="park.id">
          {{ park.parkName }}
        </option>
      </select>
      <button class="icon-btn" aria-label="刷新" @click="refreshStatus">
        <AppIcon name="refresh" :size="18" />
      </button>
    </div>

    <div class="live-hint">
      <i class="live-dot" />
      每 10s 自动刷新 · 电量 / 状态 / 信号随心跳更新
    </div>

    <div v-if="error" class="error-box">
      <span>{{ error }}</span>
      <button class="btn sm" @click="load()">重试</button>
    </div>

    <template v-if="loading && !devices.length">
      <div v-for="n in 2" :key="n" class="device-card">
        <div class="skeleton" style="width: 45%; height: 16px" />
        <div class="skeleton" style="margin-top: 10px; width: 70%; height: 12px" />
        <div class="skeleton" style="margin-top: 10px; width: 90%; height: 12px" />
        <div class="skeleton" style="margin-top: 12px; width: 100%; height: 36px" />
      </div>
    </template>

    <div v-else-if="!filteredDevices.length" class="card">
      <EmptyState
        text="暂无设备，请添加"
        icon="dog"
        action-text="添加设备"
        @action="openCreate"
      />
    </div>

    <template v-else>
      <article v-for="device in filteredDevices" :key="device.id" class="device-card">
        <div class="head">
          <div style="min-width: 0">
            <div class="device-code line-1">{{ device.deviceId }}</div>
            <div class="sub line-1" style="margin-top: 2px">
              {{ device.parkName || "未绑定园区" }} · {{ device.zoneName || "未分配区域" }}
            </div>
          </div>
          <StatusTag :tone="deviceStatusTone(device.status)">{{ device.status }}</StatusTag>
        </div>

        <div class="field-row-inline">
          <span :class="`tone-${batteryTone(device.battery)}`">
            <AppIcon name="battery" :size="15" />电量 {{ device.battery }}%
          </span>
          <span :class="`tone-${signalMeta(device.signal).tone}`">
            <AppIcon name="wifi" :size="15" />信号 {{ signalMeta(device.signal).label }}
          </span>
          <span><AppIcon name="cpu" :size="15" />{{ robotModeLabel(device.robotMode) }}</span>
          <span v-if="device.currentTaskName" class="line-1" style="max-width: 100%">
            <AppIcon name="task" :size="15" />{{ device.currentTaskName }}
          </span>
        </div>

        <div class="device-actions">
          <div class="device-actions-main">
            <button class="btn sm primary" @click="openDetail(device)">
              <AppIcon name="eye" :size="15" />详情
            </button>
            <button class="btn sm" @click="openTeleop(device)">
              <AppIcon name="board" :size="15" />手动遥控
            </button>
          </div>
          <div class="device-actions-sub">
            <button class="btn sm" @click="locateDevice(device)">
              <AppIcon name="pin" :size="13" />重新定位
            </button>
            <button class="btn sm" @click="openBind(device)">
              <AppIcon name="park" :size="13" />绑定园区
            </button>
            <button class="btn sm" @click="openEdit(device)">
              <AppIcon name="edit" :size="13" />编辑
            </button>
          </div>
        </div>
      </article>
    </template>

    <!-- 设备详情 -->
    <SheetModal v-if="activeDevice" :title="`设备详情 · ${activeDevice.deviceId}`" @close="activeDevice = null">
      <MobileFrontCamera :device="activeDevice.deviceId" :title="`${activeDevice.deviceId} · 前置摄像头`" />
      <div class="detail-actions">
        <button class="btn primary" @click="openTeleop(activeDevice)">
          <AppIcon name="board" :size="16" />手动遥控
        </button>
        <button class="btn" :disabled="activeDevice.status === '离线'" @click="locateDevice(activeDevice)">
          <AppIcon name="pin" :size="16" />重新定位
        </button>
      </div>
      <div class="kv">
        <span class="k">运行状态</span>
        <span class="v"><StatusTag :tone="deviceStatusTone(activeDevice.status)">{{ activeDevice.status }}</StatusTag></span>
      </div>
      <div class="kv"><span class="k">型号 / 固件</span><span class="v">{{ activeDevice.model || "—" }} · {{ activeDevice.firmware || "—" }}</span></div>
      <div class="kv"><span class="k">园区 / 区域</span><span class="v">{{ activeDevice.parkName || "—" }} · {{ activeDevice.zoneName || "—" }}</span></div>
      <div class="kv"><span class="k">电量 / 温度</span><span class="v">{{ activeDevice.battery }}% · {{ activeDevice.temperature }}℃</span></div>
      <div class="kv"><span class="k">信号</span><span class="v">{{ signalMeta(activeDevice.signal).label }}（{{ activeDevice.signalSource === "cellular" ? "4G" : activeDevice.signalSource === "wifi" ? "WiFi" : "—" }}）</span></div>
      <div class="kv"><span class="k">工作模式</span><span class="v">{{ robotModeLabel(activeDevice.robotMode) }} · {{ activeDevice.runMode === "sim" ? "模拟" : "接本体" }}</span></div>
      <div class="kv"><span class="k">本体在线</span><span class="v">{{ activeDevice.bodyOnline ? "是" : "否" }}</span></div>
      <div class="kv"><span class="k">定位状态</span><span class="v">{{ activeDevice.locStatus === 100 ? "正常" : activeDevice.locStatus === 255 ? "未上报" : `状态码 ${activeDevice.locStatus}` }}</span></div>
      <div class="kv"><span class="k">当前任务</span><span class="v">{{ activeDevice.currentTaskName || "—" }}</span></div>
      <div class="kv"><span class="k">经纬 / 坐标</span><span class="v small">{{ activeDevice.position || "—" }}</span></div>
      <div class="kv"><span class="k">今日运行 / 里程</span><span class="v">{{ activeDevice.runtimeMinutes }} min · {{ activeDevice.odometer }} km</span></div>
      <div class="kv"><span class="k">最后心跳</span><span class="v small">{{ dateTime(activeDevice.lastHeartbeat) }}</span></div>
      <div class="kv"><span class="k">急停 / 控制源</span><span class="v">{{ activeDevice.estopSoftware ? "急停按下" : "正常" }} · ctrl {{ activeDevice.ctrlSource }}</span></div>

      <div class="field">
        <label>远程控制</label>
        <div class="card-actions" style="flex-wrap: wrap; margin-top: 0">
          <button class="btn danger" @click="runAction(activeDevice, 'emergency_stop', '急停')">急停</button>
          <button class="btn" @click="runAction(activeDevice, 'clear_emergency_stop', '解除急停')">解除急停</button>
          <button class="btn" @click="runAction(activeDevice, 'stand_up', '站立')">站立</button>
          <button class="btn" @click="runAction(activeDevice, 'lie_down', '卧倒')">卧倒</button>
          <button class="btn" @click="runAction(activeDevice, 'light_on', '开灯')">开灯</button>
          <button class="btn" @click="runAction(activeDevice, 'light_off', '关灯')">关灯</button>
          <button class="btn" @click="locateDevice(activeDevice)">重新定位</button>
        </div>
      </div>

      <div class="field">
        <label>设备事件（最近 30 条）</label>
        <div v-if="eventsLoading" class="skeleton" style="height: 48px" />
        <template v-else-if="deviceEvents.length">
          <div v-for="event in deviceEvents.slice(0, 15)" :key="event.id" class="list-row">
            <div class="grow">
              <div class="line-1" style="font-size: 13px">{{ event.title }}</div>
              <div class="small muted">{{ shortTime(event.createdAt) }}{{ event.description ? ` · ${event.description}` : "" }}</div>
            </div>
          </div>
        </template>
        <div v-else class="small muted" style="padding: 8px 0">暂无事件</div>
      </div>
    </SheetModal>

    <!-- 添加 / 编辑设备 -->
    <SheetModal
      v-if="deviceSheet"
      :title="editing ? `编辑设备 · ${editing.deviceId}` : '添加设备'"
      @close="deviceSheet = false"
    >
      <div class="field">
        <label>设备编号</label>
        <input v-model="deviceForm.deviceId" placeholder="如 X30-001" :disabled="Boolean(editing)" />
      </div>
      <div class="field-row">
        <div class="field">
          <label>型号</label>
          <input v-model="deviceForm.model" placeholder="X30-Pro" />
        </div>
        <div class="field">
          <label>状态</label>
          <select v-model="deviceForm.status">
            <option v-for="status in DEVICE_STATUSES" :key="status">{{ status }}</option>
          </select>
        </div>
      </div>
      <div class="field-row">
        <div class="field">
          <label>园区</label>
          <select v-model="deviceForm.parkId">
            <option :value="null">未绑定</option>
            <option v-for="park in parks" :key="park.id" :value="park.id">{{ park.parkName }}</option>
          </select>
        </div>
        <div class="field">
          <label>区域</label>
          <select v-model="deviceForm.zoneId" :disabled="!deviceForm.parkId">
            <option :value="null">未分配</option>
            <option v-for="zone in formZones" :key="zone.id" :value="zone.id">{{ zone.zoneName }}</option>
          </select>
        </div>
      </div>
      <div class="field-row">
        <div class="field">
          <label>固件版本</label>
          <input v-model="deviceForm.firmware" placeholder="v2.6.1" />
        </div>
        <div class="field">
          <label>设备 IP</label>
          <input v-model="deviceForm.deviceIp" placeholder="192.168.1.10" />
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="deviceSheet = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="submitDevice">
          {{ saving ? "保存中…" : editing ? "保存修改" : "添加设备" }}
        </button>
      </template>
    </SheetModal>

    <!-- 绑定园区 -->
    <SheetModal v-if="bindSheet && bindTarget" :title="`绑定园区 · ${bindTarget.deviceId}`" @close="bindSheet = false">
      <div class="field">
        <label>园区</label>
        <select v-model="bindForm.parkId" @change="bindForm.zoneId = null">
          <option :value="null">请选择园区</option>
          <option v-for="park in parks" :key="park.id" :value="park.id">{{ park.parkName }}</option>
        </select>
      </div>
      <div class="field">
        <label>区域（可选）</label>
        <select v-model="bindForm.zoneId" :disabled="!bindForm.parkId">
          <option :value="null">不指定区域</option>
          <option v-for="zone in bindZones" :key="zone.id" :value="zone.id">{{ zone.zoneName }}</option>
        </select>
      </div>
      <template #footer>
        <button v-if="bindTarget.parkId" class="btn danger" @click="unbindDevice">解除绑定</button>
        <button class="btn" @click="bindSheet = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="submitBind">确认绑定</button>
      </template>
    </SheetModal>

    <!-- 批量指令 -->
    <SheetModal v-if="batchSheet" title="批量指令下发" @close="batchSheet = false">
      <div class="field">
        <label>指令类型</label>
        <select v-model="batchCommand">
          <option v-for="option in batchOptions" :key="option">{{ option }}</option>
        </select>
      </div>
      <p class="sub" style="margin: 12px 0 0; line-height: 1.7">
        将向所有非离线设备（{{ onlineCount }} 台）下发该指令。
      </p>
      <template #footer>
        <button class="btn" @click="batchSheet = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="batchDispatch">
          <AppIcon name="send" :size="15" />确认下发
        </button>
      </template>
    </SheetModal>

    <!-- 手动遥控全屏页 -->
    <DeviceTeleop
      :device="teleopDevice"
      :open="teleopOpen"
      @close="closeTeleop"
      @changed="load({ silent: true })"
    />
  </MobileShell>
</template>

<style scoped>
.device-actions {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 10px;
}

.device-actions-main {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}

.device-actions-sub {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 6px;
}

.device-actions .btn {
  width: 100%;
  min-width: 0;
  margin: 0;
  padding: 0 6px;
}

.device-actions-main .btn {
  height: 40px;
  font-size: 13px;
  border-radius: 20px;
  gap: 5px;
}

.device-actions-sub .btn {
  height: 36px;
  font-size: 12px;
  border-radius: 18px;
  gap: 3px;
  color: var(--text-2);
  border-color: var(--line);
}

.device-actions-sub .btn:active {
  color: var(--primary);
  border-color: var(--primary);
  background: var(--brand-soft);
}

.detail-actions {
  display: grid;
  grid-template-columns: 1.15fr 1fr;
  gap: 8px;
  margin-top: 10px;
}

.detail-actions .btn {
  width: 100%;
  height: 40px;
  font-size: 13px;
  border-radius: 20px;
  padding: 0 8px;
}
</style>
