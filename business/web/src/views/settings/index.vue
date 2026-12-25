<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue";
import { ElMessage } from "element-plus";
import { deviceApi, notifyApi, parkApi, settingApi } from "@/api/ops";
import type { NotificationRecord, NotifyWebhookStatus, Park, Setting } from "@/api/types";
import PageHeader from "@/components/PageHeader.vue";
import AppIcon from "@/components/AppIcon.vue";
import FoldSection from "@/components/FoldSection.vue";
import { COORDINATE_SYSTEMS } from "@/utils/constants";

const settings = ref<Setting[]>([]);
const parks = ref<Park[]>([]);
const deviceTotal = ref(0);
const values = reactive<Record<string, string>>({});
const saving = ref(false);
const testing = ref(false);
const testResult = ref<{ ok: boolean; message: string; webhook: string | null } | null>(null);
const recentPushes = ref<NotificationRecord[]>([]);
// webhook 在平台内配置：接口只回掩码，完整地址永远不回到浏览器
const webhookStatus = ref<NotifyWebhookStatus | null>(null);
const webhookInput = ref("");
const savingWebhook = ref(false);
// 点「显示」才向后端要一次原文；平时只有掩码，避免凭据随手进截图 / 录屏
const revealedWebhook = ref<string | null>(null);
const revealingWebhook = ref(false);
// 「每个开关的完整口径」默认收起：开关上只留一行结论，细节不摊在页面上
const notesOpen = ref(false);

const sourceLabel = computed(() => {
  switch (webhookStatus.value?.source) {
    case "db":
      return "平台配置";
    case "env":
      return "服务端环境变量";
    default:
      return "未配置";
  }
});

async function loadWebhook() {
  try {
    webhookStatus.value = await notifyApi.webhook();
  } catch {
    webhookStatus.value = null;
  }
}

/** 当前生效地址的简述：用在输入框 placeholder，避免「看起来是空的」。 */
const currentHint = computed(() => {
  switch (webhookStatus.value?.source) {
    case "db":
      return `当前已配置（平台配置）：${webhookStatus.value.masked ?? "…"}`;
    case "env":
      return `当前已配置（服务端环境变量）：${webhookStatus.value.masked ?? "…"}`;
    default:
      return "还没有配置地址：粘贴企业微信群机器人 webhook 后保存";
  }
});

async function revealWebhook() {
  if (revealedWebhook.value) {
    revealedWebhook.value = null;
    return;
  }
  revealingWebhook.value = true;
  try {
    const status = await notifyApi.webhook(true);
    revealedWebhook.value = status.url ?? null;
    webhookStatus.value = status;
  } finally {
    revealingWebhook.value = false;
  }
}

/** 保存（`clear` = 清除平台配置、回退环境变量）。改完立即生效，不用重启服务。 */
async function saveWebhook(clear = false) {
  const value = clear ? "" : webhookInput.value.trim();
  if (!clear && !value) {
    ElMessage.warning("请先粘贴企业微信群机器人地址");
    return;
  }
  savingWebhook.value = true;
  try {
    webhookStatus.value = await notifyApi.saveWebhook(value);
    webhookInput.value = "";
    revealedWebhook.value = null;
    ElMessage.success(
      clear ? "已清除平台配置（若服务端配了环境变量则回退到它）" : "地址已保存，可点「发送测试消息」验证"
    );
  } catch {
    // 接口 4xx 的提示（如缺少 key=）已由 axios 拦截器弹出
  } finally {
    savingWebhook.value = false;
  }
}

async function loadPushes() {
  try {
    recentPushes.value = (await notifyApi.records({ limit: 5 })) ?? [];
  } catch {
    recentPushes.value = [];
  }
}

async function sendTest() {
  testing.value = true;
  testResult.value = null;
  try {
    // 成功/失败都带企业微信原文：配错 key 时群里是"静默不出现"，只有 errcode 查得动
    const result = await notifyApi.test();
    testResult.value = { ok: result.sent, message: result.message, webhook: result.webhook };
    if (result.sent) {
      ElMessage.success("测试消息已发送，请检查企业微信群");
    }
    await loadPushes();
  } catch (error) {
    testResult.value = {
      ok: false,
      message: error instanceof Error ? error.message : "请求失败",
      webhook: null
    };
  } finally {
    testing.value = false;
  }
}

const platformFields = [
  { key: "platform_name", label: "平台名称", type: "text" },
  { key: "refresh_interval", label: "数据刷新频率", type: "select", options: ["5", "10", "30", "60"], unit: "秒" },
  { key: "default_park_id", label: "默认地图园区", type: "park" },
  { key: "battery_threshold", label: "低电量阈值（低于即推群）", type: "number", unit: "%" },
  { key: "task_timeout_minutes", label: "任务超时容忍", type: "number", unit: "分钟" },
  { key: "coordinate_system", label: "坐标系统", type: "select", options: COORDINATE_SYSTEMS }
];

// 这几个开关（alert_push / task_timeout_notice / wecom_alert_push /
// wecom_alert_repeat_push / daily_report_mail / night_silent）按现场反馈不再在页面
// 展示：它们仍留在库里起作用，保存时随 settings 原值提交，不会被页面改写。
//
// `desc` 是页面上那一行结论（控制在 40 字内，别铺成一段），完整口径放 `detail`，
// 统一收在卡片底部的「每个开关的完整口径」折叠区里 —— 长段落摊在开关行上会把整页撑乱。
const switches = [
  {
    key: "wecom_alert_image",
    title: "企业微信 · 告警证据图",
    desc: "数量核对不一致时，把板端抓拍的证据图跟着卡片一起发",
    detail: "原图 ≤2MB、JPG/PNG；关掉只发文字卡片。"
  },
  {
    key: "wecom_alert_video",
    title: "企业微信 · 数量核对标记视频",
    desc: "数量核对后把带框标记视频（mp4）当普通文件补发到群里",
    detail: "企业微信没有视频消息类型，按普通文件（≤20MB）补发；关掉只留平台任务录像。"
  },
  {
    key: "wecom_task_abnormal",
    title: "企业微信 · 任务执行异常",
    desc: "任务被判异常时推送到企业微信群",
    detail: "消息里带设备、执行进度与失败原因。"
  },
  {
    key: "alert_auto_workorder",
    title: "告警自动派单（生成工单）",
    desc: "执行计划期间的告警按当天排班自动建工单",
    detail: "建单时按排班找当班责任人并 @ 到人；关闭后仍会解析责任人，只是不建单、不 @ 人。"
  },
  {
    key: "alert_only_in_task",
    title: "只为执行计划期间的告警建单 + 推群",
    desc: "掉线、抢权、手动新建的告警只落库不打扰",
    detail:
      "开启（默认）：只有设备正在执行任务时产生的告警才自动建工单、推到企业微信群；掉线、控制权抢占、页面手动新建等只落库（告警中心照常可见）。关闭则退回「所有告警都建单 + 推群」的老口径。低电量不受此开关影响，始终建单 + 推群。"
  },
  {
    key: "low_battery_recharge",
    title: "低电量自动回充",
    desc: "电量低于阈值时自动下发回充任务",
    detail: "阈值在左侧「平台参数 · 低电量阈值」里改，默认 20%（正好等于阈值不算低电）。"
  }
];

/** 中继默认档位：改完立即生效（平台随 `video_start` 下发 / 保存时广播 `video_config`）。
 *
 *  现场板子出公网主要走 4G 模块（实测上行 0.25~0.6Mbps），720p/1000k 起流就会被反压，
 *  所以默认是省流档；链路更差时板端还会再降到极省流档（慢刷新，但不断线）。
 */
const relayTiers = [
  {
    value: "light",
    label: "高清 720p15 / 1000k",
    hint: "画质最好；需要稳定 ≥2Mbps 上行（Wi-Fi / 有线），4G 模块基本撑不住"
  },
  {
    value: "degrade",
    label: "省流 640x360@12 / 500k（推荐 4G）",
    hint: "4G 模块的主力档位；链路更差时自动再降到极省流档"
  },
  {
    value: "degrade2",
    label: "极省流 320x180@8 / 200k",
    hint: "弱 4G / 流量卡：约 2~3fps 慢刷新，但不会反复断线重连"
  }
];

const currentRelayTier = computed(
  () => relayTiers.find(tier => tier.value === values.video_relay_profile) ?? relayTiers[1]
);

async function load() {
  const [settingList, parkList, stats] = await Promise.all([
    settingApi.list(),
    parkApi.list(),
    deviceApi.stats()
  ]);
  settings.value = settingList;
  parks.value = parkList;
  deviceTotal.value = stats.total;
  for (const setting of settingList) {
    values[setting.settingKey] = setting.settingValue ?? "";
  }
}

function toggle(key: string) {
  values[key] = values[key] === "true" ? "false" : "true";
}

async function save() {
  saving.value = true;
  try {
    const items = settings.value.map(setting => ({
      settingKey: setting.settingKey,
      settingValue: values[setting.settingKey] ?? setting.settingValue
    }));
    settings.value = await settingApi.save(items);
    ElMessage.success("平台配置已保存");
  } finally {
    saving.value = false;
  }
}

onMounted(async () => {
  await load();
  await Promise.all([loadPushes(), loadWebhook()]);
});
</script>

<template>
  <div class="settings-page">
    <!-- 标题 + 保存常驻：页面有四五块配置，滚到下半页改开关时主按钮不能跟着滚走 -->
    <div class="settings-head">
      <PageHeader title="系统设置" subtitle="平台参数、告警策略与通知偏好">
        <template #actions>
          <button class="btn primary" :disabled="saving" @click="save">
            <AppIcon name="check" />{{ saving ? "保存中…" : "保存配置" }}
          </button>
        </template>
      </PageHeader>
    </div>

    <!-- 两列瀑布：左「平台参数 + 通知策略」/ 右「视频中继 + 企业微信机器人」。
         不用整行两列 grid —— 两列高度本来就差一半，行内会被 stretch 拉出几百像素空白；
         这里按内容长短配对（286+665 / 416+376），两列底边基本齐平。 -->
    <div class="settings-cols">
      <div class="settings-col">
        <div class="card">
          <div class="card-head">
            <div class="card-title"><AppIcon name="settings" />平台参数</div>
            <span class="card-sub">基础运行参数，改完点右上角保存</span>
          </div>
          <div class="card-body">
            <div class="form-grid">
              <div v-for="field in platformFields" :key="field.key" class="field">
                <label>{{ field.label }}</label>
                <select
                  v-if="field.type === 'select'"
                  v-model="values[field.key]"
                  class="select"
                >
                  <option v-for="option in field.options" :key="option" :value="option">
                    {{ option }}{{ field.unit ? ` ${field.unit}` : "" }}
                  </option>
                </select>
                <select
                  v-else-if="field.type === 'park'"
                  v-model="values[field.key]"
                  class="select"
                >
                  <option v-for="park in parks" :key="park.id" :value="String(park.id)">
                    {{ park.parkName }}
                  </option>
                </select>
                <div v-else class="input-unit">
                  <input
                    v-model="values[field.key]"
                    class="input"
                    :type="field.type === 'number' ? 'number' : 'text'"
                  />
                  <span v-if="field.unit" class="unit">{{ field.unit }}</span>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div class="card">
          <div class="card-head">
            <div class="card-title">
              <AppIcon name="bell" />通知策略
              <span
                class="rt-info"
                title="企业微信推送地址在「企业微信群机器人」里配置，填好即生效；推什么内容由上面的开关决定。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </div>
            <span class="card-sub">决定「推什么、什么时候推」</span>
          </div>
          <div class="card-body">
            <div v-for="item in switches" :key="item.key" class="setting-row">
              <div class="setting-text">
                <b>{{ item.title }}</b>
                <p>{{ item.desc }}</p>
              </div>
              <button
                class="switch"
                :class="{ on: values[item.key] === 'true' }"
                :aria-label="`切换 ${item.title}`"
                @click="toggle(item.key)"
              />
            </div>
            <div class="divider" />
            <div class="field">
              <label>
                告警白名单（忽略的故障码）
                <span
                  class="rt-info"
                  title="这里列出的本体故障码不落告警、不建工单、不推企业微信（事件流仍留一行，方便排查「本体确实报过」）。逗号分隔填数字即可，留空 = 全部告警照旧；默认压掉 12608（RS 与 lidar 时间不同步，每 ~90s 一条）与 13440（导航指令非法，跟着 13897 能力占用出现）两条高频噪音。"
                >
                  <AppIcon name="info" :size="13" />
                </span>
              </label>
              <input
                v-model="values.alert_ignore_fault_codes"
                class="input"
                placeholder="12608,13440"
              />
            </div>
            <FoldSection v-model:open="notesOpen" title="每个开关的完整口径（点开看）">
              <ul class="note-list">
                <li v-for="item in switches" :key="item.key">
                  <b>{{ item.title }}</b>：{{ item.detail }}
                </li>
              </ul>
            </FoldSection>
          </div>
        </div>
      </div>

      <div class="settings-col">
        <div class="card">
          <div class="card-head">
            <div class="card-title">
              <AppIcon name="video" />视频中继
              <span
                class="rt-info"
                title="背包实时视频走「平台中继」时，板端起流的默认档位在这里定。现场出公网主要走 4G 模块，默认用省流档；链路更差时板端会自己再降一档。改完保存立即生效，正在看的流几秒内就地换档（播放器不重连，只短暂等一个关键帧）。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </div>
            <span class="card-sub">背包实时视频的起流档位</span>
          </div>
          <div class="card-body">
            <div class="field relay-field">
              <label>
                默认档位
                <span
                  class="rt-info"
                  :title="`${currentRelayTier.hint}。档位对应的分辨率 / 帧率 / 码率由板端 backpack-relay 的 RELAY_* 环境变量细化（高清 1280x720@20/1200k、省流 640x360@12/500k、极省流 320x180@8/200k）；板端 relay 未升级到支持页内配置的版本时这个设置不生效，仍用板端环境变量里的档位。`"
                >
                  <AppIcon name="info" :size="13" />
                </span>
              </label>
              <select v-model="values.video_relay_profile" class="select">
                <option v-for="tier in relayTiers" :key="tier.value" :value="tier.value">
                  {{ tier.label }}
                </option>
              </select>
            </div>
            <div class="divider" />
            <div class="setting-row">
              <div class="setting-text">
                <b>
                  按上行带宽自动降档
                  <span
                    class="rt-info"
                    title="开启（默认）：上行吃不下当前档位时板端自动再降一档；关闭则锁死在选定档位，只保留「上行彻底断掉」时的重连保护。"
                  >
                    <AppIcon name="info" :size="13" />
                  </span>
                </b>
              </div>
              <button
                class="switch"
                :class="{ on: values.video_relay_auto_degrade === 'true' }"
                aria-label="切换中继自动降档"
                @click="toggle('video_relay_auto_degrade')"
              />
            </div>
          </div>
        </div>

        <div class="card">
          <div class="card-head">
            <div class="card-title">
              <AppIcon name="bell" />企业微信群机器人
              <span
                class="rt-info"
                title="企微群右上角「···」→ 添加群机器人 → 复制 webhook 地址 → 粘贴到下面保存即可（地址本身就是凭据，页面只显示掩码）。保存后不用重启服务，先点右上角「发送测试消息」验证：失败会直接显示企业微信返回的 errcode。输入框留空不会清除已有配置——只有粘贴新地址并保存才会覆盖；点「显示原文」可以找回上次填的完整地址（仅管理员，日志里不记地址）。平台配置优先于部署时的环境变量 ROBODOG_WECOM_WEBHOOK；「清除」后回退到环境变量。改了群机器人（删掉再重建会换 key）记得回来重新粘一次。"
              >
                <AppIcon name="info" :size="13" />
              </span>
            </div>
            <button class="btn" :disabled="testing" @click="sendTest">
              <AppIcon name="send" />{{ testing ? "发送中…" : "发送测试消息" }}
            </button>
          </div>
          <div class="card-body">
            <div class="webhook-box">
              <div class="webhook-status">
                <span class="push-badge" :class="webhookStatus?.configured ? 'ok' : 'warn'">
                  {{ webhookStatus?.configured ? "已配置" : "未配置" }}
                </span>
                <span class="muted">来源：{{ sourceLabel }}</span>
                <code v-if="webhookStatus?.masked" class="webhook-masked">{{
                  webhookStatus.masked
                }}</code>
                <button
                  v-if="webhookStatus?.configured"
                  class="btn btn-mini"
                  :disabled="revealingWebhook"
                  @click="revealWebhook()"
                >
                  {{ revealedWebhook ? "隐藏原文" : "显示原文" }}
                </button>
              </div>
              <div v-if="revealedWebhook" class="webhook-reveal">
                <code>{{ revealedWebhook }}</code>
                <span class="muted">仅本次显示，刷新页面即消失</span>
              </div>
              <div class="webhook-form">
                <input
                  v-model="webhookInput"
                  class="input"
                  :placeholder="currentHint"
                  @keyup.enter="saveWebhook()"
                />
                <button class="btn primary" :disabled="savingWebhook" @click="saveWebhook()">
                  {{ savingWebhook ? "保存中…" : "保存地址" }}
                </button>
                <button
                  class="btn"
                  :disabled="savingWebhook || webhookStatus?.source !== 'db'"
                  @click="saveWebhook(true)"
                >
                  清除
                </button>
              </div>
            </div>
            <div
              v-if="webhookStatus && !webhookStatus.enabled"
              class="rt-hint warn"
              style="margin-bottom: 12px"
            >
              部署级总开关已关闭（<code>wecom.enabled = false</code>）：地址会保存，但不会真的发消息。
            </div>
            <div
              v-if="testResult"
              class="rt-hint"
              :class="testResult.ok ? 'ok' : 'warn'"
              style="margin-bottom: 12px"
            >
              {{ testResult.ok ? "✅" : "❌" }} {{ testResult.message }}
              <span v-if="testResult.webhook" class="muted">（{{ testResult.webhook }}）</span>
            </div>
            <div v-if="recentPushes.length" class="push-list">
              <div v-for="item in recentPushes" :key="item.id" class="push-row">
                <span class="push-badge" :class="item.status === 'sent' ? 'ok' : 'warn'">
                  {{ item.status === "sent" ? "已发送" : "失败" }}
                </span>
                <span class="push-level">{{ item.level }}</span>
                <span class="push-type">{{
                  { alert: "告警", task: "任务异常", summary: "积压汇总", test: "测试", count: "数量核对回执" }[item.refType] ??
                  item.refType
                }}</span>
                <span class="muted push-time">{{ item.createdAt }}</span>
                <span v-if="item.lastError" class="push-error">{{ item.lastError }}</span>
              </div>
            </div>
            <p v-else class="hint-sm">暂无推送记录（推送通道未配置或还没有触发过告警）。</p>
          </div>
        </div>
      </div>
    </div>

    <!-- 「关于平台」不再占一整张卡：三个数字降级成页脚，省掉一整屏的视觉重量 -->
    <footer class="settings-foot">
      <span class="foot-brand">RoboDog OPS</span>
      <span class="foot-dot">·</span>
      <span>V 1.0.0</span>
      <span class="foot-dot">·</span>
      <span>已接入 {{ deviceTotal }} 台设备</span>
      <span class="foot-dot">·</span>
      <span>近 30 日可用性 99.96 %</span>
      <span class="foot-note">
        独立业务服务（Rust 后端 + SQLite + Vue 3 控制台），页面数据来自业务数据库，
        设备控制指令记录在事件流中。
      </span>
    </footer>
  </div>
</template>

<style scoped>
/* 标题 + 保存常驻：顶栏 64px（`prototype.css` 的 `.topbar{height:64px}`），吸附在它下面；
   z-index 低于顶栏（25）、高于卡片。底色用不透明的页面色 —— 半透明 + 模糊会让滚上去的
   卡片文字透过标题区看得见（截图上像重影）。 */
.settings-head {
  position: sticky;
  top: 64px;
  z-index: 15;
  padding: 10px 0 12px;
  margin-bottom: 18px;
  background: var(--bg);
  border-bottom: 1px solid var(--line);
}
.settings-head :deep(.page-head) {
  margin-bottom: 0;
}

/* 两列瀑布：每列自己堆卡片，高度不一致也不会在行内留下整块空白 */
.settings-cols {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.08fr);
  gap: 18px;
  align-items: start;
}
.settings-col {
  display: flex;
  flex-direction: column;
  gap: 18px;
  min-width: 0;
}
@media (max-width: 1280px) {
  .settings-cols {
    grid-template-columns: 1fr;
  }
}

/* 卡片开头那段说明：统一 12px + 1.7 行高，不再各处内联 */
.card-note {
  margin: 0 0 12px;
  font-size: 12px;
  line-height: 1.7;
  color: var(--muted);
}
.card-note b {
  color: var(--text-2);
}
/* 字段下方的辅助说明（单位、口径、注意事项）：只保留 11px 一档 */
.hint-sm {
  display: block;
  margin: 6px 0 0;
  font-size: 11px;
  line-height: 1.7;
  color: var(--muted);
}
/* 数字输入的单位放进输入框右侧：挂在下方会在两列网格里多出一行空行 */
.input-unit {
  position: relative;
}
.input-unit .input {
  padding-right: 46px;
}
.input-unit .unit {
  position: absolute;
  right: 12px;
  top: 50%;
  transform: translateY(-50%);
  font-size: 11px;
  color: var(--muted);
  pointer-events: none;
}
/* 开关行：右侧开关固定不被文字挤压 */
.setting-text {
  min-width: 0;
}
.setting-row .switch {
  flex: none;
}
/* 中继档位下拉不必铺满整行 */
.relay-field {
  max-width: 380px;
}
/* 「完整口径」折叠区里的逐条说明 */
.note-list {
  margin: 0;
  padding-left: 18px;
  font-size: 11.5px;
  line-height: 1.75;
  color: var(--text-2);
}
.note-list b {
  color: var(--text);
}
.note-list li + li {
  margin-top: 6px;
}

/* 页脚：版本 / 设备数 / 可用性，替代原来那张「关于平台」卡片 */
.settings-foot {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 7px;
  margin-top: 22px;
  padding-top: 14px;
  border-top: 1px solid var(--line);
  font-size: 11.5px;
  color: var(--muted);
}
.settings-foot .foot-brand {
  font-weight: 700;
  color: var(--text-2);
}
.settings-foot .foot-dot {
  opacity: 0.55;
}
.settings-foot .foot-note {
  flex-basis: 100%;
  margin-top: 3px;
  line-height: 1.7;
}

/* 企业微信推送记录：一行一条，失败行直接把 errcode 摊开，现场照着改配置 */
/* webhook 配置区：地址即凭据，只展示掩码 + 来源 */
.webhook-box {
  margin: 0 0 14px;
  padding: 10px 12px;
  border: 1px solid var(--line-2);
  border-radius: 10px;
  background: #fbfdff;
}
.webhook-status {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 8px;
  font-size: 11.5px;
}
.webhook-masked {
  font-family: var(--mono, monospace);
  font-size: 11px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
/* 「显示原文」：仅本次显示，不落 localStorage */
.webhook-reveal {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 8px;
  padding: 6px 8px;
  border: 1px dashed var(--line-2);
  border-radius: 8px;
  background: #fff;
}
.webhook-reveal code {
  flex: 1 1 auto;
  font-family: var(--mono, monospace);
  font-size: 11px;
  word-break: break-all;
}
.webhook-reveal .muted {
  flex: 0 0 auto;
  font-size: 10.5px;
}
.btn-mini {
  padding: 2px 8px;
  font-size: 11px;
  line-height: 1.5;
}
.webhook-form {
  display: flex;
  gap: 8px;
}
.webhook-form .input {
  flex: 1 1 auto;
  min-width: 0;
}
.push-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.push-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 9px;
  border: 1px solid var(--line-2);
  border-radius: 8px;
  font-size: 11.5px;
  background: #fbfdff;
}
.push-badge {
  flex: 0 0 auto;
  padding: 1px 7px;
  border-radius: 6px;
  font-size: 10.5px;
  font-weight: 600;
}
.push-badge.ok {
  background: #e7f6ec;
  color: #1a7f43;
}
.push-badge.warn {
  background: #fdeaea;
  color: #b42318;
}
.push-level {
  flex: 0 0 auto;
  font-weight: 600;
}
.push-type {
  flex: 0 0 auto;
  color: var(--text-3);
}
.push-time {
  flex: 0 0 auto;
  font-size: 10.5px;
}
.push-error {
  flex: 1 1 auto;
  color: #b42318;
  font-family: var(--mono, monospace);
  font-size: 10.5px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.rt-hint.warn {
  background: #fff5f5;
  border-color: #f5d0ce;
  color: #b42318;
}
.rt-hint.ok {
  background: #f0f9f3;
  border-color: #cfe9d8;
  color: #1a7f43;
}
</style>
