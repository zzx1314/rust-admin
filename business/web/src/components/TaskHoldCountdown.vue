<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import type { Route, Task, TaskEvent } from "@/api/types";
import {
  isLeftPointStageMessage,
  isPointStage,
  isPointStageMessage,
  parseRouteData,
  pointHoldSeconds
} from "@/utils/format";

/**
 * 任务事件流顶部的「航点停留倒计时」。
 *
 * 「狗现在站在这儿干什么、还要站多久」是任务详情里最常被问的一句：事件流只写
 * 「已到达航点」，看不出这一停是 15s 还是 5min（本体在点上做 AI 识别 / 拍照 / 录像）。
 * 这里给一条随秒递减的倒计时：
 *
 * - **何时算「停在点上」**：`task.robotStage` 落在点阶段白名单（与后端
 *   `ai_patrol::is_point_stage` / 客户端同一份，见 `utils/format.ts::isPointStage`）。
 *   行进 / 定位 / 返航阶段不显示。**返程段（回起点）尤其不能显示**：返程目标不在
 *   `routeData.points` 里，客户端把它报成 `patrol.returning`（非点阶段）；一旦落成
 *   `navigation.goal_arrived`，这里就会拿**最后一个航点**的 dwell 显示在「返回起步点」上
 *   （2026-12-14 `TK-1208-34` 现场）。
 * - **停多久**：路线上这一点的 `max(dwell, 录像时长)`（`pointHoldSeconds`）。板端单模型 +
 *   多个 AI 动作时客户端会把停留按动作数拉长（`node_hold_secs`），平台算不出来，所以
 *   这只是**下界**——倒计时走完显示「作业收尾中」，不代表狗已经在走。
 * - **从什么时候开始**：事件流里「这一串点阶段进度事件」**最早那条的 `createdAt`**
 *   （平台只在阶段 / 进度变化时写事件，停留期间通常只有一两条）。详情打开时狗可能已经
 *   站了十几秒，拿「前端第一次看到这个阶段」当起点会多算一整段；事件对不上（老客户端 /
 *   已经滚出接口返回的最新 40 条）时才退回「第一次看到」。
 * - **不拿服务器时间和浏览器时钟直接相减**：`createdAt` / `robotUpdatedAt` 是不带时区的
 *   服务器本地时间，浏览器时区不同（或服务器跑在 UTC 容器里）就会差出几个小时。所以先算
 *   「到达事件 → 最后一帧进度」这段**服务器时间轴上的差**，再加上「本地收到最后一帧之后
 *   过了多久」——两项各自不含时区偏移。
 *
 * 计时器放在这个小组件里：整页（看板 / 列表可能几百行）不该为了一个秒表每秒重渲染。
 */
const props = withDefaults(
  defineProps<{
    task?: Task | null;
    /** 任务绑定的路线（取航点停留时长与名字）；临时路径没有 */
    route?: Route | null;
    /** 任务事件流（按时间倒序，接口默认回最新 40 条） */
    events?: TaskEvent[];
  }>(),
  { task: null, route: null, events: () => [] }
);

/** 扫描事件流到这里就停：新一轮下发 / 任务终态 / 调度留痕都意味着「上一次停留」作废 */
const HOLD_ROUND_BREAK_EVENTS = new Set([
  "dispatch",
  "status",
  "schedule",
  "schedule_wait",
  "schedule_miss"
]);

/** 事件里的 `2026-12-04 10:31:05`（服务器本地时间）→ 毫秒；解析不了给 null */
function eventTimeMs(text?: string | null): number | null {
  if (!text) return null;
  const ms = new Date(text.replace(" ", "T")).getTime();
  return Number.isFinite(ms) ? ms : null;
}

/** 当前这次「停在航点上」的到达时刻（毫秒）；事件流里认不出来给 null */
function holdAnchorFromEvents(): number | null {
  let anchor: number | null = null;
  for (const event of props.events) {
    if (HOLD_ROUND_BREAK_EVENTS.has(event.eventType)) break;
    if (event.eventType !== "progress") continue;
    if (isPointStageMessage(event.description)) {
      const ms = eventTimeMs(event.createdAt);
      // 继续往更早找：这一串里**最早**的那条才是「刚到达」
      if (ms !== null) anchor = ms;
      continue;
    }
    // 停留期间 5s 定时摘要会写「已完成 N/M 个航点」（不是点阶段文案）：
    // 不能当成「已经离开航点」把到达事件截断，否则倒计时会时有时无。
    if (!isLeftPointStageMessage(event.description)) continue;
    // 明确的行进 / 定位 / 返程阶段：上一次停留已结束，再往前的不能算
    break;
  }
  return anchor;
}

function isRunning(task: Task): boolean {
  return task.taskStatus === "执行中" || task.taskStatus === "已暂停";
}

/** 停在哪个航点 / 停多久（不含时间进度） */
const pointHold = computed(() => {
  const task = props.task;
  if (!task || !isRunning(task)) return null;
  if (!isPointStage(task.robotStage)) return null;
  const index = task.lastWaypointIndex;
  if (index === null || index === undefined || index < 0) return null;
  const data = props.route ? parseRouteData(props.route.routeData) : null;
  const point = data?.points[index];
  if (!point) return null;
  const holdSecs = pointHoldSeconds(point);
  if (holdSecs <= 0) return null;
  return {
    key: `${task.taskCode}:${index}`,
    label: `P${index + 1}${point.name ? ` ${point.name}` : ""}`,
    holdSecs,
    paused: task.taskStatus === "已暂停"
  };
});

/** 事件流对不上时的兜底起点：第一次看到这个阶段算起 */
const holdSeenAt = ref<{ key: string; at: number } | null>(null);

/**
 * 这一停的本地起点：本地时钟口径下估计的「刚到达航点」时刻。
 *
 * 不能每次拿到新快照都把已停时长重算一遍：`robotUpdatedAt` 是服务器**写入**时刻
 * （秒级时间戳），而前端是 ~5s 轮询后才看到它 —— 「服务器写入 → 前端轮询到」的
 * 延迟每次都不一样（0~5s，叠加秒级取整）。直接算 `(syncMs - arrivalMs) + (now - receivedAt)`
 * 会让进度条每轮刷新都后退/前跳一下（总秒数大差不差，但条子来回抖）。
 * 这里每个快照只反推一个「到达时刻」的本地估计 `receivedAt - (syncMs - arrivalMs)`，
 * 取**最早**的那个当起点（传输延迟只会把它算晚、不会算早），之后只往前修正、绝不后退，
 * 进度条因此单调走完。
 */
const holdStartLocal = ref<{ key: string; at: number } | null>(null);

/**
 * 服务器时间轴的「最后一帧进度」：`robotUpdatedAt` + 本地收到的时刻。
 *
 * 倒计时不能拿 `createdAt` 直接减 `Date.now()`（两边时区 / 时钟可能不一致），
 * 所以只用服务器时间差（`robotUpdatedAt − 到达事件`）来反推到达的本地时刻。
 */
const lastServer = ref<{ at: string; receivedAt: number } | null>(null);
watch(
  () => props.task?.robotUpdatedAt ?? "",
  at => {
    lastServer.value = at ? { at, receivedAt: Date.now() } : null;
  },
  { immediate: true }
);

/** 由最新快照反推的「到达时刻（本地时钟）」；算不出来给 null */
const serverArrivalLocal = computed(() => {
  const hold = pointHold.value;
  if (!hold) return null;
  const arrivalMs = holdAnchorFromEvents();
  const sync = lastServer.value;
  const syncMs = sync ? eventTimeMs(sync.at) : null;
  if (arrivalMs === null || !sync || syncMs === null) return null;
  return sync.receivedAt - (syncMs - arrivalMs);
});

/** 起点只往前修正（更早的估计 = 更接近真实到达时刻） */
function noteHoldStart(key: string, candidate: number, now: number) {
  const at = Math.min(candidate, now);
  const existing = holdStartLocal.value;
  if (existing && existing.key === key && existing.at <= at) return;
  holdStartLocal.value = { key, at };
}

watch(
  [() => pointHold.value?.key ?? "", serverArrivalLocal],
  ([key, candidate]) => {
    if (!key) {
      holdSeenAt.value = null;
      holdStartLocal.value = null;
      return;
    }
    const now = Date.now();
    if (!holdSeenAt.value || holdSeenAt.value.key !== key) {
      holdSeenAt.value = { key, at: now };
      holdStartLocal.value = null;
    }
    const seenAt = holdSeenAt.value.at;
    noteHoldStart(key, candidate === null ? seenAt : Math.min(seenAt, candidate), now);
  },
  // 重开详情 / 再次展开事件栏时组件是重新挂载的，挂载那一刻已经停在点上：
  // 不 immediate 的话这一轮 key 不再变化，兜底起点永远是 null（倒计时整段不显示）
  { immediate: true }
);

/** 每秒刷新一次「还剩几秒」 */
const holdNow = ref(Date.now());
let holdTimer = 0;
onMounted(() => {
  holdTimer = window.setInterval(() => {
    holdNow.value = Date.now();
  }, 1000);
});
onBeforeUnmount(() => window.clearInterval(holdTimer));

/** 给模板用的倒计时状态：`remaining` / `percent` / `expired` */
const holdView = computed(() => {
  const hold = pointHold.value;
  if (!hold) return null;
  if (hold.paused) {
    // 暂停期间本体不动，倒计时也不许继续走（恢复后接着算）
    return { ...hold, remaining: null as number | null, percent: 0, expired: false };
  }
  const elapsed = elapsedHoldSeconds();
  if (elapsed === null) return null;
  const remaining = Math.max(0, Math.ceil(hold.holdSecs - elapsed));
  return {
    ...hold,
    remaining,
    percent: Math.min(100, (elapsed / hold.holdSecs) * 100),
    expired: remaining <= 0
  };
});

/** 这一停已经过了多久（秒）；算不出来给 null（先不显示，不用错的数字糊弄人） */
function elapsedHoldSeconds(): number | null {
  const hold = pointHold.value;
  if (!hold) return null;
  // 起点是上面定好的「到达时刻」本地估计，之后只靠本地时钟往前走 ——
  // 新快照只会把起点往前修正（补上漏算的那点延迟），不会把进度条往回拉。
  const start = holdStartLocal.value;
  if (start && start.key === hold.key) {
    return Math.max(0, (holdNow.value - start.at) / 1000);
  }
  // 连事件 / 服务器参考点都没有时才用「第一次看到这个阶段」兜底
  if (holdSeenAt.value?.key === hold.key) {
    return Math.max(0, (holdNow.value - holdSeenAt.value.at) / 1000);
  }
  return null;
}
</script>

<template>
  <div v-if="holdView" class="rail-hold" :class="{ paused: holdView.paused, done: holdView.expired }">
    <div class="rail-hold-top">
      <b class="rail-hold-point">{{ holdView.label }}</b>
      <span class="rail-hold-left mono">
        <template v-if="holdView.paused">已暂停</template>
        <template v-else-if="holdView.expired">作业收尾中</template>
        <template v-else>剩余 {{ holdView.remaining }}s</template>
      </span>
    </div>
    <div class="rail-hold-bar">
      <i :style="{ width: `${holdView.percent}%` }" />
    </div>
    <div class="rail-hold-note">
      <template v-if="holdView.paused">暂停中，恢复后接着倒计时</template>
      <template v-else-if="holdView.expired">
        停留已满，狗还要把 AI 识别 / 拍照 / 录像收尾完才离开
      </template>
      <template v-else>
        停留 {{ holdView.holdSecs }}s（到点作业在这一段里做完）
      </template>
    </div>
  </div>
</template>

<style scoped>
/* 钉在事件列表上面（不跟着滚），一眼看到「还剩几秒」。
   配色按状态变：进行中（蓝）/ 已暂停（黄）/ 停留已满、作业收尾中（绿）。 */
.rail-hold {
  flex: none;
  padding: 6px 8px;
  border: 1px solid #bae6fd;
  border-radius: 8px;
  background: linear-gradient(180deg, #f0f9ff, #e0f2fe);
  font-size: 11.5px;
  line-height: 1.5;
}

.rail-hold-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.rail-hold-point {
  min-width: 0;
  overflow: hidden;
  color: #0369a1;
  font-weight: 700;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.rail-hold-left {
  flex: none;
  color: #0284c7;
  font-weight: 700;
  white-space: nowrap;
}

.rail-hold-bar {
  height: 4px;
  margin-top: 4px;
  border-radius: 999px;
  background: #bae6fd;
  overflow: hidden;
}

.rail-hold-bar i {
  display: block;
  height: 100%;
  border-radius: 999px;
  background: #0284c7;
  transition: width 0.9s linear;
}

.rail-hold-note {
  margin-top: 3px;
  color: #475569;
  font-size: 10.5px;
}

.rail-hold.paused {
  border-color: #fcd34d;
  background: linear-gradient(180deg, #fffbeb, #fef3c7);
}

.rail-hold.paused .rail-hold-point,
.rail-hold.paused .rail-hold-left {
  color: #b45309;
}

.rail-hold.paused .rail-hold-bar {
  background: #fde68a;
}

.rail-hold.paused .rail-hold-bar i {
  background: #f59e0b;
}

.rail-hold.done {
  border-color: #bbf7d0;
  background: linear-gradient(180deg, #f0fdf4, #dcfce7);
}

.rail-hold.done .rail-hold-point,
.rail-hold.done .rail-hold-left {
  color: #15803d;
}

.rail-hold.done .rail-hold-bar {
  background: #bbf7d0;
}

.rail-hold.done .rail-hold-bar i {
  background: #16a34a;
}
</style>
