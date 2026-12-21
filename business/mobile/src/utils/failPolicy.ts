/**
 * 航点异常策略：与 `business/web/src/utils/failPolicy.ts`、服务端
 * `domain/waypoint.rs` 同一份口径（`routeData.points[].onFail` 存中文短句）。
 */
export type FailMode = "skip" | "retry" | "abort";

export interface FailPolicy {
  mode: FailMode;
  retries: number;
}

export const FAIL_MAX_RETRIES = 5;

export const FAIL_POLICY_OPTIONS: { value: FailMode; label: string }[] = [
  { value: "skip", label: "跳过继续" },
  { value: "retry", label: "重试 N 次" },
  { value: "abort", label: "终止任务" }
];

function clampRetries(value: unknown): number {
  const n = Math.round(Number(value));
  if (!Number.isFinite(n) || n <= 0) return 1;
  return Math.min(FAIL_MAX_RETRIES, Math.max(1, n));
}

export function parseFailPolicy(raw?: string | null): FailPolicy {
  const text = String(raw ?? "").trim();
  if (text.includes("跳过")) return { mode: "skip", retries: 0 };
  if (text.includes("重试")) {
    const digits = text.match(/(\d+)/);
    return { mode: "retry", retries: clampRetries(digits ? Number(digits[1]) : 1) };
  }
  return { mode: "abort", retries: 0 };
}

export function formatFailPolicy(mode: FailMode, retries?: number): string {
  if (mode === "skip") return "跳过继续";
  if (mode === "retry") return `重试 ${clampRetries(retries)} 次`;
  return "终止任务";
}
