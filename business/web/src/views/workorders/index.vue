<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import { ElMessage, ElMessageBox } from "element-plus";
import { alertApi, deviceApi, parkApi, staffApi, taskApi, workOrderApi } from "@/api/ops";
import type {
  AlertEvidence,
  Device,
  Park,
  Staff,
  Task,
  WorkOrder,
  WorkOrderAlert,
  WorkOrderDetail,
  WorkOrderStats
} from "@/api/types";
import PageHeader from "@/components/PageHeader.vue";
import AppIcon from "@/components/AppIcon.vue";
import StatusBadge from "@/components/StatusBadge.vue";
import { downloadCsv, initials } from "@/utils/format";

const route = useRoute();
const router = useRouter();

/** 工单生命周期：与后端 `STATUS_FLOW` 一一对应 */
const WO_COLUMNS = [
  { key: "待接单", color: "#0284c7", action: "接单" },
  { key: "处理中", color: "#d97706", action: "已处理" },
  { key: "待验收", color: "#7c3aed", action: "验收通过" },
  { key: "已完成", color: "#10b981", action: "" }
];
const WO_STATUSES = WO_COLUMNS.map(column => column.key);
const WO_TYPES = ["告警处置", "巡检复核", "设备维护", "地图补采", "临时任务"];
const WO_PRIORITIES = ["紧急", "高", "中", "低"];

const orders = ref<WorkOrder[]>([]);
/**
 * 看板每列只拉最近一页：工单表随告警自动派单只增不减，看板不能再全量拉。
 * 列头数字 / 顶部统计一律取 `/workorders/stats`，所以「列里显示 N 条」与
 * 「这一列到底有多少单」不会因为截断而混为一谈。
 */
const boardColumns = ref<Record<string, WorkOrder[]>>({});
const stats = ref<WorkOrderStats>({ total: 0, counts: {}, open: 0 });
/** 列表视图的分页状态（服务端分页） */
const total = ref(0);
const page = ref(1);
const pageSize = ref(20);
const staff = ref<Staff[]>([]);
const parks = ref<Park[]>([]);
const devices = ref<Device[]>([]);
const tasks = ref<Task[]>([]);
const viewMode = ref<"board" | "list">("board");
const statusFilter = ref("全部");
/** 按巡检计划筛选：只显示该计划关联告警派生的工单（null = 全部） */
const planFilter = ref<number | null>(null);
/**
 * 只看我负责的：按当前账号绑定的责任人过滤（`staff.user_id`）。
 * 账号没绑责任人时后端退化成「自己建的」，所以这个开关不会一点就空白。
 */
const mineOnly = ref(false);
const loading = ref(true);
const draggedId = ref<number | null>(null);
/** 请求序号：翻页 / 切筛选时后发的请求先回来会把旧数据盖上去，只认最后一次 */
let loadSeq = 0;

const createVisible = ref(false);
const saving = ref(false);
const form = reactive({
  title: "",
  orderType: "告警处置",
  priority: "中",
  staffId: null as number | null,
  parkId: null as number | null,
  deviceId: null as number | null,
  deadline: "",
  description: "",
  source: "手动创建",
  sourceRef: null as string | null,
  alertId: null as number | null
});

const detailVisible = ref(false);
const detail = ref<WorkOrderDetail | null>(null);
const progressNote = ref("");
/** 证据图 Blob → objectURL（按 alert_evidence.id 缓存；关了详情弹窗就 revoke） */
const evidenceUrls = reactive(new Map<number, string>());
const evidenceLoading = ref(false);
const evidenceDialog = ref(false);
const evidenceViewing = ref<{ alert: WorkOrderAlert; item: AlertEvidence } | null>(null);
let evidenceLoadSeq = 0;

const counts = computed(() => {
  const result: Record<string, number> = { 全部: stats.value.total };
  for (const status of WO_STATUSES) {
    result[status] = stats.value.counts[status] ?? 0;
  }
  return result;
});

const devicesOfForm = computed(() =>
  form.parkId === null
    ? devices.value
    : devices.value.filter(device => device.parkId === form.parkId)
);

/** 看板每列最多显示这么多条（列头数字不受它限制，看不过来就切列表页翻） */
const BOARD_COLUMN_LIMIT = 50;
/** 导出时一页拉多少（后端 `MAX_PAGE_SIZE`） */
const EXPORT_PAGE_SIZE = 200;
/** 导出最多拉多少页：导出是「把筛选结果全拿出来」，但不是无上限地拖垮浏览器 */
const EXPORT_MAX_PAGES = 20;

function ordersOf(status: string) {
  return boardColumns.value[status] ?? [];
}

const prioTone = (priority: string) =>
  ({ 紧急: "p-urgent", 高: "p-high", 中: "p-mid", 低: "p-low" })[priority] ?? "p-low";

/** 时限是否已过期：只对未完成的工单标红 */
function isLate(order: WorkOrder) {
  if (!order.deadline || order.status === "已完成") return false;
  return order.deadline < currentStamp();
}

function currentStamp(): string {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ${pad(now.getHours())}:${pad(now.getMinutes())}`;
}

/** 时限展示：当天只显示 HH:MM，跨天显示 MM-DD HH:MM */
function deadlineLabel(value?: string | null) {
  if (!value) return "—";
  const today = currentStamp().slice(0, 10);
  return value.startsWith(today) ? value.slice(11, 16) : value.slice(5, 16);
}

function logTone(action: string) {
  if (action === "close") return "ok";
  if (action === "submit") return "warn";
  return "";
}

function logIcon(action: string) {
  if (action === "created") return "plus";
  if (action === "close") return "check-circle";
  return "activity";
}

async function load() {
  const seq = ++loadSeq;
  loading.value = true;
  try {
    const filters: Record<string, unknown> = {};
    if (mineOnly.value) filters.mine = true;
    if (planFilter.value !== null) filters.taskId = planFilter.value;
    if (viewMode.value === "board") {
      // 看板：每列各拉一页（先前的列内容直接顶掉，不做事后 merge）
      const [statsData, pages] = await Promise.all([
        workOrderApi.stats(filters),
        Promise.all(
          WO_STATUSES.map(status =>
            workOrderApi.list({ ...filters, status, page: 1, pageSize: BOARD_COLUMN_LIMIT })
          )
        )
      ]);
      if (seq !== loadSeq) return;
      stats.value = statsData;
      const next: Record<string, WorkOrder[]> = {};
      WO_STATUSES.forEach((status, index) => {
        next[status] = pages[index].items;
      });
      boardColumns.value = next;
      total.value = statsData.total;
      return;
    }
    const [statsData, paged] = await Promise.all([
      workOrderApi.stats(filters),
      workOrderApi.list({
        ...filters,
        status: statusFilter.value === "全部" ? undefined : statusFilter.value,
        page: page.value,
        pageSize: pageSize.value
      })
    ]);
    if (seq !== loadSeq) return;
    // 处理完 / 删完最后一页的最后一条后会剩一个空页：退到最后一页重拉，别让人对着空白页
    const lastPage = Math.max(1, Math.ceil(paged.total / pageSize.value));
    if (page.value > lastPage) {
      page.value = lastPage;
      return;
    }
    stats.value = statsData;
    orders.value = paged.items;
    total.value = paged.total;
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

// 翻页 / 改每页条数直接落到服务端：工单表只增不减，前端不再全量拉回来自己 filter。
watch([page, pageSize], () => {
  void load();
});

/**
 * 筛选条件（状态 tab / 只看我负责的 / 看板↔列表）变了：回到第一页并重拉。
 * 页码已在第一页时直接重拉 —— 不能靠 `watch(page)` 兜底，否则一次点击发两轮请求。
 */
function applyFilter() {
  if (page.value !== 1) {
    page.value = 1;
  } else {
    void load();
  }
}

function pickStatus(status: string) {
  if (statusFilter.value === status) return;
  statusFilter.value = status;
  // 看板四列全显示，状态 tab 只决定「切到列表后看哪一列」，不必重新拉看板
  if (viewMode.value === "list") applyFilter();
}

function toggleMine() {
  mineOnly.value = !mineOnly.value;
  applyFilter();
}

function applyPlanFilter() {
  applyFilter();
}

function clearPlanFilter() {
  planFilter.value = null;
  applyFilter();
}

function setViewMode(mode: "board" | "list") {
  if (viewMode.value === mode) return;
  viewMode.value = mode;
  applyFilter();
}

/** 看板列尾的「列表查看全部」：切到列表 + 只看这一列，一次重拉（不要分两次触发） */
function showAllOf(status: string) {
  statusFilter.value = status;
  viewMode.value = "list";
  applyFilter();
}

async function loadOptions() {
  const [staffList, parkList, deviceList, taskList] = await Promise.all([
    staffApi.list(),
    parkApi.list(),
    deviceApi.list(),
    taskApi.list()
  ]);
  staff.value = staffList;
  parks.value = parkList;
  devices.value = deviceList;
  tasks.value = taskList;
}

function defaultDeadline(): string {
  const target = new Date(Date.now() + 2 * 60 * 60 * 1000);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${target.getFullYear()}-${pad(target.getMonth() + 1)}-${pad(target.getDate())}T${pad(target.getHours())}:${pad(target.getMinutes())}`;
}

function openCreate(preset?: Partial<typeof form>) {
  form.title = preset?.title ?? "";
  form.orderType = preset?.orderType ?? "告警处置";
  form.priority = preset?.priority ?? "中";
  form.staffId = preset?.staffId ?? staff.value.find(item => item.status === "在岗")?.id ?? staff.value[0]?.id ?? null;
  form.parkId = preset?.parkId ?? parks.value[0]?.id ?? null;
  form.deviceId = preset?.deviceId ?? null;
  form.deadline = preset?.deadline ?? defaultDeadline();
  form.description = preset?.description ?? "";
  form.source = preset?.source ?? "手动创建";
  form.sourceRef = preset?.sourceRef ?? null;
  form.alertId = preset?.alertId ?? null;
  createVisible.value = true;
}

async function submitCreate() {
  if (!form.title.trim()) {
    ElMessage.error("请填写工单标题");
    return;
  }
  if (!form.staffId) {
    ElMessage.error("请选择处理责任人");
    return;
  }
  saving.value = true;
  try {
    await workOrderApi.create({
      title: form.title.trim(),
      orderType: form.orderType,
      priority: form.priority,
      staffId: form.staffId,
      parkId: form.parkId,
      deviceId: form.deviceId,
      // datetime-local 给的是 `YYYY-MM-DDTHH:mm`，库里统一存空格分隔
      deadline: form.deadline ? form.deadline.replace("T", " ") : null,
      description: form.description || null,
      source: form.source,
      sourceRef: form.sourceRef,
      alertId: form.alertId
    });
    createVisible.value = false;
    // 新建的单在最新一页：「全部」+ 第一页（页码变了就交给 watch 重拉，别发两轮请求）
    statusFilter.value = "全部";
    ElMessage.success("工单已创建并派发");
    if (page.value !== 1) {
      page.value = 1;
    } else {
      await load();
    }
  } finally {
    saving.value = false;
  }
}

async function openDetail(order: WorkOrder) {
  await openDetailById(order.id);
}

/** 按 id 打开详情：分页后链接里的 `?focus=` 可能不在当前这一页（甚至不在看板那页），直接按 id 取 */
async function openDetailById(id: number) {
  if (!Number.isFinite(id) || id <= 0) return;
  clearEvidenceUrls();
  detail.value = await workOrderApi.get(id);
  progressNote.value = "";
  detailVisible.value = true;
  void loadEvidence();
}

function clearEvidenceUrls() {
  evidenceLoadSeq += 1;
  for (const url of evidenceUrls.values()) URL.revokeObjectURL(url);
  evidenceUrls.clear();
  evidenceViewing.value = null;
  evidenceDialog.value = false;
}

/** 拉取当前工单关联告警的全部证据图（逐张取 Blob；单张失败不影响其他图） */
async function loadEvidence() {
  const pending = (detail.value?.alerts ?? [])
    .flatMap(alert => alert.evidence ?? [])
    .filter(item => !evidenceUrls.has(item.id));
  if (!pending.length) return;
  const seq = ++evidenceLoadSeq;
  evidenceLoading.value = true;
  try {
    for (const item of pending) {
      if (seq !== evidenceLoadSeq) return;
      if (evidenceUrls.has(item.id)) continue;
      try {
        const blob = await alertApi.evidenceBlob(item.id);
        if (seq !== evidenceLoadSeq) return;
        evidenceUrls.set(item.id, URL.createObjectURL(blob));
      } catch {
        // 文件可能被保留期清理 / 请求失败：缩略图位置留占位，不打断其他图
      }
    }
  } finally {
    if (seq === evidenceLoadSeq) evidenceLoading.value = false;
  }
}

function onDetailClosed() {
  clearEvidenceUrls();
  evidenceLoading.value = false;
}

function evidenceCaption(alert: WorkOrderAlert, item: AlertEvidence) {
  const label = item.label?.trim();
  return label ? `${label} · ${item.fileName}` : item.fileName;
}

function openEvidence(alert: WorkOrderAlert, item: AlertEvidence) {
  evidenceViewing.value = { alert, item };
  evidenceDialog.value = true;
}

function downloadEvidence() {
  const viewing = evidenceViewing.value;
  if (!viewing) return;
  const url = evidenceUrls.get(viewing.item.id);
  if (!url) return;
  const link = document.createElement("a");
  link.href = url;
  link.download = (viewing.item.fileName || `evidence-${viewing.item.id}.jpg`).replace(
    /[\\/:*?"<>|]/g,
    "_"
  );
  link.style.display = "none";
  document.body.appendChild(link);
  link.click();
  link.remove();
}

onBeforeUnmount(clearEvidenceUrls);

function nextStatus(order: WorkOrder) {
  const index = WO_STATUSES.indexOf(order.status);
  return index >= 0 && index < WO_STATUSES.length - 1 ? WO_STATUSES[index + 1] : null;
}

/** 详情页主按钮：按状态机推进一步（接单 / 已处理 / 验收） */
async function advance() {
  if (!detail.value) return;
  const target = nextStatus(detail.value);
  if (!target) return;
  await changeStatus(detail.value.id, target);
}

async function changeStatus(id: number, status: string) {
  const updated = await workOrderApi.updateStatus(id, { status });
  detail.value = updated;
  void loadEvidence();
  ElMessage.success(`${updated.orderCode} 已流转至「${updated.status}」`);
  await load();
  // 导航栏红点跟着刷新
  window.dispatchEvent(new CustomEvent("robodog:workorders-changed"));
}

async function addNote() {
  if (!detail.value) return;
  if (!progressNote.value.trim()) {
    ElMessage.error("请填写处理记录");
    return;
  }
  detail.value = await workOrderApi.addLog(detail.value.id, progressNote.value.trim());
  void loadEvidence();
  progressNote.value = "";
  ElMessage.success("已记录处理进展");
}

async function removeOrder(order: WorkOrder) {
  await ElMessageBox.confirm(`确定删除工单 ${order.orderCode} 吗？`, "删除工单", {
    type: "warning"
  });
  await workOrderApi.remove(order.id);
  detailVisible.value = false;
  ElMessage.success("工单已删除");
  await load();
}

function onDragStart(order: WorkOrder) {
  draggedId.value = order.id;
}

/** 在已加载的数据里找这张单：列表视图在本页里，看板分在四列里 */
function findLoaded(id: number): WorkOrder | undefined {
  const inList = orders.value.find(item => item.id === id);
  if (inList) return inList;
  for (const status of WO_STATUSES) {
    const hit = ordersOf(status).find(item => item.id === id);
    if (hit) return hit;
  }
  return undefined;
}

async function onDrop(status: string) {
  const id = draggedId.value;
  draggedId.value = null;
  if (!id) return;
  const order = findLoaded(id);
  if (!order || order.status === status) return;
  await workOrderApi.updateStatus(id, { status });
  ElMessage.success(`${order.orderCode} 已移至「${status}」`);
  await load();
  window.dispatchEvent(new CustomEvent("robodog:workorders-changed"));
}

/**
 * 导出：把**当前筛选下的全部工单**导出来，而不是只导当前这一页。
 * 分页后一页只有 20 条，只导本页会让人以为「工单就这么多」
 * （上限 `EXPORT_MAX_PAGES × EXPORT_PAGE_SIZE` 条，超出部分在提示里说清楚）。
 */
async function exportCsv() {
  const filters: Record<string, unknown> = { pageSize: EXPORT_PAGE_SIZE };
  if (mineOnly.value) filters.mine = true;
  if (planFilter.value !== null) filters.taskId = planFilter.value;
  // 看板不认状态 tab（四列全显示），导出也就不拿它当筛选
  if (viewMode.value === "list" && statusFilter.value !== "全部") {
    filters.status = statusFilter.value;
  }
  const rows: Array<Array<unknown>> = [
    ["工单编号", "标题", "类型", "来源", "优先级", "处理人", "园区", "设备", "时限", "状态", "进度"]
  ];
  let exported = 0;
  let matched = 0;
  for (let current = 1; current <= EXPORT_MAX_PAGES; current++) {
    const chunk = await workOrderApi.list({ ...filters, page: current });
    matched = chunk.total;
    for (const order of chunk.items) {
      rows.push([
        order.orderCode,
        order.title,
        order.orderType,
        order.source,
        order.priority,
        order.assignee,
        order.parkName ?? "",
        order.deviceCode ?? "",
        order.deadline ?? "",
        order.status,
        `${order.progress}%`
      ]);
    }
    exported += chunk.items.length;
    if (!chunk.items.length || exported >= chunk.total) break;
  }
  downloadCsv(`工单列表-${currentStamp().slice(0, 10)}.csv`, rows);
  if (exported < matched) {
    ElMessage.warning(`已导出 ${exported} 条（共 ${matched} 条，单次导出上限 ${EXPORT_MAX_PAGES * EXPORT_PAGE_SIZE} 条）`);
  } else {
    ElMessage.success(`工单列表已导出（${exported} 条）`);
  }
}

onMounted(async () => {
  await Promise.all([load(), loadOptions()]);
  // 从排班详情 / 告警中心「转工单」进来时直接打开新建弹窗并预填
  if (route.query.create === "1") {
    const staffId = Number(route.query.staffId);
    const parkId = Number(route.query.parkId);
    const deviceId = Number(route.query.deviceId);
    const alertId = Number(route.query.alertId);
    openCreate({
      title: String(route.query.title ?? ""),
      orderType: String(route.query.orderType ?? "巡检复核"),
      staffId: Number.isFinite(staffId) && staffId > 0 ? staffId : null,
      parkId: Number.isFinite(parkId) && parkId > 0 ? parkId : null,
      deviceId: Number.isFinite(deviceId) && deviceId > 0 ? deviceId : null,
      source: String(route.query.source ?? "手动创建"),
      sourceRef: route.query.sourceRef ? String(route.query.sourceRef) : null,
      description: String(route.query.description ?? ""),
      alertId: Number.isFinite(alertId) && alertId > 0 ? alertId : null,
      priority: String(route.query.priority ?? "中")
    });
    // 预填参数用完就清掉：刷新页面不该再弹一次新建窗口
    void router.replace({ path: "/workorders" });
  }
  // 从告警中心「查看工单」/ 企业微信消息里的链接进来时直接打开这条工单详情
  const focus = Number(route.query.focus);
  if (Number.isFinite(focus) && focus > 0) {
    // 分页后目标单不一定在当前的页 / 列里，直接按 id 打开（企业微信 / 告警中心链接触达）
    await openDetailById(focus);
    void router.replace({ path: "/workorders" });
  }
});
</script>

<template>
  <div>
    <PageHeader title="工单管理" subtitle="把异常与人工任务派发给责任人，跟踪处理全过程">
      <template #actions>
        <button class="btn" @click="exportCsv">
          <AppIcon name="download" />导出
        </button>
        <button class="btn primary" @click="openCreate()">
          <AppIcon name="plus" />新建工单
        </button>
      </template>
    </PageHeader>

    <div class="stat-strip">
      <div
        v-for="tab in [{ key: '全部', color: '#0284c7' }, ...WO_COLUMNS.map(column => ({ key: column.key, color: column.color }))]"
        :key="tab.key"
        class="stat-tab"
        :class="{ on: statusFilter === tab.key }"
        @click="pickStatus(tab.key)"
      >
        <div class="st-label"><i :style="{ background: tab.color }" />{{ tab.key === "全部" ? "全部工单" : tab.key }}</div>
        <div class="st-val">{{ counts[tab.key] ?? 0 }} <small>单</small></div>
      </div>
    </div>

    <div class="wo-filterbar">
      <div
        class="wo-plan-pick"
        :class="{ active: planFilter !== null }"
        title="按巡检计划筛选：只显示该计划期间告警所派生的工单"
      >
        <AppIcon name="task" />
        <span class="wo-plan-cap">巡检计划</span>
        <span class="wo-plan-divider" />
        <select v-model="planFilter" @change="applyPlanFilter()">
          <option :value="null">全部计划</option>
          <option v-for="task in tasks" :key="task.id" :value="task.id">
            {{ task.taskName }}
          </option>
        </select>
        <button
          v-if="planFilter !== null"
          type="button"
          class="wo-plan-clear"
          title="清除计划筛选"
          @click="clearPlanFilter()"
        >
          <AppIcon name="close" :size="11" />
        </button>
      </div>
      <div class="wo-filter-actions">
        <div class="seg">
          <button
            :class="{ on: mineOnly }"
            title="只看派给「我」（当前账号绑定的责任人）的单。账号未绑定责任人时按「自己建的」算"
            @click="toggleMine()"
          >
            只看我负责的
          </button>
        </div>
        <div class="seg">
          <button
            v-for="key in ['全部', ...WO_STATUSES]"
            :key="key"
            :class="{ on: statusFilter === key }"
            @click="pickStatus(key)"
          >
            {{ key }}
          </button>
          <span style="width: 8px" />
          <button :class="{ on: viewMode === 'board' }" @click="setViewMode('board')">
            <AppIcon name="board" />看板
          </button>
          <button :class="{ on: viewMode === 'list' }" @click="setViewMode('list')">
            <AppIcon name="list" />列表
          </button>
        </div>
      </div>
    </div>

    <div v-if="viewMode === 'board'" class="kanban">
      <div
        v-for="column in WO_COLUMNS"
        :key="column.key"
        class="kcol"
        :data-wo-col="column.key"
        @dragover.prevent
        @drop="onDrop(column.key)"
      >
        <div class="kcol-head">
          <b><i :style="{ background: column.color }" />{{ column.key }}</b>
          <span class="kcol-count">{{ counts[column.key] ?? 0 }}</span>
        </div>
        <div
          v-for="order in ordersOf(column.key)"
          :key="order.id"
          class="wo-card"
          draggable="true"
          @dragstart="onDragStart(order)"
          @click="openDetail(order)"
        >
          <div class="wo-top">
            <div style="min-width: 0">
              <div class="wo-id">{{ order.orderCode }} · {{ order.orderType }}</div>
              <div class="wo-title">{{ order.title }}</div>
            </div>
            <span class="prio" :class="prioTone(order.priority)"><i />{{ order.priority }}</span>
          </div>
          <div class="wo-meta">
            <span><AppIcon name="pin" />{{ order.parkName ?? "未指定园区" }}</span>
            <span>
              <AppIcon name="dog" />
              <span class="mono">{{ order.deviceCode ?? "—" }}</span>
              <span>· 来源 {{ order.source }}</span>
            </span>
            <span>
              <AppIcon name="clock" />创建 {{ deadlineLabel(order.createdAt) }} · 时限
              <b class="wo-deadline" :class="{ late: isLate(order) }" style="font-weight: 600">
                {{ deadlineLabel(order.deadline) }}
              </b>
            </span>
          </div>
          <div class="tc-prog">
            <div class="bar" :class="{ ok: order.progress >= 100 }">
              <i :style="{ width: `${order.progress}%` }" />
            </div>
            <span class="num" style="font-size: 11px; color: var(--muted)">{{ order.progress }}%</span>
          </div>
          <div class="wo-assignee">
            <span class="sc-ava" :style="{ background: order.staffColor ?? '#94a3b8' }">
              {{ initials(order.assignee) }}
            </span>
            <span class="wa-name">{{ order.assignee }}</span>
            <span style="font-size: 10px; color: var(--muted)">{{ order.staffTeam ?? "" }}</span>
          </div>
        </div>
        <div
          v-if="!ordersOf(column.key).length"
          style="text-align: center; padding: 24px 0; color: var(--muted); font-size: 11px"
        >
          {{ loading ? "加载中…" : "暂无工单" }}
        </div>
        <!-- 列里只放最近一页（服务端分页），超出的在列尾给出总数与去处 -->
        <div
          v-else-if="(counts[column.key] ?? 0) > ordersOf(column.key).length"
          class="kcol-more"
        >
          仅显示最近 {{ ordersOf(column.key).length }} 条（共 {{ counts[column.key] }} 条）
          <button class="link" @click="showAllOf(column.key)">
            列表查看全部
          </button>
        </div>
      </div>
    </div>

    <div v-else class="card">
      <div class="table-wrap">
        <table class="table">
          <thead>
            <tr>
              <th>工单编号</th>
              <th>标题 / 来源</th>
              <th>优先级</th>
              <th>处理人</th>
              <th>园区 / 设备</th>
              <th>时限</th>
              <th>状态</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="order in orders" :key="order.id">
              <td class="mono">{{ order.orderCode }}</td>
              <td>
                <div class="cell-main">{{ order.title }}</div>
                <div class="cell-sub">{{ order.orderType }} · 来源 {{ order.source }}</div>
              </td>
              <td>
                <span class="prio" :class="prioTone(order.priority)"><i />{{ order.priority }}</span>
              </td>
              <td>
                <div class="row-flex">
                  <span class="sc-ava" :style="{ background: order.staffColor ?? '#94a3b8' }">
                    {{ initials(order.assignee) }}
                  </span>
                  <div>
                    <div class="cell-main">{{ order.assignee }}</div>
                    <div class="cell-sub">{{ order.staffTeam ?? "" }}</div>
                  </div>
                </div>
              </td>
              <td>
                {{ order.parkName ?? "—" }}
                <div class="cell-sub mono">{{ order.deviceCode ?? "—" }}</div>
              </td>
              <td class="mono" :class="{ late: isLate(order) }">
                {{ deadlineLabel(order.deadline) }}
              </td>
              <td><StatusBadge :status="order.status" /></td>
              <td>
                <div class="actions">
                  <button class="btn sm" @click="openDetail(order)">
                    <AppIcon name="eye" />详情
                  </button>
                </div>
              </td>
            </tr>
            <tr v-if="!orders.length">
              <td colspan="8">
                <div class="empty-box">{{ loading ? "加载中…" : "暂无工单" }}</div>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="tfoot">
        <span>共 {{ total }} 条工单{{ loading ? "（加载中）" : "" }}</span>
        <el-pagination
          v-model:current-page="page"
          v-model:page-size="pageSize"
          :total="total"
          :page-sizes="[10, 20, 50, 100]"
          layout="sizes, prev, pager, next, jumper"
          background
          small
        />
      </div>
    </div>

    <!-- 新建工单 -->
    <el-dialog v-model="createVisible" title="新建工单" width="640px">
      <div class="form-grid">
        <div class="field" style="grid-column: 1 / -1">
          <label>工单标题 <em>*</em></label>
          <input v-model="form.title" class="input" placeholder="例如：RD-009 电池温度异常处置" />
        </div>
        <div class="field">
          <label>工单类型</label>
          <select v-model="form.orderType" class="select">
            <option v-for="type in WO_TYPES" :key="type" :value="type">{{ type }}</option>
          </select>
        </div>
        <div class="field">
          <label>优先级</label>
          <select v-model="form.priority" class="select">
            <option v-for="priority in WO_PRIORITIES" :key="priority" :value="priority">
              {{ priority }}
            </option>
          </select>
        </div>
        <div class="field">
          <label>处理责任人 <em>*</em></label>
          <select v-model="form.staffId" class="select">
            <option v-for="item in staff" :key="item.id" :value="item.id">
              {{ item.name }}（{{ item.role ?? "运维" }}）
            </option>
          </select>
        </div>
        <div class="field">
          <label>所属园区</label>
          <select v-model="form.parkId" class="select">
            <option :value="null">未指定</option>
            <option v-for="park in parks" :key="park.id" :value="park.id">
              {{ park.parkName }}
            </option>
          </select>
        </div>
        <div class="field">
          <label>关联设备</label>
          <select v-model="form.deviceId" class="select">
            <option :value="null">未指定</option>
            <option v-for="device in devicesOfForm" :key="device.id" :value="device.id">
              {{ device.deviceId }}
            </option>
          </select>
        </div>
        <div class="field">
          <label>处理时限</label>
          <input v-model="form.deadline" class="input" type="datetime-local" />
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <label>问题描述</label>
          <textarea
            v-model="form.description"
            class="textarea"
            placeholder="描述异常现象、处理要求与验收标准"
          />
        </div>
        <div class="field" style="grid-column: 1 / -1">
          <div class="link-hint">
            工单创建后进入「待接单」，由责任人接单 → 处理 → 已处理（待验收）→ 验收通过后关闭。
            来源为告警的工单会保留原始告警编号。
          </div>
        </div>
      </div>
      <template #footer>
        <button class="btn" @click="createVisible = false">取消</button>
        <button class="btn primary" :disabled="saving" @click="submitCreate">
          <AppIcon name="send" />派发工单
        </button>
      </template>
    </el-dialog>

    <!-- 工单详情 -->
    <el-dialog
      v-model="detailVisible"
      title="工单详情"
      width="720px"
      class="wo-detail-dialog"
      @closed="onDetailClosed"
    >
      <template v-if="detail">
        <div
          style="display: flex; align-items: flex-start; justify-content: space-between; gap: 12px; margin-bottom: 12px"
        >
          <div>
            <div style="font-size: 15px; font-weight: 700; line-height: 1.4">{{ detail.title }}</div>
            <div style="font-size: 11px; color: var(--muted); margin-top: 4px">
              {{ detail.orderCode }} · {{ detail.orderType }} · 来源 {{ detail.source }} · 创建于
              {{ detail.createdAt }}
            </div>
          </div>
          <span class="prio" :class="prioTone(detail.priority)"><i />{{ detail.priority }}</span>
        </div>
        <div class="kv"><span>当前状态</span><b><StatusBadge :status="detail.status" /></b></div>
        <div class="kv">
          <span>处理责任人</span>
          <b>{{ detail.assignee }}{{ detail.staffTeam ? ` · ${detail.staffTeam}` : "" }}</b>
        </div>
        <div class="kv">
          <span>所属园区 / 设备</span>
          <b>{{ detail.parkName ?? "—" }} / <span class="mono">{{ detail.deviceCode ?? "—" }}</span></b>
        </div>
        <div class="kv">
          <span>处理时限</span>
          <b class="mono" :class="{ 'wo-deadline late': isLate(detail) }">
            {{ detail.deadline ?? "—" }}
          </b>
        </div>
        <div class="kv"><span>完成进度</span><b>{{ detail.progress }}%</b></div>
        <div class="bar" :class="{ ok: detail.progress >= 100 }" style="margin: 10px 0 14px">
          <i :style="{ width: `${detail.progress}%` }" />
        </div>
        <div class="rt-hint" style="margin-bottom: 14px">{{ detail.description ?? "暂无问题描述" }}</div>

        <div class="card-head" style="padding: 0 0 10px; border: none">
          <div class="card-title">
            <AppIcon name="activity" />处理轨迹
            <span class="card-sub">共 {{ detail.logs.length }} 条记录</span>
          </div>
        </div>
        <div class="timeline">
          <div v-for="log in detail.logs" :key="log.id" class="tl-item">
            <div class="tl-dot" :class="logTone(log.action)">
              <AppIcon :name="logIcon(log.action)" />
            </div>
            <div class="tl-body">
              <b>{{ log.content }}</b>
              <p>操作人：{{ log.actor }}　<time>{{ log.createdAt }}</time></p>
            </div>
          </div>
        </div>

        <!-- 关联告警：自动派单是「告警建单」，同类告警会持续挂到这张单上；
             板端 result.json 每轮覆盖，历次结论 / 留档证据图要从这里翻 -->
        <div
          v-if="detail.alerts?.length"
          class="card-head"
          style="padding: 16px 0 10px; border: none"
        >
          <div class="card-title">
            <AppIcon name="warn" />关联告警
            <span class="card-sub">共 {{ detail.alerts.length }} 条（含证据图）</span>
          </div>
        </div>
        <div v-if="detail.alerts?.length" class="timeline">
          <div v-for="alert in detail.alerts" :key="alert.id" class="tl-item">
            <div class="tl-dot" :class="alert.level === '严重' ? 'bad' : 'warn'">
              <AppIcon name="warn" />
            </div>
            <div class="tl-body">
              <b>{{ alert.content }}</b>
              <p>
                <span class="mono">{{ alert.alertCode }}</span> · {{ alert.level }} ·
                {{ alert.status }}
                <time>{{ alert.occurredAt }}</time>
              </p>
              <!-- 平台留档的证据图：点开看大图 / 下载；旧告警没有留档就只剩正文路径 -->
              <div v-if="alert.evidence?.length" class="alert-evidence">
                <div
                  v-for="item in alert.evidence"
                  :key="item.id"
                  class="alert-evidence-card"
                  :title="item.sourcePath || evidenceCaption(alert, item)"
                  @click="openEvidence(alert, item)"
                >
                  <img
                    v-if="evidenceUrls.get(item.id)"
                    :src="evidenceUrls.get(item.id)"
                    alt=""
                  />
                  <div v-else class="alert-evidence-pending">
                    {{ evidenceLoading ? "加载中…" : "暂无图片" }}
                  </div>
                  <div class="alert-evidence-name">
                    {{ evidenceCaption(alert, item) }}
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div class="wo-log-form">
          <input
            v-model="progressNote"
            class="input"
            placeholder="补充一条处理进展（例如：已更换充电触点，观察一个充放电周期）"
            @keydown.enter="addNote"
          />
          <button class="btn" @click="addNote"><AppIcon name="edit" />记录</button>
        </div>
      </template>
      <template #footer>
        <button v-if="detail" class="btn" @click="removeOrder(detail)">
          <AppIcon name="trash" />删除
        </button>
        <button class="btn" @click="detailVisible = false">关闭</button>
        <button
          v-if="detail && nextStatus(detail)"
          class="btn primary"
          @click="advance"
        >
          <AppIcon name="check" />{{ WO_COLUMNS.find(column => column.key === detail?.status)?.action }}
        </button>
      </template>
    </el-dialog>

    <el-dialog
      v-model="evidenceDialog"
      :title="evidenceViewing ? evidenceCaption(evidenceViewing.alert, evidenceViewing.item) : '证据图'"
      width="min(960px, 94vw)"
      top="6vh"
      destroy-on-close
      @closed="evidenceViewing = null"
    >
      <template v-if="evidenceViewing">
        <div class="rt-hint" style="margin-bottom: 8px; word-break: break-all">
          <span class="mono">{{ evidenceViewing.alert.alertCode }}</span>
          <template v-if="evidenceViewing.item.sourcePath">
            · 板端路径：{{ evidenceViewing.item.sourcePath }}
          </template>
          <template v-if="evidenceViewing.item.createdAt">
            · 留档 {{ evidenceViewing.item.createdAt }}
          </template>
        </div>
        <img
          v-if="evidenceUrls.get(evidenceViewing.item.id)"
          :src="evidenceUrls.get(evidenceViewing.item.id)"
          alt=""
          style="width: 100%; max-height: 68vh; object-fit: contain; background: #000; border-radius: 8px"
        />
        <div v-else class="empty-box" style="padding: 40px 0">正在取证据图…</div>
      </template>
      <template #footer>
        <button
          v-if="evidenceViewing && evidenceUrls.get(evidenceViewing.item.id)"
          class="btn"
          title="下载原图"
          @click="downloadEvidence"
        >
          <AppIcon name="download" />下载
        </button>
        <button class="btn" @click="evidenceDialog = false">
          <AppIcon name="close" />关闭
        </button>
      </template>
    </el-dialog>
  </div>
</template>

<style scoped>
.wo-detail-dialog :deep(.el-dialog__body) {
  max-height: 72vh;
  overflow-y: auto;
}
/* 关联告警里「严重」级别单独用红色，和「警告」区分开 */
.tl-dot.bad {
  background: #fdecec;
  border-color: #f8c9c9;
  color: #dc2626;
}
/* 关联告警下方的证据图缩略图（平台留档），点开看大图 */
.alert-evidence {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 8px;
}
.alert-evidence-card {
  width: 132px;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  overflow: hidden;
  background: #0f172a;
  cursor: zoom-in;
}
.alert-evidence-card img {
  width: 100%;
  height: 92px;
  object-fit: cover;
  display: block;
}
.alert-evidence-pending {
  height: 92px;
  display: flex;
  align-items: center;
  justify-content: center;
  color: #94a3b8;
  font-size: 11.5px;
}
.alert-evidence-name {
  padding: 3px 6px;
  background: #111827;
  color: #cbd5e1;
  font-size: 10.5px;
  line-height: 1.4;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

/* 工单筛选条：计划筛选做成带图标 / 标签的独立选择器，和右侧分段按钮分开 */
.wo-filterbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 10px 14px;
  margin-bottom: 16px;
  background: #fff;
  border: 1px solid var(--line);
  border-radius: var(--r);
  box-shadow: var(--shadow);
}
.wo-filter-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.wo-plan-pick {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  height: 36px;
  padding: 0 10px 0 12px;
  border: 1px solid var(--line);
  border-radius: 10px;
  background: #f8fafc;
  color: var(--text-2);
  transition: border-color 0.15s, background 0.15s, box-shadow 0.15s;
}
.wo-plan-pick:focus-within {
  border-color: var(--brand);
  box-shadow: 0 0 0 3px rgba(2, 132, 199, 0.11);
}
.wo-plan-pick.active {
  border-color: rgba(2, 132, 199, 0.45);
  background: #f0f8fd;
  color: var(--brand);
}
.wo-plan-pick .ic {
  width: 15px;
  height: 15px;
  flex: none;
}
.wo-plan-cap {
  font-size: 12px;
  font-weight: 600;
  color: var(--muted);
  white-space: nowrap;
}
.wo-plan-pick.active .wo-plan-cap {
  color: var(--brand);
}
.wo-plan-divider {
  width: 1px;
  height: 16px;
  background: var(--line);
  flex: none;
}
.wo-plan-pick select {
  appearance: none;
  -webkit-appearance: none;
  border: 0;
  outline: none;
  background-color: transparent;
  height: 100%;
  max-width: 220px;
  padding: 0 19px 0 0;
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
  cursor: pointer;
  background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 24 24' fill='none' stroke='%2394a3b8' stroke-width='2.2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='m6 9 6 6 6-6'/%3E%3C/svg%3E");
  background-repeat: no-repeat;
  background-position: right 0 center;
}
.wo-plan-clear {
  display: grid;
  place-items: center;
  width: 18px;
  height: 18px;
  padding: 0;
  border: 0;
  border-radius: 50%;
  background: rgba(2, 132, 199, 0.14);
  color: var(--brand);
  cursor: pointer;
  flex: none;
}
.wo-plan-clear:hover {
  background: rgba(2, 132, 199, 0.24);
}
@media (max-width: 640px) {
  .wo-plan-pick {
    width: 100%;
  }
  .wo-plan-pick select {
    flex: 1;
    max-width: none;
  }
}

/* 看板列只放最近一页（服务端分页），超出的在列尾说明去哪看全部 */
.kcol-more {
  text-align: center;
  padding: 10px 4px 2px;
  font-size: 11px;
  color: var(--muted);
  line-height: 1.6;
}
.kcol-more .link {
  display: block;
  margin: 2px auto 0;
  background: none;
  border: none;
  padding: 0;
  font-size: 11px;
  color: var(--brand);
  cursor: pointer;
}
.kcol-more .link:hover {
  text-decoration: underline;
}
</style>
