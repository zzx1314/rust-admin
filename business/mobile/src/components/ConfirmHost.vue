<script setup lang="ts">
import { confirmState, settleConfirm } from "@/utils/confirm";
</script>

<template>
  <div v-if="confirmState.resolve" class="dialog-mask" @click.self="settleConfirm(false)">
    <section class="dialog">
      <div class="sheet-title">{{ confirmState.title }}</div>
      <p class="sub" style="margin: 10px 0 16px; line-height: 1.6">{{ confirmState.message }}</p>
      <div class="sheet-foot" style="border-top: none; padding-top: 0">
        <button class="btn" @click="settleConfirm(false)">取消</button>
        <button
          class="btn primary"
          :class="{ danger: confirmState.danger }"
          @click="settleConfirm(true)"
        >
          {{ confirmState.confirmText }}
        </button>
      </div>
    </section>
  </div>
</template>
