<script setup lang="ts">
/**
 * 移动端手动遥控全屏页（设备详情 / 设备卡进入）。
 *
 * 与桌面端 `DeviceDrawer.vue` 同一套控制口径（接管 / 强制接管 / 摇杆 / 动作 /
 * 急停 / 控制源门禁），但按手机触屏重排：视频置顶、摇杆加大、转向改成大按钮、
 * 急停固定在底部，所有可点区域 ≥ 44px。
 */
import { computed, onBeforeUnmount, ref, watch } from "vue";
import AppIcon from "./AppIcon.vue";
import StatusTag from "./StatusTag.vue";
import MobileFrontCamera from "./MobileFrontCamera.vue";
import TeleopJoystick from "./TeleopJoystick.vue";
import type { Device, TeleopAxes } from "@/api/types";
import { deviceApi } from "@/api/ops";
import { showToast } from "@/api/http";
import { confirmAction } from "@/utils/confirm";
import {
  batteryTone,
  canGait,
  ctrlSourceMeta,
  deviceStatusTone,
  isLocReady,
  locStatusMeta,
  motionStatusLabel,
  signalMeta
} from "@/utils/format";

const props = defineProps<{
  device: Device | null;
  open: boolean;
}>();

const emit = defineEmits<{
  (event: "close"): void;
  (event: "changed"): void;
}>();

const live = ref<Device | null>(null);
const busy = ref(false);
const speed = ref(0.5);
const lastAck = ref("");

const speedPresets = [
  { value: 0.2, label: "慢" },
  { value: 0.5, label: "中" },
  { value: 1, label: "快" }
];

const actions = [
  { code: "stand_up", label: "站立", icon: "trend-up", danger: false },
  { code: "lie_down", label: "卧倒", icon: "trend-down", danger: true },
  { code: "clear_emergency_stop", label: "解除急停", icon: "shield", danger: false },
  { code: "light_on", label: "开灯", icon: "scan", danger: false },
  { code: "light_off", label: "关灯", icon: "shield", danger: false },
  { code: "generic_mode", label: "通用模式", icon: "activity", danger: false },
  { code: "navigation_mode", label: "导航模式", icon: "route", danger: false },
  { code: "avoid_off", label: "避障关闭", icon: "warn", danger: true },
  { code: "avoid_on", label: "避障开启", icon: "check", danger: false }
] as const;

const RECOVERY_ACTIONS = ["clear_emergency_stop", "avoid_on", "avoid_off"];

const online = computed(() => !!live.value && live.value.status !== "离线");
const holding = computed(() => !!live.value?.teleopHolder);
const locMeta = computed(() => locStatusMeta(live.value?.locStatus));
const locReady = computed(() => isLocReady(live.value?.locStatus));

const healthIssue = computed(() => {
  const device = live.value;
  if (!device) return "";
  if (!device.bodyOnline) return "本体 1315 状态超时（body_online=false）";
  if (device.sdkNodeAvailable === false) return "本体 SDK 节点未就绪（sdk_node=false）";
  if (device.estopSoftware === true) return "本体软件急停已触发";
  return "";
});

const ctrlByOther = computed(() => live.value?.ctrlSource === 3);
const ctrlPreempt = computed(() => !!live.value?.ctrlPreempt);
const ctrlMeta = computed(() => {
  const device = live.value;
  if (device?.ctrlSource === 3 && !ctrlPreempt.value) {
    return { label: "其他控制源（本体任务收尾）", tone: "info" };
  }
  return ctrlSourceMeta(device?.ctrlSource);
});
const forceHeld = computed(() => !!live.value?.teleopForce);
const controlIssue = computed(() =>
  ctrlByOther.value && !forceHeld.value
    ? "控制权不在平台（ctrl_source=3：遥控器 / 第三方 App / 本体内部残留任务）"
    : ""
);
const canControl = computed(
  () => holding.value && online.value && !healthIssue.value && !controlIssue.value
);
const takeoverAllowed = computed(
  () =>
    online.value &&
    live.value?.sdkNodeAvailable !== false &&
    live.value?.estopSoftware !== true &&
    !!live.value?.bodyOnline
);
const gaitReady = computed(() => canGait(live.value?.motionStatus));
const takeoverBlocked = computed(
  () => holding.value && (!!healthIssue.value || !!controlIssue.value || !gaitReady.value)
);

function actionDisabled(code: string) {
  if (RECOVERY_ACTIONS.includes(code)) return !online.value;
  return !canControl.value;
}

/* ── 数据刷新 / 保活 ─────────────────────────────── */
let refreshTimer: number | null = null;
let keepTimer: number | null = null;

function clearTimers() {
  if (refreshTimer !== null) {
    window.clearInterval(refreshTimer);
    refreshTimer = null;
  }
  if (keepTimer !== null) {
    window.clearInterval(keepTimer);
    keepTimer = null;
  }
}

async function refresh() {
  const id = live.value?.id ?? props.device?.id;
  if (!id) return;
  try {
    const fresh = await deviceApi.get(id);
    if (live.value?.id === id) live.value = fresh;
  } catch {
    /* 轮询失败静默，下一轮再来 */
  }
}

function startTimers() {
  clearTimers();
  refreshTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") void refresh();
  }, 5000);
  keepTimer = window.setInterval(() => {
    if (!live.value || !holding.value || document.visibilityState !== "visible") return;
    deviceApi.ping(live.value.id, { silent: true }).catch(() => undefined);
  }, 45_000);
}

watch(
  () => [props.open, props.device?.id] as const,
  ([open]) => {
    clearTimers();
    lastAck.value = "";
    if (!open) {
      stopMotion();
      live.value = null;
      return;
    }
    live.value = props.device ?? null;
    if (!live.value) return;
    void refresh();
    startTimers();
  },
  { immediate: true }
);

watch(
  () => props.device,
  device => {
    if (props.open && device && live.value?.id === device.id) live.value = device;
  }
);

onBeforeUnmount(() => {
  clearTimers();
  stopMotion();
});

function scheduleRefresh() {
  void refresh();
  for (const ms of [1200, 3000, 6000, 12000]) {
    window.setTimeout(() => {
      if (props.open) void refresh();
    }, ms);
  }
}

function stopMotion() {
  const device = live.value;
  if (!device || !holding.value) return;
  void deviceApi
    .teleop(device.id, { forward: 0, strafe: 0, turn: 0, speed: speed.value }, { silent: true })
    .catch(() => undefined);
}

/* ── 接管 / 释放 ─────────────────────────────────── */
async function takeOver() {
  if (!live.value || busy.value) return;
  const id = live.value.id;
  const force = ctrlByOther.value;
  if (force) {
    const ok = await confirmAction(
      "本体当前仍报告控制权不在平台（ctrl_source=3）：可能是物理遥控器 / 第三方 App，也可能是本体内残留任务占着导航能力。如果遥控器已经断电或按下了「释放控制」键，可以强制接管：平台只跳过这一条门禁，急停 / 离线 / SDK 节点 / 姿态等其余健康检查照旧。外部控制还在使用中请勿继续，否则两边会互相抢控制。",
      {
        title: "强制接管",
        confirmText: "确认遥控器已关闭，强制接管",
        danger: true
      }
    );
    if (!ok) return;
  }
  busy.value = true;
  try {
    const res = await deviceApi.takeOver(id, force);
    if (res.bodyControl && !res.bodyControl.ok) {
      showToast(
        `接管记录已建立，但本体没交出控制权：${res.bodyControl.message}。请在官方 App 取消本体上的残留任务`,
        "warn"
      );
    } else if (res.bodyControl?.ok && res.stoppedFirst) {
      showToast("已强制接管，但本体之前正在移动，平台已先下发急停：摇杆前请先点「解除急停」", "warn");
    } else if (res.forced) {
      showToast(
        res.wsDelivered
          ? "已强制接管（本体仍报 ctrl_source=3）：摇杆无效说明外部控制还在，请确认遥控器已断电"
          : "已强制接管，但设备未连接（指令无法下发）",
        "warn"
      );
    } else {
      showToast(
        res.wsDelivered ? "已接管，可以遥控了" : "已接管，但设备未连接（指令无法下发）",
        res.wsDelivered ? "success" : "warn"
      );
    }
    emit("changed");
    scheduleRefresh();
  } catch {
    /* 拦截器已提示 */
  } finally {
    busy.value = false;
  }
}

async function release() {
  if (!live.value || busy.value) return;
  busy.value = true;
  try {
    await deviceApi.release(live.value.id);
    showToast("已释放接管", "success");
    lastAck.value = "";
    emit("changed");
    scheduleRefresh();
  } catch {
    /* 拦截器已提示 */
  } finally {
    busy.value = false;
  }
}

/* ── 摇杆 / 动作 / 急停 ───────────────────────────── */
async function sendAxes(axes: TeleopAxes) {
  const device = live.value;
  if (!device || !canControl.value) return;
  try {
    const res = await deviceApi.teleop(device.id, axes, { silent: true });
    lastAck.value = res.stopped ? "已停止" : "遥控中";
  } catch {
    lastAck.value = "遥控下发失败";
  }
}

async function sendAction(code: string, label: string, danger: boolean) {
  if (!live.value) return;
  if (danger) {
    const ok = await confirmAction(`确定让 ${live.value.deviceId} 执行「${label}」？`, {
      title: "确认动作",
      confirmText: "执行",
      danger: true
    });
    if (!ok) return;
  }
  try {
    const res = await deviceApi.action(live.value.id, code);
    lastAck.value = `${res.label}已下发`;
    if (!res.wsDelivered) {
      showToast(`${res.label} 未送达：设备客户端不在线`, "warn");
    } else if (res.verify) {
      showToast(
        `${res.label} 已下发，${res.verify.timeoutSec} 秒内自动校验本体回读（未生效会进告警中心）`,
        "success"
      );
    } else {
      showToast(`${res.label} 已下发至设备，等待本体受理`, "success");
    }
    scheduleRefresh();
  } catch {
    /* 拦截器已提示 */
  }
}

async function emergencyStop() {
  if (!live.value) return;
  try {
    const res = await deviceApi.action(live.value.id, "emergency_stop");
    showToast(
      res.verify
        ? `急停已下发，${res.verify.timeoutSec} 秒内自动校验本体回读（未生效会进告警中心）`
        : "急停已下发",
      "warn"
    );
    lastAck.value = "急停";
    scheduleRefresh();
  } catch {
    /* 拦截器已提示 */
  }
}

function closePage() {
  stopMotion();
  emit("close");
}

async function relocalize() {
  if (!live.value || busy.value) return;
  const device = live.value;
  const ok = await confirmAction(
    `对 ${device.deviceId} 下发重新定位（地图：${device.activeMapId || "园区基线"}）。设备没被搬动时约 10~30 秒即可收敛；若已被搬到地图外，请先远程接管移回原位。`,
    { title: "重新定位", confirmText: "下发" }
  );
  if (!ok) return;
  busy.value = true;
  try {
    const res = await deviceApi.locate(device.id, { mapId: device.activeMapId });
    showToast(res.wsDelivered ? "已下发重新定位，等待定位收敛" : "设备未连接，指令未送达", res.wsDelivered ? "success" : "warn");
    scheduleRefresh();
  } catch {
    /* 拦截器已提示 */
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div v-if="open && live" class="teleop-page">
    <header class="teleop-head">
      <button class="teleop-back" aria-label="返回" @click="closePage">
        <AppIcon name="chevron-left" :size="22" />
      </button>
      <div class="teleop-title">
        <b>{{ live.deviceId }}</b>
        <span class="tag muted">{{ live.model || "设备" }}</span>
        <span v-if="holding" class="tag warn"><i />已接管</span>
      </div>
      <StatusTag :tone="deviceStatusTone(live.status)">{{ live.status }}</StatusTag>
    </header>

    <div class="teleop-scroll">
      <MobileFrontCamera :device="live.deviceId" :title="`${live.deviceId} · 前置摄像头`" />

      <div class="teleop-chips">
        <span class="chip" :class="`tone-${batteryTone(live.battery)}`">
          <AppIcon name="battery" :size="14" />{{ live.battery }}%
        </span>
        <span class="chip">
          <AppIcon name="activity" :size="14" />{{ live.robotMode || "模式 —" }}
        </span>
        <span class="chip">
          <AppIcon name="wifi" :size="14" />{{ signalMeta(live.signal).label }}
        </span>
        <span class="chip" :class="`tone-${locMeta.tone}`">
          <AppIcon name="pin" :size="14" />{{ locMeta.label }}
        </span>
        <span class="chip">
          <AppIcon name="cpu" :size="14" />{{ motionStatusLabel(live.motionStatus) }}
        </span>
      </div>

      <!-- 接管 / 控制权门禁 -->
      <section class="teleop-card take" :class="{ on: holding, bad: takeoverBlocked }">
        <div class="take-row">
          <div class="take-info">
            <b>{{ holding ? "已接管控制权" : "未接管" }}</b>
            <p>
              {{ holding ? "遥控与动作已解锁，闲置 2 分钟自动释放" : "必须先接管才能遥控，避免多人同时操作" }}
            </p>
          </div>
          <button
            v-if="!holding"
            class="btn primary sm take-btn"
            :disabled="!takeoverAllowed || busy"
            @click="takeOver"
          >
            <AppIcon name="shield" :size="16" />{{ ctrlByOther ? "强制接管" : "接管" }}
          </button>
          <button v-else class="btn sm take-btn" :disabled="busy" @click="release">
            <AppIcon name="undo" :size="16" />释放
          </button>
        </div>

        <div class="diag-row">
          <span>控制源</span>
          <b><span class="badge" :class="ctrlMeta.tone"><i />{{ ctrlMeta.label }}</span></b>
          <span>运动状态</span>
          <b>{{ motionStatusLabel(live.motionStatus) }}</b>
          <span>机器模式</span>
          <b>{{ live.robotMode || "—" }}</b>
        </div>

        <p v-if="healthIssue" class="teleop-tip warn">
          <AppIcon name="warn" :size="15" />
          本体健康检查未通过：{{ healthIssue }}。遥控 / 任务已暂停，请先处理本体状态。
        </p>
        <p v-else-if="forceHeld && ctrlByOther" class="teleop-tip warn">
          <AppIcon name="warn" :size="15" />
          已强制接管，但本体仍报控制权不在平台。若摇杆无效，说明外部控制仍在，请断开后重新接管。
        </p>
        <p v-else-if="ctrlByOther && !ctrlPreempt" class="teleop-tip info">
          <AppIcon name="info" :size="15" />
          本体刚结束任务（返回起点 / 收尾中），控制源还报 3：服务端会等本体自己交回导航能力（宽限 60s）。
        </p>
        <p v-else-if="ctrlByOther" class="teleop-tip warn">
          <AppIcon name="warn" :size="15" />
          本体控制权不在平台（ctrl_source=3）：可能是物理遥控器 / 第三方 App，或本体残留任务。
          确认遥控器已断电而状态还没刷新时，可直接点「强制接管」。
        </p>
        <p v-else-if="holding && !gaitReady" class="teleop-tip warn">
          <AppIcon name="warn" :size="15" />
          本体当前是「{{ motionStatusLabel(live.motionStatus) }}」，摇杆不会动。请先点「站立」。
        </p>
        <p v-else-if="holding && (!ctrlByOther || forceHeld) && gaitReady" class="teleop-tip ok">
          <AppIcon name="check-circle" :size="15" />
          已完全接管：控制权在平台、本体可迈步，摇杆按住持续下发。
        </p>
        <p v-else-if="holding && !canControl" class="teleop-tip warn">
          <AppIcon name="warn" :size="15" />
          {{ healthIssue || controlIssue }}
        </p>

        <div v-if="live.bodyOnline && !locReady" class="teleop-tip warn loc">
          <AppIcon name="warn" :size="15" />
          <span>
            定位状态：{{ locMeta.label }}，机器狗可能不在地图上（当前地图：
            {{ live.activeMapId || "未载图" }}），任务会被拒绝下发。
          </span>
          <button class="btn sm" :disabled="busy" @click="relocalize">
            <AppIcon name="waypoint" :size="14" />重新定位
          </button>
        </div>
      </section>

      <!-- 摇杆 / 速度 -->
      <section class="teleop-card">
        <div class="teleop-card-head">
          <span><AppIcon name="board" :size="16" />运动控制</span>
          <span class="speed-val">速度 {{ Math.round(speed * 100) }}%</span>
        </div>
        <div class="teleop-speed" role="group" aria-label="速度档位">
          <button
            v-for="preset in speedPresets"
            :key="preset.value"
            :class="{ on: speed === preset.value }"
            @click="speed = preset.value"
          >
            {{ preset.label }}
          </button>
        </div>
        <TeleopJoystick
          :disabled="!canControl || takeoverBlocked"
          :speed="speed"
          @control="sendAxes"
        />
        <p v-if="lastAck" class="ack-line">
          <AppIcon name="check-circle" :size="14" />{{ lastAck }}
        </p>
      </section>

      <!-- 本体动作 -->
      <section class="teleop-card">
        <div class="teleop-card-head">
          <span><AppIcon name="layers" :size="16" />本体动作</span>
          <span class="small muted">恢复类动作无需接管</span>
        </div>
        <div class="teleop-actions">
          <button
            v-for="action in actions"
            :key="action.code"
            class="teleop-action"
            :class="{ danger: action.danger }"
            :disabled="actionDisabled(action.code)"
            @click="sendAction(action.code, action.label, action.danger)"
          >
            <AppIcon :name="action.icon" :size="17" />
            <span>{{ action.label }}</span>
          </button>
        </div>
      </section>

      <ul class="teleop-notes">
        <li>摇杆推住即连续下发，松手立即停车；网络中断时设备侧 1 秒看门狗自动停车。</li>
        <li>电池低于 15% 时本体可能拒绝大速度指令。</li>
        <li>急停不释放接管，恢复后需先点「解除急停」再站立。</li>
      </ul>
    </div>

    <footer class="teleop-foot">
      <button class="teleop-estop" :disabled="!online" @click="emergencyStop">
        <AppIcon name="warn" :size="20" />
        <span>急停</span>
        <small>任何状态下可用</small>
      </button>
    </footer>
  </div>
</template>

<style scoped>
.teleop-page {
  position: fixed;
  inset: 0;
  z-index: 100;
  background: var(--bg);
  display: flex;
  flex-direction: column;
  max-width: 520px;
  margin: 0 auto;
  box-shadow: 0 0 40px rgb(15 23 42 / 30%);
}

.teleop-head {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: calc(var(--safe-top) + 6px) 10px 8px;
  background: var(--surface);
  border-bottom: 1px solid var(--line);
}

.teleop-back {
  width: 40px;
  height: 40px;
  display: grid;
  place-items: center;
  border-radius: 50%;
  color: var(--text);
  flex: none;
}

.teleop-title {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
  overflow: hidden;
}

.teleop-title b {
  font-size: 15px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.teleop-scroll {
  flex: 1;
  overflow-y: auto;
  overflow-x: hidden;
  -webkit-overflow-scrolling: touch;
  padding: 10px 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.teleop-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 26px;
  padding: 0 8px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: var(--surface);
  font-size: 12px;
  color: var(--text-2);
  white-space: nowrap;
}

.chip.tone-ok {
  color: var(--ok);
  border-color: #a7f3d0;
  background: var(--ok-bg);
}

.chip.tone-warn {
  color: var(--warn);
  border-color: #fde68a;
  background: var(--warn-bg);
}

.chip.tone-danger {
  color: var(--danger);
  border-color: #fecaca;
  background: var(--danger-bg);
}

.teleop-card {
  background: var(--surface);
  border-radius: var(--r-l);
  padding: 12px;
  box-shadow: var(--shadow);
  border: 1px solid transparent;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.teleop-card.take {
  border-color: var(--line);
}

.teleop-card.take.on {
  border-color: #fde68a;
  background: #fffdf5;
}

.teleop-card.take.bad {
  border-color: #fecaca;
}

.take-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.take-info {
  flex: 1;
  min-width: 0;
}

.take-info b {
  font-size: 14px;
}

.take-info p {
  margin: 3px 0 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-2);
}

.take-btn {
  flex: none;
  height: 40px;
  padding: 0 14px;
  font-size: 13px;
}

.diag-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 8px;
  font-size: 12px;
  color: var(--muted);
}

.diag-row b {
  color: var(--text);
  font-weight: 600;
}

.diag-row span:not(:first-child) {
  margin-left: 4px;
}

.badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 6px;
  border-radius: 6px;
  font-size: 11px;
  font-weight: 600;
  background: var(--muted-bg);
  color: var(--text-2);
}

.badge i {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: currentColor;
}

.badge.ok {
  background: var(--ok-bg);
  color: var(--ok);
}

.badge.warn {
  background: var(--warn-bg);
  color: var(--warn);
}

.badge.danger {
  background: var(--danger-bg);
  color: var(--danger);
}

.badge.info {
  background: var(--info-bg);
  color: var(--info);
}

.teleop-tip {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  margin: 0;
  padding: 8px 10px;
  border-radius: var(--r-m);
  background: var(--muted-bg);
  color: var(--text-2);
  font-size: 12px;
  line-height: 1.55;
}

.teleop-tip.warn {
  background: var(--warn-bg);
  color: var(--warn);
}

.teleop-tip.info {
  background: var(--info-bg);
  color: var(--info);
}

.teleop-tip.ok {
  background: var(--ok-bg);
  color: var(--ok);
}

.teleop-tip.loc {
  align-items: center;
  flex-wrap: wrap;
}

.teleop-tip.loc span {
  flex: 1;
  min-width: 150px;
}

.teleop-card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 14px;
  font-weight: 600;
}

.teleop-card-head > span:first-child {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.speed-val {
  font-size: 12px;
  font-weight: 500;
  color: var(--primary);
}

.teleop-speed {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 8px;
}

.teleop-speed button {
  height: 42px;
  border-radius: 10px;
  border: 1px solid var(--line);
  background: var(--surface);
  color: var(--text-2);
  font-size: 13px;
  font-weight: 600;
}

.teleop-speed button.on {
  border-color: var(--primary);
  background: var(--brand-soft);
  color: var(--primary);
}

.ack-line {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  margin: 0;
  font-size: 12px;
  color: var(--ok);
}

.teleop-actions {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}

.teleop-action {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-width: 0;
  height: 46px;
  padding: 0 8px;
  border-radius: 10px;
  border: 1px solid var(--line);
  background: var(--surface);
  color: var(--text);
  font-size: 13px;
  font-weight: 600;
  white-space: nowrap;
}

.teleop-action:active:not(:disabled) {
  border-color: var(--primary);
  background: var(--brand-soft);
  color: var(--primary);
}

.teleop-action.danger {
  color: var(--danger);
  border-color: #fecaca;
  background: #fffafa;
}

.teleop-action:disabled {
  opacity: 0.42;
}

.teleop-notes {
  margin: 0;
  padding-left: 18px;
  font-size: 11px;
  line-height: 1.8;
  color: var(--muted);
}

.teleop-foot {
  flex: none;
  padding: 8px 12px calc(8px + var(--safe-bottom));
  background: var(--surface);
  border-top: 1px solid var(--line);
}

.teleop-estop {
  width: 100%;
  height: 52px;
  border-radius: 14px;
  border: 1px solid #dc2626;
  background: #fef2f2;
  color: #dc2626;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  font-size: 16px;
  font-weight: 700;
}

.teleop-estop small {
  font-size: 11px;
  font-weight: 400;
  opacity: 0.75;
}

.teleop-estop:active:not(:disabled) {
  background: #fee2e2;
}

.teleop-estop:disabled {
  opacity: 0.4;
}
</style>
