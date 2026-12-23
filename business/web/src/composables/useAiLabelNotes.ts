/**
 * 自定义标签说明（`aiLabelNotes`）的全局记忆（浏览器 localStorage）。
 *
 * 云端 / 混合引擎的 AI 识别动作里，操作员会给自定义标签写「补充说明」（写进云端提示词
 * 作为判定依据）。同一个标签在不同航点 / 路线 / 页面反复配置时，说明**默认带出最近一次
 * 保存的那一份**；用户在某个航点改了说明只改那个航点自己的动作，不会回写别的航点。
 *
 * 位置：`robodog_ai_label_notes`，JSON 数组 `[{ name, note }]`，最近保存的在前，
 * 最多 100 条；标签名忽略大小写匹配（保留最近一次保存的写法），空说明不记。
 */
import { ref } from "vue";

const STORE = "robodog_ai_label_notes";
const MAX = 100;
const NOTE_MAX = 120;

export interface AiLabelNoteMemory {
  name: string;
  note: string;
}

function load(): AiLabelNoteMemory[] {
  try {
    if (typeof localStorage === "undefined") return [];
    const raw = JSON.parse(localStorage.getItem(STORE) || "[]");
    if (!Array.isArray(raw)) return [];
    const out: AiLabelNoteMemory[] = [];
    const seen = new Set<string>();
    for (const item of raw) {
      if (!item || typeof item !== "object") continue;
      const name = String((item as { name?: unknown }).name ?? "")
        .trim()
        .slice(0, 64);
      const note = String((item as { note?: unknown }).note ?? "")
        .trim()
        .slice(0, NOTE_MAX);
      if (!name || !note) continue;
      const key = name.toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      out.push({ name, note });
      if (out.length >= MAX) break;
    }
    return out;
  } catch {
    return [];
  }
}

const memories = ref<AiLabelNoteMemory[]>(load());

function persist() {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(STORE, JSON.stringify(memories.value));
    }
  } catch {
    /* 隐私模式 / 存满：记忆失败不影响本次使用 */
  }
}

/** 某标签的默认说明（最近一次保存的）；没有返回空串 */
export function labelNoteDefault(name: string): string {
  const key = name.trim().toLowerCase();
  if (!key) return "";
  return memories.value.find(item => item.name.toLowerCase() === key)?.note ?? "";
}

/** 记一条标签说明（置顶 = 最近保存的，供其它航点默认带出）；空说明不记 */
export function rememberLabelNote(name: string, note: string) {
  const label = name.trim().slice(0, 64);
  if (!label) return;
  const text = note.trim().slice(0, NOTE_MAX);
  const key = label.toLowerCase();
  const rest = memories.value.filter(item => item.name.toLowerCase() !== key);
  memories.value = text ? [{ name: label, note: text }, ...rest].slice(0, MAX) : rest;
  persist();
}

/**
 * 保存一组说明（动作保存 / 实时视频开始或热更新成功时调用）：
 * 只记已勾选标签的非空说明，置顶为最近一次保存的默认值。
 */
export function rememberLabelNotes(
  labels: string[] | null | undefined,
  notes: Record<string, string> | null | undefined
) {
  if (!notes || !labels?.length) return;
  const picked = new Set(labels);
  for (const [name, note] of Object.entries(notes)) {
    if (!picked.has(name)) continue;
    if (!String(note ?? "").trim()) continue;
    rememberLabelNote(name, String(note));
  }
}

/** 删除自定义标签时连带清掉它的默认说明 */
export function forgetLabelNote(name: string) {
  const key = name.trim().toLowerCase();
  if (!key) return;
  const next = memories.value.filter(item => item.name.toLowerCase() !== key);
  if (next.length === memories.value.length) return;
  memories.value = next;
  persist();
}

/**
 * 给已勾选且**没有说明**的标签补默认说明（已有非空说明绝不覆盖）。
 * - `only` 限定本次要补的标签（比如刚勾选 / 新添加的那几个）；不传 = 所有已勾选标签。
 * - 返回新对象；没有任何补写时返回 `null`，调用方据此跳过赋值。
 */
export function fillLabelNoteDefaults(
  labels: string[],
  notes: Record<string, string>,
  only?: string[]
): Record<string, string> | null {
  const checked = new Set(labels);
  const targets = only?.length ? only : labels;
  let out: Record<string, string> | null = null;
  for (const name of targets) {
    if (!checked.has(name)) continue;
    const current = notes[name] ?? "";
    if (current.trim()) continue;
    const fallback = labelNoteDefault(name);
    if (!fallback || current === fallback) continue;
    out ??= { ...notes };
    out[name] = fallback;
  }
  return out;
}
