<script setup lang="ts">
/**
 * 航点 / 航段动作「AI 识别」的场景 / 类别 / 阈值选择器。
 *
 * 与「实时视频 → AI 识别」面板共用同一份模型目录：场景 = 板端模型包（`task`），
 * 类别 = 该模型输出的标签（英文 `name` 存库，中文 `zh` 展示）。选出来的
 * `scene` + `labels` 会原样写进航点动作，服务端 `ai_patrol` 直接拿它们开识别窗口，
 * 不再依赖中文关键词匹配。
 *
 * 目录读不到（比如规划时不在园区内网）时组件只报错，不阻断规划：
 * 父组件会让用户手填场景关键词，后端仍有关键词兜底。
 */
import { computed, ref, watch } from "vue";
import { CLOUD_MODEL_HINT, DEFAULT_CLOUD_MODELS } from "@/api/backpack";
import type { BackpackCloudInfo, BackpackTask } from "@/api/backpack";
import type { LiveAiSelection } from "@/composables/useAiCatalog";
import { useCustomLabels } from "@/composables/useCustomLabels";
import { fillLabelNoteDefaults } from "@/composables/useAiLabelNotes";
import { vAutogrow } from "@/lib/autogrow";
import AppIcon from "@/components/AppIcon.vue";

const scene = defineModel<string>("scene", { required: true });
const labels = defineModel<string[]>("labels", { required: true });
const conf = defineModel<number>("conf", { required: true });
/** 推理引擎：`local` = 板端 RKNN 模型；`cloud` = 云端视觉大模型；`hybrid` = 本地先筛 + 云端确认 */
const engine = defineModel<string>("engine", { required: true });
/** 云端模型名（`cloud` / `hybrid` 时生效；空 = 板端默认 `DASHSCOPE_MODEL`） */
const cloudModel = defineModel<string>("cloudModel", { default: "" });
/** 自定义标签说明 `{标签: 补充说明}`（云端 / 混合引擎写进提示词） */
const labelNotes = defineModel<Record<string, string>>("labelNotes", {
  default: () => ({})
});

const props = defineProps<{
  tasks: BackpackTask[];
  loading: boolean;
  error: string;
  /** 「实时视频」当前正在跑的识别：同一场景时直接套用它勾选的类别 */
  live?: LiveAiSelection | null;
  /** 云端引擎状态（板端 /api/detect/tasks 的 cloud 字段） */
  cloud?: BackpackCloudInfo | null;
  /** 平台模型库已汇总的设备数（只用于说明文字） */
  deviceCount?: number;
}>();

const emit = defineEmits<{ (event: "retry"): void }>();

const current = computed(() => props.tasks.find(item => item.task === scene.value) ?? null);
const labelList = computed(
  () => current.value?.labels.filter(label => !label.ignored) ?? []
);

/** 云端 / 混合引擎允许手动输入板端模型包之外的标签（本地 RKNN 的类别是模型包固定的） */
const manualEngine = computed(() => engine.value === "cloud" || engine.value === "hybrid");
/** 历史自定义标签（localStorage）：下次打开还能直接勾选 */
const {
  customLabels,
  remember: rememberCustomLabel,
  forget: forgetCustomLabel
} = useCustomLabels();
const newLabel = ref("");
/** 模型目录来源说明（悬停在「识别场景」旁的小图标上显示） */
const sourceHint = computed(
  () =>
    `模型目录来自平台 AI 模型库（已汇总 ${props.deviceCount ?? 0} 台设备上报的板端目录），` +
    "路线模板不绑定某只狗、离线也能编辑。执行时按任务实际下发到的那只狗自己的板端目录解析：" +
    "那只狗缺这个模型包会跳过该动作并在任务时间线留痕，不会换成别的模型跑。"
);
/** 推理引擎说明（悬停在「推理引擎」旁的小图标上显示） */
/** 云端模型下拉选项：板端上报的 `cloud.models`，老板端只给 `cloud.model` */
const cloudModels = computed(() => {
  const listed = (props.cloud?.models ?? []).filter(Boolean);
  if (listed.length) return listed;
  if (props.cloud?.model) return [props.cloud.model];
  return DEFAULT_CLOUD_MODELS;
});
const engineHint = computed(() => {
  if (engine.value === "cloud") {
    return (
      "使用阿里云 DashScope 云端视觉大模型推理（需要板端联网，延迟比本地高；" +
      "适合验证 / 对比本地模型效果，失败不会影响本地模型与巡检）"
    );
  }
  if (engine.value === "hybrid") {
    return (
      "先用本地 RKNN 识别：没检出、或置信度 ≥ " +
      `${(props.cloud?.hybrid_high_conf ?? 0.75).toFixed(2)} 时不请求云端；` +
      "命中但置信度低时才发云端确认（省流量、降误报）"
    );
  }
  return "本地 RKNN 模型在板端 NPU 上推理（默认，延迟最低，不依赖联网）";
});
const sceneLabelNames = computed(() => new Set(labelList.value.map(label => label.name)));
/**
 * 自定义标签候选：已勾选的自定义标签（含老数据 / 切场景保留的）+ localStorage 历史，
 * 排除场景自带类别（那些走上面的勾选列表）。
 */
const customOptions = computed(() => {
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (raw: string) => {
    const text = raw.trim();
    if (!text) return;
    const key = text.toLowerCase();
    if (seen.has(key) || sceneLabelNames.value.has(text)) return;
    seen.add(key);
    out.push(text);
  };
  if (!manualEngine.value) return out;
  for (const name of labels.value) push(name);
  for (const name of customLabels.value) push(name);
  return out;
});
/** 可填写判定说明的类别：已勾选的内置类别 + 自定义标签（仅云端 / 混合引擎） */
const noteOptions = computed(() => {
  if (!manualEngine.value) return [] as { name: string; title: string }[];
  const out: { name: string; title: string }[] = [];
  const seen = new Set<string>();
  for (const label of labelList.value) {
    if (!labels.value.includes(label.name)) continue;
    const key = label.name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ name: label.name, title: `${label.zh || label.name}（${label.name}）` });
  }
  for (const name of customOptions.value) {
    if (!labels.value.includes(name)) continue;
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ name, title: name });
  }
  return out;
});
/**
 * 路线里配的模型包在板端目录里找不到（被删 / 改名）→ 返回那个名字。
 *
 * 2026-12 现场（广汇园区二期 v1.1-东区 P3 / P8）：板端把 `model_1207_*` 删了，平台
 * 既没提示也没拦住，任务照跑 —— 而且平台会退回关键词匹配跑**另一个**模型。
 * 所以这里**绝不**把找不到的场景自动换成别的（旧版就是那样，一打开动作框就变成另一个
 * 模型，顺手保存就把路线改掉了）：留着这个名字，由父组件拦住保存。
 */
const missing = computed(() =>
  scene.value && props.tasks.length && !props.tasks.some(item => item.task === scene.value)
    ? scene.value
    : ""
);
/** 当前选中的场景就是实时视频在跑的那个：类别/阈值默认沿用现场那一路 */
const liveMatch = computed(
  () => !!props.live && props.live.task === scene.value && props.live.labels.length > 0
);

/** 记住已经套用过的场景：同一场景重渲染时不要覆盖用户手动改过的类别 */
let applied = "";

/**
 * 场景与目录的联动：
 * - 还没选场景（新动作）→ 优先落到「实时视频」正在识别的那个模型包，否则第一个可用
 *   模型包，与实时视频页开识别时的默认值一致；
 * - 选了场景但**板端已经没有它** → 原样留着（不换模型），由父组件提示并拦住保存；
 * - 场景变化 → 类别默认全选 + 阈值取模型包自带的 `conf`；
 * - 选中的就是实时视频在跑的场景 → 类别 / 阈值直接沿用现场勾选的那一套。
 */
watch(
  [() => props.tasks, () => scene.value, () => props.live],
  ([list, value, live]) => {
    if (!list.length) return;
    if (!value) {
      const preferred =
        (live && list.find(item => item.task === live.task)) ??
        list.find(item => item.ok) ??
        list[0];
      if (preferred) scene.value = preferred.task;
      return;
    }
    // 配了但板端没有：**不许悄悄换成别的模型**（那正是「配的是 1207、跑的是别的」的
    // 来源）。保留原值、也不动已存的类别 / 阈值。
    if (!list.some(item => item.task === value)) return;
    if (value === applied) return;
    applied = value;
    const task = list.find(item => item.task === value);
    if (!task) return;
    if (live && live.task === value && live.labels.length) {
      const nextLabels = [...live.labels];
      labels.value = nextLabels;
      conf.value = clampConf(live.conf);
      if (manualEngine.value) fillLabelNotes(undefined, nextLabels);
      return;
    }
    const known = task.labels.filter(label => !label.ignored).map(label => label.name);
    // 云端 / 混合引擎：切场景时保留已经勾选的自定义标签（板端场景目录里没有的那些）
    const keepCustom = manualEngine.value
      ? labels.value.filter(name => !known.includes(name))
      : [];
    const nextLabels = [...known, ...keepCustom];
    labels.value = nextLabels;
    if (manualEngine.value && keepCustom.length) fillLabelNotes(keepCustom, nextLabels);
    if (task.conf >= 0.05 && task.conf <= 0.95) {
      conf.value = Math.round(task.conf * 100) / 100;
    }
  },
  { immediate: true }
);

/**
 * 给已勾选但没写说明的标签补默认说明（该标签最近一次保存的说明）。
 * 已有非空说明不覆盖（用户改过的以用户为准；用户清空后本次编辑不再补回）。
 */
// 注意：`defineModel` 被父组件 v-model 绑定时，给 `labels.value` 赋值只会 emit，
// 同步再读 `labels.value` 还是旧数组（要等父组件下一轮更新）。所以这里必须把
// 「赋值后的新数组」显式传进来，否则刚勾上的标签会被判成未勾选、带不出说明。
function fillLabelNotes(only?: string[], currentLabels: string[] = labels.value) {
  const next = fillLabelNoteDefaults(currentLabels, labelNotes.value, only);
  if (next) labelNotes.value = next;
}

function toggleLabel(name: string) {
  const on = labels.value.includes(name);
  const nextLabels = on
    ? labels.value.filter(item => item !== name)
    : [...labels.value, name];
  labels.value = nextLabels;
  // 新勾选时带出默认说明（已有说明不动）
  if (!on && manualEngine.value) fillLabelNotes([name], nextLabels);
}

function selectAllLabels() {
  const known = labelList.value.map(label => label.name);
  const added = known.filter(name => !labels.value.includes(name));
  labels.value = known;
  if (manualEngine.value && added.length) fillLabelNotes(added, known);
}

function clearLabels() {
  labels.value = [];
}

function toggleCustomLabel(name: string) {
  toggleLabel(name);
}

/** 删除一个自定义标签：从勾选里去掉，同时从 localStorage 历史里移除（下次不再出现） */
function removeCustomLabel(name: string) {
  forgetCustomLabel(name);
  labels.value = labels.value.filter(item => item !== name);
  if (name in labelNotes.value) {
    const next = { ...labelNotes.value };
    delete next[name];
    labelNotes.value = next;
  }
}

/** 改一个自定义标签的补充说明（空串保留原样，保存时再过滤） */
function setLabelNote(name: string, value: string) {
  labelNotes.value = { ...labelNotes.value, [name]: value };
}

/** 添加自定义标签（多个用逗号分隔）：存 localStorage + 立即勾选 */
function addCustomLabel() {
  const parts = newLabel.value
    .split(/[,，\n]/)
    .map(item => item.trim())
    .filter(Boolean);
  if (!parts.length) return;
  const next = [...labels.value];
  const added: string[] = [];
  for (const part of parts) {
    const value = rememberCustomLabel(part);
    if (value && !next.includes(value)) {
      next.push(value);
      added.push(value);
    }
  }
  labels.value = next;
  newLabel.value = "";
  if (manualEngine.value && added.length) fillLabelNotes(added, next);
}

// 切回本地 RKNN：自定义标签板端模型包认不了，去掉只留场景自带类别；
// 切到云端 / 混合：已勾选的标签带出默认说明（空的才补）
watch(engine, value => {
  if (value === "cloud" || value === "hybrid") {
    fillLabelNotes();
    return;
  }
  if (!labelList.value.length) return;
  labels.value = labels.value.filter(name => sceneLabelNames.value.has(name));
});

function clampConf(value: number) {
  if (!Number.isFinite(value)) return 0.35;
  return Math.min(0.95, Math.max(0.05, Math.round(value * 100) / 100));
}
</script>

<template>
  <div class="ai-action">
    <p v-if="loading" class="ai-action-note">
      <AppIcon name="refresh" :size="13" />正在读取平台 AI 模型库…
    </p>

    <p v-else-if="error" class="ai-action-note bad">
      <AppIcon name="warn" :size="13" />读不到 AI 模型目录：{{ error }}
      <button type="button" class="ai-action-retry" @click="emit('retry')">重新读取</button>
    </p>

    <p v-if="liveMatch" class="ai-action-note quiet">
      <AppIcon name="activity" :size="13" />已沿用「实时视频」当前识别中的场景与类别（{{ labels.length }} 类）。
    </p>

    <p v-if="missing" class="ai-action-note bad">
      <AppIcon name="warn" :size="13" />
      模型包「<b>{{ missing }}</b>」在板端已不存在（被删除或改名）。
      这个动作现在<b>不会执行</b>，请重新选择识别场景后再保存。
    </p>

    <template v-if="tasks.length">
      <div class="field ai-action-engine">
        <label for="route-ai-engine" class="ai-action-scene-head">
          推理引擎
          <span class="ai-action-info" :title="engineHint" aria-label="推理引擎说明">
            <AppIcon name="info" :size="13" />
          </span>
        </label>
        <select id="route-ai-engine" v-model="engine" class="select">
          <option value="local">本地 RKNN 模型（板端 NPU）</option>
          <option value="cloud">
            云端视觉大模型（{{ cloud?.model || "qwen3.8-omni-flash" }}）
          </option>
          <option value="hybrid">本地优先 + 云端确认（混合）</option>
        </select>
        <div v-if="engine === 'cloud' || engine === 'hybrid'" class="field ai-model-field">
          <label for="route-ai-cloud-model" class="ai-action-scene-head">
            云端模型
            <span class="ai-action-info" :title="CLOUD_MODEL_HINT" aria-label="云端模型说明">
              <AppIcon name="info" :size="13" />
            </span>
          </label>
          <select id="route-ai-cloud-model" v-model="cloudModel" class="select">
            <option value="">
              板端默认（{{ cloud?.model || "qwen3.8-omni-flash" }}）
            </option>
            <option v-for="item in cloudModels" :key="item" :value="item">
              {{ item }}
            </option>
          </select>
        </div>
        <p
          v-if="(engine === 'cloud' || engine === 'hybrid') && cloud && !cloud.available"
          class="ai-action-note bad"
        >
          <AppIcon name="warn" :size="13" />
          {{
            engine === "cloud"
              ? `云端引擎不可用：${cloud.error || "板端未配置 DASHSCOPE_API_KEY"}`
              : `云端不可用（${cloud.error || "板端未配置 DASHSCOPE_API_KEY"}）：会退回只用本地模型结果`
          }}
        </p>
      </div>

      <div class="field ai-action-scene">
        <label for="route-ai-scene" class="ai-action-scene-head">
          识别场景（模型包）
          <span class="ai-action-info" :title="sourceHint" aria-label="模型目录说明">
            <AppIcon name="info" :size="13" />
          </span>
        </label>
        <select id="route-ai-scene" v-model="scene" class="select">
          <option v-if="missing" :value="missing">
            {{ missing }} · 板端已不存在（请重选）
          </option>
          <option v-for="item in tasks" :key="item.task" :value="item.task">
            {{ item.name }}（{{ item.nc }} 类）{{ item.ok ? "" : " · 校验未通过" }}
          </option>
        </select>
        <p v-if="current && !current.ok" class="ai-action-note bad">
          <AppIcon name="warn" :size="13" />{{ current.issues.join("；") }}
        </p>
      </div>

      <div v-if="!missing" class="field ai-action-labels-field">
        <label class="ai-action-head">
          识别类别
          <span class="muted">（不勾 = 该场景全部类别）</span>
          <span class="ai-action-links">
            <button type="button" @click="selectAllLabels">全选</button>
            <button type="button" @click="clearLabels">清空</button>
          </span>
        </label>
        <div class="ai-action-labels">
          <label
            v-for="label in labelList"
            :key="label.name"
            class="ai-action-label"
            :class="{ on: labels.includes(label.name) }"
          >
            <input
              type="checkbox"
              :checked="labels.includes(label.name)"
              @change="toggleLabel(label.name)"
            />
            <i :style="{ background: label.color || '#8c9bb4' }" />
            {{ label.zh }}
          </label>
        </div>
        <template v-if="manualEngine">
          <div class="ai-action-head ai-action-custom-head">
            自定义标签
            <span class="muted">（云端 / 混合可识别模型包之外的类别；平台共享，所有操作员都能看到）</span>
            <span
              class="ai-action-info"
              title="标签说明会写进云端模型提示词作为判定依据；内置类别和自定义标签都可在下方填写（建议写清：什么算、什么不算/易混淆反例、最小判定条件），云端返回的判断原因会随企业微信 / 工单告警展示"
              aria-label="标签说明提示"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </div>
          <div v-if="customOptions.length" class="ai-action-labels">
            <label
              v-for="name in customOptions"
              :key="`custom-${name}`"
              class="ai-action-label custom"
              :class="{ on: labels.includes(name) }"
            >
              <input
                type="checkbox"
                :checked="labels.includes(name)"
                @change="toggleCustomLabel(name)"
              />
              <i style="background: #8c9bb4" />
              {{ name }}
              <span
                class="ai-action-del"
                role="button"
                title="删除这个自定义标签（全平台共享：所有操作员的候选列表都会移除；已写进动作的标签 / 说明不受影响）"
                @click.stop.prevent="removeCustomLabel(name)"
              >
                ×
              </span>
            </label>
          </div>
          <div class="ai-action-add">
            <input
              v-model="newLabel"
              class="select"
              type="text"
              placeholder="输入标签名（多个用逗号分隔），回车添加"
              maxlength="64"
              @keydown.enter.prevent="addCustomLabel"
            />
            <button type="button" class="ai-action-add-btn" @click="addCustomLabel">添加</button>
          </div>
        </template>
        <div v-if="noteOptions.length" class="ai-action-notes">
          <div class="ai-action-head ai-action-custom-head">
            类别判定说明
            <span class="muted">（选填，写进提示词；建议写：怎么算、不算的情况、最小特征）</span>
          </div>
          <label
            v-for="item in noteOptions"
            :key="`note-${item.name}`"
            class="ai-action-note-row"
          >
            <span class="ai-action-note-name" :title="item.title">{{ item.title }}</span>
            <textarea
              v-autogrow
              class="textarea ai-action-note-input"
              maxlength="500"
              rows="1"
              placeholder="判定依据与反例边界（选填，最多 500 字）"
              :value="labelNotes[item.name] ?? ''"
              @input="setLabelNote(item.name, ($event.target as HTMLTextAreaElement).value)"
            />
          </label>
        </div>
      </div>

      <div v-if="!missing" class="field ai-action-conf">
        <label for="route-ai-conf">置信度阈值</label>
        <div class="ai-action-inline">
          <input
            id="route-ai-conf"
            v-model.number="conf"
            type="range"
            min="0.05"
            max="0.95"
            step="0.05"
            @change="conf = clampConf(conf)"
          />
          <span class="ai-action-num">{{ conf.toFixed(2) }}</span>
        </div>
      </div>
    </template>
  </div>
</template>

<style scoped>
/*
 * 两列网格：推理引擎 / 识别场景并排，类别与置信度占满一行。
 * 动作弹框里字段多，竖着堆会顶出视口（2026-12 优化：少滚动）。
 */
.ai-action {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 10px 14px;
  align-items: start;
}

.ai-action > * {
  min-width: 0;
}

/* 提示条 / 类别 / 置信度 横跨整行 */
.ai-action > .ai-action-note,
.ai-action > .ai-action-labels-field,
.ai-action > .ai-action-conf {
  grid-column: 1 / -1;
}

@media (max-width: 640px) {
  .ai-action {
    grid-template-columns: minmax(0, 1fr);
  }
}

.ai-action-note {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
  margin: 0;
  font-size: 11.5px;
  line-height: 1.6;
  color: var(--muted);
}

.ai-action-note.ok {
  color: #0c6f9c;
}

.ai-action-note.quiet {
  font-size: 11px;
  color: var(--muted);
  opacity: 0.8;
}

.ai-action-scene-head {
  display: flex;
  align-items: center;
  gap: 6px;
}

.ai-action-info {
  display: inline-flex;
  align-items: center;
  color: var(--muted);
  cursor: help;
}

.ai-action-info:hover {
  color: var(--brand);
}

.ai-action-note.bad {
  color: var(--danger);
}

.ai-action-retry {
  border: 0;
  background: transparent;
  color: var(--brand);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  padding: 0;
}

.ai-action-desc {
  margin: 6px 0 0;
  font-size: 11.5px;
  line-height: 1.55;
  color: var(--muted);
}

.ai-action-head {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.ai-action-head .muted {
  font-weight: 400;
  font-size: 11px;
}

.ai-action-links {
  margin-left: auto;
  display: flex;
  gap: 8px;
}

.ai-action-links button {
  border: 0;
  background: transparent;
  color: var(--brand);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  padding: 0;
}

.ai-action-labels {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  max-height: 96px;
  overflow-y: auto;
  padding-right: 2px;
}

.ai-action-label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 8px;
  border-radius: 7px;
  border: 1px solid var(--line);
  background: #fbfcfe;
  font-size: 11.5px;
  color: var(--text-2);
  cursor: pointer;
  user-select: none;
  transition: border-color 0.15s, background 0.15s, color 0.15s;
}

.ai-action-label:hover {
  border-color: #b9d8ec;
}

.ai-action-label.on {
  border-color: #9ed3f2;
  background: var(--brand-soft);
  color: #075985;
}

.ai-action-label input {
  margin: 0;
  accent-color: var(--brand);
  cursor: pointer;
}

.ai-action-label i {
  width: 7px;
  height: 7px;
  border-radius: 2px;
  flex: none;
}

.ai-action-label.custom {
  border-style: dashed;
}

.ai-action-del {
  margin-left: 2px;
  font-size: 13px;
  line-height: 1;
  color: var(--muted);
  cursor: pointer;
  padding: 0 1px;
}

.ai-action-del:hover {
  color: var(--danger);
}

.ai-action-custom-head {
  margin-top: 4px;
}

.ai-action-add {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 8px;
}

.ai-action-add .select {
  flex: 1;
  min-width: 0;
}

.ai-action-add-btn {
  border: 1px solid var(--line);
  background: #fbfcfe;
  color: var(--brand);
  border-radius: 7px;
  padding: 5px 10px;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}

.ai-action-inline {
  display: flex;
  align-items: center;
  gap: 8px;
}

/* 置信度：标签与滑杆同一行，省掉一整行标签高度 */
.ai-action-conf {
  display: flex;
  align-items: center;
  gap: 10px;
}

.ai-action-conf > label {
  margin-bottom: 0;
  flex: none;
  white-space: nowrap;
}

.ai-action-conf > .ai-action-inline {
  flex: 1 1 auto;
  min-width: 0;
}

.ai-action-inline input[type="range"] {
  flex: 1;
  accent-color: var(--brand);
  min-width: 0;
}

.ai-action-num {
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  color: var(--text-2);
  background: var(--line-2);
  border-radius: 6px;
  padding: 2px 6px;
}

.ai-model-field {
  margin-top: 8px;
}


.ai-action-notes {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 6px;
}

.ai-action-note-row {
  display: grid;
  grid-template-columns: minmax(72px, 28%) 1fr;
  align-items: start;
  gap: 8px;
  font-size: 11.5px;
  color: var(--muted);
}

.ai-action-note-row .ai-action-note-name {
  padding-top: 8px;
}

.ai-action-note-input {
  width: 100%;
  height: 34px;
  min-height: 34px;
  box-sizing: border-box;
  padding: 7px 10px;
  font-size: 12px;
  line-height: 1.5;
  resize: none;
  overflow-y: hidden;
}

.ai-action-note-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
