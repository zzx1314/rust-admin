/**
 * 自定义标签说明（`aiLabelNotes`）的默认值记忆（平台共享）。
 *
 * 云端 / 混合引擎的 AI 识别动作里，操作员会给自定义标签写「补充说明」（写进云端提示词
 * 作为判定依据）。同一个标签在不同航点 / 路线 / 页面反复配置时，说明**默认带出最近一次
 * 保存的那一份**；用户在某个航点改了说明只改那个航点自己的动作，不会回写别的航点。
 *
 * 数据落业务平台 `ai_label_memory`（全平台共享），浏览器 localStorage 仅缓存兜底；
 * 读写细节见 `useAiLabelMemory.ts`。
 */
import {
  aiLabelNoteDefault,
  ensureAiLabelMemory,
  rememberAiLabelNotes
} from "@/composables/useAiLabelMemory";

/** 某标签的默认说明（最近一次保存的）；没有返回空串 */
export function labelNoteDefault(name: string): string {
  return aiLabelNoteDefault(name);
}

/** 记一条标签说明（置顶 = 最近保存的，供其它航点默认带出）；空说明不记 */
export function rememberLabelNote(name: string, note: string) {
  rememberAiLabelNotes([name], { [name]: note });
}

/**
 * 保存一组说明（动作保存 / 实时视频开始或热更新成功时调用）：
 * 只记已勾选标签的非空说明，置顶为最近一次保存的默认值。
 */
export function rememberLabelNotes(
  labels: string[] | null | undefined,
  notes: Record<string, string> | null | undefined
) {
  rememberAiLabelNotes(labels, notes);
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
  void ensureAiLabelMemory();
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
