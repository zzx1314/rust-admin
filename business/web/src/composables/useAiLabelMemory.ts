/**
 * AI 识别「自定义标签 + 标签说明」的平台共享记忆。
 *
 * 数据主库是业务平台 `ai_label_memory`（`/api/ai-label-memory`）：全平台登录用户共享，
 * 换电脑 / 清缓存 / 换操作员都能看到同一份自定义标签和说明默认值。
 *
 * 浏览器 localStorage 只做**缓存 / 离线兜底**：
 * - 启动 / 进入页面时拉服务端（`ensureAiLabelMemory`），写操作乐观更新本地并异步提交；
 * - 服务端读不到时继续用本地缓存，不阻塞 AI 识别配置；
 * - 老版本只存在本机的缓存（`robodog_ai_custom_labels` / `robodog_ai_label_notes`），
 *   首次同步发现服务端还是空的时自动上云一次，避免升级丢数据。
 *
 * 语义沿用之前：
 * - 自定义标签候选按「最近使用」倒序（最多展示 50 条）；
 * - 每个标签的说明只保留**最近一次保存**的那份，作为其它航点勾选该标签时的默认值；
 *   用户在某个航点改了说明只影响那个航点自己的动作；
 * - 删除标签 = 从共享字典移除（连带说明默认值；已写进各航点动作的说明不动）。
 */
import { computed, ref } from "vue";
import { aiLabelMemoryApi, type AiLabelMemoryItem } from "@/api/ops";
import { tokenStorage } from "@/api/http";

const CACHE_KEY = "robodog_ai_label_memory";
const LEGACY_LABELS_KEY = "robodog_ai_custom_labels";
const LEGACY_NOTES_KEY = "robodog_ai_label_notes";
const LABEL_MAX_CHARS = 64;
const NOTE_MAX_CHARS = 120;
const MAX_ROWS = 200;
/** 自定义标签候选列表展示上限（与旧版本一致） */
const CUSTOM_LABELS_MAX = 50;
/** 同一页面反复开弹窗不必每次都拉服务端 */
const FRESH_MS = 30_000;

export interface AiLabelMemoryEntry {
  label: string;
  note: string;
}

/** 解析旧版 localStorage（两个独立键）合并成统一列表 */
function loadLegacyEntries(): AiLabelMemoryEntry[] {
  const labelsRaw = JSON.parse(localStorage.getItem(LEGACY_LABELS_KEY) || "[]");
  const labels = Array.isArray(labelsRaw)
    ? labelsRaw
        .filter((item): item is string => typeof item === "string" && !!item.trim())
        .map(item => item.trim().slice(0, LABEL_MAX_CHARS))
    : [];
  const notesRaw = JSON.parse(localStorage.getItem(LEGACY_NOTES_KEY) || "[]");
  const noteList: { name: string; note: string }[] = Array.isArray(notesRaw)
    ? notesRaw
        .filter(item => item && typeof item === "object")
        .map(item => {
          const record = item as { name?: unknown; note?: unknown };
          return {
            name: String(record.name ?? "")
              .trim()
              .slice(0, LABEL_MAX_CHARS),
            note: String(record.note ?? "")
              .trim()
              .slice(0, NOTE_MAX_CHARS)
          };
        })
        .filter(item => item.name && item.note)
    : [];
  const noteMap = new Map<string, string>();
  for (const item of noteList) {
    const key = item.name.toLowerCase();
    if (!noteMap.has(key)) noteMap.set(key, item.note);
  }
  const out: AiLabelMemoryEntry[] = [];
  const seen = new Set<string>();
  for (const label of labels) {
    const key = label.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ label, note: noteMap.get(key) ?? "" });
  }
  for (const item of noteList) {
    const key = item.name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ label: item.name, note: item.note });
  }
  return out.slice(0, MAX_ROWS);
}

function loadCache(): AiLabelMemoryEntry[] {
  try {
    if (typeof localStorage === "undefined") return [];
    const raw = JSON.parse(localStorage.getItem(CACHE_KEY) || "null");
    if (Array.isArray(raw)) {
      const out: AiLabelMemoryEntry[] = [];
      const seen = new Set<string>();
      for (const item of raw) {
        if (!item || typeof item !== "object") continue;
        const record = item as { label?: unknown; note?: unknown };
        const label = String(record.label ?? "")
          .trim()
          .slice(0, LABEL_MAX_CHARS);
        const note = String(record.note ?? "")
          .trim()
          .slice(0, NOTE_MAX_CHARS);
        if (!label) continue;
        const key = label.toLowerCase();
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({ label, note });
        if (out.length >= MAX_ROWS) break;
      }
      return out;
    }
    const legacy = loadLegacyEntries();
    if (legacy.length) persistEntries(legacy);
    return legacy;
  } catch {
    return [];
  }
}

function persistEntries(list: AiLabelMemoryEntry[]) {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(CACHE_KEY, JSON.stringify(list));
    }
  } catch {
    /* 隐私模式 / 存满：缓存失败不影响本次使用 */
  }
}

const entries = ref<AiLabelMemoryEntry[]>(loadCache());

/** 自定义标签候选列表（最近使用在前） */
export const customLabelNames = computed(() =>
  entries.value.map(item => item.label).slice(0, CUSTOM_LABELS_MAX)
);

/**
 * 本地修改版本号：每次乐观更新自增。异步请求回来时如果版本号已经变了，
 * 说明期间用户又改过，不能用旧的服务端响应覆盖更新的本地状态。
 */
let revision = 0;
let lastSyncedAt = 0;
let hydrating: Promise<void> | null = null;

function persist() {
  persistEntries(entries.value);
}

function applyServer(list: AiLabelMemoryItem[]) {
  const out: AiLabelMemoryEntry[] = [];
  const seen = new Set<string>();
  for (const item of list ?? []) {
    if (!item || typeof item.label !== "string") continue;
    const label = item.label.trim().slice(0, LABEL_MAX_CHARS);
    const note = String(item.note ?? "")
      .trim()
      .slice(0, NOTE_MAX_CHARS);
    if (!label) continue;
    const key = label.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ label, note });
    if (out.length >= MAX_ROWS) break;
  }
  entries.value = out;
  persist();
}

function applyIfCurrent(list: AiLabelMemoryItem[], revAtStart: number) {
  if (revision !== revAtStart) return;
  applyServer(list);
}

/** 把旧版本存在本机的标签 / 说明一次性上传到服务端（仅服务端为空时） */
async function migrateLocalToServer(local: AiLabelMemoryEntry[], revAtStart: number) {
  const notes: Record<string, string> = {};
  for (const item of local) {
    if (item.note) notes[item.label] = item.note;
  }
  try {
    if (Object.keys(notes).length) {
      const afterNotes = await aiLabelMemoryApi.saveNotes(notes, { silent: true });
      if (revision !== revAtStart) return;
      applyServer(afterNotes);
    }
    // 从最久未使用的开始 touch，最终本地顺序（最近的在前）与服务端一致
    let latest: AiLabelMemoryItem[] | null = null;
    for (const item of [...local].reverse()) {
      latest = await aiLabelMemoryApi.touchLabel(item.label, { silent: true });
      if (revision !== revAtStart) return;
    }
    if (latest) applyServer(latest);
  } catch {
    /* 上传失败：保留本地缓存，下次再试 */
  }
}

async function hydrate(force: boolean) {
  if (!tokenStorage.get()) return;
  if (!force && lastSyncedAt && Date.now() - lastSyncedAt < FRESH_MS) return;
  if (hydrating) return hydrating;
  hydrating = (async () => {
    const revAtStart = revision;
    try {
      const list = await aiLabelMemoryApi.list({ silent: true });
      lastSyncedAt = Date.now();
      if (revision !== revAtStart) return;
      if (!list.length && entries.value.length) {
        // 服务端还是空的、本机有旧缓存 → 迁移上云（只做一次）
        await migrateLocalToServer(entries.value, revAtStart);
        return;
      }
      applyServer(list);
    } catch {
      /* 读不到服务端就用本地缓存兜底 */
    } finally {
      hydrating = null;
    }
  })();
  return hydrating;
}

/**
 * 拉取 / 刷新共享标签记忆（`force = true` 忽略 30s 新鲜度直接拉）。
 * 未登录 / 读不到时静默回退本地缓存，不抛错。
 */
export function ensureAiLabelMemory(force = false): Promise<void> {
  return hydrate(force) ?? Promise.resolve();
}

/** 某标签的默认说明（最近一次保存的）；没有返回空串 */
export function aiLabelNoteDefault(rawName: string): string {
  const key = rawName.trim().toLowerCase();
  if (!key) return "";
  return entries.value.find(item => item.label.toLowerCase() === key)?.note ?? "";
}

/** 记一个自定义标签（忽略大小写去重、置顶、保留已有说明），返回实际保存的写法 */
export function rememberAiCustomLabel(rawName: string): string {
  const text = rawName.trim().slice(0, LABEL_MAX_CHARS);
  if (!text) return "";
  const key = text.toLowerCase();
  const existing = entries.value.find(item => item.label.toLowerCase() === key);
  const label = existing?.label ?? text;
  const note = existing?.note ?? "";
  const rest = entries.value.filter(item => item.label.toLowerCase() !== key);
  entries.value = [{ label, note }, ...rest].slice(0, MAX_ROWS);
  persist();
  const rev = ++revision;
  void aiLabelMemoryApi
    .touchLabel(label, { silent: true })
    .then(list => applyIfCurrent(list, rev))
    .catch(() => {});
  return label;
}

/** 删除一个自定义标签（同时删除它的说明默认值） */
export function forgetAiCustomLabel(rawName: string) {
  const label = rawName.trim().slice(0, LABEL_MAX_CHARS);
  if (!label) return;
  const key = label.toLowerCase();
  const next = entries.value.filter(item => item.label.toLowerCase() !== key);
  if (next.length === entries.value.length) return;
  entries.value = next;
  persist();
  const rev = ++revision;
  void aiLabelMemoryApi
    .deleteLabel(label, { silent: true })
    .then(list => applyIfCurrent(list, rev))
    .catch(() => {});
}

/**
 * 保存一组标签说明（动作保存 / 实时视频开始或热更新成功时调用）：
 * 只记已勾选标签的非空说明（作为最近一次保存的默认值），空说明跳过。
 */
export function rememberAiLabelNotes(
  labels: string[] | null | undefined,
  notes: Record<string, string> | null | undefined
) {
  if (!notes || !labels?.length) return;
  const picked = new Set(labels);
  const outgoing: Record<string, string> = {};
  let next: AiLabelMemoryEntry[] | null = null;
  for (const [rawLabel, rawNote] of Object.entries(notes)) {
    if (!picked.has(rawLabel)) continue;
    const label = rawLabel.trim().slice(0, LABEL_MAX_CHARS);
    const note = String(rawNote ?? "")
      .trim()
      .slice(0, NOTE_MAX_CHARS);
    if (!label || !note) continue;
    outgoing[label] = note;
    if (next === null) next = [...entries.value];
    const key = label.toLowerCase();
    const index = next.findIndex(item => item.label.toLowerCase() === key);
    if (index >= 0) {
      next[index] = { ...next[index], note };
    } else {
      next.unshift({ label, note });
    }
  }
  const filtered: Record<string, string> = {};
  for (const [label, note] of Object.entries(outgoing)) {
    if (!note) continue;
    // 标签名按本地已有写法（大小写）发送，避免把已有标签名改掉大小写
    const existing = entries.value.find(
      item => item.label.toLowerCase() === label.toLowerCase()
    );
    filtered[existing?.label ?? label] = note;
  }
  if (!next || !Object.keys(filtered).length) return;
  entries.value = next.slice(0, MAX_ROWS);
  persist();
  const rev = ++revision;
  void aiLabelMemoryApi
    .saveNotes(filtered, { silent: true })
    .then(list => applyIfCurrent(list, rev))
    .catch(() => {});
}
