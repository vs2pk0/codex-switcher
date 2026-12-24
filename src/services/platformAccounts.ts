import type { PlatformAccount, PlatformQuota } from "./extensions";

export const platformSortLabels = {
  created_at: "按创建时间",
  updated_at: "按更新时间",
  weekly_quota: "按周配额",
  hourly_quota: "按5小时配额",
  quota_reset_countdown: "按额度恢复倒计时",
  tags: "按标签",
  weekly_reset: "按周配额重置时间",
  hourly_reset: "按5小时配额重置时间",
  subscription: "按订阅有效期",
} as const;

type PlatformSortMode = keyof typeof platformSortLabels;
export const platformPageSizes = [20, 50, 100, 200] as const;
export const platformRefreshScopes = ["current", "list"] as const;
export type PlatformRefreshScope = (typeof platformRefreshScopes)[number];
export const platformRefreshMaxMinutes = 518_400;

export interface PlatformAccountPreferences {
  sortMode: PlatformSortMode;
  sortDirection: "asc" | "desc";
  pageSize: number;
  viewMode: "card" | "list";
  subscriptionDates: Record<string, string>;
  hiddenAccounts: Record<string, boolean>;
  refreshMinutes: Record<PlatformRefreshScope, number>;
}

const preferencesKey = "codex-switcher:platform-accounts-preferences";

function cursorRecordRank(row: PlatformAccount): number {
  if (row.quotaIssue === "reauthorize") return 0;
  return row.quotaError ? 1 : 2;
}

function combineCursorRecords(a: PlatformAccount, b: PlatformAccount): PlatformAccount {
  const order = cursorRecordRank(b) - cursorRecordRank(a)
    || (b.updatedAt ?? 0) - (a.updatedAt ?? 0)
    || b.quotas.length - a.quotas.length
    || Number(!!b.current) - Number(!!a.current);
  const [active, previous] = order > 0 ? [b, a] : [a, b];
  return {
    ...active,
    current: active.current || previous.current,
    // The plugin supplies pinned and phone together whenever a record has its own notes.
    ...(active.pinned === undefined && previous.pinned !== undefined ? {
      nickname: previous.nickname,
      tags: previous.tags,
      phone: previous.phone,
      pinned: previous.pinned,
      hidden: previous.hidden,
    } : {}),
  };
}

/** Keep the originals for subsequent updates. Actions always use the working record's ID. */
export function visibleCursorAccounts(rows: PlatformAccount[]): PlatformAccount[] {
  const groups = new Map<string, PlatformAccount>();
  for (const row of rows) {
    const key = row.cursorUserKey ? `user:${row.cursorUserKey}` : `record:${row.id}`;
    const previous = groups.get(key);
    groups.set(key, previous ? combineCursorRecords(previous, row) : row);
  }

  // Older workers have no user key. Only hide an expired copy when exactly
  // one other record has working quota for that address. Never write by email.
  const byEmail = new Map<string, [string, PlatformAccount][]>();
  for (const entry of groups) {
    const [, row] = entry;
    const email = row.email?.trim().toLowerCase();
    if (!email || !/^[^@\s*]+@[^@\s*]+$/.test(email)) continue;
    const entries = byEmail.get(email) ?? [];
    entries.push(entry);
    byEmail.set(email, entries);
  }
  for (const entries of byEmail.values()) {
    if (entries.length !== 2) continue;
    const [first, second] = entries;
    const [[staleKey, stale], [activeKey, active]] = first[1].quotaIssue === "reauthorize"
      ? [first, second] : [second, first];
    if (stale.cursorUserKey && active.cursorUserKey) continue;
    if (stale.quotaIssue !== "reauthorize" || active.quotaError || !active.quotas.length) continue;
    groups.delete(staleKey);
    if (stale.current) groups.set(activeKey, { ...active, current: true });
  }
  return [...groups.values()];
}

export function platformQuotaFailure(issue: PlatformAccount["quotaIssue"]): string {
  switch (issue) {
    case "unauthorized": return "Grok Build 额度验证失败，请重试";
    case "reauthorize": return "Grok Build 需要重新授权";
    case "network": return "网络连接失败，请稍后重试";
    case "forbidden": return "当前账号无权查看额度";
    case "rate_limited": return "请求过于频繁，请稍后重试";
    default: return "未能刷新额度";
  }
}

export function normalizePlatformRefreshMinutes(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.min(platformRefreshMaxMinutes, Math.max(0, Math.round(value)))
    : 0;
}

export function normalizePlatformSubscriptionDate(value: unknown): string | null {
  if (typeof value !== "string" || !/^[1-9]\d{3}-\d{2}-\d{2}$/.test(value)) return null;
  const date = new Date(`${value}T00:00:00Z`);
  return Number.isFinite(date.getTime()) && date.toISOString().startsWith(value) ? value : null;
}

export function isPlatformAccountHidden(
  account: Pick<PlatformAccount, "hidden">,
  localHidden?: boolean,
): boolean {
  if (account.hidden !== undefined) return Boolean(account.hidden);
  return Boolean(localHidden);
}

export function matchesPlatformAccountCategory(
  filter: string,
  hidden: boolean,
  rowCategories: readonly string[],
): boolean {
  if (filter === "hidden") return hidden;
  if (hidden) return false;
  return filter === "all" || rowCategories.includes(filter);
}

export function readPlatformAccountPreferences(): PlatformAccountPreferences {
  const defaults: PlatformAccountPreferences = {
    sortMode: "created_at",
    sortDirection: "desc",
    pageSize: 50,
    viewMode: "card",
    subscriptionDates: {},
    hiddenAccounts: {},
    refreshMinutes: { current: 0, list: 0 },
  };
  try {
    const stored = JSON.parse(localStorage.getItem(preferencesKey) ?? "null") as Partial<PlatformAccountPreferences> | null;
    const mode = stored?.sortMode;
    const pageSize = platformPageSizes.find((size) => size === stored?.pageSize);
    return {
      sortMode: mode && Object.hasOwn(platformSortLabels, mode) ? mode : defaults.sortMode,
      sortDirection: stored?.sortDirection === "asc" ? "asc" : defaults.sortDirection,
      pageSize: pageSize ?? defaults.pageSize,
      viewMode: stored?.viewMode === "list" ? "list" : defaults.viewMode,
      subscriptionDates: Object.fromEntries(
        Object.entries(stored?.subscriptionDates ?? {}).filter(([, date]) => normalizePlatformSubscriptionDate(date)),
      ),
      hiddenAccounts: Object.fromEntries(
        Object.entries(stored?.hiddenAccounts ?? {}).filter(([, flag]) => flag === true),
      ),
      refreshMinutes: {
        current: normalizePlatformRefreshMinutes(stored?.refreshMinutes?.current),
        list: normalizePlatformRefreshMinutes(stored?.refreshMinutes?.list),
      },
    };
  } catch {
    return defaults;
  }
}

export function savePlatformAccountPreferences(preferences: PlatformAccountPreferences): void {
  try {
    localStorage.setItem(preferencesKey, JSON.stringify(preferences));
  } catch {
    // The preferences can still be used for the current session.
  }
}

const legacyQuotaMinutes: Record<string, number> = {
  "gemini:weekly": 10080,
  "claude:weekly": 10080,
  "gemini:5h": 300,
  "claude:5h": 300,
  "周额度": 10080,
  "每周额度": 10080,
  "7 天": 10080,
  "5 小时": 300,
};

function quotaMinimum(
  quotas: PlatformQuota[],
  value: (quota: PlatformQuota) => number | null,
): number | null {
  let minimum: number | null = null;
  for (const quota of quotas) {
    const amount = value(quota);
    if (amount !== null && Number.isFinite(amount) && (minimum === null || amount < minimum)) {
      minimum = amount;
    }
  }
  return minimum;
}

function quotaWindowMinutes(quota: PlatformQuota): number | undefined {
  return quota.windowMinutes ?? legacyQuotaMinutes[quota.id ?? quota.label];
}

export function sortPlatformAccountRows<T extends { account: PlatformAccount; subscriptionDate: string | null }>(
  rows: readonly T[],
  mode: PlatformSortMode,
  direction: PlatformAccountPreferences["sortDirection"],
  locale: string,
  nowMs: number,
): T[] {
  function sortValue({ account, subscriptionDate }: T): number | string | null {
    switch (mode) {
      case "created_at":
        return account.createdAt ?? account.updatedAt;
      case "updated_at":
        return account.updatedAt;
      case "weekly_quota":
      case "hourly_quota": {
        const windowMinutes = mode === "weekly_quota" ? 10080 : 300;
        return quotaMinimum(account.quotas, (quota) =>
          quotaWindowMinutes(quota) === windowMinutes ? quota.remainingPercent : null,
        );
      }
      case "weekly_reset":
      case "hourly_reset": {
        const windowMinutes = mode === "weekly_reset" ? 10080 : 300;
        return quotaMinimum(account.quotas, (quota) =>
          quotaWindowMinutes(quota) === windowMinutes ? quota.resetAt : null,
        );
      }
      case "quota_reset_countdown":
        return quotaMinimum(account.quotas, (quota) =>
          quota.resetAt !== null && quota.resetAt > nowMs ? quota.resetAt : null,
        );
      case "tags":
        return account.tags.find((tag) => tag.trim()) ?? null;
      case "subscription":
        return subscriptionDate;
    }
  }

  const multiplier = direction === "asc" ? 1 : -1;
  return rows.map((row) => ({ row, value: sortValue(row) }))
    .sort((a, b) => {
      const pinned = Number(Boolean(b.row.account.pinned)) - Number(Boolean(a.row.account.pinned));
      if (pinned) return pinned;
      if ((a.value === null) !== (b.value === null)) return a.value === null ? 1 : -1;
      const difference = typeof a.value === "number" && typeof b.value === "number"
        ? a.value - b.value
        : String(a.value).localeCompare(String(b.value), locale);
      return difference * multiplier || a.row.account.id.localeCompare(b.row.account.id);
    })
    .map(({ row }) => row);
}
