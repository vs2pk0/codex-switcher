import assert from "node:assert/strict";
import test from "node:test";
import type { PlatformAccount, PlatformQuota } from "../src/services/extensions.ts";
import {
  isPlatformAccountHidden,
  matchesPlatformAccountCategory,
  normalizePlatformRefreshMinutes,
  normalizePlatformSubscriptionDate,
  platformQuotaFailure,
  sortPlatformAccountRows,
  visibleCursorAccounts,
} from "../src/services/platformAccounts.ts";

function account(id: string, fields: Partial<PlatformAccount> = {}): PlatformAccount {
  return {
    id, name: null, email: null, plan: null, tags: [], updatedAt: null, quotaError: false, quotas: [],
    ...fields,
  };
}

function quota(fields: Partial<PlatformQuota>): PlatformQuota {
  return {
    label: "Quota", used: null, limit: null, balance: null, remainingPercent: null,
    resetAt: null, unit: null, unlimited: false, ...fields,
  };
}

test("额度刷新区分可重试的失败、需要重新授权和旧插件的通用错误", () => {
  assert.equal(platformQuotaFailure("unauthorized"), "Grok Build 额度验证失败，请重试");
  assert.equal(platformQuotaFailure("reauthorize"), "Grok Build 需要重新授权");
  assert.equal(platformQuotaFailure("network"), "网络连接失败，请稍后重试");
  assert.equal(platformQuotaFailure("forbidden"), "当前账号无权查看额度");
  assert.equal(platformQuotaFailure("rate_limited"), "请求过于频繁，请稍后重试");
  assert.equal(platformQuotaFailure(undefined), "未能刷新额度");
});

test("Grok Build 重新授权保留可用记录、当前标记和备注，不改原记录", () => {
  const stale = account("old", {
    cursorUserKey: "same", current: true, quotaError: true, quotaIssue: "reauthorize",
    pinned: true, nickname: "工作", tags: ["开发"], updatedAt: 100,
  });
  const valid = account("new", {
    cursorUserKey: "same", current: false, updatedAt: 50,
    quotas: ["套餐额度", "Auto", "API", "Sand"].map((label) => quota({ label, remainingPercent: 0 })),
  });
  for (const rows of [[stale, valid], [valid, stale]]) {
    const visible = visibleCursorAccounts(rows);
    assert.equal(visible.length, 1);
    assert.equal(visible[0].id, "new");
    assert.equal(visible[0].current, true);
    assert.equal(visible[0].pinned, true);
    assert.equal(visible[0].nickname, "工作");
    assert.deepEqual(visible[0].tags, ["开发"]);
    assert.equal(visible[0].quotaIssue, undefined);
    assert.deepEqual(visible[0].quotas, valid.quotas);
  }
  assert.equal(valid.current, false);
  assert.equal(stale.quotaError, true);
  assert.equal(visibleCursorAccounts([stale, { ...valid, pinned: false }])[0].pinned, false);
});

test("Grok Build 仅额度验证失败的登录优先于已失效副本", () => {
  const retry = account("retry", { cursorUserKey: "same", quotaIssue: "unauthorized", quotaError: true, updatedAt: 10 });
  const expired = account("expired", { cursorUserKey: "same", quotaIssue: "reauthorize", quotaError: true, updatedAt: 20 });
  const healthy = account("healthy", { cursorUserKey: "same", updatedAt: 5 });
  for (const rows of [[retry, expired], [expired, retry]]) {
    assert.deepEqual(visibleCursorAccounts(rows).map(({ id }) => id), ["retry"]);
    assert.deepEqual(visibleCursorAccounts([...rows, healthy]).map(({ id }) => id), ["healthy"]);
  }
});

test("Grok Build 旧插件只折叠同邮箱且明确过期的副本，身份冲突或多账号时分开", () => {
  const email = "name@example.test";
  const stale = account("old", { email: " Name@EXAMPLE.test ", quotaIssue: "reauthorize", quotaError: true, current: true });
  const active = account("new", { email, quotas: [quota({ remainingPercent: 64 })] });
  const other = account("other", { email });
  const visible = visibleCursorAccounts([active, stale]);
  assert.deepEqual(visible.map((row) => row.id), ["new"]);
  assert.equal(visible[0].current, true);
  assert.equal(visibleCursorAccounts([stale, active, other]).length, 3);
  assert.equal(visibleCursorAccounts([stale, other]).length, 2);
  assert.equal(visibleCursorAccounts([other, active]).length, 2);
  assert.equal(visibleCursorAccounts([{ ...stale, quotaIssue: "network" }, active]).length, 2);
  assert.equal(visibleCursorAccounts([{ ...stale, email: null }, { ...active, email: null }]).length, 2);
  assert.equal(visibleCursorAccounts([
    { ...stale, cursorUserKey: "first" }, { ...active, cursorUserKey: "second" },
  ]).length, 2);
});

function row(id: string, fields?: Partial<PlatformAccount>, subscriptionDate: string | null = null) {
  return { account: account(id, fields), subscriptionDate };
}

test("全部平台统一置顶和排序，同 ID 的不同平台账号保留各自的到期日", () => {
  const rows = [
    { ...row("same", { createdAt: 10 }, "2027-06-08"), platform: "cursor" },
    { ...row("same", { createdAt: 30 }, "2027-02-01"), platform: "windsurf" },
    { ...row("other", { createdAt: 5, pinned: true }), platform: "antigravity" },
  ];
  assert.deepEqual(sortPlatformAccountRows(rows, "created_at", "desc", "zh-CN", 0), [rows[2], rows[1], rows[0]]);
  assert.deepEqual(sortPlatformAccountRows(rows, "subscription", "desc", "zh-CN", 0), [rows[2], rows[0], rows[1]]);
  assert.equal(rows[0].platform, "cursor");
});

test("刷新后仍按创建时间排序，旧插件回退到更新时间且置顶优先", () => {
  const accounts = [
    row("older", { createdAt: 20, updatedAt: 900 }),
    row("newer", { createdAt: 60, updatedAt: 60 }),
    row("legacy", { updatedAt: 40 }),
    row("pinned", { createdAt: 10, pinned: true }),
  ];
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "created_at", "desc", "zh-CN", 0).map(({ account }) => account.id),
    ["pinned", "newer", "legacy", "older"],
  );
});

test("同周期用最低剩余值排序，未知额度排在已知额度后面", () => {
  const accounts = [
    row("withoutQuota"),
    row("legacy", { quotas: [quota({ id: "gemini:weekly", remainingPercent: 70 })] }),
    row("multiple", { quotas: [
      quota({ windowMinutes: 10080, remainingPercent: 99 }),
      quota({ windowMinutes: 10080, remainingPercent: 0 }),
      quota({ windowMinutes: 300, remainingPercent: 80 }),
    ] }),
  ];
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "weekly_quota", "asc", "zh-CN", 0).map(({ account }) => account.id),
    ["multiple", "legacy", "withoutQuota"],
  );
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "weekly_quota", "desc", "zh-CN", 0).map(({ account }) => account.id),
    ["legacy", "multiple", "withoutQuota"],
  );
});

test("恢复倒计时排序只考虑将来的重置时间", () => {
  const accounts = [
    row("expired", { quotas: [quota({ resetAt: 90 })] }),
    row("last", { quotas: [quota({ resetAt: 300 })] }),
    row("next", { quotas: [quota({ resetAt: 200 }), quota({ resetAt: 80 })] }),
  ];
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "quota_reset_countdown", "asc", "zh-CN", 100).map(({ account }) => account.id),
    ["next", "last", "expired"],
  );
});

test("按指定周期的重置时间排序，兼容旧版的额度标签", () => {
  const accounts = [
    row("shortOnly", { quotas: [quota({ windowMinutes: 300, resetAt: 200 })] }),
    row("weekLater", { quotas: [quota({ windowMinutes: 10080, resetAt: 500 })] }),
    row("weekSooner", { quotas: [
      quota({ label: "每周额度", resetAt: 400 }),
      quota({ windowMinutes: 300, resetAt: 300 }),
    ] }),
  ];
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "weekly_reset", "asc", "zh-CN", 100).map(({ account }) => account.id),
    ["weekSooner", "weekLater", "shortOnly"],
  );
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "hourly_reset", "desc", "zh-CN", 100).map(({ account }) => account.id),
    ["weekSooner", "shortOnly", "weekLater"],
  );
});

test("会员到期日只接受有效的日历日期", () => {
  assert.equal(normalizePlatformSubscriptionDate("2028-02-29"), "2028-02-29");
  for (const invalid of ["2026-02-29", "2026-04-31", "2026-12-3", "2026-12-03T00:00:00Z", "", null]) {
    assert.equal(normalizePlatformSubscriptionDate(invalid), null);
  }
});

test("按会员到期日排序时，额度重置时间不影响顺序", () => {
  const accounts = [
    row("undated", { quotas: [quota({ resetAt: 300 })] }),
    row("later", {}, "2027-01-02"),
    row("sooner", {}, "2026-12-31"),
  ];
  assert.deepEqual(
    sortPlatformAccountRows(accounts, "subscription", "desc", "zh-CN", 100).map(({ account }) => account.id),
    ["later", "sooner", "undated"],
  );
});

test("自动刷新间隔允许关闭并限制输入范围", () => {
  for (const disabled of [undefined, null, 0, -3, "5", Infinity, NaN]) {
    assert.equal(normalizePlatformRefreshMinutes(disabled), 0);
  }
  assert.equal(normalizePlatformRefreshMinutes(10), 10);
  assert.equal(normalizePlatformRefreshMinutes(10.8), 11);
  assert.equal(normalizePlatformRefreshMinutes(1_000_000), 518_400);
});

test("插件隐藏账号在默认列表和其他类别中不显示，但在已隐藏类别中可筛选到", () => {
  assert.equal(isPlatformAccountHidden(account("a"), false), false);
  assert.equal(isPlatformAccountHidden(account("a"), true), true);
  assert.equal(isPlatformAccountHidden(account("a", { hidden: false }), true), false);
  assert.equal(isPlatformAccountHidden(account("a", { hidden: true }), false), true);

  const categories = ["valid", "current", "plan:pro", "tag:主力"];
  // Visible account matches normal filters, never matches "hidden".
  assert.equal(matchesPlatformAccountCategory("all", false, categories), true);
  assert.equal(matchesPlatformAccountCategory("valid", false, categories), true);
  assert.equal(matchesPlatformAccountCategory("current", false, categories), true);
  assert.equal(matchesPlatformAccountCategory("plan:pro", false, categories), true);
  assert.equal(matchesPlatformAccountCategory("tag:主力", false, categories), true);
  assert.equal(matchesPlatformAccountCategory("hidden", false, categories), false);

  // Hidden account is excluded from default/normal filters, but visible under "hidden".
  assert.equal(matchesPlatformAccountCategory("all", true, categories), false);
  assert.equal(matchesPlatformAccountCategory("valid", true, categories), false);
  assert.equal(matchesPlatformAccountCategory("current", true, categories), false);
  assert.equal(matchesPlatformAccountCategory("plan:pro", true, categories), false);
  assert.equal(matchesPlatformAccountCategory("tag:主力", true, categories), false);
  assert.equal(matchesPlatformAccountCategory("hidden", true, categories), true);
});

test("Grok Build 合并重复记录时保留隐藏设置", () => {
  const stale = account("old", {
    cursorUserKey: "same", quotaError: true, quotaIssue: "reauthorize",
    pinned: false, hidden: true, updatedAt: 100,
  });
  const valid = account("new", {
    cursorUserKey: "same", updatedAt: 50,
    quotas: [quota({ label: "套餐额度", remainingPercent: 80 })],
  });
  const merged = visibleCursorAccounts([stale, valid]);
  assert.equal(merged.length, 1);
  assert.equal(merged[0].id, "new");
  assert.equal(merged[0].hidden, true);
});
