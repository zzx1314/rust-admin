<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import type { Device, TaskEvent, TeleopAxes } from "@/api/types";
import { deviceApi } from "@/api/ops";
import { verifyCommandAccepted } from "@/utils/commandFeedback";
import AppIcon from "./AppIcon.vue";
import StatusBadge from "./StatusBadge.vue";
import FrontCameraVideo from "./FrontCameraVideo.vue";
import PhoneCallPanel from "./PhoneCallPanel.vue";
import TeleopJoystick from "./TeleopJoystick.vue";
import {
  canGait,
  ctrlSourceMeta,
  formatDuration,
  formatOdometer,
  isLocReady,
  locStatusMeta,
  motionStatusLabel,
  signalMeta,
  signalSourceLabel,
  timeOnly
} from "@/utils/format";

const props = defineProps<{ device: Device | null; open: boolean }>();
const emit = defineEmits<{
  close: [];
  command: [command: string];
  /** 接管态或设备数据变化，通知父级刷新列表 */
  changed: [];
}>();

/** 面板页签：监控 / 遥控 */
const tab = ref<"monitor" | "teleop">("monitor");
/** 速度档位 0.1 ~ 1.0 */
const speed = ref(0.5);
/** 接管请求进行中，防重复点击 */
const busy = ref(false);
/** 最近一次遥控回执，用于显示「指令已送达」 */
const lastAck = ref("");

const online = computed(() => !!props.device && props.device.status !== "离线");
const holding = computed(() => !!props.device?.teleopHolder);

/** 本体健康门禁：与客户端/服务端保持一致。
 *
 * 官方 App 在 sdk_node 未就绪时显示“设备初始化中”，在 ctrl_source 被外部
 * 抢占时暂停遥控，在急停未解除时不允许运动；这里同样给出可读原因并禁用操作。
 *
 * 注意：**不包含 ctrl_source**。控制权跑出平台单列在 `controlIssue`，因为它可以被
 * 「强制接管」越过（遥控器关了但本体还在报 ctrl_source=3 就是这种情况）。
 */
const healthIssue = computed(() => {
  const device = props.device;
  if (!device) return "";
  if (!device.bodyOnline) return "本体 1315 状态超时（body_online=false）";
  if (device.sdkNodeAvailable === false) return "本体 SDK 节点未就绪（sdk_node=false）";
  if (device.estopSoftware === true) return "本体软件急停已触发";
  return "";
});
/** 原始读数：`ctrl_source=3`（门禁照旧按它拦） */
const ctrlByOther = computed(() => props.device?.ctrlSource === 3);
/** 服务端结论：确实像被外部抢占（任务在跑 / 刚结束的宽限里为 false） */
const ctrlPreempt = computed(() => !!props.device?.ctrlPreempt);
/** 控制源与运动状态：判断「是否真的完全接管」的两个硬指标 */
const ctrlMeta = computed(() => {
  const device = props.device;
  // 原始读数 3，但服务端算「不是抢占」（任务刚结束 / 返回起点的 60s 宽限）：
  // 只改展示口径，门禁（`ctrlByOther` / `controlIssue`）仍按原始 3 拦。
  if (device?.ctrlSource === 3 && !ctrlPreempt.value) {
    return { label: "其他控制源（本体任务收尾）", tone: "info" };
  }
  return ctrlSourceMeta(device?.ctrlSource);
});
/** 平台强制接管中（跳过了 ctrl_source 门禁） */
const forceHeld = computed(() => !!props.device?.teleopForce);
/** 控制权不在平台且没有强制接管时才拦遥控 */
const controlIssue = computed(() =>
  ctrlByOther.value && !forceHeld.value
    ? "控制权不在平台（ctrl_source=3：遥控器 / 第三方 App / 本体内部残留任务）"
    : ""
);
/** 已接管、在线、本体健康且控制权可用才允许遥控 */
const canControl = computed(
  () => holding.value && online.value && !healthIssue.value && !controlIssue.value
);
/** 本体离线 / SDK 节点未就绪时不建议接管；急停允许先接管再解除 */
const takeoverAllowed = computed(
  () =>
    online.value &&
    props.device?.sdkNodeAvailable !== false &&
    props.device?.estopSoftware !== true &&
    !!props.device?.bodyOnline
);

const gaitReady = computed(() => canGait(props.device?.motionStatus));
/** 接管了但本体/别的客户端还在拦着，摇杆按下去不会走 */
const takeoverBlocked = computed(
  () =>
    holding.value && (!!healthIssue.value || !!controlIssue.value || !gaitReady.value)
);


/** 重连本体链路：只在空闲时允许（任务/建图/接管中重连会丢运行态，服务端也会拒） */
const canReconnect = computed(
  () =>
    online.value &&
    !holding.value &&
    props.device?.status !== "执行任务" &&
    props.device?.runMode !== "sim"
);

/** 恢复类动作不要求接管、也不受急停/控制权门禁限制（与后端一致） */
const RECOVERY_ACTIONS = ["clear_emergency_stop", "avoid_on", "avoid_off"];
/** 危险动作二次确认时的补充说明（避免误以为“点了没反应”） */
const ACTION_NOTES: Record<string, string> = {
  lock: "锁定后摇杆与任务类指令会被禁用（设计如此），需点「站立」解锁；锁定不是急停，不会置 estop.software。"
};
function actionDisabled(code: string) {
  if (RECOVERY_ACTIONS.includes(code)) return !online.value;
  return !canControl.value;
}

/** 定位状态：100 才算可以接任务，其余需要重定位或人工介入 */
const locMeta = computed(() => locStatusMeta(props.device?.locStatus));
const locReady = computed(() => isLocReady(props.device?.locStatus));

const statusText = computed(() => {
  if (!props.device) return "";
  if (props.device.status === "执行任务") return "正在执行巡检任务";
  if (props.device.status === "充电中") return "正在充电座回充";
  if (props.device.status === "故障") return "设备故障，等待运维处理";
  if (props.device.status === "离线") return "设备离线，最后心跳已超时";
  return "在线待命，等待任务下发";
});

/** 本体动作按钮：按驾驶舱「动作矩阵」分组（姿态 / 运动与安全 / 灯光 / 模式 / 避障）
 *
 * 只列协议 1302 里真实存在的动作（码值在设备客户端按文档映射）。
 * 「位姿复位」在 1302 枚举里没有对应值，已下线。
 */
type RobotAction = { code: string; label: string; icon: string; danger: boolean };
const actionGroups: { key: string; label: string; en: string; actions: RobotAction[] }[] = [
  {
    key: "posture",
    label: "姿态",
    en: "POSTURE",
    actions: [
      { code: "stand_up", label: "站立", icon: "trend-up", danger: false },
      { code: "lie_down", label: "卧倒", icon: "trend-down", danger: true },
      // 1302 cmd=13：锁定（驻车）。**实测（2026-12-23 .236 / Hermes 固件）**：
      // 0.1s 后 1315 `motion_status=locked`，`estop.software` 不变（与急停 `cmd=0` 是两回事，
      // 急停才会变 `unknown` + `estop.software=true`）；解锁发 `站立`（cmd=10）→ 1s 后 `walk`。
      // 锁定后摇杆会被禁用（`canGait`），所以加二次确认
      { code: "lock", label: "锁定", icon: "shield", danger: true }
    ]
  },
  {
    key: "safety",
    label: "运动与安全",
    en: "LOCOMOTION & SAFETY",
    actions: [
      // 1302 cmd=19：步态行走（`motion_status=gait`）。实测「站立」就能解锁，本按钮仅作备用
      { code: "gait_walk", label: "步态行走", icon: "activity", danger: false },
      // 1302 cmd=1：现场 X30-Pro 没有物理急停按钮，`estop.software=true` 时只能靠它解锁
      { code: "clear_emergency_stop", label: "解除急停", icon: "shield", danger: false }
    ]
  },
  {
    key: "light",
    label: "灯光",
    en: "LIGHT",
    actions: [
      { code: "light_on", label: "开灯", icon: "scan", danger: false },
      { code: "light_off", label: "关灯", icon: "shield", danger: false }
    ]
  },
  {
    key: "mode",
    label: "模式",
    en: "MODE",
    actions: [
      // 1302 模式切换：摇杆走不动时先确认本体在「通用模式」（运动模式）
      { code: "generic_mode", label: "通用模式", icon: "activity", danger: false },
      { code: "navigation_mode", label: "导航模式", icon: "route", danger: false }
    ]
  },
  {
    key: "avoid",
    label: "避障",
    en: "AVOIDANCE",
    actions: [
      // 1302 cmd=110/111：感知降级（相机无图/检测延迟）时规划器会报「终点附近有障碍物，等待中」
      { code: "avoid_off", label: "避障关闭", icon: "warn", danger: true },
      { code: "avoid_on", label: "避障开启", icon: "check", danger: false }
    ]
  }
];

const speedPresets = [
  { value: 0.2, label: "慢" },
  { value: 0.5, label: "中" },
  { value: 1, label: "快" }
];

/** 设备事件流：来自后端 `GET /devices/{id}/events`（以前这里是写死的假数据） */
const deviceEvents = ref<TaskEvent[]>([]);

async function loadEvents() {
  const device = props.device;
  if (!device) return;
  try {
    deviceEvents.value = await deviceApi.events(device.id);
  } catch {
    /* 事件流拉取失败不影响主面板 */
  }
}

const events = computed(() =>
  deviceEvents.value.slice(0, 12).map(event => ({
    time: timeOnly(event.createdAt),
    text: `${event.title}${event.description ? ` · ${event.description}` : ""}`,
    color:
      event.eventType === "error"
        ? "#dc2626"
        : event.eventType === "fault"
          ? "#f59e0b"
          : event.eventType === "teleop" || event.eventType === "command"
            ? "#0284c7"
            : "#10b981"
  }))
);

watch(
  () => [props.open, props.device?.id, props.device?.updatedAt],
  () => {
    if (props.open) void loadEvents();
  },
  { immediate: true }
);

// ── 接管保活 ────────────────────────────────────────────
// 服务端接管 120s 超时，这里 45s 续一次，页面关掉自然失效
let keepalive: number | null = null;

function stopKeepalive() {
  if (keepalive !== null) {
    window.clearInterval(keepalive);
    keepalive = null;
  }
}

function startKeepalive() {
  stopKeepalive();
  if (!props.device) return;
  const id = props.device.id;
  keepalive = window.setInterval(() => {
    if (!holding.value) return;
    deviceApi.ping(id, { silent: true }).catch(() => stopKeepalive());
  }, 45_000);
}

watch(
  () => [props.open, props.device?.id, props.device?.teleopHolder],
  () => {
    if (props.open && holding.value) startKeepalive();
    else stopKeepalive();
  }
);

onBeforeUnmount(stopKeepalive);

// ── 操作 ────────────────────────────────────────────────
async function takeOver() {
  if (!props.device || busy.value) return;
  // 遥控器还占着控制权时，普通接管会被服务端 400 拒掉；这里引导运维二次确认后强制接管
  const force = ctrlByOther.value;
  if (force) {
    try {
      await ElMessageBox.confirm(
        "本体当前仍报告控制权不在平台（ctrl_source=3）：可能是物理遥控器 / 第三方 App，" +
          "也可能是本体内残留任务占着导航能力。" +
          "如果遥控器已经断电或按下了「释放控制」键，可以强制接管：平台只跳过这一条门禁，" +
          "急停/离线/SDK 节点/姿态等其余健康检查照旧。外部控制还在使用中请勿继续，否则两边会互相抢控制。",
        "强制接管",
        {
          type: "warning",
          confirmButtonText: "确认遥控器已关闭，强制接管",
          cancelButtonText: "取消"
        }
      );
    } catch {
      return;
    }
  }
  busy.value = true;
  try {
    const res = await deviceApi.takeOver(props.device.id, force);
    // 强制接管是「一键」的，但结果要说清：本体到底交没交出 1204 控制权。
    // （以前只有 wsDelivered，页面说「已强制接管」、摇杆却不动）
    if (res.bodyControl && !res.bodyControl.ok) {
      ElMessage.warning(
        `接管记录已建立，但本体没交出控制权：${res.bodyControl.message}。` +
          "请在官方 App 取消本体上的残留任务（下一次下发也会按本体内上报的任务号自动清理）；" +
          "确认遥控器已断电而状态仍是 3 时按上述本体残留任务处理"
      );
    } else if (res.bodyControl?.ok && res.stoppedFirst) {
      ElMessage.warning(
        "已强制接管，但本体之前正在移动，平台已先下发急停：摇杆前请先点「解除急停」。" +
          "若本体卡在残留任务，下次下发时会自动按本体内上报的任务号取消它；" +
          "清不掉则在官方 App 里取消那条任务"
      );
    } else if (res.forced) {
      ElMessage.warning(
        res.wsDelivered
          ? "已强制接管（本体仍报 ctrl_source=3）：摇杆无效说明外部控制还在，请确认遥控器已断电"
          : "已强制接管，但设备未连接（指令无法下发）"
      );
    } else {
      ElMessage.success(
        res.wsDelivered ? "已接管，可以遥控了" : "已接管，但设备未连接（指令无法下发）"
      );
    }
    emit("changed");
  } catch (error) {
    ElMessage.error((error as Error).message || "接管失败");
  } finally {
    busy.value = false;
  }
}

/** 重连本体链路：设备客户端原地重建它与本体的 WS（不退出进程、平台连接保持） */
async function reconnectBody() {
  if (!props.device || busy.value) return;
  try {
    await ElMessageBox.confirm(
      "将重建设备客户端与本体的 WebSocket 连接（约 5~15 秒）。" +
        "客户端不会重启、平台连接保持，本体、任务与遥控器都不受影响；" +
        "期间设备会短暂显示「设备初始化中」，接管态会失效需要重新接管。" +
        "请确认当前没有正在执行的任务或建图。",
      "重连本体链路",
      { type: "warning", confirmButtonText: "重连", cancelButtonText: "取消" }
    );
  } catch {
    return;
  }
  busy.value = true;
  try {
    const res = await deviceApi.command(props.device.id, "本体重连");
    if (res.wsDelivered) {
      ElMessage.success("已下发重连指令：客户端正在原地重建到本体的连接");
    } else {
      ElMessage.warning("重连指令未送达（设备客户端不在线）");
    }
    emit("changed");
  } catch (error) {
    ElMessage.error((error as Error).message || "重连失败");
  } finally {
    busy.value = false;
  }
}

async function release() {
  if (!props.device || busy.value) return;
  busy.value = true;
  try {
    await deviceApi.release(props.device.id);
    ElMessage.success("已释放接管");
    emit("changed");
  } catch (error) {
    ElMessage.error((error as Error).message || "释放失败");
  } finally {
    busy.value = false;
  }
}

async function sendAxes(axes: TeleopAxes) {
  if (!props.device || !canControl.value) return;
  try {
    const res = await deviceApi.teleop(props.device.id, axes);
    lastAck.value = res.stopped ? "已停止" : "遥控中";
  } catch (error) {
    lastAck.value = "下发失败";
    ElMessage.error((error as Error).message || "遥控下发失败");
  }
}

/** 动作下发后刷新设备：本体状态变化经心跳回传有延迟，先立即刷一次，再补几次。
 *
 * 加了 20s 那一档，是因为「急停 / 解除急停」的回读校验（服务端 20s 窗口）
 * 刚好在 12s 之后才有结论，不补一次页面会停在旧值上。
 */
function scheduleDeviceRefresh() {
  emit("changed");
  for (const ms of [1200, 3000, 6000, 12000, 20000]) {
    window.setTimeout(() => emit("changed"), ms);
  }
}

async function sendAction(code: string, label: string, danger: boolean) {
  if (!props.device) return;
  // 危险动作二次确认，防误触
  if (danger) {
    try {
      const note = ACTION_NOTES[code];
      await ElMessageBox.confirm(
        `确定让 ${props.device.deviceId} 执行「${label}」？${note ? `\n${note}` : ""}`,
        "确认动作",
        {
          type: "warning",
          confirmButtonText: "执行",
          cancelButtonText: "取消"
        }
      );
    } catch {
      return;
    }
  }
  try {
    const res = await deviceApi.action(props.device.id, code);
    // 服务端只保证「指令送进了设备连接」，本体是否受理要看设备侧回执
    // （受理失败会以 error 事件落到告警中心）。
    lastAck.value = `${res.label}已下发`;
    if (!res.wsDelivered) {
      ElMessage.warning(`${res.label} 未送达：设备客户端不在线`);
    } else if (res.verify) {
      // 1302 没有 1303 回执：服务端会在 verify.timeoutSec 内回读 estop.software，
      // 没变成期望值就落一条「本体动作未生效」告警。
      ElMessage.success(
        `${res.label} 已下发，${res.verify.timeoutSec} 秒内自动校验本体回读（未生效会进告警中心）`
      );
    } else {
      ElMessage.success(`${res.label} 已下发至设备，等待本体受理`);
    }
    // 解除急停/站立等动作会改变 1315 状态；设备心跳有间隔，补几次刷新，
    // 否则抽屉会一直停在动作前的 estopSoftware=true，看起来像“没生效”。
    scheduleDeviceRefresh();
    // 客户端门禁拒绝只回一条 error 事件，不主动看就是「点了没反应」
    void verifyCommandAccepted(props.device.id, label);
  } catch (error) {
    ElMessage.error((error as Error).message || `${label} 下发失败`);
  }
}

async function relocalize() {
  if (!props.device || busy.value) return;
  const device = props.device;
  try {
    await ElMessageBox.confirm(
      `对 ${device.deviceId} 下发重新定位（地图：${device.activeMapId || "园区基线"}）。\n` +
        "设备没被搬动时约 10~30 秒即可收敛；若已被搬到地图外，请先远程接管移回原位。",
      "重新定位",
      { type: "warning", confirmButtonText: "下发", cancelButtonText: "取消" }
    );
  } catch {
    return;
  }
  busy.value = true;
  try {
    const res = await deviceApi.locate(device.id, { mapId: device.activeMapId });
    ElMessage.success(
      res.wsDelivered ? "已下发重新定位，等待定位收敛" : "设备未连接，指令未送达"
    );
    emit("changed");
  } catch (error) {
    ElMessage.error((error as Error).message || "重新定位下发失败");
  } finally {
    busy.value = false;
  }
}

/** 急停：不受接管态限制，任何状态都能停 */
async function emergencyStop() {
  if (!props.device) return;
  try {
    const res = await deviceApi.action(props.device.id, "emergency_stop");
    ElMessage.warning(
      res.verify
        ? `急停已下发，${res.verify.timeoutSec} 秒内自动校验本体回读（未生效会进告警中心）`
        : "急停已下发"
    );
    lastAck.value = "急停";
    scheduleDeviceRefresh();
    void verifyCommandAccepted(props.device.id, "急停");
  } catch (error) {
    ElMessage.error((error as Error).message || "急停下发失败");
  }
}
</script>

<template>
  <div v-if="open" class="drawer-overlay" @click="emit('close')" />
  <aside v-if="open && device" class="drawer" :class="{ 'drawer-wide': tab === 'teleop' }">
    <div class="drawer-head">
      <div>
        <div class="drawer-title">
          <AppIcon name="dog" />{{ device.deviceId }}
          <span class="tag blue">{{ device.model }}</span>
          <span v-if="holding" class="tag amber"><i class="dot" />已接管</span>
          <span v-if="device.estopSoftware" class="tag orange">软件急停</span>
          <span v-else-if="device.sdkNodeAvailable === false" class="tag orange">SDK未就绪</span>
          <span
            v-if="ctrlPreempt"
            class="tag orange"
            :title="`1315 ctrl_source=3：控制权不在平台（遥控器 / 第三方 App / 本体内部残留任务），平台摇杆与任务下发会失效${forceHeld ? '（当前为强制接管）' : ''}`"
          >
            控制权被占用{{ forceHeld ? "（强制接管）" : "" }}
          </span>
        </div>
        <div class="muted" style="font-size: 11px; margin-top: 5px">
          {{ device.parkName || "未绑定园区" }}{{ device.zoneName ? ` · ${device.zoneName}` : "" }}
        </div>
      </div>
      <button class="btn ghost icon" title="关闭" @click="emit('close')">
        <AppIcon name="close" />
      </button>
    </div>

    <div class="drawer-tabs">
      <button class="drawer-tab" :class="{ on: tab === 'monitor' }" @click="tab = 'monitor'">
        <AppIcon name="video" />实时监控
      </button>
      <button class="drawer-tab" :class="{ on: tab === 'teleop' }" @click="tab = 'teleop'">
        <AppIcon name="board" />手动遥控
      </button>
    </div>

    <div class="drawer-body">
      <!-- 电话（对讲）：常驻挂在页签之上，切「手动遥控」不会挂断；关抽屉 / 切设备才收尾 -->
      <PhoneCallPanel :device-id="device.id" :offline="!online" />

      <!-- ── 实时监控 ─────────────────────────────── -->
      <template v-if="tab === 'monitor'">
        <!-- 与「实时视频」页的前置摄像头同源同路（背包 dogcam） -->
        <FrontCameraVideo :title="`${device.deviceId} · 前置摄像头`" :device="device.deviceId" />

        <div class="drawer-section-head">
          <div class="card-title"><AppIcon name="activity" />运行指标</div>
          <StatusBadge :status="device.status" />
        </div>
        <div class="metric-grid">
          <div class="metric">
            <span><AppIcon name="battery" />剩余电量</span><b>{{ device.battery }}<small> %</small></b>
          </div>
          <div class="metric">
            <span><AppIcon name="cpu" />机身温度</span>
            <b :style="{ color: device.temperature > 50 ? '#dc2626' : 'inherit' }">
              {{ device.temperature.toFixed(1) }}<small> ℃</small>
            </b>
          </div>
          <div class="metric">
            <span><AppIcon name="clock" />今日运行时长</span>
            <b>{{ formatDuration(device.runtimeMinutes * 60) }}</b>
          </div>
          <div class="metric">
            <span><AppIcon name="pin" />累计里程</span>
            <b>{{ formatOdometer(device.odometer) }}</b>
          </div>
          <div class="metric">
            <span><AppIcon name="wifi" />联网信号</span>
            <b
              v-if="device.signal > 0"
              :title="`板端 ${signalSourceLabel(device.signalSource) || '联网'} 信号 ${
                device.signal
              }/100（WiFi 优先，未连 WiFi 时用 4G 的 CSQ 折算）`"
            >
              {{ device.signal }}<small>
                /100 · {{ signalMeta(device.signal).label }} ·
                {{ signalSourceLabel(device.signalSource) || "未知来源" }}</small
              >
            </b>
            <b v-else class="muted" title="板端未连网 / 客户端未上报">—</b>
          </div>
        </div>

        <div v-if="healthIssue || controlIssue" class="loc-alert">
          <AppIcon name="warn" />
          <span>
            本体健康检查未通过：<b>{{ healthIssue || controlIssue }}</b>，遥控与任务下发已暂停。
            请先等待 SDK 节点就绪 / 解除急停；控制源为 3 时先确认遥控器已断电；
            若是本体内残留任务占着导航能力，下一次下发会自动按本体内上报的任务号清理
            （清不掉说明那条任务不响应取消，需在官方 App 里取消或联系厂商）。
          </span>
        </div>

        <div v-if="device.bodyOnline && !locReady" class="loc-alert">
          <AppIcon name="warn" />
          <span>
            定位状态：<b>{{ locMeta.label }}</b>，机器狗可能不在地图上（当前地图：
            {{ device.activeMapId || "未载图" }}），任务会被拒绝下发。请先远程接管把设备
            移回地图覆盖范围，或下发「重新定位」。
          </span>
          <button class="btn sm" :disabled="busy" @click="relocalize">
            <AppIcon name="waypoint" />重新定位
          </button>
        </div>

        <div class="card-title" style="margin-bottom: 10px"><AppIcon name="list" />设备档案</div>
        <div class="kv"><span>设备编号</span><b class="mono">{{ device.deviceId }}</b></div>
        <div class="kv"><span>设备型号</span><b>{{ device.model }}</b></div>
        <div class="kv">
          <span>联网信号</span>
          <b v-if="device.signal > 0">
            {{ signalSourceLabel(device.signalSource) || "未知来源" }} · {{ device.signal }}/100 ·
            {{ signalMeta(device.signal).label }}
          </b>
          <b v-else class="mono muted">—（WiFi / 4G 都未连上或未上报）</b>
        </div>
        <div class="kv"><span>所属园区</span><b>{{ device.parkName || "未绑定" }}</b></div>
        <div class="kv"><span>当前区域</span><b>{{ device.zoneName || "—" }}</b></div>
        <div class="kv"><span>实时位置</span><b class="mono">{{ device.position }}</b></div>
        <div class="kv"><span>当前任务</span><b>{{ device.currentTaskName }}</b></div>
        <div class="kv"><span>工作模式</span><b>{{ device.robotMode || "—" }}</b></div>
        <div class="kv">
          <span>定位状态</span>
          <b>
            <span class="badge" :class="locMeta.tone"><i />{{ locMeta.label }}</span>
            <span v-if="!locReady" class="muted" style="margin-left: 6px; font-weight: 400">
              需要重定位后任务才能起步
            </span>
          </b>
        </div>
        <div class="kv">
          <span>当前地图</span><b class="mono">{{ device.activeMapId || "未载图" }}</b>
        </div>
        <div class="kv">
          <span>控制源</span>
          <b>
            <span class="badge" :class="ctrlMeta.tone"><i />{{ ctrlMeta.label }}</span>
            <span
              v-if="holding && ctrlByOther && !forceHeld"
              class="muted"
              style="margin-left: 6px; font-weight: 400"
            >
              控制权不在平台，摇杆不会生效
            </span>
            <span
              v-else-if="holding && forceHeld"
              class="muted"
              style="margin-left: 6px; font-weight: 400"
            >
              已强制接管（本体仍报占用，摇杆无效说明外部控制未断开）
            </span>
          </b>
        </div>
        <div class="kv">
          <span>运动状态</span>
          <b>
            {{ motionStatusLabel(device.motionStatus) }}
            <span v-if="!gaitReady" class="muted" style="margin-left: 6px; font-weight: 400">
              卧倒 / 锁定状态无法迈步
            </span>
          </b>
        </div>
        <div class="kv"><span>固件版本</span><b class="mono">{{ device.firmware }}</b></div>
        <div class="kv">
          <span>视频源</span>
          <b>机器狗前置（背包 dogcam，与「实时视频」同源）</b>
        </div>
        <div class="kv"><span>运行状态</span><b>{{ statusText }}</b></div>

        <div class="card-title" style="margin: 18px 0 10px"><AppIcon name="clock" />最近事件</div>
        <div class="timeline">
          <div v-for="event in events" :key="event.text + event.time" class="tl-item">
            <div
              class="tl-dot"
              :style="{
                background: `${event.color}1a`,
                borderColor: `${event.color}55`,
                color: event.color
              }"
            >
              <AppIcon name="check" />
            </div>
            <div class="tl-body">
              <b>{{ event.text }}</b>
              <time class="mono">{{ event.time }}</time>
            </div>
          </div>
        </div>
      </template>

      <!-- ── 手动遥控：驾驶舱布局（左视口 / 急停，右仲裁 / 摇杆 / 动作） ── -->
      <template v-else>
        <div class="cockpit-layout">
          <div class="cockpit-visual">
            <section class="visual-panel">
              <div class="panel-head">
                <div class="card-title"><AppIcon name="video" />实时视口</div>
                <span class="panel-sub">平台中继</span>
              </div>
              <div class="visual-cam">
                <FrontCameraVideo :title="`${device.deviceId} · 前置摄像头`" :device="device.deviceId" />
              </div>
              <div class="telemetry-strip">
                <div class="tele-cell" :class="{ 'is-warn': device.battery < 20 }">
                  <div class="tele-ico"><AppIcon name="battery" /></div>
                  <div class="tele-body">
                    <div class="tele-lbl">BATTERY / 电量</div>
                    <div class="tele-val">{{ device.battery }}%</div>
                    <div class="tele-bar">
                      <i :style="{ width: `${Math.max(0, Math.min(100, device.battery))}%` }" />
                    </div>
                  </div>
                </div>
                <div class="tele-cell">
                  <div class="tele-ico"><AppIcon name="activity" /></div>
                  <div class="tele-body">
                    <div class="tele-lbl">CONTROL SOURCE / 控制源</div>
                    <div class="tele-val" :class="`tone-${ctrlMeta.tone}`" :title="ctrlMeta.label">
                      {{ ctrlMeta.label }}
                    </div>
                  </div>
                </div>
                <div class="tele-cell">
                  <div class="tele-ico"><AppIcon name="pin" /></div>
                  <div class="tele-body">
                    <div class="tele-lbl">POSITION / 实时位置</div>
                    <div class="tele-val mono-val" :title="device.position || '—'">
                      {{ device.position || "—" }}
                    </div>
                  </div>
                </div>
                <div class="tele-cell" :class="{ 'is-danger': device.estopSoftware }">
                  <div class="tele-ico"><AppIcon name="shield" /></div>
                  <div class="tele-body">
                    <div class="tele-lbl">E-STOP / 急停状态</div>
                    <div class="tele-val">{{ device.estopSoftware ? "已触发" : "待命" }}</div>
                  </div>
                </div>
              </div>
            </section>

            <div v-if="device.estopSoftware" class="estop-alert">
              <AppIcon name="warn" />
              EMERGENCY STOP ACTIVE · 急停已触发，运动指令已锁止 · 恢复后需手动点击「解除急停」或「站立」
            </div>

            <!-- 急停放在左侧常驻栏（桌面端 sticky）：不随右侧动作区滚动，任何状态都能一眼看到 -->
            <section class="safety-panel" :class="{ locked: device.estopSoftware }">
              <div class="safety-copy">
                <div class="safety-title">安全联锁 <span class="en">E-STOP</span></div>
                <p class="safety-desc">
                  点击物理急停锁止全部运动输出；急停期间不释放接管权，恢复后需手动点击
                  「解除急停」或「站立」重新使能。
                </p>
                <span class="safety-state">
                  <i />{{ device.estopSoftware ? "LOCKED · 急停已触发" : "READY · 待命（未触发）" }}
                </span>
              </div>
              <button class="estop-btn" :disabled="!online" aria-label="急停" @click="emergencyStop">
                <span class="estop-core">
                  <AppIcon name="warn" :size="14" />
                  <b>急停</b>
                  <small>任何状态可用</small>
                </span>
              </button>
            </section>

            <p v-if="lastAck" class="ack-line">
              <AppIcon name="check-circle" />{{ lastAck }}
            </p>

            <ul class="teleop-notes">
              <li>摇杆推住即连续下发指令，松手立即停车，无需手动停止。</li>
              <li>电量低于 15% 时，本体可能拒绝极速运动指令。</li>
              <li>网络中断超 1 秒，设备侧看门狗会自动停车。</li>
              <li>急停不释放接管，恢复后需手动点「站立」或「解除急停」。</li>
            </ul>
          </div>

          <div class="cockpit-controls">
            <section class="ctrl-panel">
              <div class="panel-head">
                <div class="card-title"><AppIcon name="shield" />控制仲裁</div>
                <span class="panel-sub">唯一控制权</span>
              </div>

              <div class="authority-top">
                <div class="authority-state">
                  <span class="state-led" :class="{ on: holding }" />
                  <div>
                    <b>{{ holding ? "已接管控制权" : "未接管" }}</b>
                    <small v-if="holding">遥控与动作指令已解锁，闲置 2 分钟自动释放</small>
                    <small v-else>必须先接管才能遥控，避免多人同时操作</small>
                  </div>
                </div>
                <button
                  v-if="!holding"
                  class="btn primary sm takeover-btn"
                  :disabled="!takeoverAllowed || busy"
                  @click="takeOver"
                >
                  <AppIcon name="shield" />{{ ctrlByOther ? "强制接管" : "接管控制" }}
                </button>
                <button v-else class="btn sm takeover-btn" :disabled="busy" @click="release">
                  <AppIcon name="undo" />释放接管
                </button>
              </div>

              <div class="meta-row">
                <div class="meta-item">
                  <div class="meta-k">控制源 / SOURCE</div>
                  <div class="meta-v" :class="`tone-${ctrlMeta.tone}`" :title="ctrlMeta.label">
                    {{ ctrlMeta.label }}
                  </div>
                </div>
                <div class="meta-item">
                  <div class="meta-k">运动状态 / MOTION</div>
                  <div class="meta-v">{{ motionStatusLabel(device.motionStatus) }}</div>
                </div>
                <div class="meta-item">
                  <div class="meta-k">机器模式 / MODE</div>
                  <div class="meta-v">{{ device.robotMode || "—" }}</div>
                </div>
              </div>

              <div class="takeover-diag" :class="{ bad: takeoverBlocked }">
                <p v-if="healthIssue" class="diag-tip">
                  <AppIcon name="warn" />
                  本体健康检查未通过：{{ healthIssue }}。遥控/任务已暂停，请先处理本体状态。
                </p>
                <p v-else-if="forceHeld && ctrlByOther" class="diag-tip">
                  <AppIcon name="warn" />
                  已强制接管，但本体仍报控制权不在平台：平台已跳过这条门禁，摇杆照常下发。
                  若摇杆无效，说明外部控制（遥控器 / 第三方 App）仍在，请断开后重新点「接管」
                  （或先「释放」）。
                </p>
                <p v-else-if="ctrlByOther && !ctrlPreempt" class="diag-tip">
                  <AppIcon name="info" />
                  本体刚结束任务（返回起点 / 收尾中），控制源还报 3：服务端会等本体自己把导航
                  能力交回来（宽限 60s），这段时间不按「控制权被抢占」告警。
                </p>
                <p v-else-if="ctrlByOther" class="diag-tip">
                  <AppIcon name="warn" />
                  本体控制权不在平台（ctrl_source=3）：可能是物理遥控器 / 第三方 App，
                  也可能是本体内残留任务占着导航能力（本体常回 13897 capability busy）。
                  请关遥控器电源；残留任务会在下一次下发时按本体内上报的任务号自动清理
                  （清不掉说明那条任务不响应取消，需在官方 App 里取消或联系厂商）。
                  确认遥控器已断电而状态还没刷新时，可直接点「强制接管」。
                </p>
                <p v-else-if="holding && !gaitReady" class="diag-tip">
                  <AppIcon name="warn" />
                  本体当前是「{{ motionStatusLabel(device.motionStatus) }}」，摇杆不会动。请先点
                  「站立」，等运动状态变成「行走」再遥控。
                </p>
                <p v-else-if="holding && (!ctrlByOther || forceHeld) && gaitReady" class="diag-tip ok">
                  <AppIcon name="check-circle" />
                  已完全接管：控制权在平台、本体可迈步，摇杆按 50Hz 持续下发。
                </p>
              </div>

              <button class="link-btn" :disabled="!canReconnect || busy" @click="reconnectBody">
                <AppIcon name="refresh" />重连本体链路
              </button>
            </section>

            <section class="ctrl-panel">
              <div class="panel-head">
                <div class="card-title"><AppIcon name="compass" />运动摇杆</div>
                <span class="panel-sub">按住拖动</span>
              </div>

              <p v-if="device?.motionStatus === 'locked'" class="diag-tip locked-tip">
                <AppIcon name="warn" />
                本体当前为「锁定」姿态（1302 cmd=13 已生效，不是急停）：摇杆与任务类指令已按
                设计禁用。点下方「站立」即可解锁，运动状态回到「行走」后即可遥控。
              </p>

              <div class="teleop-panel" :class="{ locked: !canControl }">
                <TeleopJoystick
                  :disabled="!canControl || takeoverBlocked"
                  :speed="speed"
                  @control="sendAxes"
                />

                <div class="speed-box">
                  <span class="speed-label">速度档位</span>
                  <div class="speed-presets">
                    <button
                      v-for="preset in speedPresets"
                      :key="preset.value"
                      class="speed-btn"
                      :class="{ on: speed === preset.value }"
                      @click="speed = preset.value"
                    >
                      {{ preset.label }}
                    </button>
                  </div>
                  <small class="muted">{{ Math.round(speed * 100) }}% 上限</small>
                </div>
              </div>
            </section>

            <section class="ctrl-panel">
              <div class="panel-head">
                <div class="card-title"><AppIcon name="grid" />动作与模式</div>
                <span class="panel-sub">本体指令</span>
              </div>

              <div class="action-groups">
                <div v-for="group in actionGroups" :key="group.key" class="action-group">
                  <div class="action-group-lbl">
                    {{ group.label }} <em>/ {{ group.en }}</em>
                  </div>
                  <div class="action-grid" :class="{ 'cols-2': group.actions.length <= 2 }">
                    <button
                      v-for="action in group.actions"
                      :key="action.code"
                      class="action-btn"
                      :class="{
                        hint: device?.motionStatus === 'locked' && action.code === 'stand_up',
                        danger: action.danger
                      }"
                      :disabled="actionDisabled(action.code)"
                      @click="sendAction(action.code, action.label, action.danger)"
                    >
                      <AppIcon :name="action.icon" />{{ action.label }}
                    </button>
                  </div>
                </div>
              </div>
            </section>
          </div>
        </div>
      </template>
    </div>

    <div class="drawer-foot">
      <div v-if="tab === 'teleop'" class="cmd-status">
        <span>链路 <b :class="online ? 'ok' : 'bad'">{{ online ? "ONLINE" : "OFFLINE" }}</b></span>
        <span>授权 <b :class="holding ? 'ok' : 'warn'">{{ holding ? "GRANTED" : "WAITING" }}</b></span>
        <span>
          安全
          <b :class="device.estopSoftware ? 'bad' : 'ok'">
            {{ device.estopSoftware ? "ESTOP" : "NORMAL" }}
          </b>
        </span>
      </div>
      <button
        class="btn primary"
        :disabled="!online || !!healthIssue"
        @click="emit('command', '开始巡检')"
      >
        <AppIcon name="play" />开始巡检
      </button>
      <button class="btn" :disabled="!online || !!healthIssue" @click="emit('command', '暂停任务')">
        <AppIcon name="pause" />暂停
      </button>
      <button class="btn" :disabled="!online || !!healthIssue" @click="emit('command', '召回充电')">
        <AppIcon name="charge" />召回充电
      </button>
      <button class="btn" @click="tab = 'teleop'">
        <AppIcon name="board" />遥控
      </button>
    </div>
  </aside>
</template>

<style scoped>
/* 遥控页要看画面，440px 太窄：接管后把抽屉拉宽做双栏（驾驶舱布局） */
.drawer.drawer-wide {
  width: min(800px, 100%);
}

.cockpit-layout {
  display: grid;
  grid-template-columns: minmax(0, 1.05fr) minmax(0, 1fr);
  gap: 14px;
  align-items: start;
}

.cockpit-visual {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.cockpit-controls {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

/* ---------- 面板通用头 ---------- */
.panel-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 8px;
  margin-bottom: 10px;
  border-bottom: 1px solid var(--line-2);
}

.panel-head .card-title {
  min-width: 0;
  font-size: 13px;
  gap: 7px;
}

.panel-head .card-title :deep(.ic) {
  width: 15px;
  height: 15px;
}

.panel-sub {
  flex: none;
  font-size: 10px;
  color: var(--muted);
  white-space: nowrap;
}

/* ---------- 左列：实时视口 + 遥测 ---------- */
.visual-panel {
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 12px;
  box-shadow: var(--shadow);
  overflow: hidden;
}

.visual-panel .panel-head {
  padding: 10px 12px 8px;
  margin-bottom: 0;
}

.visual-cam {
  padding: 10px;
}

.telemetry-strip {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 1px;
  background: var(--line);
  border-top: 1px solid var(--line);
}

.tele-cell {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
  padding: 9px 11px;
  background: linear-gradient(180deg, #fbfdff, #f7fafd);
}

.tele-ico {
  width: 28px;
  height: 28px;
  flex: none;
  display: grid;
  place-items: center;
  border-radius: 8px;
  border: 1px solid #cfe9f8;
  background: var(--brand-soft);
  color: var(--brand);
}

.tele-ico :deep(.ic) {
  width: 14px;
  height: 14px;
}

.tele-body {
  min-width: 0;
  flex: 1;
}

.tele-lbl {
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 8.5px;
  font-weight: 600;
  letter-spacing: 0.04em;
  color: var(--muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.tele-val {
  margin-top: 2px;
  font-size: 13px;
  font-weight: 700;
  line-height: 1.35;
  color: var(--text);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-variant-numeric: tabular-nums;
}

.tele-val.mono-val {
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 11.5px;
}

.tele-bar {
  height: 3px;
  margin-top: 4px;
  border-radius: 99px;
  background: #e2edf7;
  overflow: hidden;
}

.tele-bar i {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: linear-gradient(90deg, #10b981, #06b6d4);
  transition: width 0.3s ease;
}

.tele-cell.is-warn .tele-val,
.tele-cell.is-danger .tele-val {
  color: #dc2626;
}

.tele-cell.is-warn .tele-bar i {
  background: linear-gradient(90deg, #f59e0b, #ef4444);
}

.tele-cell.is-danger .tele-ico {
  border-color: #fecaca;
  background: #fef2f2;
  color: #dc2626;
}

.tone-info {
  color: #0369a1;
}

.tone-ok {
  color: #059669;
}

.tone-warn {
  color: #b45309;
}

.tone-danger {
  color: #dc2626;
}

.tone-neutral {
  color: var(--text-2);
}

/* ---------- 急停警示条 / 安全联锁 ---------- */
.estop-alert {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 9px;
  border: 1px solid #fca5a5;
  background: repeating-linear-gradient(45deg, #fef2f2 0 10px, #fee2e2 10px 20px);
  color: #b91c1c;
  font-size: 10.5px;
  font-weight: 700;
  line-height: 1.5;
  animation: estop-pulse 1.8s ease-in-out infinite;
}

.estop-alert :deep(.ic) {
  width: 14px;
  height: 14px;
  flex: none;
}

@keyframes estop-pulse {
  0%,
  100% {
    box-shadow: 0 0 0 0 rgba(220, 38, 38, 0.12);
  }
  50% {
    box-shadow: 0 0 0 4px rgba(220, 38, 38, 0.05);
  }
}

.safety-panel {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
  border-radius: 12px;
  border: 1px solid #fde2e2;
  background: linear-gradient(135deg, #fffafa, #fff);
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.03);
}

.safety-panel.locked {
  border-color: #fca5a5;
  background: #fff5f5;
  box-shadow: 0 0 0 2px rgba(220, 38, 38, 0.08);
}

.safety-copy {
  flex: 1;
  min-width: 0;
}

.safety-title {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 12.5px;
  font-weight: 700;
  color: var(--text);
}

.safety-title .en {
  padding: 1px 5px;
  border-radius: 4px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #dc2626;
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 9px;
  font-weight: 700;
  letter-spacing: 0.06em;
}

.safety-desc {
  margin: 4px 0 0;
  font-size: 10.5px;
  line-height: 1.6;
  color: var(--text-2);
}

.safety-state {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  margin-top: 7px;
  padding: 2px 7px;
  border-radius: 999px;
  border: 1px solid #b8f0dd;
  background: #e9fbf3;
  color: #059669;
  font-size: 10px;
  font-weight: 700;
}

.safety-state i {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}

.safety-panel.locked .safety-state {
  border-color: #fecaca;
  background: #fef2f2;
  color: #dc2626;
}

.estop-btn {
  flex: none;
  width: 74px;
  height: 74px;
  padding: 6px;
  border: none;
  border-radius: 50%;
  background-color: #f59e0b;
  background-image: repeating-conic-gradient(#f59e0b 0 15deg, #1f2937 15deg 30deg);
  box-shadow: 0 4px 14px rgba(220, 38, 38, 0.22);
  cursor: pointer;
  transition:
    transform 0.12s,
    box-shadow 0.2s;
}

.estop-btn:hover:not(:disabled) {
  transform: translateY(-1px);
  box-shadow: 0 6px 18px rgba(220, 38, 38, 0.32);
}

.estop-btn:active:not(:disabled) {
  transform: translateY(2px) scale(0.97);
}

.estop-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.estop-core {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 1px;
  border-radius: 50%;
  border: 2px solid #7f1d1d;
  background: radial-gradient(circle at 35% 30%, #ff7b84, #e11d2f 55%, #8c0f1e);
  color: #fff;
  box-shadow:
    inset 0 2px 5px rgba(255, 255, 255, 0.35),
    inset 0 -4px 8px rgba(0, 0, 0, 0.3);
}

.estop-core :deep(.ic) {
  width: 14px;
  height: 14px;
  margin-bottom: -1px;
}

.estop-core b {
  font-size: 13px;
  font-weight: 800;
  line-height: 1.1;
  letter-spacing: 0.06em;
}

.estop-core small {
  font-size: 8px;
  line-height: 1.2;
  opacity: 0.82;
  white-space: nowrap;
}

.ack-line {
  display: flex;
  align-items: center;
  gap: 6px;
  margin: 0;
  padding: 7px 9px;
  border-radius: 8px;
  border: 1px solid #bbf7d0;
  background: #ecfdf5;
  color: #059669;
  font-size: 11px;
  font-weight: 600;
}

.ack-line :deep(.ic) {
  width: 13px;
  height: 13px;
}

.teleop-notes {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 5px;
  counter-reset: note;
}

.teleop-notes li {
  position: relative;
  padding-left: 25px;
  font-size: 10.5px;
  line-height: 1.55;
  color: var(--text-2);
  counter-increment: note;
}

.teleop-notes li::before {
  content: counter(note, decimal-leading-zero);
  position: absolute;
  left: 0;
  top: 1px;
  padding: 0 4px;
  border-radius: 4px;
  border: 1px solid #cfe9f8;
  background: var(--brand-soft);
  color: #0369a1;
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 9px;
  font-weight: 700;
  line-height: 1.5;
}

/* ---------- 右列：控制面板 ---------- */
.ctrl-panel {
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 12px;
  padding: 11px 12px;
  box-shadow: var(--shadow);
  min-width: 0;
}

.authority-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 10px;
}

.authority-state {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}

.state-led {
  width: 9px;
  height: 9px;
  flex: none;
  border-radius: 50%;
  background: #f59e0b;
  box-shadow: 0 0 0 3px rgba(245, 158, 11, 0.14);
}

.state-led.on {
  background: #10b981;
  box-shadow: 0 0 0 3px rgba(16, 185, 129, 0.16);
}

.authority-state b {
  display: block;
  font-size: 13px;
  line-height: 1.25;
}

.authority-state small {
  display: block;
  margin-top: 2px;
  font-size: 10.5px;
  line-height: 1.4;
  color: var(--muted);
}

.takeover-btn {
  flex: none;
  justify-content: center;
  min-width: 88px;
}

.meta-row {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 6px;
  margin-bottom: 9px;
}

.meta-item {
  min-width: 0;
  padding: 7px 8px;
  border-radius: 8px;
  border: 1px solid var(--line);
  background: #f8fafc;
}

.meta-k {
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 8.5px;
  letter-spacing: 0.03em;
  color: var(--muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.meta-v {
  margin-top: 3px;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
  font-size: 11px;
  font-weight: 700;
  line-height: 1.35;
  color: var(--text);
}

.takeover-diag {
  margin: 0;
  font-size: 11px;
}

.diag-tip {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  margin: 0 0 8px;
  line-height: 1.55;
  color: #92400e;
}

.diag-tip :deep(.ic) {
  width: 13px;
  height: 13px;
  flex: none;
  margin-top: 2px;
  color: #d97706;
}

.diag-tip.ok {
  color: #0f766e;
}

.diag-tip.ok :deep(.ic) {
  color: #0d9488;
}

.diag-tip.locked-tip {
  margin-bottom: 8px;
}

.link-btn {
  width: 100%;
  height: 30px;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  border-radius: 8px;
  border: 1px dashed #cbd5e1;
  background: #fff;
  color: var(--text-2);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  transition: 0.18s;
}

.link-btn :deep(.ic) {
  width: 13px;
  height: 13px;
}

.link-btn:hover:not(:disabled) {
  border-color: var(--brand);
  color: #0369a1;
  background: var(--brand-soft);
}

.link-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.teleop-panel {
  display: flex;
  align-items: center;
  justify-content: space-around;
  gap: 12px;
  padding: 12px 6px;
  border-radius: 10px;
  border: 1px dashed var(--line);
}

.teleop-panel.locked {
  opacity: 0.85;
}

.speed-box {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 7px;
}

.speed-label {
  font-size: 11px;
  color: var(--muted);
}

.speed-presets {
  display: flex;
  gap: 5px;
}

.speed-btn {
  width: 34px;
  height: 28px;
  border-radius: 7px;
  border: 1px solid var(--line);
  background: var(--card);
  color: var(--text);
  font-size: 12px;
  cursor: pointer;
}

.speed-btn.on {
  border-color: #2563eb;
  color: #2563eb;
  background: #eff6ff;
}

/* ---------- 动作矩阵 ---------- */
.action-groups {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.action-group-lbl {
  display: flex;
  align-items: center;
  gap: 7px;
  margin: 0 0 5px;
  font-size: 9.5px;
  font-weight: 700;
  letter-spacing: 0.05em;
  color: var(--muted);
}

.action-group-lbl em {
  font-style: normal;
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 8.5px;
  color: #b6c2d2;
}

.action-group-lbl::after {
  content: "";
  flex: 1;
  height: 1px;
  background: var(--line-2);
}

.action-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 6px;
}

.action-grid.cols-2 {
  grid-template-columns: repeat(2, minmax(0, 1fr));
}

.action-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  height: 33px;
  padding: 0 4px;
  border-radius: 8px;
  border: 1px solid var(--line);
  background: #fff;
  color: var(--text-2);
  font-size: 11.5px;
  font-weight: 600;
  white-space: nowrap;
  cursor: pointer;
  transition: 0.16s;
}

.action-btn :deep(.ic) {
  width: 14px;
  height: 14px;
}

.action-btn:hover:not(:disabled) {
  border-color: #7dd3fc;
  color: #0369a1;
  background: #f0f9ff;
}

.action-btn.danger {
  color: #b91c1c;
}

.action-btn.danger:hover:not(:disabled) {
  border-color: #fca5a5;
  background: #fef2f2;
  color: #b91c1c;
}

/* 锁定态时把「站立」标出来：它是解锁入口（实测 10 站立 → 1s 后 walk） */
.action-btn.hint {
  border-color: #f59e0b;
  color: #b45309;
  background: #fffbeb;
  box-shadow: 0 0 0 2px rgba(245, 158, 11, 0.16);
}

.action-btn:disabled {
  opacity: 0.42;
  cursor: not-allowed;
}

/* ---------- 底部指令栏 ---------- */
.cmd-status {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 14px;
  padding-bottom: 7px;
  margin-bottom: 1px;
  border-bottom: 1px dashed var(--line-2);
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", monospace;
  font-size: 9.5px;
  font-weight: 600;
  letter-spacing: 0.04em;
  color: var(--muted);
}

.cmd-status span {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.cmd-status b {
  color: var(--text-2);
  font-weight: 700;
}

.cmd-status b.ok {
  color: #059669;
}

.cmd-status b.warn {
  color: #d97706;
}

.cmd-status b.bad {
  color: #dc2626;
}

/* ---------- 抽屉其它区域 ---------- */
.drawer-title {
  font-size: 15px;
  font-weight: 700;
  display: flex;
  align-items: center;
  gap: 9px;
}

.drawer-section-head {
  margin-top: 16px;
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: #f59e0b;
  display: inline-block;
  margin-right: 4px;
}

.drawer-tabs {
  display: flex;
  gap: 4px;
  padding: 0 16px;
  border-bottom: 1px solid var(--line);
}

.drawer-tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 9px 12px;
  font-size: 12px;
  font-weight: 600;
  color: var(--muted);
  background: none;
  border: none;
  border-bottom: 2px solid transparent;
  cursor: pointer;
}

.drawer-tab.on {
  color: #2563eb;
  border-bottom-color: #2563eb;
}

/* ---------- 响应式 ---------- */
@media (max-width: 860px) {
  .cockpit-layout {
    grid-template-columns: 1fr;
  }

  .cockpit-visual {
    position: static;
  }
}

@media (max-width: 640px) {
  .authority-top {
    flex-wrap: wrap;
  }

  .takeover-btn {
    flex: 1 1 100%;
  }

  .safety-panel {
    padding: 10px 12px;
  }

  .estop-btn {
    width: 64px;
    height: 64px;
  }

  .action-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .action-grid.cols-2 {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .action-btn {
    height: 38px;
  }

  .cmd-status {
    gap: 10px;
    flex-wrap: wrap;
  }

  .teleop-panel {
    gap: 8px;
    padding: 12px 4px;
    flex-wrap: wrap;
    justify-content: center;
  }

  .speed-btn {
    width: 40px;
    height: 32px;
  }
}

@media (max-width: 420px) {
  .panel-sub {
    display: none;
  }

  .meta-row {
    grid-template-columns: 1fr;
  }

  .meta-v {
    -webkit-line-clamp: 1;
  }
}

@media (prefers-reduced-motion: reduce) {
  .estop-alert {
    animation: none;
  }
}
</style>
