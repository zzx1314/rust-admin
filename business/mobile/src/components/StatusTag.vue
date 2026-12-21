<script setup lang="ts">
import { computed } from "vue";

const props = defineProps<{ tone?: string; dot?: boolean }>();
const toneClass = computed(() => `tag ${props.tone || "muted"}`);
</script>

<template>
  <span :class="toneClass">
    <i v-if="dot !== false" />
    <slot />
  </span>
</template>
