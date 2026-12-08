import { defineStore } from "pinia";
import { ref } from "vue";
import { alertApi } from "@/api/ops";

export const useAppStore = defineStore("app", () => {
  /** 侧栏默认收成图标轨（74px）：鼠标移上去自动展开，移出自动收起（见 `layout/OpsLayout.vue`）。
   *  点顶栏按钮则是「固定展开」，选择记在 localStorage，刷新后保持。 */
  const SIDEBAR_KEY = "robodog.sidebar-collapsed";
  function readCollapsed() {
    try {
      const raw = localStorage.getItem(SIDEBAR_KEY);
      return raw === null ? true : raw === "1";
    } catch {
      return true;
    }
  }

  const sidebarCollapsed = ref(readCollapsed());
  const pendingAlerts = ref(0);

  function toggleSidebar() {
    sidebarCollapsed.value = !sidebarCollapsed.value;
    try {
      localStorage.setItem(SIDEBAR_KEY, sidebarCollapsed.value ? "1" : "0");
    } catch {
      /* 隐私模式 / 存储被禁：只影响记住选择，不影响展开收起 */
    }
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
