<script setup lang="ts">
/**
 * 设备页「远程终端」。
 *
 * 现场跑的是**独立**的 shell 代理（`/opt/robodog/shell-agent`，自己的 systemd
 * unit），与设备客户端互不影响：客户端重启 / 升级 / 崩溃都不会断开这条通道，
 * 这正是「客户端本身出问题」时还要能上去看日志的原因。
 *
 * 交互刻意保持「一次性命令 + 轮询输出」而不是完整 PTY：现场链路是 4G，交互式
 * 全屏程序（vim / top）的体验没有意义，而且 PTY 还要处理终端尺寸、信号等一堆
 * 只在本地才有意义的东西。要跑长命令就让它跑，输出会持续追加；不看了点「取消」
 * （现场端 SIGKILL 整个进程组）。
 */
import { computed, onBeforeUnmount, onMounted, ref, nextTick } from "vue";
import {
  dogDeviceShellCancel,
  dogDeviceShellExec,
  dogDeviceShellOutput,
  dogDeviceShellStatus
} from "@/api/dogDevice";
import { SUCCESS } from "@/api/base";
import { message } from "@/utils/message";

defineOptions({ name: "DogDeviceShellTerminal" });

const props = defineProps<{
  deviceId: number;
  deviceName?: string | null;
  /** 从「发布包」下发过来的命令：打开抽屉就接着轮询这条 execId 的输出 */
  initialExec?: { execId: string; command: string } | null;
}>();

/** 轮询间隔：4G 上再快也只是把上行塞满，400ms 已经足够「实时」 */
const POLL_MS = 400;
/** 状态刷新：代理上下线 / 最近历史 */
const STATUS_MS = 5000;
/** 输出缓冲上限：超过就从最前面截掉（页面只留最后一段，完整输出在历史里） */
const MAX_OUTPUT_CHARS = 400_000;
/**
 * 快捷命令：现场排障最常敲的几条。
 *
 * 设备客户端的 unit 名**以现场为准**（本仓库示例板是 `robodog-device-client`，
 * 老 `.246` 那套文档里写的是 `robodog-client`）；记不住就
 * `systemctl list-units --type=service | grep robodog`。
 */
const QUICK_COMMANDS = [
  "uptime",
  "free -m",
  "df -h",
  "systemctl status robodog-device-client --no-pager",
  "journalctl -u robodog-device-client -n 100 --no-pager",
  "ls -l /opt/robodog",
  "ip -br addr"
];

const enabled = ref(true);
const allowed = ref(true);
const online = ref(false);
const agent = ref<Record<string, any> | null>(null);
const maxTimeoutSecs = ref(3600);
/** 输出上限（中台下发 / 历史落库同一个值，默认 256 KiB） */
const maxOutputBytes = ref(256 * 1024);
const historyOutputBytes = ref(256 * 1024);
const recent = ref<Array<Record<string, any>>>([]);
const statusLoading = ref(false);

const command = ref("");
const output = ref("");
const outputEl = ref<HTMLPreElement | null>(null);
const starting = ref(false);
const runningExecId = ref<string | null>(null);
const runningCommand = ref("");
const runningStatus = ref("running");
const afterSeq = ref(0);
const startedAt = ref<number>(0);
const truncated = ref(false);
const history = ref<string[]>([]);
const historyIndex = ref(-1);
/** 用户往上翻看时不要再强制滚到底 */
const stickToBottom = ref(true);

let outputTimer: ReturnType<typeof setTimeout> | null = null;
let statusTimer: ReturnType<typeof setInterval> | null = null;

const canRun = computed(
  () => enabled.value && allowed.value && online.value && !runningExecId.value
);

function formatBytes(bytes: number) {
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MiB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KiB`;
}

function resetOutput() {
  output.value = "";
  afterSeq.value = 0;
  truncated.value = false;
  stickToBottom.value = true;
}

function appendOutput(text: string) {
  output.value += text;
  if (output.value.length > MAX_OUTPUT_CHARS) {
    output.value = `…（前面 ${output.value.length - MAX_OUTPUT_CHARS} 字符已截断；历史里只保留最后 ${formatBytes(historyOutputBytes.value)}）\n${output.value.slice(-MAX_OUTPUT_CHARS)}`;
  }
  scrollToBottom();
}

function appendLine(text: string) {
  appendOutput(`${text}\n`);
}

async function scrollToBottom() {
  if (!stickToBottom.value) return;
  await nextTick();
  const el = outputEl.value;
  if (el) el.scrollTop = el.scrollHeight;
}

function onOutputScroll() {
  const el = outputEl.value;
  if (!el) return;
  stickToBottom.value = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
}

async function refreshStatus() {
  statusLoading.value = true;
  try {
    const res = await dogDeviceShellStatus(props.deviceId);
    if (res.code === SUCCESS) {
      const data = res.data ?? {};
      enabled.value = data.enabled !== false;
      allowed.value = data.allowed !== false;
      online.value = data.online === true;
      agent.value = data.agent ?? null;
      recent.value = data.recent ?? [];
      maxTimeoutSecs.value = data.maxTimeoutSecs ?? 3600;
      maxOutputBytes.value = Number(data.maxOutputBytes ?? 256 * 1024);
      historyOutputBytes.value = Number(
        data.historyOutputBytes ?? data.maxOutputBytes ?? 256 * 1024
      );
    } else {
      message(res.msg || "读取终端状态失败", { type: "error" });
    }
  } finally {
    statusLoading.value = false;
  }
}

const agentSummary = computed(() => {
  const info = agent.value;
  if (!info) return "";
  const since = Number(info.sinceSecs ?? 0);
  const duration =
    since > 3600
      ? `${Math.floor(since / 3600)} 小时`
      : since > 60
        ? `${Math.floor(since / 60)} 分钟`
        : `${since} 秒`;
  return `${info.user}@${info.hostname}:${info.cwd} · 代理 v${info.version} · 已连接 ${duration}`;
});

/** 执行命令 */
async function run() {
  const text = command.value.trim();
  if (!text || starting.value || runningExecId.value) return;
  starting.value = true;
  try {
    const res = await dogDeviceShellExec(props.deviceId, {
      command: text
    });
    if (res.code !== SUCCESS) {
      message(res.msg || "下发命令失败", { type: "error" });
      return;
    }
    const execId = res.data?.execId as string;
    if (!execId) {
      message("下发命令失败：没有拿到 execId", { type: "error" });
      return;
    }
    // 记住历史（↑/↓ 翻）
    history.value = [
      ...history.value.filter(item => item !== text),
      text
    ].slice(-50);
    historyIndex.value = -1;

    runningExecId.value = execId;
    runningCommand.value = text;
    runningStatus.value = "running";
    startedAt.value = Date.now();
    resetOutput();
    appendLine(`$ ${text}`);
    command.value = "";
    startPollingOutput(execId);
  } finally {
    starting.value = false;
  }
}

function startPollingOutput(execId: string) {
  stopPollingOutput();
  // 递归 setTimeout 而不是 setInterval：4G 上一次请求可能比 400ms 还慢，
  // 叠加请求会拿着同一个 afterSeq 重复拉，输出就重复了。
  const tick = async () => {
    await pollOutput(execId);
    if (runningExecId.value === execId) {
      outputTimer = setTimeout(() => void tick(), POLL_MS);
    }
  };
  outputTimer = setTimeout(() => void tick(), POLL_MS);
}

function stopPollingOutput() {
  if (outputTimer) {
    clearTimeout(outputTimer);
    outputTimer = null;
  }
}

async function pollOutput(execId: string) {
  const res = await dogDeviceShellOutput(
    props.deviceId,
    execId,
    afterSeq.value
  );
  if (res.code !== SUCCESS) {
    stopPollingOutput();
    runningExecId.value = null;
    message(res.msg || "读取命令输出失败", { type: "error" });
    return;
  }
  const data = res.data ?? {};
  const chunks: Array<Record<string, any>> = data.chunks ?? [];
  if (data.replay === true) {
    // 命令已经回收（页面刷新 / 中台重启 / 5 分钟后）：整段替换
    resetOutput();
    appendOutput(String(chunks[0]?.data ?? ""));
  } else {
    for (const chunk of chunks) {
      appendOutput(String(chunk.data ?? ""));
    }
  }
  afterSeq.value = Number(data.nextSeq ?? afterSeq.value);
  truncated.value = data.truncated === true;
  runningStatus.value = String(data.status ?? "running");

  if (!["running", "cancelling"].includes(runningStatus.value)) {
    finishExec(data);
  }
}

function finishExec(data: Record<string, any>) {
  stopPollingOutput();
  const status = String(data.status ?? "");
  const seconds = ((Date.now() - startedAt.value) / 1000).toFixed(1);
  const exitCode =
    data.exitCode === null || data.exitCode === undefined
      ? ""
      : ` · exit ${data.exitCode}`;
  const error = data.error ? ` · ${data.error}` : "";
  appendLine(`\n[${statusLabel(status)}${exitCode} · ${seconds}s${error}]`);
  if (truncated.value) {
    appendLine(
      `[输出超过上限（${formatBytes(maxOutputBytes.value)}），后面的内容没有转发；可缩小范围（如 journalctl --since / tail -n）重跑]`
    );
  }
  runningExecId.value = null;
  runningCommand.value = "";
  void refreshStatus();
}

function statusLabel(status: string) {
  switch (status) {
    case "succeeded":
      return "已完成";
    case "cancelled":
      return "已取消";
    case "timeout":
      return "已超时";
    case "interrupted":
      return "已中断";
    default:
      return "失败";
  }
}

async function cancel() {
  const execId = runningExecId.value;
  if (!execId) return;
  const res = await dogDeviceShellCancel(props.deviceId, execId);
  if (res.code !== SUCCESS) {
    message(res.msg || "取消失败", { type: "error" });
    return;
  }
  runningStatus.value = "cancelling";
  appendLine("[已发送取消，现场正在结束进程组…]");
}

/** 回放一条历史命令的输出（命令已回收时走数据库里截断后的那份） */
async function replay(record: Record<string, any>) {
  const execId = String(record.execId ?? "");
  if (!execId) return;
  stopPollingOutput();
  runningExecId.value = null;
  resetOutput();
  appendLine(`$ ${record.command ?? ""}`);
  const res = await dogDeviceShellOutput(props.deviceId, execId, 0);
  if (res.code !== SUCCESS) {
    message(res.msg || "读取历史输出失败", { type: "error" });
    return;
  }
  const data = res.data ?? {};
  for (const chunk of data.chunks ?? []) {
    appendOutput(String(chunk.data ?? ""));
  }
  const exitCode =
    data.exitCode === null || data.exitCode === undefined
      ? ""
      : ` · exit ${data.exitCode}`;
  appendLine(
    `[${statusLabel(String(data.status ?? ""))}${exitCode} · ${data.durationMs ?? "-"}ms]`
  );
}

function fillQuick(text: string) {
  command.value = text;
}

/** ↑ / ↓ 翻历史 */
function historyPrev() {
  if (!history.value.length) return;
  historyIndex.value =
    historyIndex.value < 0
      ? history.value.length - 1
      : Math.max(0, historyIndex.value - 1);
  command.value = history.value[historyIndex.value] ?? "";
}

function historyNext() {
  if (historyIndex.value < 0) return;
  historyIndex.value += 1;
  if (historyIndex.value >= history.value.length) {
    historyIndex.value = -1;
    command.value = "";
    return;
  }
  command.value = history.value[historyIndex.value] ?? "";
}

function clearScreen() {
  resetOutput();
}

onMounted(async () => {
  await refreshStatus();
  const initial = props.initialExec;
  if (initial?.execId) {
    runningExecId.value = initial.execId;
    runningCommand.value = initial.command;
    runningStatus.value = "running";
    startedAt.value = Date.now();
    resetOutput();
    appendLine(`$ ${initial.command}`);
    startPollingOutput(initial.execId);
  }
  statusTimer = setInterval(() => {
    // 有命令在跑时不刷状态（避免列表跳动），只刷在线态
    if (!runningExecId.value) void refreshStatus();
  }, STATUS_MS);
});

onBeforeUnmount(() => {
  stopPollingOutput();
  if (statusTimer) {
    clearInterval(statusTimer);
    statusTimer = null;
  }
});
</script>

<template>
  <div class="shell">
    <div class="shell-bar">
      <el-tag :type="online ? 'success' : 'info'" size="small">
        {{ online ? "代理在线" : "代理离线" }}
      </el-tag>
      <el-tag v-if="!enabled" type="warning" size="small">
        中台未启用远程终端（APP_DOG__SHELL_TOKEN）
      </el-tag>
      <el-tag v-else-if="!allowed" type="warning" size="small">
        仅管理员可用
      </el-tag>
      <span class="meta">{{ agentSummary }}</span>
      <span v-if="!online && enabled" class="meta">
        现场 `/opt/robodog/shell-agent` 没连上中台（systemd 状态 / 网络方向）
      </span>
      <span class="spacer" />
      <el-button size="small" :loading="statusLoading" @click="refreshStatus">
        刷新
      </el-button>
      <el-button size="small" @click="clearScreen">清屏</el-button>
    </div>

    <pre ref="outputEl" class="shell-out" @scroll="onOutputScroll">{{
      output ||
      `$ 在这里执行命令（不是 PTY：vim / top 这类全屏程序请改用 ssh）
输出上限 ${formatBytes(maxOutputBytes.value)}
`
    }}</pre>

    <div class="shell-input">
      <span class="prompt">$</span>
      <el-input
        v-model="command"
        :disabled="!canRun"
        placeholder="输入命令，回车执行（↑/↓ 翻历史）"
        @keyup.enter="run"
        @keydown.up.prevent="historyPrev"
        @keydown.down.prevent="historyNext"
      />
      <el-button
        type="primary"
        :loading="starting"
        :disabled="!canRun || !command.trim()"
        @click="run"
      >
        执行
      </el-button>
      <el-button
        v-if="runningExecId"
        type="danger"
        plain
        :loading="runningStatus === 'cancelling'"
        @click="cancel"
      >
        取消
      </el-button>
    </div>

    <div v-if="runningExecId" class="shell-running">
      正在执行：<code>{{ runningCommand }}</code> · 超时上限
      {{ maxTimeoutSecs }}s · 输出上限 {{ formatBytes(maxOutputBytes.value) }}
    </div>

    <div class="shell-quick">
      <span class="meta">常用：</span>
      <el-tag
        v-for="item in QUICK_COMMANDS"
        :key="item"
        size="small"
        class="quick"
        @click="fillQuick(item)"
      >
        {{ item }}
      </el-tag>
    </div>

    <div v-if="recent.length" class="shell-history">
      <div class="meta">最近执行（点一条回放输出）：</div>
      <div
        v-for="record in recent"
        :key="record.execId"
        class="history-row"
        @click="replay(record)"
      >
        <el-tag
          size="small"
          :type="
            record.status === 'succeeded'
              ? 'success'
              : record.status === 'running'
                ? 'info'
                : 'danger'
          "
        >
          {{ statusLabel(String(record.status ?? "")) }}
        </el-tag>
        <code class="history-cmd">{{ record.command }}</code>
        <span class="meta">
          {{ record.username }} · {{ record.createTime }}
          <template
            v-if="record.exitCode !== null && record.exitCode !== undefined"
          >
            · exit {{ record.exitCode }}
          </template>
        </span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.shell {
  display: flex;
  flex-direction: column;
  gap: 10px;
  height: 100%;
  min-height: 0;
}

.shell-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  align-items: center;
}

.shell-bar .spacer {
  flex: 1;
}

.meta {
  color: var(--el-text-color-secondary);
  font-size: 12px;
}

.shell-out {
  flex: 1;
  min-height: 260px;
  margin: 0;
  padding: 12px;
  overflow: auto;
  color: #d6e2ff;
  white-space: pre-wrap;
  word-break: break-all;
  background: #10151f;
  border-radius: 6px;
  font-family: Menlo, Consolas, "Courier New", monospace;
  font-size: 12.5px;
  line-height: 1.55;
}

.shell-input {
  display: flex;
  gap: 8px;
  align-items: center;
}

.shell-input .prompt {
  color: var(--el-text-color-secondary);
  font-family: Menlo, Consolas, monospace;
}

.shell-running {
  color: var(--el-color-primary);
  font-size: 12px;
}

.shell-quick {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  align-items: center;
}

.shell-quick .quick {
  cursor: pointer;
}

.shell-history {
  max-height: 160px;
  overflow: auto;
  padding-top: 6px;
  border-top: 1px solid var(--el-border-color-lighter);
}

.history-row {
  display: flex;
  gap: 8px;
  align-items: center;
  padding: 4px 2px;
  cursor: pointer;
}

.history-row:hover {
  background: var(--el-fill-color-light);
}

.history-cmd {
  overflow: hidden;
  max-width: 45%;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
