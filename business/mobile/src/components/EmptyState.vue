<script setup lang="ts">
import AppIcon from "./AppIcon.vue";

withDefaults(
  defineProps<{
    text?: string;
    icon?: string;
    actionText?: string;
  }>(),
  { text: "暂无数据", icon: "file", actionText: "" }
);

defineEmits<{ (e: "action"): void }>();
</script>

<template>
  <div class="empty-state">
    <div class="art"><AppIcon :name="icon" :size="44" /></div>
    <div>{{ text }}</div>
    <div v-if="actionText" style="margin-top: 12px">
      <button class="btn sm primary" @click="$emit('action')">{{ actionText }}</button>
    </div>
  </div>
</template>
