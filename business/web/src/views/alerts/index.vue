<script setup lang="ts">
import { onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { ElMessage, ElMessageBox } from "element-plus";
import { alertApi } from "@/api/ops";
import type { Alert } from "@/api/types";
import PageHeader from "@/components/PageHeader.vue";
import AppIcon from "@/components/AppIcon.vue";
import StatusBadge from "@/components/StatusBadge.vue";
import { useAppStore } from "@/stores/app";
import { dateTime } from "@/utils/format";

const app = useAppStore();
const router = useRouter();
const alerts = ref<Alert[]>([]);
/** 当前筛选条件下的总条数（服务端分页的 `total`，不是本页条数） */
const total = ref(0);
const page = ref(1);
const pageSize = ref(20);
const loading = ref(false);
const stats = ref<{ total: number; counts: Record<string, number>; pending: number }>({
  total: 0,
  counts: {},
  pending: 0
});
const filter = ref("全部");
const levelFilter = ref("全部");
const detailVisible = ref(false);
const detailAlert = ref<Alert | null>(null);

const tabs = ["全部", "未处理", "处理中", "已处理"];

function countOf(key: string) {
  return key === "全部" ? stats.value.total : stats.value.counts[key] ?? 0;
}

/**
 * 请求序号：翻页 / 切筛选时后发的请求先回来会把旧数据盖上去，只认最后一次。
 */
let loadSeq = 0;

async function load() {
  const seq = ++loadSeq;
  loading.value = true;
  try {
    const [paged, statsData] = await Promise.all([
      alertApi.list({
        status: filter.value === "全部" ? undefined : filter.value,
        level: levelFilter.value === "全部" ? undefined : levelFilter.value,
        page: page.value,
        pageSize: pageSize.value
      }),
      alertApi.stats()
    ]);
    if (seq !== loadSeq) return;
    // 处理完 / 删完最后一页的最后一条后会剩一个空页：退到最后一页重拉，别让人对着空白页
    const lastPage = Math.max(1, Math.ceil(paged.total / pageSize.value));
    if (page.value > lastPage) {
      page.value = lastPage;
      return;
    }
    alerts.value = paged.items;
    total.value = paged.total;
    stats.value = statsData;
    app.pendingAlerts = statsData.pending;
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

// 翻页（页码 / 每页条数）和筛选条件都直接落到服务端：告警表只增不减，
// 前端不再全量拉回来自己 filter。
watch([page, pageSize], () => {
  void load();
});
watch([filter, levelFilter], () => {
  if (page.value !== 1) {
    page.value = 1;
  } else {
    void load();
  }
});

async function handleAlert(alert: Alert) {
  await alertApi.handle(alert.id);
  ElMessage.success(`${alert.alertCode} 已标记为处理完成`);
  await load();
}

async function handleAll() {
  if (!stats.value.pending) {
    ElMessage.info("当前没有未处理告警");
    return;
  }
  await ElMessageBox.confirm("确定将全部告警标记为已处理吗？", "批量处理", {
    type: "warning"
  });
  const count = await alertApi.handleAll();
  ElMessage.success(`已处理 ${count} 条告警`);
  await load();
}

/** 已自动派单的告警：不再重复建单（后端同样会拦），直接去工单看板 */
function openWorkOrder(alert: Alert) {
  detailVisible.value = false;
  router.push({ path: "/workorders", query: { focus: String(alert.workOrderId ?? "") } });
}

/** 告警 → 工单：内容、来源、园区、设备全带上，派单时只需选责任人 */
function convertToOrder(alert: Alert) {
  if (alert.workOrderId) {
    openWorkOrder(alert);
    return;
  }
  detailVisible.value = false;
  router.push({
    path: "/workorders",
    query: {
      create: "1",
      title: alert.content,
      orderType: "告警处置",
      priority: alert.level === "严重" ? "紧急" : alert.level === "警告" ? "高" : "中",
      parkId: alert.parkId ? String(alert.parkId) : "",
      deviceId: alert.deviceId ? String(alert.deviceId) : "",
      source: `告警 ${alert.alertCode}`,
      sourceRef: alert.alertCode,
      alertId: String(alert.id),
      description: alert.content
    }
  });
}

function openDetail(alert: Alert) {
  detailAlert.value = alert;
  detailVisible.value = true;
}

const levelTag = (level: string) => {
  if (level === "严重") return "orange";
  if (level === "警告") return "orange";
  return "";
};

onMounted(load);
</script>

<template>
  <div>
    <PageHeader title="告警中心" subtitle="设备异常、任务超时与环境风险的统一处置">
      <template #actions>
        <button class="btn" @click="handleAll">
          <AppIcon name="check-circle" />全部标记已处理
        </button>
      </template>
    </PageHeader>

    <div class="stat-strip">
      <div
        class="stat-tab"
        :class="{ on: filter === '全部' }"
        @click="filter = '全部'"
      >
        <div class="st-label"><i style="background: #0284c7" />告警总数</div>
        <div class="st-val">{{ countOf("全部") }} <small>条</small></div>
      </div>
      <div
        class="stat-tab"
        :class="{ on: filter === '未处理' }"
        @click="filter = '未处理'"
      >
        <div class="st-label"><i style="background: #ef4444" />未处理</div>
        <div class="st-val">{{ countOf("未处理") }} <small>条</small></div>
      </div>
      <div
        class="stat-tab"
        :class="{ on: filter === '处理中' }"
        @click="filter = '处理中'"
      >
        <div class="st-label"><i style="background: #f59e0b" />处理中</div>
        <div class="st-val">{{ countOf("处理中") }} <small>条</small></div>
      </div>
      <div
        class="stat-tab"
        :class="{ on: filter === '已处理' }"
        @click="filter = '已处理'"
      >
        <div class="st-label"><i style="background: #10b981" />已处理</div>
        <div class="st-val">{{ countOf("已处理") }} <small>条</small></div>
      </div>
    </div>

    <div class="card">
      <div class="card-head">
        <div class="card-title">
          <AppIcon name="bell" />告警记录
          <span class="card-sub">按发生时间倒序</span>
        </div>
        <div class="actions">
          <select v-model="levelFilter" class="select" style="width: 130px">
            <option>全部</option>
            <option>严重</option>
            <option>警告</option>
            <option>提示</option>
          </select>
          <div class="seg">
            <button
              v-for="tab in tabs"
              :key="tab"
              :class="{ on: filter === tab }"
              @click="filter = tab"
            >
              {{ tab }}
            </button>
          </div>
        </div>
      </div>
      <div class="table-wrap">
        <table class="table">
          <thead>
            <tr>
              <th>级别</th>
              <th>告警内容</th>
              <th>关联设备</th>
              <th>所属园区</th>
              <th>责任人 / 工单</th>
              <th>发生时间</th>
              <th>状态</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="alert in alerts" :key="alert.id">
              <td><span class="tag" :class="levelTag(alert.level)">{{ alert.level }}</span></td>
              <td>
                <div class="cell-main">{{ alert.content }}</div>
                <div class="cell-sub mono">{{ alert.alertCode }}</div>
              </td>
              <td class="mono">{{ alert.deviceCode ?? "—" }}</td>
              <td>{{ alert.parkName ?? "—" }}</td>
              <td>
                <div class="cell-main">{{ alert.assignee ?? "—" }}</div>
                <div v-if="alert.workOrderCode" class="cell-sub mono">
                  {{ alert.workOrderCode }}
                </div>
                <div v-else-if="alert.assigneeNote" class="cell-sub">
                  {{ alert.assigneeNote }}
                </div>
              </td>
              <td class="mono muted">{{ dateTime(alert.occurredAt) }}</td>
              <td><StatusBadge :status="alert.status" /></td>
              <td>
                <div class="actions">
                  <button
                    v-if="alert.status !== '已处理'"
                    class="btn sm"
                    @click="handleAlert(alert)"
                  >
                    <AppIcon name="check" />标记处理
                  </button>
                  <button
                    v-if="alert.workOrderId"
                    class="btn sm"
                    title="已按当班排班自动派单，打开工单查看处置进度"
                    @click="openWorkOrder(alert)"
                  >
                    <AppIcon name="ticket" />查看工单
                  </button>
                  <button
                    v-else
                    class="btn sm"
                    title="派发工单给责任人现场处理"
                    @click="convertToOrder(alert)"
                  >
                    <AppIcon name="ticket" />转工单
                  </button>
                  <button class="btn sm ghost icon" @click="openDetail(alert)">
                    <AppIcon name="eye" />
                  </button>
                </div>
              </td>
            </tr>
            <tr v-if="!alerts.length">
              <td colspan="8"><div class="empty-box">暂无告警记录</div></td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="tfoot">
        <span>共 {{ total }} 条记录{{ loading ? "（加载中）" : "" }}</span>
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

    <el-dialog v-model="detailVisible" title="告警详情" width="560px">
      <template v-if="detailAlert">
        <div class="kv">
          <span>告警级别</span><b><StatusBadge :status="detailAlert.level" /></b>
        </div>
        <div class="kv"><span>告警编号</span><b class="mono">{{ detailAlert.alertCode }}</b></div>
        <div class="kv"><span>告警内容</span><b>{{ detailAlert.content }}</b></div>
        <div class="kv"><span>关联设备</span><b class="mono">{{ detailAlert.deviceCode ?? "—" }}</b></div>
        <div class="kv"><span>所属园区</span><b>{{ detailAlert.parkName ?? "—" }}</b></div>
        <div class="kv">
          <span>当班责任人</span><b>{{ detailAlert.assignee ?? "—" }}</b>
        </div>
        <div class="kv">
          <span>派单依据</span><b>{{ detailAlert.assigneeNote ?? "—" }}</b>
        </div>
        <div class="kv">
          <span>处置工单</span>
          <b class="mono">{{ detailAlert.workOrderCode ?? "—" }}</b>
        </div>
        <div class="kv"><span>发生时间</span><b class="mono">{{ detailAlert.occurredAt }}</b></div>
        <div class="kv">
          <span>处理状态</span><b><StatusBadge :status="detailAlert.status" /></b>
        </div>
        <div class="kv">
          <span>处理时间</span><b class="mono">{{ detailAlert.handledAt ?? "—" }}</b>
        </div>
      </template>
      <template #footer>
        <button class="btn" @click="detailVisible = false">关闭</button>
        <button
          v-if="detailAlert && detailAlert.workOrderId"
          class="btn"
          @click="openWorkOrder(detailAlert)"
        >
          <AppIcon name="ticket" />查看工单
        </button>
        <button
          v-else-if="detailAlert"
          class="btn"
          @click="convertToOrder(detailAlert)"
        >
          <AppIcon name="ticket" />转为工单
        </button>
        <button
          v-if="detailAlert && detailAlert.status !== '已处理'"
          class="btn primary"
          @click="handleAlert(detailAlert); detailVisible = false"
        >
          <AppIcon name="check" />标记处理
        </button>
      </template>
    </el-dialog>
  </div>
</template>
