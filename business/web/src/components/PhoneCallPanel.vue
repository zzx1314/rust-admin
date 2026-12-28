<script setup lang="ts">
/**
 * 电话（对讲）面板：浏览器 ⇄ 板端双向语音，音频经设备客户端中继。
 *
 * 链路口径见 `composables/usePhoneCall.ts` 与 `business/docs/phone-intercom.md`。
 * 平台入口**只有这里**（设备管理 → 设备抽屉）；不再挂在任务详情里。
 *
 * 三条约定（改这块先看）：
 * 1. 一定要收尾：关抽屉 / 切设备 / 换页都要 `stop()`，否则板子停在 phone 模式；
 * 2. 一次只允许一路：同一台设备第二个页面会接管，先来的收到「已被接管」；
 * 3. 必须安全上下文（https / localhost / 浏览器白名单）：不支持时按钮置灰 + 可见提示。
 */
import { watch } from "vue";
import AppIcon from "./AppIcon.vue";
import { phoneCallSupport, usePhoneCall } from "@/composables/usePhoneCall";

const props = defineProps<{
  /** 设备主键（`devices.id`） */
  deviceId: number;
  /** 设备离线（设备客户端未连上）时禁用呼叫 */
  offline?: boolean;
}>();

/** 悬停说明（界面说明不写成常驻段落，挂在信息图标气泡里） */
const PHONE_HINT =
  "网页直连不需要填 IP：音频经设备客户端中继（板端 UDP → 客户端 → 平台 → 浏览器），" +
  "公网也能用；占用约 256kbps 上行。一次只允许一路；建议戴耳机（外放会啸叫），" +
  "并避开正在跑视频中继的时候长时间占用。";

const support = phoneCallSupport();
const pageOrigin = typeof location === "undefined" ? "" : location.origin;

const {
  active,
  connecting,
  muted,
  status,
  error,
  stats,
  start,
  stop,
  setMuted
} = usePhoneCall();

async function toggle() {
  if (active.value || connecting.value) {
    await stop("挂断");
    return;
  }
  if (props.offline) return;
  await start({ deviceId: props.deviceId });
}

function onMuteChange(event: Event) {
  setMuted((event.target as HTMLInputElement).checked);
}

/** 换设备 / 离线：先收掉正在进行的通话（板端 FIFO 单通道） */
watch(
  () => props.deviceId,
  () => {
    if (active.value || connecting.value) void stop("切换设备");
  }
);
watch(
  () => props.offline,
  offline => {
    if (offline && (active.value || connecting.value)) void stop("设备离线");
  }
);
// 组件卸载（关抽屉 / 切页）由 `usePhoneCall` 的 onBeforeUnmount 收尾
</script>

<template>
  <div class="phone-panel">
    <div class="phone-row">
      <span class="phone-label">
        电话（对讲）
        <span class="phone-info" :title="PHONE_HINT" aria-label="网页对讲说明">
          <AppIcon name="info" :size="14" />
        </span>
      </span>
      <button
        class="btn sm"
        :disabled="connecting || !support.ok || (offline && !active)"
        :title="support.ok ? '' : support.reason"
        @click="toggle"
      >
        <AppIcon :name="active || connecting ? 'close' : 'sound'" />
        {{ active || connecting ? "挂断" : "网页直连通话" }}
      </button>
      <label v-if="active" class="phone-mute">
        <input type="checkbox" :checked="muted" @change="onMuteChange" />静音
      </label>
      <span class="phone-status" :class="{ on: active, bad: !!error }">{{ status }}</span>
    </div>

    <div v-if="active" class="phone-stats mono">
      收 {{ stats.rx }} / 发 {{ stats.tx }} · 积压 {{ stats.backlog }}ms · 欠载
      {{ stats.underruns }}ms
      <span v-if="stats.drops > 0" class="bad">
        · 丢 {{ stats.drops }} 帧（帧长不是 640B）
      </span>
    </div>

    <div v-if="offline && !active" class="phone-note warn">
      设备离线（设备客户端未连上），无法建立网页对讲。
    </div>

    <div v-if="!support.ok" class="phone-note warn">
      ⚠ {{ support.reason }}。
      <template v-if="support.insecure">
        <br />
        · Chrome / Edge：地址栏打开
        <code>chrome://flags/#unsafely-treat-insecure-origin-as-secure</code>，把
        <code>{{ pageOrigin }}</code> 填进去并设为 Enabled，重启浏览器；
        <br />
        · Firefox：<code>about:config</code> 里把 <code>media.devices.insecure.enabled</code>
        与 <code>media.getusermedia.insecure.enabled</code> 设为 true；
        <br />
        · 长期方案：给控制台配 https（域名 + 证书），一次配好所有操作员都能直接用。
      </template>
    </div>

    <div v-if="error" class="phone-note bad">{{ error }}</div>
  </div>
</template>

<style scoped>
.phone-panel {
  padding: 10px 12px;
  margin-bottom: 14px;
  border-radius: 9px;
  border: 1px solid var(--line);
  background: var(--panel, #f8fafc);
  font-size: 11.5px;
}

.phone-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.phone-label {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-weight: 600;
  color: var(--text);
}

.phone-info {
  display: inline-flex;
  align-items: center;
  color: var(--muted);
  cursor: help;
}

.phone-info:hover {
  color: var(--brand);
}

.phone-mute {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--muted);
}

.phone-status {
  color: var(--muted);
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}

.phone-status.on {
  color: #15803d;
  font-weight: 600;
}

.phone-status.bad {
  color: #b91c1c;
}

.phone-stats {
  margin-top: 4px;
  color: var(--muted);
  font-size: 11px;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}

.phone-stats .bad {
  color: #b91c1c;
}

.phone-note {
  margin-top: 6px;
  line-height: 1.7;
}

.phone-note.warn {
  color: #b45309;
}

.phone-note.bad {
  color: #b91c1c;
}

.phone-note code {
  font-size: 10.5px;
}
</style>
