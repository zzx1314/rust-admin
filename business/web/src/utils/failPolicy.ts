/**
 * 航点「异常策略」：本体没能完成这个航点时的处理方式。
 *
 * 存在航点的 `onFail` 字段里（`routeData.points[].onFail`，中文短句，
 * 与历史数据里已经存在的 `"跳过继续"` / `"重试 2 次"` 同一份口径）：
 *
 * - `跳过继续` = 不跑这个航点，从下一个航点接着跑；
 * - `重试 N 次` = 从断点重跑这个航点（含前往它的那一段）最多 N 次；
 * - `终止任务` = 任务直接报「异常」等人工处理（**缺省行为**，升级不改场上表现）。
 *
 * 真正执行策略的是**业务平台**（`business/server/src/gateway/tasks.rs::
 * maybe_auto_redispatch`）：它按「断点 + 异常策略」把任务重新下发一次，
 * 载荷带 `startIndex`，与人工「从断点继续」完全同一条路径。客户端 / 板端
 * 不解析这个字段。
 *
 * 为什么不放在动作上：策略是**航点级**的（「这个点没到怎么办」），
 * 与到点动作（拍照 / 识别 / 录像）无关，一个点只该有一个口径。
 */

/** 三种策略 */
export type FailMode = "skip" | "retry" | "abort";

export interface FailPolicy {
  mode: FailMode;
  /** 仅 `retry` 有意义：这个点最多重跑几次（1~{@link FAIL_MAX_RETRIES}） */
  retries: number;
}

/** 重试次数上限：与平台 `waypoint::MAX_RETRIES` 一致，防止一个点把电量跑光 */
export const FAIL_MAX_RETRIES = 5;

/** 下拉选项（`retry` 的 N 由输入框单独给） */
export const FAIL_POLICY_OPTIONS: { value: FailMode; label: string }[] = [
  { value: "skip", label: "跳过继续" },
  { value: "retry", label: "重试 N 次" },
  { value: "abort", label: "终止任务" }
];

function clampRetries(value: unknown): number {
  const number = Math.round(Number(value));
  if (!Number.isFinite(number) || number <= 0) return 1;
  return Math.min(FAIL_MAX_RETRIES, Math.max(1, number));
}

/**
 * 解析航点的 `onFail`。
 *
 * 容错口径（历史数据是手填的，字段从来没被校验过）：
 * - 含「跳过」→ `skip`；
 * - 含「重试」→ `retry`，N 取里面的数字（`"重试 2 次"` → 2；没有数字 → 1）；
 * - 其余（`终止任务` / 老的 `中止路线` / `人工接管` / 空 / 认不出来）→ `abort`。
 *
 * **缺省就是 `abort`**：字段是 2026-11 才真正接上消费方的，不能让「没配」的航点
 * 在升级当天开始自己跳过。
 */
export function parseFailPolicy(raw?: string | null): FailPolicy {
  const text = String(raw ?? "").trim();
  if (text.includes("跳过")) return { mode: "skip", retries: 0 };
  if (text.includes("重试")) {
    const digits = text.match(/(\d+)/);
    const retries = clampRetries(digits ? Number(digits[1]) : 1);
    return { mode: "retry", retries };
  }
  return { mode: "abort", retries: 0 };
}

/** 反解成落库的短句（`saveAction` / 属性面板写回 `onFail` 都用它） */
export function formatFailPolicy(mode: FailMode, retries?: number): string {
  switch (mode) {
    case "skip":
      return "跳过继续";
    case "retry":
      return `重试 ${clampRetries(retries)} 次`;
    default:
      return "终止任务";
  }
}

/** 卡片 / 执行时序上的展示文案：`跳过继续` / `重试 3 次` / `终止任务` */
export function failPolicyLabel(raw?: string | null): string {
  const policy = parseFailPolicy(raw);
  return formatFailPolicy(policy.mode, policy.retries);
}

/** 策略的一句话说明（属性面板上给现场看，不要只有下拉选项） */
export function failPolicyHint(raw?: string | null): string {
  const policy = parseFailPolicy(raw);
  switch (policy.mode) {
    case "skip":
      return "本体没能完成这个航点（规划失败 / 到点作业失败）时跳过它，从下一个航点接着跑；时间线会记一条「已跳过」。";
    case "retry":
      return `没能完成时从这个航点重跑，最多 ${policy.retries} 次（每次间隔约 20 s，含重新载图定位）；用完了按「终止任务」处理。`;
    default:
      return "没能完成时任务直接报「异常」，等人工处理（可在任务详情「从断点继续」）。";
  }
}
