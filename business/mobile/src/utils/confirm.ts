import { reactive } from "vue";

interface ConfirmState {
  title: string;
  message: string;
  confirmText: string;
  danger: boolean;
  resolve: ((value: boolean) => void) | null;
}

export const confirmState = reactive<ConfirmState>({
  title: "",
  message: "",
  confirmText: "确定",
  danger: false,
  resolve: null
});

/** 全局二次确认（移动端 webview 的 window.confirm 样式不统一，用自绘弹窗） */
export function confirmAction(
  message: string,
  options: { title?: string; confirmText?: string; danger?: boolean } = {}
): Promise<boolean> {
  return new Promise(resolve => {
    confirmState.title = options.title ?? "请确认";
    confirmState.message = message;
    confirmState.confirmText = options.confirmText ?? "确定";
    confirmState.danger = options.danger ?? false;
    confirmState.resolve = resolve;
  });
}

export function settleConfirm(value: boolean) {
  const resolve = confirmState.resolve;
  confirmState.resolve = null;
  resolve?.(value);
}
