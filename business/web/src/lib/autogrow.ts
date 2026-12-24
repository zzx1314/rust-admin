/**
 * 自适应高度的多行文本框指令 `v-autogrow`。
 *
 * 默认按单行高度（与 `.input` 对齐）显示，内容换行后自动长高，超过上限改为内部滚动；
 * 这样「能写 500 字」的多行输入框在空着 / 一两行时不会占满整页。
 */
import type { Directive } from "vue";

/** 与 `.input` 一致的单行高度（px） */
const MIN_HEIGHT = 34;
/** 最多长到多高，再长内部滚动（px） */
const MAX_HEIGHT = 132;

function resize(el: HTMLTextAreaElement) {
  // 隐藏（抽屉没开 / v-if 还没挂出来）时量不出高度，等可见后的 updated / focus 再算
  if (!el.isConnected || !el.getClientRects().length) return;
  el.style.height = "auto";
  const border = el.offsetHeight - el.clientHeight;
  const natural = el.scrollHeight + border;
  const next = Math.max(MIN_HEIGHT, Math.min(MAX_HEIGHT, natural));
  el.style.height = `${next}px`;
  el.style.overflowY = natural > MAX_HEIGHT ? "auto" : "hidden";
}

export const vAutogrow: Directive<HTMLTextAreaElement> = {
  mounted(el) {
    el.addEventListener("input", () => resize(el));
    el.addEventListener("focus", () => resize(el));
    resize(el);
  },
  updated(el) {
    resize(el);
  },
};
