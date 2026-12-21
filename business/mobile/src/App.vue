<script setup lang="ts">
import { onMounted, ref } from "vue";
import { useRouter } from "vue-router";
import IconSprite from "@/components/IconSprite.vue";
import ToastHost from "@/components/ToastHost.vue";
import ConfirmHost from "@/components/ConfirmHost.vue";
import { onSessionExpired, setToastHandler, showToast } from "@/api/http";
import { useAuthStore } from "@/stores/auth";

const router = useRouter();
const auth = useAuthStore();
const toast = ref<InstanceType<typeof ToastHost> | null>(null);

setToastHandler((message, kind) => {
  toast.value?.push(message, kind);
});

onSessionExpired(() => {
  auth.logout();
  showToast("登录已过期，请重新登录", "warn");
  const current = router.currentRoute.value;
  if (current.path !== "/login") {
    router.replace({ path: "/login", query: { redirect: current.fullPath } });
  }
});

onMounted(() => {
  if (auth.loggedIn) {
    void auth.ensureProfile();
    void auth.renewIfNeeded();
  }
});
</script>

<template>
  <IconSprite />
  <router-view />
  <ConfirmHost />
  <ToastHost ref="toast" />
</template>
