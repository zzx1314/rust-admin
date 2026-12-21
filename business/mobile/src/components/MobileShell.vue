<script setup lang="ts">
import { onMounted, onBeforeUnmount, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import AppIcon from "./AppIcon.vue";
import { useAuthStore } from "@/stores/auth";

const props = withDefaults(
  defineProps<{
    title: string;
    /** 底部 Tab 选中项：dashboard / tasks / devices / alerts；空串 = 无选中态（二级页） */
    tab?: string;
    showTab?: boolean;
    back?: boolean;
  }>(),
  { tab: "", showTab: true, back: false }
);

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const menuOpen = ref(false);

const tabs = [
  { key: "dashboard", label: "总览", icon: "grid", path: "/dashboard" },
  { key: "tasks", label: "任务", icon: "task", path: "/tasks" },
  { key: "devices", label: "设备", icon: "dog", path: "/devices" },
  { key: "alerts", label: "告警", icon: "bell", path: "/alerts" }
];

function goTab(path: string) {
  if (route.path !== path) router.push(path);
}

function handleBack() {
  if (window.history.length > 1) router.back();
  else router.push("/tasks");
}

// Android 物理返回键：Tauri 内由前端兜底（历史可回退就回退）
function onKeydown(event: KeyboardEvent) {
  if (event.key === "Escape") menuOpen.value = false;
}

onMounted(() => window.addEventListener("keydown", onKeydown));
onBeforeUnmount(() => window.removeEventListener("keydown", onKeydown));

watch(
  () => route.fullPath,
  () => {
    menuOpen.value = false;
  }
);

function logout() {
  auth.logout();
  router.replace("/login");
}

defineExpose({ props });
</script>

<template>
  <div class="app-shell">
    <header class="top-nav">
      <div class="top-nav-inner">
        <button v-if="back" class="nav-icon-btn" aria-label="返回" @click="handleBack">
          <AppIcon name="chevron-left" :size="22" />
        </button>
        <button v-else class="nav-icon-btn" aria-label="菜单" @click="menuOpen = true">
          <AppIcon name="menu" :size="22" />
        </button>
        <div class="nav-title">{{ title }}</div>
        <button class="nav-icon-btn" aria-label="告警" @click="router.push('/alerts')">
          <AppIcon name="bell" :size="20" />
        </button>
        <button class="nav-icon-btn" aria-label="账号" @click="menuOpen = true">
          <span
            style="
              width: 26px;
              height: 26px;
              border-radius: 50%;
              background: var(--brand-gradient);
              color: #fff;
              display: inline-flex;
              align-items: center;
              justify-content: center;
              font-size: 12px;
              font-weight: 600;
            "
            >{{ (auth.user?.displayName || auth.user?.username || "U").slice(0, 1).toUpperCase() }}</span
          >
        </button>
      </div>
    </header>

    <main class="page-scroll" :class="{ 'no-tab': !showTab }">
      <slot />
    </main>

    <nav v-if="showTab" class="tabbar">
      <div class="tabbar-inner">
        <button
          v-for="item in tabs"
          :key="item.key"
          class="tab-item"
          :class="{ on: tab === item.key }"
          @click="goTab(item.path)"
        >
          <AppIcon :name="item.icon" :size="22" />
          <span>{{ item.label }}</span>
        </button>
      </div>
    </nav>

    <!-- 侧边菜单 / 账号 -->
    <div v-if="menuOpen" class="sheet-mask" @click.self="menuOpen = false">
      <aside class="sheet" style="max-height: 70dvh">
        <div class="sheet-head">
          <div class="sheet-title">账号与导航</div>
          <button class="nav-icon-btn" aria-label="关闭" @click="menuOpen = false">
            <AppIcon name="close" :size="20" />
          </button>
        </div>
        <div class="sheet-body">
          <div class="kv">
            <span class="k">当前账号</span>
            <span class="v">{{ auth.user?.displayName || auth.user?.username || "—" }}</span>
          </div>
          <div class="kv">
            <span class="k">角色</span>
            <span class="v">{{ auth.user?.isAdmin ? "管理员" : auth.user?.role || "操作员" }}</span>
          </div>
          <div class="kv">
            <span class="k">接口地址</span>
            <span class="v small" style="word-break: break-all">{{ auth.apiBase }}</span>
          </div>
          <button
            v-for="item in tabs"
            :key="item.key"
            class="list-row"
            @click="goTab(item.path)"
          >
            <AppIcon :name="item.icon" :size="18" />
            <span class="grow">{{ item.label }}</span>
            <AppIcon name="chevron-right" :size="16" />
          </button>
          <button class="list-row" @click="router.push('/routes')">
            <AppIcon name="route" :size="18" />
            <span class="grow">巡检任务规划（路线编辑）</span>
            <AppIcon name="chevron-right" :size="16" />
          </button>
          <button class="list-row" @click="router.push('/parks')">
            <AppIcon name="park" :size="18" />
            <span class="grow">园区管理</span>
            <AppIcon name="chevron-right" :size="16" />
          </button>
        </div>
        <div class="sheet-foot">
          <button class="btn danger" @click="logout">
            <AppIcon name="shield" :size="16" />退出登录
          </button>
        </div>
      </aside>
    </div>
  </div>
</template>
