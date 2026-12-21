<script setup lang="ts">
/**
 * 移动端背包实时视频（WebRTC / WHEP）。
 *
 * 默认走平台中继：`POST /api/backpack/whep/<stream>/whep?device=…&token=…`
 * （与桌面端同一条链路，媒体由浏览器 ⇄ 平台 mediamtx 的 UDP 承载）。
 * 同时必须连着 `/api/backpack/video/ws` 在场心跳：没有它平台不会给板端下发
 * `video_start`，看门狗也会把流停掉。
 *
 * 传入 `whepBase`（板端 mediamtx 地址）时走现场直连，不经过平台也不连在场 WS。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import AppIcon from "./AppIcon.vue";
import { tokenStorage } from "@/api/http";
import { apiBaseUrl, wsOrigin } from "@/utils/runtime";
import { startWhep, type WhepSession } from "@/lib/whep";
import { relayRoom, whepPath } from "@/lib/videoNaming";

const props = withDefaults(
  defineProps<{
    /** 背包通道：前置摄像头固定 `dogcam` */
    stream: string;
    /** 设备编号（多设备部署）：决定房间名与 WHEP 查询参数 */
    device?: string | null;
    /** 左上角标题（不传则不显示） */
    title?: string;
    /** 底部说明（平台中继 / 现场直连） */
    detail?: string;
    /** 直连模式的板端 mediamtx 基址；不传 = 平台中继 */
    whepBase?: string | null;
  }>(),
  { device: "", title: "", detail: "", whepBase: null }
);

const emit = defineEmits<{ (event: "meta", size: { w: number; h: number }): void }>();

type Status = "idle" | "loading" | "playing" | "retrying" | "error";

const videoRef = ref<HTMLVideoElement | null>(null);
const status = ref<Status>("idle");
const errorText = ref("");
const retryAttempt = ref(0);
const waitingSecs = ref(0);
const buffering = ref(false);
const muted = ref(true);
/** 已经出过画：重连期间保留最后一帧，别黑屏闪一下 */
const hasFrame = ref(false);

const direct = computed(() => Boolean(props.whepBase));
const playable = computed(() => Boolean(props.stream));

const whepUrl = computed(() => {
  if (!props.stream) return "";
  if (props.whepBase) {
    return `${props.whepBase.replace(/\/+$/, "")}/${encodeURIComponent(props.stream)}/whep`;
  }
  const token = tokenStorage.get() || "";
  const path = whepPath(props.device, props.stream);
  const separator = path.includes("?") ? "&" : "?";
  return `${apiBaseUrl().replace(/\/+$/, "")}${path}${separator}token=${encodeURIComponent(token)}`;
});

const badge = computed(() => {
  if (!playable.value) return "OFFLINE";
  if (status.value === "playing") return buffering.value ? "缓冲中" : "LIVE";
  if (status.value === "retrying") return `重连中 ${Math.max(1, retryAttempt.value)}`;
  if (status.value === "error") return "连接失败";
  return waitingSecs.value >= 2 ? `起流中 ${waitingSecs.value}s` : "连接中";
});

const badgeTone = computed(() => {
  if (!playable.value) return "off";
  if (status.value === "playing") return buffering.value ? "wait" : "live";
  if (status.value === "error") return "err";
  return "wait";
});

const startHint = computed(() => {
  if (!playable.value) return "";
  if (status.value === "retrying") {
    return `重连中 · 已等 ${waitingSecs.value}s${errorText.value ? ` · ${errorText.value}` : ""}`;
  }
  if (status.value === "loading") {
    return waitingSecs.value >= 2
      ? `板端起流中 · 已等 ${waitingSecs.value}s（约 1~7s）`
      : "正在连接平台中继…";
  }
  return "";
});

const fallbackText = computed(() => {
  if (!playable.value) return "未选择视频通道";
  if (status.value === "error") return errorText.value || "中继拉流失败：确认背包 relay 服务在线";
  return "";
});

let whep: WhepSession | null = null;
let whepSeq = 0;
let presence: WebSocket | null = null;
let presenceWanted = false;
let presenceTimer: ReturnType<typeof setTimeout> | null = null;
let retryTimer: ReturnType<typeof setTimeout> | null = null;
let stallTimer: ReturnType<typeof setInterval> | null = null;
let startedAt = 0;
let lastTime = 0;
let lastProgressAt = 0;

function clearRetryTimer() {
  if (retryTimer) {
    clearTimeout(retryTimer);
    retryTimer = null;
  }
}

function teardownWhep() {
  whepSeq += 1;
  const session = whep;
  whep = null;
  if (session) session.close();
}

function openPresence() {
  if (!props.stream || direct.value) return;
  presenceWanted = true;
  if (presence) return;
  const token = tokenStorage.get() || "";
  const scope = props.device ? `&device=${encodeURIComponent(props.device)}` : "";
  const socket = new WebSocket(
    `${wsOrigin()}/api/backpack/video/ws?media=0&stream=${encodeURIComponent(props.stream)}${scope}&token=${encodeURIComponent(token)}`
  );
  presence = socket;
  socket.onclose = () => {
    if (presence !== socket) return;
    presence = null;
    if (!presenceWanted) return;
    presenceTimer = setTimeout(() => {
      presenceTimer = null;
      if (presenceWanted) openPresence();
    }, 3000);
  };
}

function closePresence() {
  presenceWanted = false;
  if (presenceTimer) {
    clearTimeout(presenceTimer);
    presenceTimer = null;
  }
  const socket = presence;
  presence = null;
  if (socket) socket.close();
}

function destroy() {
  clearRetryTimer();
  teardownWhep();
  closePresence();
  const el = videoRef.value;
  if (el) {
    el.pause();
    el.srcObject = null;
  }
  status.value = "idle";
  errorText.value = "";
  retryAttempt.value = 0;
  waitingSecs.value = 0;
  buffering.value = false;
  hasFrame.value = false;
  lastTime = 0;
  lastProgressAt = 0;
  startedAt = 0;
}

function scheduleRestart(reason: string) {
  if (!playable.value) return;
  if (retryTimer) return;
  clearRetryTimer();
  teardownWhep();
  status.value = "retrying";
  errorText.value = reason;
  retryAttempt.value += 1;
  buffering.value = false;
  const delay = Math.min(250 * 2 ** (retryAttempt.value - 1), 3000);
  retryTimer = setTimeout(() => {
    retryTimer = null;
    attach();
  }, delay);
}

function attach() {
  const el = videoRef.value;
  if (!el || !playable.value) return;
  clearRetryTimer();
  teardownWhep();
  const seq = ++whepSeq;
  startedAt = performance.now();
  lastProgressAt = performance.now();
  waitingSecs.value = 0;
  buffering.value = false;
  status.value = "loading";
  errorText.value = "";
  openPresence();

  const url = whepUrl.value;
  if (!url) return;
  whep = startWhep({
    url,
    video: el,
    onPhase: detail => {
      if (seq !== whepSeq) return;
      if (detail.phase === "live") return; // onPlaying 接管
      if (detail.phase === "connecting") {
        if (status.value !== "retrying") status.value = "loading";
        return;
      }
      if (detail.phase === "waiting") {
        // 板端按需起 ffmpeg（1~7s）是常态，不显示成「重连中 N」
        errorText.value = detail.message;
        retryAttempt.value = 0;
        if (status.value !== "loading") status.value = "loading";
        return;
      }
      if (detail.phase === "retry") {
        retryAttempt.value += 1;
        errorText.value = detail.message;
        status.value = retryAttempt.value >= 5 ? "error" : "retrying";
      }
    }
  });
}

function onPlaying() {
  status.value = "playing";
  hasFrame.value = true;
  buffering.value = false;
  errorText.value = "";
  retryAttempt.value = 0;
  const el = videoRef.value;
  if (el?.videoWidth && el.videoHeight) emit("meta", { w: el.videoWidth, h: el.videoHeight });
  lastTime = el?.currentTime ?? 0;
  lastProgressAt = performance.now();
}

function onWaiting() {
  if (status.value === "playing") buffering.value = true;
}

function onMediaError() {
  if (status.value === "idle" || status.value === "retrying") return;
  scheduleRestart("视频源不可达");
}

function tick() {
  if (document.visibilityState === "hidden") return;
  const el = videoRef.value;
  if (!el || !playable.value) {
    lastProgressAt = performance.now();
    return;
  }
  if (status.value === "loading" || status.value === "retrying") {
    waitingSecs.value = startedAt ? Math.max(0, Math.round((performance.now() - startedAt) / 1000)) : 0;
    return;
  }
  if (status.value !== "playing") {
    lastProgressAt = performance.now();
    return;
  }
  if (el.currentTime !== lastTime) {
    lastTime = el.currentTime;
    lastProgressAt = performance.now();
    if (el.readyState >= 3) buffering.value = false;
    return;
  }
  if (performance.now() - lastProgressAt > 8000) {
    scheduleRestart("画面停住，正在重新拉流");
  }
}

function onVisibility() {
  if (document.visibilityState !== "visible") return;
  lastProgressAt = performance.now();
  startedAt = performance.now();
  if (retryTimer) return;
  if (status.value === "retrying" || status.value === "error") {
    retryAttempt.value = 0;
    attach();
  }
}

function toggleMute() {
  muted.value = !muted.value;
  if (videoRef.value) videoRef.value.muted = muted.value;
}

function toggleFullscreen() {
  const el = videoRef.value?.parentElement;
  if (!el) return;
  if (document.fullscreenElement) void document.exitFullscreen();
  else void el.requestFullscreen?.().catch(() => undefined);
}

watch(
  () => [props.whepBase, props.device, props.stream],
  () => {
    destroy();
    requestAnimationFrame(() => attach());
  }
);

onMounted(() => {
  document.addEventListener("visibilitychange", onVisibility);
  stallTimer = setInterval(tick, 1000);
  attach();
});

onBeforeUnmount(() => {
  document.removeEventListener("visibilitychange", onVisibility);
  if (stallTimer) {
    clearInterval(stallTimer);
    stallTimer = null;
  }
  destroy();
});
</script>

<template>
  <div class="mvideo-stage">
    <video
      ref="videoRef"
      class="mvideo-el"
      :class="{ on: status === 'playing' || hasFrame }"
      :muted="muted"
      playsinline
      autoplay
      @playing="onPlaying"
      @waiting="onWaiting"
      @stalled="onWaiting"
      @error="onMediaError"
    />

    <div v-if="startHint" class="mvideo-starting">
      <i />
      <strong>{{ startHint }}</strong>
    </div>

    <div v-if="fallbackText" class="mvideo-fallback">
      <AppIcon name="video" :size="26" />
      <p>{{ fallbackText }}</p>
      <button v-if="playable && status === 'error'" class="mvideo-retry" @click="attach">
        <AppIcon name="refresh" :size="14" />重连
      </button>
    </div>

    <div class="mvideo-top">
      <span v-if="title" class="mvideo-title">{{ title }}</span>
      <span class="mvideo-badge" :class="badgeTone"><i />{{ badge }}</span>
    </div>

    <div v-if="playable" class="mvideo-bottom">
      <span v-if="detail" class="mvideo-detail">{{ detail }}</span>
      <span class="mvideo-tools">
        <button class="mvideo-btn" :aria-label="muted ? '取消静音' : '静音'" @click="toggleMute">
          <AppIcon name="sound" :size="15" />
        </button>
        <button class="mvideo-btn" aria-label="全屏" @click="toggleFullscreen">
          <AppIcon name="maximize" :size="15" />
        </button>
      </span>
    </div>
  </div>
</template>

<style scoped>
.mvideo-stage {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 9;
  border-radius: 10px;
  overflow: hidden;
  background: radial-gradient(120% 120% at 20% 0%, #16233a 0%, #0b1220 55%, #080e18 100%);
  border: 1px solid #1e293b;
}

.mvideo-el {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
  opacity: 0;
  transition: opacity 0.2s;
}

.mvideo-el.on {
  opacity: 1;
}

.mvideo-starting {
  position: absolute;
  left: 50%;
  top: 50%;
  transform: translate(-50%, -50%);
  display: flex;
  align-items: center;
  gap: 6px;
  max-width: 88%;
  padding: 8px 12px;
  border-radius: 8px;
  background: rgb(11 18 32 / 78%);
  border: 1px solid rgb(148 163 184 / 22%);
  color: #e2e8f0;
  font-size: 11px;
  line-height: 1.4;
  pointer-events: none;
}

.mvideo-starting i {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #38bdf8;
  flex: none;
  animation: mvideo-pulse 1.2s ease-in-out infinite;
}

@keyframes mvideo-pulse {
  0%,
  100% {
    opacity: 0.35;
  }
  50% {
    opacity: 1;
  }
}

.mvideo-fallback {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 14px;
  text-align: center;
  color: #94a3b8;
  background: rgb(11 18 32 / 78%);
}

.mvideo-fallback p {
  margin: 0;
  max-width: 88%;
  font-size: 12px;
  line-height: 1.6;
}

.mvideo-retry {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 32px;
  padding: 0 12px;
  border-radius: 16px;
  border: 1px solid #38bdf8;
  color: #38bdf8;
  font-size: 12px;
}

.mvideo-top {
  position: absolute;
  left: 8px;
  right: 8px;
  top: 8px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  pointer-events: none;
}

.mvideo-title {
  min-width: 0;
  font-size: 11px;
  font-weight: 600;
  color: #e2e8f0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  text-shadow: 0 1px 4px rgb(0 0 0 / 60%);
}

.mvideo-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex: none;
  padding: 3px 7px;
  border-radius: 999px;
  font-size: 10px;
  font-weight: 700;
  background: rgb(15 23 42 / 78%);
  color: #cbd5e1;
  border: 1px solid rgb(148 163 184 / 28%);
}

.mvideo-badge i {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: currentColor;
}

.mvideo-badge.live {
  color: #34d399;
  border-color: rgb(52 211 153 / 45%);
}

.mvideo-badge.wait {
  color: #fbbf24;
  border-color: rgb(251 191 36 / 45%);
}

.mvideo-badge.err {
  color: #f87171;
  border-color: rgb(248 113 113 / 45%);
}

.mvideo-badge.off {
  color: #94a3b8;
}

.mvideo-bottom {
  position: absolute;
  left: 8px;
  right: 8px;
  bottom: 8px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  pointer-events: none;
}

.mvideo-detail {
  min-width: 0;
  font-size: 10px;
  color: #cbd5e1;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  text-shadow: 0 1px 4px rgb(0 0 0 / 60%);
}

.mvideo-tools {
  display: inline-flex;
  gap: 6px;
  flex: none;
  pointer-events: auto;
}

.mvideo-btn {
  width: 32px;
  height: 32px;
  display: grid;
  place-items: center;
  border-radius: 50%;
  background: rgb(15 23 42 / 72%);
  color: #e2e8f0;
  border: 1px solid rgb(148 163 184 / 28%);
}
</style>
