/**
 * 云端 / 混合引擎的用户自定义识别标签（平台共享记忆）。
 *
 * 本地 RKNN 模型的类别由模型包 `labels.txt` 固定，不能凭空加；云端 / 混合模式走
 * 视觉大模型，提示词按类别清单生成，允许操作员额外输入板端模型包之外的标签。
 * 输入过的标签存到业务平台 `ai_label_memory`（全平台登录用户共享），浏览器
 * localStorage 只做缓存 / 离线兜底；读写细节见 `useAiLabelMemory.ts`。
 */
import {
  customLabelNames,
  ensureAiLabelMemory,
  forgetAiCustomLabel,
  rememberAiCustomLabel
} from "@/composables/useAiLabelMemory";

export function useCustomLabels() {
  void ensureAiLabelMemory();
  /** 记一条自定义标签（trim、忽略大小写去重、置顶），返回实际保存的写法 */
  function remember(name: string): string {
    return rememberAiCustomLabel(name);
  }

  /** 从共享字典里删掉一条（下次不再出现；已写进动作的标签 / 说明不动） */
  function forget(name: string) {
    forgetAiCustomLabel(name);
  }

  return { customLabels: customLabelNames, remember, forget };
}
