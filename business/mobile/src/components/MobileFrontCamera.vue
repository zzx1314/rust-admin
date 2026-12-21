<script setup lang="ts">
/**
 * 机器狗前置摄像头（设备详情 / 手动遥控共用，与桌面端同源同路）。
 * 未接入背包时给配置说明，不放一块永远黑屏的播放器。
 */
import { computed } from "vue";
import AppIcon from "./AppIcon.vue";
import MobileVideoPlayer from "./MobileVideoPlayer.vue";
import { FRONT_STREAM, useFrontCamera } from "@/composables/useFrontCamera";

const props = withDefaults(
  defineProps<{
    title?: string;
    /** 设备编号（多设备部署）：决定看的是哪一台背包 */
    device?: string;
  }>(),
  { title: "机器狗前置", device: "" }
);

const { path, whepBase, hint, detail, device: activeDevice } = useFrontCamera(() => props.device);

const emptyText = computed(() => {
  if (hint.value) return hint.value;
  return "本部署未接入数据采集背包，看不到机器狗前置摄像头。请在业务服务配置 ROBODOG_BACKPACK_URL / ROBODOG_BACKPACK_WEBRTC_URL 后重试。";
});
</script>

<template>
  <div class="mfront-cam">
    <MobileVideoPlayer
      v-if="path === 'relay'"
      :title="title"
      :device="activeDevice"
      :stream="FRONT_STREAM"
      :detail="detail"
    />
    <MobileVideoPlayer
      v-else-if="path === 'direct'"
      :title="title"
      :device="activeDevice"
      :stream="FRONT_STREAM"
      :detail="detail"
      :whep-base="whepBase"
    />
    <div v-else class="mfront-cam-empty">
      <AppIcon name="video" :size="26" />
      <p>{{ emptyText }}</p>
    </div>
  </div>
</template>

<style scoped>
.mfront-cam {
  width: 100%;
  min-width: 0;
}

.mfront-cam-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  aspect-ratio: 16 / 9;
  padding: 16px;
  border-radius: 10px;
  border: 1px solid #1e293b;
  background: #0b1220;
  color: #94a3b8;
  text-align: center;
}

.mfront-cam-empty p {
  margin: 0;
  max-width: 86%;
  font-size: 12px;
  line-height: 1.6;
}
</style>
