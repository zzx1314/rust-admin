/**
 * 云端 / 混合引擎的用户自定义识别标签（localStorage 记忆）。
 *
 * 本地 RKNN 模型的类别由模型包 `labels.txt` 固定；云端 / 混合走视觉大模型，
 * 提示词按类别清单生成，允许额外输入模型包之外的标签。
 * 与桌面端 `web/src/composables/useCustomLabels.ts` 同一份 key / 规则：
 * `robodog_ai_custom_labels`，JSON 字符串数组，最近使用在前，最多 50 条，忽略大小写去重。
 */
import { ref } from "vue";

const STORE = "robodog_ai_custom_labels";
const MAX = 50;

function load(): string[] {
  try {
    if (typeof localStorage === "undefined") return [];
    const raw = JSON.parse(localStorage.getItem(STORE) || "[]");
    if (!Array.isArray(raw)) return [];
    return raw
      .filter((item): item is string => typeof item === "string" && !!item.trim())
      .slice(0, MAX);
  } catch {
    return [];
  }
}

const customLabels = ref<string[]>(load());

function persist() {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(STORE, JSON.stringify(customLabels.value));
    }
  } catch {
    /* 隐私模式 / 存满：记忆失败不影响本次使用 */
  }
}

export function useCustomLabels() {
  /** 记一条自定义标签（trim、忽略大小写去重、置顶），返回实际保存的写法 */
  function remember(name: string): string {
    const text = name.trim().slice(0, 64);
    if (!text) return "";
    const existing = customLabels.value.find(
      item => item.toLowerCase() === text.toLowerCase()
    );
    const value = existing ?? text;
    customLabels.value = [value, ...customLabels.value.filter(item => item !== value)].slice(
      0,
      MAX
    );
    persist();
    return value;
  }

  /** 从历史里删掉一条（下次不再出现） */
  function forget(name: string) {
    const next = customLabels.value.filter(item => item !== name);
    if (next.length === customLabels.value.length) return;
    customLabels.value = next;
    persist();
  }

  return { customLabels, remember, forget };
}
