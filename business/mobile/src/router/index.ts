import { createRouter, createWebHashHistory, createWebHistory } from "vue-router";
import { currentToken } from "@/api/http";
import { isTauri } from "@/utils/runtime";

const router = createRouter({
  // Tauri 内置协议没有服务端 SPA 回退，移动壳子用 hash；浏览器 / H5 用正常路径
  history: isTauri() ? createWebHashHistory() : createWebHistory(),
  scrollBehavior(_to, _from, savedPosition) {
    return savedPosition ?? { top: 0 };
  },
  routes: [
    {
      path: "/login",
      name: "login",
      component: () => import("@/views/LoginView.vue"),
      meta: { public: true, title: "登录" }
    },
    {
      path: "/",
      redirect: "/dashboard"
    },
    {
      path: "/dashboard",
      name: "dashboard",
      component: () => import("@/views/DashboardView.vue"),
      meta: { title: "总览驾驶舱" }
    },
    {
      path: "/tasks",
      name: "tasks",
      component: () => import("@/views/TasksView.vue"),
      meta: { title: "计划管理" }
    },
    {
      path: "/devices",
      name: "devices",
      component: () => import("@/views/DevicesView.vue"),
      meta: { title: "设备管理" }
    },
    {
      path: "/alerts",
      name: "alerts",
      component: () => import("@/views/AlertsView.vue"),
      meta: { title: "告警中心" }
    },
    {
      path: "/routes",
      name: "routes",
      component: () => import("@/views/RoutesView.vue"),
      meta: { title: "巡检任务规划" }
    },
    {
      path: "/parks",
      name: "parks",
      component: () => import("@/views/ParksView.vue"),
      meta: { title: "园区管理" }
    },
    {
      path: "/:pathMatch(.*)*",
      redirect: "/dashboard"
    }
  ]
});

router.beforeEach(to => {
  const logged = Boolean(currentToken());
  if (!to.meta.public && !logged) {
    return { path: "/login", query: to.fullPath !== "/" ? { redirect: to.fullPath } : undefined };
  }
  if (to.path === "/login" && logged) {
    return { path: "/dashboard" };
  }
  return true;
});

router.afterEach(to => {
  const title = typeof to.meta.title === "string" ? to.meta.title : "";
  document.title = title ? `${title} · RoboDog OPS` : "RoboDog OPS";
});

export default router;
