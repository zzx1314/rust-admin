<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import { useAuthStore } from "@/stores/auth";
import { useAppStore } from "@/stores/app";
import { alertApi, deviceApi, workOrderApi } from "@/api/ops";
import type { Alert } from "@/api/types";
import { ElNotification, type NotificationHandle } from "element-plus";
import AppIcon from "@/components/AppIcon.vue";
import { ensureAiLabelMemory } from "@/composables/useAiLabelMemory";
import { initials, timeOnly } from "@/utils/format";

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const app = useAppStore();

const search = ref("");
const clock = ref("");
const syncTime = ref("");
const bellOpen = ref(false);
const userOpen = ref(false);
const bellAlerts = ref<Alert[]>([]);
/** 未处理告警总数（铃铛标题上的角标）：列表本身只取前几条，总数得看分页的 `total` */
const bellAlertTotal = ref(0);
const deviceTotal = ref(0);
const onlineDevices = ref(0);
/** 在办工单数（侧边栏红点）：待接单 / 处理中 / 待验收 合计 */
const openWorkOrders = ref(0);
let clockTimer = 0;
let pollTimer = 0;
let warmTimer = 0;
let controlTimer = 0;
let mobileNavQuery: MediaQueryList | null = null;
/** 滑动续期检查（令牌快到期时换新，否则每次都空转） */
let renewTimer = 0;
/** AI 自定义标签 / 说明共享记忆的定时刷新（服务端为准，30s 拉一次） */
let labelMemoryTimer = 0;
/** 多久看一次「令牌是不是快到期了」（真正换新只在剩余不足 2h 时发生） */
const RENEW_CHECK_MS = 10 * 60 * 1000;

const currentTitle = computed(() => (route.meta.title as string) || "总览驾驶舱");

/** 悬停展开侧栏。
 *
 * 侧栏默认是 74px 图标轨，指针移进去就展开成完整栏、移出去再收起（有 120ms 收尾延时，
 * 手抖划出去又回来不会闪一下）。展开的是**覆盖层**：`.sidebar-host` 始终只占 74px，
 * 中间的地图 / 表格不会被推来推去；顶栏按钮才是「固定展开」，那时宿主变宽、内容让位
 * （两份宽度都写在 `prototype.css` 的 `.sidebar-host` / `.sidebar` 上）。
 */
const hoverOpen = ref(false);
/** 手机 / 窄屏：侧栏改为抽屉，点顶栏菜单按钮展开，点遮罩 / 选中菜单 / 切换路由收起 */
const mobileNavOpen = ref(false);
const MOBILE_NAV_QUERY = "(max-width: 900px)";
const sidebarOpen = computed(
  () => !app.sidebarCollapsed || hoverOpen.value || mobileNavOpen.value
);
let hoverTimer = 0;
/** 收起的收尾延时：给「手抖划出去又划回来」留一点容忍 */
const HOVER_OUT_MS = 120;

/** 窄屏 / 触屏没有 hover 语义：只认顶栏按钮，否则点一下会把侧栏弹成覆盖层挡在半边屏上 */
function canHoverExpand() {
  return window.innerWidth > 900 && window.matchMedia("(hover: hover)").matches;
}

function onSidebarEnter() {
  window.clearTimeout(hoverTimer);
  if (app.sidebarCollapsed && canHoverExpand()) hoverOpen.value = true;
}

function onSidebarLeave() {
  window.clearTimeout(hoverTimer);
  // 固定展开（按钮切过）时移出不收起：那时用户已经明确要它一直开着
  if (!app.sidebarCollapsed) return;
  hoverTimer = window.setTimeout(() => {
    hoverOpen.value = false;
  }, HOVER_OUT_MS);
}

// 按钮把侧栏切回收起态时，顺手把悬停痕迹清掉，否则看起来「点了没反应」
watch(
  () => app.sidebarCollapsed,
  (collapsed) => {
    if (collapsed) hoverOpen.value = false;
  }
);
const displayName = computed(() => auth.user?.displayName || "管理员");
/** 构建时间（vite `define` 注入）：确认页面是不是最新产物 */
const buildTime = __APP_BUILD__;
const roleName = computed(() =>
  auth.user?.role === "admin" ? "平台运维组 · 管理员" : auth.user?.role || "运维人员"
);

const navGroups = [
  {
    title: "工作台",
    items: [{ path: "/dashboard", label: "总览驾驶舱", icon: "grid" }]
  },
  {
    title: "业务管理",
    items: [
      { path: "/parks", label: "园区管理", icon: "park" },
      { path: "/routes", label: "巡检任务", icon: "route" },
      { path: "/devices", label: "设备管理", icon: "dog" },
      { path: "/tasks", label: "计划管理", icon: "task" },
      { path: "/schedules", label: "排班管理", icon: "shift" },
      { path: "/workorders", label: "工单管理", icon: "ticket" }
    ]
  },
  {
    title: "监控运维",
    items: [
      { path: "/monitor", label: "实时视频", icon: "video" },
      { path: "/alerts", label: "告警中心", icon: "bell" },
      { path: "/settings", label: "系统设置", icon: "settings" }
    ]
  }
];

function tick() {
  const now = new Date();
  const weekdays = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
  const pad = (value: number) => String(value).padStart(2, "0");
  clock.value = `${now.getFullYear()}年${now.getMonth() + 1}月${now.getDate()}日 ${weekdays[now.getDay()]} ${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`;
  syncTime.value = `${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`;
}

function go(path: string) {
  mobileNavOpen.value = false;
  if (route.path !== path) router.push(path);
}

/** 顶栏菜单按钮：窄屏开抽屉，宽屏仍是固定展开 / 收起图标轨 */
function onMenuClick() {
  if (window.matchMedia(MOBILE_NAV_QUERY).matches) {
    mobileNavOpen.value = !mobileNavOpen.value;
    return;
  }
  app.toggleSidebar();
}

function onViewportChange(event: MediaQueryListEvent) {
  if (!event.matches) mobileNavOpen.value = false;
}

function prefetch(path: string) {
  if (route.path === path) return;
  for (const record of router.resolve(path).matched) {
    for (const component of Object.values(record.components ?? {})) {
      if (typeof component !== "function") continue;
      const result = (component as () => unknown)();
      if (result && typeof (result as Promise<unknown>).catch === "function") {
        (result as Promise<unknown>).catch(() => undefined);
      }
    }
  }
}

function warmNavRoutes() {
  for (const group of navGroups) {
    for (const item of group.items) prefetch(item.path);
  }
}

function globalSearch() {
  const keyword = search.value.trim();
  if (!keyword) return;
  router.push({ path: "/devices", query: { q: keyword } });
  search.value = "";
}

async function loadBell() {
  try {
    // 下拉里只展示前几条，总数单独取 `total` —— 告警列表已是服务端分页，
    // 不带 `pageSize` 也会走默认 20 条，但角标必须显示真实的未处理总数。
    const paged = await alertApi.list({ status: "未处理", pageSize: 5 });
    bellAlerts.value = paged.items;
    bellAlertTotal.value = paged.total;
  } catch {
    bellAlerts.value = [];
    bellAlertTotal.value = 0;
  }
}

async function toggleBell() {
  userOpen.value = false;
  bellOpen.value = !bellOpen.value;
  if (bellOpen.value) await loadBell();
}

async function refreshStatus() {
  await app.refreshPendingAlerts();
  try {
    // 后台轮询：失败静默（见 `api/http.ts` 的 `silent`），下一轮 15s 后再来
    const stats = await deviceApi.stats({ silent: true });
    deviceTotal.value = stats.total;
    onlineDevices.value = stats.online;
  } catch {
    /* ignore transient polling errors */
  }
  try {
    const stats = await workOrderApi.stats(undefined, { silent: true });
    openWorkOrders.value = stats.open;
  } catch {
    /* ignore transient polling errors */
  }
}

function logout() {
  auth.logout();
  router.push("/login");
}

/** 切回前台立刻检查一次：后台标签页的定时器会被浏览器节流 */
function renewOnVisible() {
  if (document.visibilityState === "visible") {
    void auth.renew();
    void ensureAiLabelMemory();
  }
}

/** 控制源监控：本体控制权跑出平台时全局弹提示。
 *
 * 现场最难受的一种状态：控制台显示「在线待命、电量正常」，摇杆推不动、任务也下发不了。
 * 有两条互补的判据（都在服务端落 `AL-CTRL-*` 告警，这里轮询设备列表弹常驻提示）：
 * 1. `ctrlOwner`：`1205` / `1523` 广播里的 RoamerX owner 是**别的 client_id**
 *    （官方 App / 另一个平台）。它可能仍报 `ctrl_source=1`，而且任务执行期间也要弹
 *    （那才是真抢占）；
 * 2. `ctrlPreempt`（服务端按 `ctrlSource===3` 算的结论）：物理遥控器 / 本体内部残留任务。
 *    本体跑**我们自己的**任务、以及任务刚结束 / 刚返回起点（宽限 60s，本体还没把
 *    导航能力交回来）时也会报 3，这两种服务端会算成 `false`，不弹；超过宽限仍报 3
 *    才是真抢占——所以这里**按当前状态**判，不按「变化」判。
 *
 * 文案不写死「遥控器」：`3` 是「其他控制源」，本体内部残留任务占着导航能力时
 * 固件同样报 3（现场更常见，伴随 13897 capability busy）。
 */
interface ControlNotice {
  /** 当前展示的提示种类：种类不变就不重建通知（避免每 10s 刷一遍） */
  key: string;
  handle: NotificationHandle;
}

const ctrlNotices = new Map<number, ControlNotice>();
/** 运维手动关掉的提示（key）：条件不变就不重新弹，否则每 10s 又跳回来 */
const ctrlDismissed = new Map<number, string>();
/** 每台设备当前应该展示哪一条提示（null = 不展示） */
function desiredControlNotice(device: {
  deviceId: string;
  status: string;
  ctrlSource: number;
  /** 服务端结论：确实像被外部抢占（任务刚结束的宽限里为 false） */
  ctrlPreempt?: boolean;
  ctrlOwner: number | null;
}): { key: string; title: string; message: string } | null {
  if (device.status === "离线") return null;
  if (device.ctrlOwner && device.ctrlOwner > 0) {
    return {
      key: `owner:${device.ctrlOwner}`,
      title: `控制权被其他客户端接管（RoamerX client_id=${device.ctrlOwner}）`,
      message:
        `设备 ${device.deviceId} 上报 1205/1523 控制权 owner=client_id=${device.ctrlOwner}：` +
        "官方 App / 物理遥控器 / 另一个平台正在控制本体。平台的摇杆（1304）、载图定位（4030）" +
        "与任务下发（5000）会被网关静默丢弃。请退出官方 App 或关闭遥控器电源；确认无人控制后" +
        "可在设备抽屉「强制接管」（客户端会重新发 1204 抢回 owner）。点此查看设备。"
    };
  }
  // 本体在跑我们下发的任务时也会报 ctrl_source=3（导航能力在本体手里），任务刚结束 /
  // 刚返回起点的那几十秒也一样（本体还没释放）——服务端把它们都算成 ctrlPreempt=false
  if (device.status === "执行任务") return null;
  // `ctrlPreempt` 才是「确实像外部抢占」的结论；老服务端不带这个字段时退回看原始读数
  const preempt = device.ctrlPreempt ?? device.ctrlSource === 3;
  if (preempt) {
    return {
      key: "source:3",
      title: "控制权不在平台（ctrl_source=3）",
      message:
        `设备 ${device.deviceId} 上报 ctrl_source=3：可能是物理遥控器 / 第三方 App，` +
        "也可能是本体内残留任务占着导航能力（本体常回 13897 capability busy）。" +
        "摇杆与任务下发已暂停：请关闭遥控器电源；残留任务在官方 App 取消 " +
        "（下一次下发也会按本体内上报的任务号自动清理），清不掉再联系厂商。" +
        "确认遥控器已断电可直接「强制接管」。点此查看设备。"
    };
  }
  return null;
}

async function watchControlSource() {
  try {
    const devices = await deviceApi.list(undefined, { silent: true });
    const seen = new Set<number>();
    for (const device of devices) {
      seen.add(device.id);
      const desired = desiredControlNotice(device);
      const dismissed = ctrlDismissed.get(device.id);
      if (dismissed && dismissed !== desired?.key) ctrlDismissed.delete(device.id);
      if (desired && dismissed === desired.key) continue;
      const current = ctrlNotices.get(device.id);
      if ((desired?.key ?? null) === (current?.key ?? null)) continue;

      current?.handle.close();
      ctrlNotices.delete(device.id);
      if (!desired) continue;

      const handle = ElNotification({
        title: desired.title,
        message: desired.message,
        type: "warning",
        // 常驻：控制权收回时自动关闭，防止一闪而过被忽略
        duration: 0,
        position: "top-right",
        onClick: () => {
          current?.handle.close();
          ctrlNotices.get(device.id)?.handle.close();
          ctrlNotices.delete(device.id);
          // 点一下就关掉，但条件（同一类抢占）还在：记住已被手动关掉，别 10s 后再跳回来
          ctrlDismissed.set(device.id, desired.key);
          router.push({ path: "/devices", query: { q: device.deviceId } });
        }
      });
      ctrlNotices.set(device.id, { key: desired.key, handle });
    }
    // 设备被删 / 列表里消失了：别把提示留在屏幕上
    for (const [id, notice] of ctrlNotices) {
      if (seen.has(id)) continue;
      notice.handle.close();
      ctrlNotices.delete(id);
    }
  } catch {
    /* 轮询失败忽略：一次网络抖动不该弹提示 */
  }
}

function onDocumentClick(event: MouseEvent) {
  const target = event.target as HTMLElement;
  if (!target.closest("#bellPop") && !target.closest("#btnBell")) {
    bellOpen.value = false;
  }
  if (!target.closest(".tb-user") && !target.closest(".user-pop")) {
    userOpen.value = false;
  }
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === "Escape") {
    bellOpen.value = false;
    userOpen.value = false;
    mobileNavOpen.value = false;
  }
}

onMounted(async () => {
  tick();
  clockTimer = window.setInterval(tick, 1000);
  await auth.loadMe();
  // AI 自定义标签 + 标签说明：平台共享字典（跨操作员 / 跨电脑），进控制台就拉一次
  void ensureAiLabelMemory(true);
  labelMemoryTimer = window.setInterval(() => void ensureAiLabelMemory(), 30_000);
  // 令牌快到期就静默换一枚新的：业务平台的 JWT 是绝对过期的（默认 24h），
  // 没有续期的话操作员干着活就会被 401 踢回登录页（每天必掉一次）。
  void auth.renew();
  renewTimer = window.setInterval(() => void auth.renew(), RENEW_CHECK_MS);
  document.addEventListener("visibilitychange", renewOnVisible);
  await refreshStatus();
  pollTimer = window.setInterval(refreshStatus, 15000);
  // 控制权抢占随时会发生：10s 一轮够及时，也不会给后端添压力
  await watchControlSource();
  controlTimer = window.setInterval(watchControlSource, 10000);
  document.addEventListener("click", onDocumentClick);
  document.addEventListener("keydown", onKeydown);
  mobileNavQuery = window.matchMedia(MOBILE_NAV_QUERY);
  mobileNavQuery.addEventListener("change", onViewportChange);
  // 工单页改了状态就刷新侧边栏红点，不用等下一轮轮询
  window.addEventListener("robodog:workorders-changed", refreshStatus);
  warmTimer = window.setTimeout(warmNavRoutes, 600);
});

onBeforeUnmount(() => {
  window.clearInterval(clockTimer);
  window.clearInterval(pollTimer);
  window.clearInterval(controlTimer);
  window.clearInterval(renewTimer);
  window.clearInterval(labelMemoryTimer);
  window.clearTimeout(warmTimer);
  window.clearTimeout(hoverTimer);
  document.removeEventListener("visibilitychange", renewOnVisible);
  for (const notice of ctrlNotices.values()) notice.handle.close();
  ctrlNotices.clear();
  ctrlDismissed.clear();
  document.removeEventListener("click", onDocumentClick);
  document.removeEventListener("keydown", onKeydown);
  mobileNavQuery?.removeEventListener("change", onViewportChange);
  mobileNavQuery = null;
  window.removeEventListener("robodog:workorders-changed", refreshStatus);
});

watch(
  () => route.path,
  () => {
    bellOpen.value = false;
    userOpen.value = false;
    mobileNavOpen.value = false;
  }
);
</script>

<template>
  <div class="app">
    <div
      v-if="mobileNavOpen"
      class="sidebar-backdrop"
      aria-hidden="true"
      @click="mobileNavOpen = false"
    />
    <div class="sidebar-host" :class="{ pinned: !app.sidebarCollapsed }">
      <aside
        class="sidebar"
        :class="{
          open: sidebarOpen,
          pinned: !app.sidebarCollapsed,
          'mobile-open': mobileNavOpen
        }"
        @mouseenter="onSidebarEnter"
        @mouseleave="onSidebarLeave"
      >
        <div class="brand">
          <div class="brand-logo"><AppIcon name="dog" :size="23" /></div>
          <div class="brand-text">
            <b>机器狗巡检业务平台</b>
            <span>ROBODOG OPS</span>
          </div>
        </div>
        <div class="sb-scroll">
          <template v-for="group in navGroups" :key="group.title">
            <div class="nav-group-title">{{ group.title }}</div>
            <div
              v-for="item in group.items"
              :key="item.path"
              class="nav-item"
              :class="{ active: route.path === item.path }"
              @click="go(item.path)"
              @mouseenter="prefetch(item.path)"
              @focus="prefetch(item.path)"
            >
              <AppIcon :name="item.icon" />
              <span class="hide-c">{{ item.label }}</span>
              <span
                v-if="item.path === '/alerts' && app.pendingAlerts > 0"
                class="nav-badge hide-c"
              >
                {{ app.pendingAlerts }}
              </span>
              <span
                v-else-if="item.path === '/workorders' && openWorkOrders > 0"
                class="nav-badge hide-c"
              >
                {{ openWorkOrders }}
              </span>
            </div>
          </template>
        </div>
        <div class="sb-status">
          <div class="st-row"><i class="breath" />系统运行正常</div>
          <p>已接入设备 {{ deviceTotal }} 台 · 在线 {{ onlineDevices }} 台</p>
          <p>数据同步于 <span>{{ syncTime }}</span></p>
        </div>
      </aside>
    </div>

    <div class="main">
      <header class="topbar">
        <button
          class="tb-toggle"
          title="展开 / 收起导航"
          :aria-label="mobileNavOpen ? '收起导航' : '展开导航'"
          :aria-expanded="mobileNavOpen"
          @click="onMenuClick"
        >
          <AppIcon name="menu" />
        </button>
        <div class="crumb">
          <span>智慧巡检平台</span>
          <AppIcon name="chevron-right" :size="13" />
          <b>{{ currentTitle }}</b>
        </div>
        <div class="tb-spacer" />
        <div class="tb-search">
          <AppIcon name="search" />
          <input
            v-model="search"
            class="input"
            placeholder="搜索设备编号 / 园区 / 任务…"
            @keydown.enter="globalSearch"
          />
        </div>
        <div class="tb-time">{{ clock }}</div>
        <button id="btnBell" class="tb-icon" title="告警通知" @click.stop="toggleBell">
          <AppIcon name="bell" />
          <span v-if="app.pendingAlerts > 0" class="red-dot" />
        </button>
        <div class="tb-user" @click.stop="userOpen = !userOpen">
          <div class="avatar">{{ initials(displayName) }}</div>
          <div>
            <div class="u-name">{{ displayName }}</div>
            <div class="u-role">{{ roleName }}</div>
          </div>
          <AppIcon name="chevron-down" :size="13" style="color: #94a3b8" />
        </div>

        <div v-if="bellOpen" id="bellPop" class="popover">
          <div class="popover-head">
            <span>告警通知</span>
            <span class="tag orange">{{ bellAlertTotal }} 条未处理</span>
          </div>
          <template v-if="bellAlerts.length">
            <div
              v-for="alert in bellAlerts.slice(0, 4)"
              :key="alert.id"
              class="alert-item"
              style="padding: 11px 15px; border-bottom: 1px solid var(--line-2)"
            >
              <div class="alert-ico danger"><AppIcon name="bell" /></div>
              <div class="alert-txt">
                <b>{{ alert.content }}</b>
                <span>{{ alert.parkName }} · {{ timeOnly(alert.occurredAt) }}</span>
              </div>
            </div>
          </template>
          <div v-else class="empty-box" style="padding: 26px 16px">暂无未处理告警</div>
          <div class="popover-foot">
            <button class="btn sm ghost" @click="go('/alerts')">
              查看全部告警 <AppIcon name="chevron-right" />
            </button>
          </div>
        </div>

        <div v-if="userOpen" class="user-pop">
          <div class="user-pop-head">
            <b>{{ displayName }}</b>
            <span>{{ auth.user?.username }} · {{ roleName }}</span>
            <!-- 前端构建时间：排查「你看到的是不是旧缓存 / 旧包」时有用 -->
            <span class="muted" style="font-size: 10.5px">前端构建：{{ buildTime }}</span>
          </div>
          <button @click="logout"><AppIcon name="close" />退出登录</button>
        </div>
      </header>

      <div class="content">
        <RouterView v-slot="{ Component, route: currentRoute }">
          <Transition name="page" mode="out-in">
            <component :is="Component" :key="currentRoute.path" />
          </Transition>
        </RouterView>
      </div>
    </div>
  </div>
</template>
