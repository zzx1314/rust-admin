<script setup lang="ts">
import { reactive } from "vue";
import AppIcon from "./AppIcon.vue";
import { showToast } from "@/api/http";

interface ToastItem {
  id: number;
  message: string;
  kind: "error" | "success" | "info" | "warn";
}

const items = reactive<ToastItem[]>([]);
let seq = 0;

function push(message: string, kind: ToastItem["kind"] = "info") {
  const id = ++seq;
  items.push({ id, message, kind });
  window.setTimeout(() => {
    const index = items.findIndex(item => item.id === id);
    if (index >= 0) items.splice(index, 1);
  }, 2200);
}

defineExpose({ push });
</script>

<template>
  <div class="toast-host">
    <div v-for="item in items" :key="item.id" class="toast" :class="item.kind">
      <AppIcon
        :name="item.kind === 'success' ? 'check-circle' : item.kind === 'error' ? 'warn' : 'info'"
        :size="16"
      />
      <span>{{ item.message }}</span>
    </div>
  </div>
</template>
