import type { CodexQuota } from "./types/codex";
import type { PlatformQuota } from "./services/extensions";

export type QuotaWindowKind = "hourly" | "weekly";

export interface QuotaWindowSnapshot {
  percentage: number;
  resetTime?: number;
}

export interface AdditionalQuotaWindowSnapshot {
  key: string;
  label: string;
  percentage: number;
  resetTime?: number;
  windowMinutes?: number;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

export interface CreditBalanceSnapshot {
  balance?: number;
  rawBalance?: string;
  unlimited: boolean;
}

/** Credits balance is separate from rate_limit_reset_credits (limit reset vouchers). */
export function creditBalance(quota: CodexQuota | null | undefined): CreditBalanceSnapshot | undefined {
  if (!isRecord(quota?.raw_data)) return undefined;
  const root = quota.raw_data;
  const data = isRecord(root.data) ? root.data : undefined;
  const credits = isRecord(root.credits) ? root.credits : isRecord(data?.credits) ? data.credits : undefined;
  if (!credits) return undefined;
  const raw = credits.balance;
  const rawBalance = typeof raw === "number" || typeof raw === "string" ? String(raw).trim() : "";
  // Null/blank/boolean balances are unknown, never a zero balance.
  const balance = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(rawBalance)
    ? Number(rawBalance) : NaN;
  return {
    unlimited: credits.unlimited === true,
    ...(Number.isFinite(balance) ? { balance, rawBalance } : {}),
  };
}

export function hasCreditBalance(quota: CodexQuota | null | undefined): boolean {
  const credits = creditBalance(quota);
  return Boolean(credits?.unlimited || (credits?.balance !== undefined && credits.balance !== 0));
}

export function formatCreditBalance(balance: number, locale: string): string {
  const formatter = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 });
  if (balance !== 0 && Math.abs(balance) < 0.01) {
    return `${balance > 0 ? "<" : ">"} ${formatter.format(balance > 0 ? 0.01 : -0.01)}`;
  }
  return formatter.format(balance);
}

export function quotaColor(value?: number): string {
  const percentage = value ?? 0;
  if (percentage >= 70) return "#22c55e";
  if (percentage >= 40) return "#f59e0b";
  return "#ef4444";
}

export function quotaProgressStyle(value?: number): Record<string, string> {
  const width = Number.isFinite(value) ? Math.max(0, Math.min(100, Number(value))) : 0;
  return { width: `${width}%`, background: quotaColor(value) };
}

export function quotaResetCountdown(resetAtMs: number, nowMs: number): string {
  const totalMinutes = Math.floor(Math.max(0, resetAtMs - nowMs) / 60_000);
  const days = Math.floor(totalMinutes / 1440);
  const hours = Math.floor((totalMinutes % 1440) / 60);
  const minutes = totalMinutes % 60;
  return days ? `${days}d ${hours}h ${minutes}m` : `${hours}h ${minutes}m`;
}

export function formatQuotaRefreshCountdown(remainingMs: number): string {
  const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const fields = hours > 0 ? [hours, minutes, seconds] : [minutes, seconds];
  return fields.map((value) => String(value).padStart(2, "0")).join(":");
}

const antigravityQuotaWindows = [
  { label: "Gemini 模型", weekly: "gemini:weekly", short: "gemini:5h" },
  { label: "Claude 和 GPT 模型", weekly: "claude:weekly", short: "claude:5h" },
] as const;

export function antigravityQuotaGroups(quotas: readonly Pick<PlatformQuota, "id" | "remainingPercent" | "resetAt">[]) {
  return antigravityQuotaWindows.flatMap(({ label, weekly, short }) => {
    const definitions = [[weekly, "每周额度"], [short, "5 小时额度"]] as const;
    const windows = definitions.flatMap(([id, windowLabel]) => {
      const quota = quotas.find((quota) => quota.id === id);
      if (!quota || quota.remainingPercent === null || !Number.isFinite(quota.remainingPercent)) return [];
      const { resetAt } = quota;
      return [{
        id,
        label: windowLabel,
        percentage: quota.remainingPercent,
        resetAt: resetAt !== null && Number.isFinite(new Date(resetAt).getTime()) ? resetAt : null,
      }];
    });
    return windows.length ? [{ label, windows }] : [];
  });
}

function isPositiveNumber(value: unknown): boolean {
  return typeof value === "number" && Number.isFinite(value) && value > 0;
}

function finiteNumber(value: unknown): number | undefined {
  const parsed = typeof value === "string" && value.trim() ? Number(value) : value;
  return typeof parsed === "number" && Number.isFinite(parsed) ? parsed : undefined;
}

function recordValue(
  record: Record<string, unknown>,
  snakeCaseKey: string,
  camelCaseKey: string,
): unknown {
  return record[snakeCaseKey] ?? record[camelCaseKey];
}

function additionalRateLimits(quota: CodexQuota): unknown[] {
  if (!isRecord(quota.raw_data)) return [];
  const nestedData = isRecord(quota.raw_data.data) ? quota.raw_data.data : undefined;
  const value =
    recordValue(quota.raw_data, "additional_rate_limits", "additionalRateLimits") ??
    (nestedData
      ? recordValue(nestedData, "additional_rate_limits", "additionalRateLimits")
      : undefined);
  return Array.isArray(value) ? value : [];
}

function additionalLimitLabel(limit: Record<string, unknown>): string {
  const value = recordValue(limit, "limit_name", "limitName");
  return typeof value === "string" ? value.trim().replace(/[-_]+/g, " ") : "";
}

export function additionalQuotaWindows(
  quota: CodexQuota | null | undefined,
): AdditionalQuotaWindowSnapshot[] {
  if (!quota) return [];

  const snapshots: AdditionalQuotaWindowSnapshot[] = [];
  additionalRateLimits(quota).forEach((value, limitIndex) => {
    if (!isRecord(value)) return;
    const label = additionalLimitLabel(value);
    const rateLimitValue = recordValue(value, "rate_limit", "rateLimit");
    if (!label || !isRecord(rateLimitValue)) return;

    (["primary", "secondary"] as const).forEach((slot) => {
      const windowValue = recordValue(
        rateLimitValue,
        `${slot}_window`,
        `${slot}Window`,
      );
      if (!isRecord(windowValue) || Object.keys(windowValue).length === 0) return;

      const usedPercentage = finiteNumber(
        recordValue(windowValue, "used_percent", "usedPercent"),
      );
      const remainingPercentage = finiteNumber(
        recordValue(windowValue, "remaining_percent", "remainingPercent"),
      );
      const percentage = remainingPercentage ??
        (usedPercentage === undefined ? undefined : 100 - usedPercentage);
      if (percentage === undefined) return;

      const windowSeconds = finiteNumber(
        recordValue(windowValue, "limit_window_seconds", "limitWindowSeconds"),
      );
      const resetTime = finiteNumber(recordValue(windowValue, "reset_at", "resetAt"));
      snapshots.push({
        key: `${limitIndex}:${label}:${slot}:${windowSeconds ?? "unknown"}`,
        label,
        percentage: Math.round(Math.max(0, Math.min(100, percentage)) * 10) / 10,
        ...(resetTime === undefined ? {} : { resetTime }),
        ...(windowSeconds && windowSeconds > 0
          ? { windowMinutes: Math.max(1, Math.round(windowSeconds / 60)) }
          : {}),
      });
    });
  });

  return snapshots;
}

function rawWindowPresence(
  quota: CodexQuota,
  kind: QuotaWindowKind,
): boolean | undefined {
  if (!isRecord(quota.raw_data)) return undefined;
  const nestedData = isRecord(quota.raw_data.data) ? quota.raw_data.data : undefined;
  const rateLimit = isRecord(quota.raw_data.rate_limit)
    ? quota.raw_data.rate_limit
    : isRecord(nestedData?.rate_limit)
      ? nestedData.rate_limit
      : undefined;
  if (!rateLimit) return undefined;
  const key = kind === "hourly" ? "primary_window" : "secondary_window";
  if (!(key in rateLimit)) return undefined;
  const window = rateLimit[key];
  return isRecord(window) && Object.keys(window).length > 0;
}

export function hasQuotaWindow(
  quota: CodexQuota | null | undefined,
  kind: QuotaWindowKind,
): boolean {
  if (!quota) return false;
  if (kind === "hourly") {
    if (quota.hourly_window_present === false) return false;
    const rawPresent = rawWindowPresence(quota, kind);
    if (rawPresent !== undefined) return rawPresent;
    return isPositiveNumber(quota.hourly_window_minutes)
      || isPositiveNumber(quota.hourly_reset_time);
  }
  if (quota.weekly_window_present === false) return false;
  const rawPresent = rawWindowPresence(quota, kind);
  if (rawPresent !== undefined) return rawPresent;
  return isPositiveNumber(quota.weekly_window_minutes)
    || isPositiveNumber(quota.weekly_reset_time);
}

export function hasAnyQuotaWindow(quota: CodexQuota | null | undefined): boolean {
  return hasQuotaWindow(quota, "hourly") || hasQuotaWindow(quota, "weekly");
}

export function quotaWindowForMinutes(
  quota: CodexQuota | null | undefined,
  targetMinutes: number,
): QuotaWindowSnapshot | undefined {
  if (!quota) return undefined;
  if (hasQuotaWindow(quota, "hourly") && quota.hourly_window_minutes === targetMinutes) {
    return {
      percentage: quota.hourly_percentage,
      resetTime: quota.hourly_reset_time,
    };
  }
  if (hasQuotaWindow(quota, "weekly") && quota.weekly_window_minutes === targetMinutes) {
    return {
      percentage: quota.weekly_percentage,
      resetTime: quota.weekly_reset_time,
    };
  }
  return undefined;
}

export interface QuotaListStackInput {
  accountId: string;
  windows: Array<{ key: string; label: string; percentage: number; resetTime?: number; windowMinutes?: number }>;
}

export interface StackedQuotaBucket {
  key: string;
  label: string;
  percentage: number;
  accountCount: number;
  windowMinutes?: number;
  resetTime?: number;
}

/** 叠加显示：把同一窗口的额度百分比跨账号相加。
 * 5h / 周 / 30 天按窗口时长分桶，避免 Free 月额度与 Plus 5h 混成一行；
 * 任一账号有该窗口就显示（不再要求全部账号共有）。命名窗口即使周期相同也不与基础窗口合并。 */
export function stackQuotaAccounts(accounts: QuotaListStackInput[]): StackedQuotaBucket[] {
  const contributors = accounts.filter((account) => account.windows.length > 0);
  if (!contributors.length) return [];
  const buckets = new Map<
    string,
    { percentage: number; accountIds: Set<string>; windowMinutes?: number; label: string; resetTime?: number }
  >();
  for (const account of contributors) {
    for (const window of account.windows) {
      const key = quotaStackKey(window);
      const bucket = buckets.get(key) ?? {
        percentage: 0,
        accountIds: new Set<string>(),
        windowMinutes: window.windowMinutes,
        label: window.label,
        resetTime: undefined,
      };
      bucket.percentage += window.percentage;
      bucket.accountIds.add(account.accountId);
      if (window.resetTime !== undefined) {
        bucket.resetTime = bucket.resetTime === undefined
          ? window.resetTime
          : Math.min(bucket.resetTime, window.resetTime);
      }
      buckets.set(key, bucket);
    }
  }
  return [...buckets.entries()]
    .map(([key, bucket]) => ({
      key,
      label: bucket.label,
      percentage: Math.round(bucket.percentage * 10) / 10,
      accountCount: bucket.accountIds.size,
      windowMinutes: bucket.windowMinutes,
      resetTime: bucket.resetTime,
    }))
    .sort((left, right) => {
      const leftRank = quotaStackSortRank(left.key, left.windowMinutes);
      const rightRank = quotaStackSortRank(right.key, right.windowMinutes);
      return leftRank - rightRank || left.label.localeCompare(right.label, "zh");
    });
}

function quotaStackKey(window: QuotaListStackInput["windows"][number]): string {
  // 同一 key 但窗口时长不同（5h vs 30 天）必须分开，否则叠加后只剩一行「30 天」。
  if (window.key === "hourly" || window.key === "weekly") {
    return `${window.key}:${window.windowMinutes ?? "unknown"}`;
  }
  return `named:${window.label}:${window.windowMinutes ?? "unknown"}`;
}

function quotaStackSortRank(key: string, windowMinutes?: number): number {
  if (key.startsWith("hourly:")) return windowMinutes ?? 300;
  if (key.startsWith("weekly:")) return 100_000 + (windowMinutes ?? 10_080);
  return 1_000_000 + (windowMinutes ?? Number.MAX_SAFE_INTEGER);
}
