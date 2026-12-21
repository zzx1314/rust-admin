<script setup lang="ts">
import AppIcon from "./AppIcon.vue";

withDefaults(defineProps<{ title: string; maxHeight?: string }>(), { maxHeight: "86dvh" });

const emit = defineEmits<{ (e: "close"): void }>();
</script>

<template>
  <div class="sheet-mask" @click.self="emit('close')">
    <section class="sheet" :style="{ maxHeight }">
      <div class="sheet-head">
        <div class="sheet-title">{{ title }}</div>
        <button class="nav-icon-btn" aria-label="关闭" @click="emit('close')">
          <AppIcon name="close" :size="20" />
        </button>
      </div>
      <div class="sheet-body">
        <slot />
      </div>
      <div v-if="$slots.footer" class="sheet-foot">
        <slot name="footer" />
      </div>
    </section>
  </div>
</template>
