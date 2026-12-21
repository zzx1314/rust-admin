<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import AppIcon from "@/components/AppIcon.vue";
import EmptyState from "@/components/EmptyState.vue";
import MobileShell from "@/components/MobileShell.vue";
import SheetModal from "@/components/SheetModal.vue";
import StatusTag from "@/components/StatusTag.vue";
import { alertApi, staffApi, workOrderApi } from "@/api/ops";
import type { Alert, Staff } from "@/api/types";
import { showToast } from "@/api/http";
import { confirmAction } from "@/utils/confirm";
import { alertLevelTone, alertStatusTone, dateTime, shortTime } from "@/utils/format";

const PAGE_SIZE = 20;
const alerts = ref<Alert[]>([]);
const total = ref(0);
const page = ref(1);
const loading = ref(true);
const loadingMore = ref(false);
const error = ref("");
const stats = ref<{ total: number; counts: Record<string, number>; pending: number }>({
  total: 0,
  counts: {},
  pending: 0
});
const filter = ref("全部");
const levelFilter = ref("全部");
const statusTabs = ["全部", "未处理", "处理中", "已处理"];
const levelOptions = ["全部", "严重", "警告", "提示"];

let loadSeq = 0;

function countOf(key: string) {
  if (key === "全部") return stats.value.total;
  return stats.value.counts[key] ?? 0;
}

async function load(reset = true) {
  const seq = ++loadSeq;
  if (reset) {
    loading.value = true;
    error.value = "";
  } else {
    loadingMore.value = true;
  }
  try {
    const [paged, statsData] = await Promise.all([
      alertApi.list({
        status: filter.value === "全部" ? undefined : filter.value,
        level: levelFilter.value === "全部" ? undefined : levelFilter.value,
        page: page.value,
        pageSize: PAGE_SIZE
      }),
      alertApi.stats()
    ]);
    if (seq !== loadSeq) return;
    if (reset) {
      alerts.value = paged.items;
    } else {
      const seen = new Set(alerts.value.map(item => item.id));
      alerts.value = [...alerts.value, ...paged.items.filter(item => !seen.has(item.id))];
    }
    total.value = paged.total;
    stats.value = statsData;
    error.value = "";
  } catch {
    if (reset) error.value = "告警列表加载失败，请重试";
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
      loadingMore.value = false;
    }
  }
}

const hasMore = computed(() => alerts.value.length < total.value);

function loadMore() {
  if (!hasMore.value || loadingMore.value) return;
  page.value += 1;
  void load(false);
}

watch([filter, levelFilter], () => {
  page.value = 1;
  void load(true);
});

async function handleAlert(alert: Alert) {
  const ok = await confirmAction(`将告警 ${alert.alertCode} 标记为已处理？`, { title: "处理告警" });
  if (!ok) return;
  try {
    await alertApi.handle(alert.id);
    showToast(`${alert.alertCode} 已标记为处理完成`, "success");
    await load(true);
  } catch {
    /* 已提示 */
  }
}

async function handleAll() {
  if (!stats.value.pending) {
    showToast("当前没有未处理告警", "info");
    return;
  }
  const ok = await confirmAction(`确定将全部 ${stats.value.pending} 条未处理告警标记为已处理吗？`, {
    title: "批量处理",
    danger: true
  });
  if (!ok) return;
  try {
    const count = await alertApi.handleAll();
    showToast(`已处理 ${count} 条告警`, "success");
    await load(true);
  } catch {
    /* 已提示 */
  }
}

/* 详情 */
const detailAlert = ref<Alert | null>(null);

/* 派发工单 */
const staff = ref<Staff[]>([]);
const orderSheet = ref(false);
const orderAlert = ref<Alert | null>(null);
const orderStaffId = ref<number | null>(null);
const orderSaving = ref(false);

async function ensureStaff() {
  if (staff.value.length) return;
  try {
    staff.value = await staffApi.list();
  } catch {
    staff.value = [];
  }
}

async function openOrder(alert: Alert) {
  if (alert.workOrderId) {
    showToast(`该告警已派单：${alert.workOrderCode || `工单 #${alert.workOrderId}`}`, "info");
    return;
  }
  orderAlert.value = alert;
  await ensureStaff();
  orderStaffId.value =
    staff.value.find(item => item.status === "在岗")?.id ?? staff.value[0]?.id ?? null;
  orderSheet.value = true;
}

async function submitOrder() {
  if (!orderAlert.value) return;
  if (!orderStaffId.value) {
    showToast("请选择处理责任人", "warn");
    return;
  }
  const alert = orderAlert.value;
  orderSaving.value = true;
  try {
    await workOrderApi.create({
      title: alert.content,
      orderType: "告警处置",
      priority: alert.level === "严重" ? "紧急" : alert.level === "警告" ? "高" : "中",
      staffId: orderStaffId.value,
      parkId: alert.parkId,
      deviceId: alert.deviceId,
      source: `告警 ${alert.alertCode}`,
      sourceRef: alert.alertCode,
      alertId: alert.id,
      description: alert.content
    });
    showToast("工单已创建并派发", "success");
    orderSheet.value = false;
    await load(true);
  } catch {
    /* 已提示 */
  } finally {
    orderSaving.value = false;
  }
}

function sourceOf(alert: Alert) {
  return [alert.parkName, alert.deviceCode, alert.alertCode].filter(Boolean).join(" · ");
}

onMounted(() => {
  void load(true);
});
</script>

<template>
  <MobileShell title="告警中心" tab="alerts">
    <div class="page-head">
      <h1>告警中心</h1>
      <p>设备异常、任务超时与环境风险的统一处置</p>
    </div>

    <div class="action-row">
      <button class="btn sm" :disabled="!stats.pending" @click="handleAll">
        <AppIcon name="check-circle" :size="15" />全部处理
      </button>
    </div>

    <div v-if="loading && !alerts.length" class="stat-grid cols-4">
      <div v-for="n in 4" :key="n" class="stat-card">
        <div class="skeleton" style="margin: 4px auto; width: 60%; height: 18px" />
        <div class="skeleton" style="margin: 8px auto 2px; width: 70%; height: 10px" />
      </div>
    </div>
    <div v-else class="stat-grid cols-4">
      <button
        v-for="tab in statusTabs"
        :key="tab"
        class="stat-card"
        :class="{ on: filter === tab }"
        @click="filter = tab"
      >
        <div class="val" :class="{ danger: tab === '未处理' }">{{ countOf(tab) }}</div>
        <div class="lbl">{{ tab }}</div>
      </button>
    </div>

    <div class="filter-row" style="justify-content: space-between">
      <span class="sub" style="font-size: 13px">按发生时间倒序</span>
      <select v-model="levelFilter" aria-label="级别筛选" style="width: 108px; height: 36px; font-size: 13px">
        <option v-for="level in levelOptions" :key="level" :value="level">
          {{ level === "全部" ? "级别筛选" : level }}
        </option>
      </select>
    </div>

    <div v-if="error" class="error-box">
      <span>{{ error }}</span>
      <button class="btn sm" @click="load(true)">重试</button>
    </div>

    <template v-if="loading && !alerts.length">
      <div v-for="n in 2" :key="n" class="alert-card">
        <div class="skeleton" style="width: 30%; height: 16px" />
        <div class="skeleton" style="margin-top: 10px; width: 85%; height: 16px" />
        <div class="skeleton" style="margin-top: 10px; width: 60%; height: 12px" />
        <div class="skeleton" style="margin-top: 12px; width: 100%; height: 34px" />
      </div>
    </template>

    <div v-else-if="!alerts.length" class="card">
      <EmptyState text="暂无告警" icon="bell" />
    </div>

    <template v-else>
      <article
        v-for="alert in alerts"
        :key="alert.id"
        class="alert-card"
        :class="`level-${alertLevelTone(alert.level)}`"
      >
        <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
          <StatusTag :tone="alertLevelTone(alert.level)">{{ alert.level }}</StatusTag>
          <span class="small muted">{{ shortTime(alert.occurredAt) }}</span>
        </div>
        <div class="title line-2">{{ alert.content }}</div>
        <div class="source line-1">{{ sourceOf(alert) }}</div>
        <div
          style="display: flex; align-items: center; justify-content: space-between; margin-top: 6px"
        >
          <StatusTag :tone="alertStatusTone(alert.status)">{{ alert.status }}</StatusTag>
          <span v-if="alert.assignee" class="small muted">责任人：{{ alert.assignee }}</span>
        </div>
        <div class="card-actions">
          <button
            v-if="alert.status !== '已处理'"
            class="btn primary"
            @click="handleAlert(alert)"
          >
            处理
          </button>
          <button
            v-else-if="alert.workOrderId"
            class="btn primary"
            @click="openOrder(alert)"
          >
            查看工单
          </button>
          <button
            v-if="alert.status !== '已处理'"
            class="btn"
            @click="openOrder(alert)"
          >
            {{ alert.workOrderId ? "查看工单" : "派发工单" }}
          </button>
          <button class="btn plain" @click="detailAlert = alert">
            详情<AppIcon name="chevron-right" :size="14" />
          </button>
        </div>
      </article>

      <div style="text-align: center; margin-top: 12px">
        <button v-if="hasMore" class="btn sm" :disabled="loadingMore" @click="loadMore">
          {{ loadingMore ? "加载中…" : `加载更多（${alerts.length}/${total}）` }}
        </button>
        <span v-else class="small muted">已显示全部 {{ total }} 条</span>
      </div>
    </template>

    <!-- 告警详情 -->
    <SheetModal v-if="detailAlert" :title="`告警详情 · ${detailAlert.alertCode}`" @close="detailAlert = null">
      <div class="kv">
        <span class="k">级别</span>
        <span class="v"><StatusTag :tone="alertLevelTone(detailAlert.level)">{{ detailAlert.level }}</StatusTag></span>
      </div>
      <div class="kv">
        <span class="k">状态</span>
        <span class="v"><StatusTag :tone="alertStatusTone(detailAlert.status)">{{ detailAlert.status }}</StatusTag></span>
      </div>
      <div class="kv"><span class="k">内容</span><span class="v">{{ detailAlert.content }}</span></div>
      <div class="kv"><span class="k">园区</span><span class="v">{{ detailAlert.parkName || "—" }}</span></div>
      <div class="kv"><span class="k">设备</span><span class="v">{{ detailAlert.deviceCode || "—" }}</span></div>
      <div class="kv"><span class="k">发生时间</span><span class="v small">{{ dateTime(detailAlert.occurredAt) }}</span></div>
      <div class="kv"><span class="k">处理时间</span><span class="v small">{{ dateTime(detailAlert.handledAt) }}</span></div>
      <div class="kv"><span class="k">责任人</span><span class="v">{{ detailAlert.assignee || "—" }}</span></div>
      <div class="kv"><span class="k">派单依据</span><span class="v small">{{ detailAlert.assigneeNote || "—" }}</span></div>
      <div class="kv"><span class="k">关联工单</span><span class="v">{{ detailAlert.workOrderCode || "—" }}</span></div>
      <template #footer>
        <button
          v-if="detailAlert.status !== '已处理'"
          class="btn"
          @click="openOrder(detailAlert)"
        >
          {{ detailAlert.workOrderId ? "查看工单" : "派发工单" }}
        </button>
        <button
          v-if="detailAlert.status !== '已处理'"
          class="btn primary"
          @click="handleAlert(detailAlert); detailAlert = null"
        >
          标记已处理
        </button>
        <button v-else class="btn" @click="detailAlert = null">关闭</button>
      </template>
    </SheetModal>

    <!-- 派发工单 -->
    <SheetModal v-if="orderSheet && orderAlert" title="派发工单" @close="orderSheet = false">
      <div class="kv"><span class="k">告警</span><span class="v">{{ orderAlert.alertCode }}</span></div>
      <div class="kv"><span class="k">标题</span><span class="v">{{ orderAlert.content }}</span></div>
      <div class="field">
        <label>处理责任人</label>
        <select v-model="orderStaffId">
          <option :value="null">请选择责任人</option>
          <option v-for="person in staff" :key="person.id" :value="person.id">
            {{ person.name }}{{ person.role ? ` · ${person.role}` : "" }}{{ person.status === "在岗" ? "" : `（${person.status}）` }}
          </option>
        </select>
      </div>
      <p class="small muted" style="margin-top: 10px">
        优先级按告警级别自动带入：{{ orderAlert.level === "严重" ? "紧急" : orderAlert.level === "警告" ? "高" : "中" }}
      </p>
      <template #footer>
        <button class="btn" @click="orderSheet = false">取消</button>
        <button class="btn primary" :disabled="orderSaving" @click="submitOrder">
          {{ orderSaving ? "派发中…" : "确认派单" }}
        </button>
      </template>
    </SheetModal>
  </MobileShell>
</template>
