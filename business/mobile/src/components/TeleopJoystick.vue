<script setup lang="ts">
/**
 * 移动端四向摇杆 + 转向（触屏优化版）。
 *
 * - 按住摇杆拖拽：100ms 一帧下发当前三轴（设备侧有 1s 看门狗）；
 * - 松手立即发全 0，不依赖服务端超时；
 * - 转向为两个大尺寸按住按钮，和摇杆同一节奏下发；
 * - 未接管 / 本体不可迈步时整体锁定。
 */
import { computed, onBeforeUnmount, reactive, ref } from "vue";
import AppIcon from "./AppIcon.vue";

const props = defineProps<{
  disabled: boolean;
  /** 速度档 0.1 ~ 1.0 */
  speed: number;
}>();

const emit = defineEmits<{
  control: [axes: { forward: number; strafe: number; turn: number; speed: number }];
}>();

const SURFACE = 156;
const KNOB = 56;
const MAX_OFFSET = (SURFACE - KNOB) / 2;

const padRef = ref<HTMLDivElement | null>(null);
const knob = reactive({ x: 0, y: 0 });
const dragging = ref(false);
let timer: number | null = null;
let turnTimer: number | null = null;
let activeTurn: -1 | 0 | 1 = 0;

const axes = computed(() => ({
  forward: -knob.y,
  strafe: knob.x
}));

const engaged = computed(() => Math.abs(knob.x) > 0.01 || Math.abs(knob.y) > 0.01);

function emitAxes(turn = activeTurn) {
  emit("control", {
    forward: Number(axes.value.forward.toFixed(3)),
    strafe: Number(axes.value.strafe.toFixed(3)),
    turn,
    speed: props.speed
  });
}

function stopTurn() {
  if (turnTimer !== null) {
    window.clearInterval(turnTimer);
    turnTimer = null;
  }
  if (activeTurn !== 0) {
    activeTurn = 0;
    emitAxes(0);
  }
}

function startTurn(direction: -1 | 1, event: PointerEvent) {
  if (props.disabled) return;
  event.preventDefault();
  (event.currentTarget as HTMLElement).setPointerCapture?.(event.pointerId);
  stopTurn();
  activeTurn = direction;
  emitAxes(direction);
  turnTimer = window.setInterval(() => emitAxes(direction), 100);
}

function startDrag(event: PointerEvent) {
  if (props.disabled) return;
  event.preventDefault();
  dragging.value = true;
  (event.currentTarget as HTMLElement).setPointerCapture?.(event.pointerId);
  moveDrag(event);
  timer = window.setInterval(() => {
    if (engaged.value || activeTurn !== 0) emitAxes();
  }, 100);
}

function moveDrag(event: PointerEvent) {
  if (!dragging.value || !padRef.value) return;
  const rect = padRef.value.getBoundingClientRect();
  const centerX = rect.left + rect.width / 2;
  const centerY = rect.top + rect.height / 2;
  let dx = event.clientX - centerX;
  let dy = event.clientY - centerY;
  const len = Math.hypot(dx, dy);
  if (len > MAX_OFFSET) {
    dx = (dx / len) * MAX_OFFSET;
    dy = (dy / len) * MAX_OFFSET;
  }
  knob.x = dx / MAX_OFFSET;
  knob.y = dy / MAX_OFFSET;
  emitAxes();
}

function endDrag() {
  if (!dragging.value) return;
  dragging.value = false;
  knob.x = 0;
  knob.y = 0;
  if (timer !== null) {
    window.clearInterval(timer);
    timer = null;
  }
  activeTurn = 0;
  if (turnTimer !== null) {
    window.clearInterval(turnTimer);
    turnTimer = null;
  }
  // 松手立刻停，不等服务端看门狗
  emit("control", { forward: 0, strafe: 0, turn: 0, speed: props.speed });
}

function stopAll() {
  endDrag();
  stopTurn();
}

onBeforeUnmount(() => {
  if (timer !== null) window.clearInterval(timer);
  if (turnTimer !== null) window.clearInterval(turnTimer);
  if (dragging.value || activeTurn !== 0) {
    emit("control", { forward: 0, strafe: 0, turn: 0, speed: props.speed });
  }
});
</script>

<template>
  <div class="tjoy">
    <div class="tjoy-main">
      <div
        ref="padRef"
        class="tjoy-pad"
        :class="{ disabled, active: dragging }"
        :style="{ width: `${SURFACE}px`, height: `${SURFACE}px` }"
        aria-label="行走摇杆"
        @pointerdown="startDrag"
        @pointermove="moveDrag"
        @pointerup="endDrag"
        @pointercancel="endDrag"
        @lostpointercapture="endDrag"
      >
        <span class="tjoy-ring" />
        <span class="tjoy-cross-h" />
        <span class="tjoy-cross-v" />
        <span class="tjoy-dir up">前</span>
        <span class="tjoy-dir down">后</span>
        <span class="tjoy-dir left">左</span>
        <span class="tjoy-dir right">右</span>
        <span
          class="tjoy-knob"
          :style="{
            width: `${KNOB}px`,
            height: `${KNOB}px`,
            transform: `translate(${knob.x * MAX_OFFSET}px, ${knob.y * MAX_OFFSET}px)`
          }"
        >
          <AppIcon name="dog" :size="24" />
        </span>
      </div>
      <p class="tjoy-hint">{{ disabled ? "接管并满足运动条件后可遥控" : "按住拖动行走 · 松手即停" }}</p>
    </div>

    <div class="tjoy-turns">
      <button
        class="tjoy-turn"
        :disabled="disabled"
        aria-label="按住左转"
        @pointerdown="startTurn(-1, $event)"
        @pointerup="stopTurn"
        @pointercancel="stopTurn"
        @lostpointercapture="stopTurn"
      >
        <AppIcon name="undo" :size="20" />
        <span>左转</span>
      </button>
      <button
        class="tjoy-turn"
        :disabled="disabled"
        aria-label="按住右转"
        @pointerdown="startTurn(1, $event)"
        @pointerup="stopTurn"
        @pointercancel="stopTurn"
        @lostpointercapture="stopTurn"
      >
        <AppIcon name="flag" :size="20" />
        <span>右转</span>
      </button>
    </div>
  </div>
</template>

<style scoped>
.tjoy {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
}

.tjoy-main {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}

.tjoy-pad {
  position: relative;
  border-radius: 50%;
  background: radial-gradient(circle at 50% 42%, #1e293b 0%, #0f172a 72%);
  border: 1px solid #334155;
  display: grid;
  place-items: center;
  touch-action: none;
  user-select: none;
  -webkit-user-select: none;
  cursor: grab;
  box-shadow: inset 0 0 22px rgb(2 132 199 / 12%);
}

.tjoy-pad.active {
  cursor: grabbing;
  border-color: #0ea5e9;
}

.tjoy-pad.disabled {
  opacity: 0.5;
}

.tjoy-ring {
  position: absolute;
  inset: 16px;
  border-radius: 50%;
  border: 1px dashed rgb(148 163 184 / 35%);
}

.tjoy-cross-h,
.tjoy-cross-v {
  position: absolute;
  background: rgb(148 163 184 / 22%);
}

.tjoy-cross-h {
  width: 62%;
  height: 1px;
}

.tjoy-cross-v {
  height: 62%;
  width: 1px;
}

.tjoy-dir {
  position: absolute;
  font-size: 10px;
  color: rgb(148 163 184 / 75%);
  pointer-events: none;
}

.tjoy-dir.up {
  top: 8px;
}

.tjoy-dir.down {
  bottom: 8px;
}

.tjoy-dir.left {
  left: 10px;
  top: 50%;
  transform: translateY(-50%);
}

.tjoy-dir.right {
  right: 10px;
  top: 50%;
  transform: translateY(-50%);
}

.tjoy-knob {
  position: relative;
  border-radius: 50%;
  display: grid;
  place-items: center;
  color: #38bdf8;
  background: linear-gradient(160deg, #1e3a5f, #0c1a2b);
  border: 1.5px solid #2563eb;
  box-shadow: 0 4px 16px rgb(2 132 199 / 40%);
  transition: transform 0.06s linear;
  pointer-events: none;
}

.tjoy-hint {
  margin: 0;
  font-size: 11px;
  color: var(--muted);
}

.tjoy-turns {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
  width: 100%;
  max-width: 280px;
}

.tjoy-turn {
  height: 48px;
  border-radius: 12px;
  border: 1px solid var(--line);
  background: var(--surface);
  color: var(--text);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  font-size: 14px;
  font-weight: 600;
  touch-action: none;
  user-select: none;
  -webkit-user-select: none;
}

.tjoy-turn:active:not(:disabled) {
  border-color: var(--primary);
  background: var(--brand-soft);
  color: var(--primary);
}

.tjoy-turn:disabled {
  opacity: 0.4;
}
</style>
