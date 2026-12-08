import { defineStore } from "pinia";
import { ref } from "vue";
import { alertApi } from "@/api/ops";

export const useAppStore = defineStore("app", () => {
  const sidebarCollapsed = ref(false);
  const pendingAlerts = ref(0);

  function toggleSidebar() {
    sidebarCollapsed.value = !sidebarCollapsed.value;
  }

  async function refreshPendingAlerts() {
    try {
      // 15s 一轮的侧边栏轮询：失败只在下次再来，不弹 toast（断网 / 重启 / 唤醒时
      // 每轮都弹会把屏幕刷满）
      const stats = await alertApi.stats({ silent: true });
      pendingAlerts.value = stats.pending;
    } catch {
      pendingAlerts.value = 0;
    }
  }

  return {
    sidebarCollapsed,
    pendingAlerts,
    toggleSidebar,
    refreshPendingAlerts
  };
});
