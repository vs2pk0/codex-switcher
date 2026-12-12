import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import { reactive } from "vue";

const app = readFileSync(new URL("../src/App.vue", import.meta.url), "utf8");
function between(start: string, end: string, source = app): string {
  const from = source.indexOf(start);
  const to = source.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return source.slice(from, to);
}

function compile(source: string, context: object) {
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  return runInNewContext(code, context, { timeout: 2_000 });
}

test("设置读取前、时间未变或应用已退出时，不安排倒计时写入", () => {
  let writes = 0;
  const context = {
    appUnmounted: false, settingsReady: false, settings: {}, nextQuotaRefreshAt: { value: 0 },
    countdownSettingsPersistTimer: undefined,
    window: { setTimeout() { return ++writes; }, clearTimeout() {} },
  };
  const schedule = compile(between("function scheduleCountdownSettingsPersist(", "function isApiKeyAccount(")
    + "\nsetQuotaNextRefreshAt", context);
  schedule(100);
  assert.equal(writes, 0);
  context.settingsReady = true;
  schedule(200);
  schedule(200);
  assert.equal(writes, 1);
  context.appUnmounted = true;
  schedule(300);
  assert.equal(writes, 1);
});

test("预约任务领取为空、重复或失败时不忙等，其他任务照常执行", async () => {
  let now = 500;
  const makeTask = (id: string, scheduledAt: number) => ({ id, scheduledAt, status: "scheduled" });
  const tasks = [makeTask("ok", 3), makeTask("wait", 1), makeTask("wait", 1), makeTask("error", 2)];
  const calls: string[] = [];
  const completed: string[] = [];
  const state = { scheduledResets: tasks };
  const run = compile(between("async function runDueResetTasks(", "function isFreePlanAccount(") +
    "\nrunDueResetTasks", {
    Date: { now: () => now },
    resetExecutionRunning: false, resetRetryAfter: new Map(), appUnmounted: false,
    resetState: { value: state },
    runResetStateMutation: (claim: () => Promise<unknown>) => claim(),
    async claimCodexScheduledReset(id: string) {
      calls.push(id);
      if (calls.length > 10 || id === "error") throw new Error("failed");
      const task = id === "ok" ? tasks[0] : null;
      if (task) task.status = "running";
      return { task, state };
    },
    async executeScheduledReset(task: { id: string }) { completed.push(task.id); },
    Message: { error() {} }, formatTranslatedText: String, errorText: String,
  });
  await Promise.all([run(), run()]);
  assert.deepEqual(calls, ["wait", "error", "ok"]);
  assert.deepEqual(completed, ["ok"]);
  now += 29_999;
  await run();
  assert.equal(calls.length, 3);
  now++;
  await run();
  assert.deepEqual(calls, ["wait", "error", "ok", "wait", "error"]);
});

function quotaFixture() {
  let now = 1_800_000_000_000;
  const calls: string[] = [];
  const current = { id: "current" };
  const page = [current, { id: "failed" }, { id: "other" }, { id: "api" }];
  const context = {
    Date: { now: () => now }, scheduledQuotaRefreshRunning: false, appUnmounted: false,
    currentAccount: { value: current }, accounts: { value: page }, pagedAccounts: { value: page },
    nextQuotaRefreshAt: { value: 0 }, nextCurrentAccountRefreshAt: { value: 0 },
    quotaRefreshingId: { value: "" }, refreshingAllQuotas: { value: false },
    settings: { monitorQuota: true, quotaRefreshMinutes: 518400, currentAccountRefreshMinutes: 518400 },
    scheduleCountdownSettingsPersist() {},
    async apiServiceQuotaRefreshAccountIds() { return new Set(["current", "removed"]); },
    canShowQuota: (account: { id: string }) => account.id !== "api",
    async refreshCodexQuota(id: string) {
      calls.push(id);
      if (id === "failed") throw new Error("offline");
      return { id };
    },
    async loadAccounts() { calls.push("reload"); },
  };
  const run = compile(
    between("function clampRefreshMinutes(", "function scheduleCountdownSettingsPersist(") +
    between("function setQuotaNextRefreshAt(", "function isApiKeyAccount(") +
    between("function resetCurrentAccountQuotaTimer(", "async function handleRefreshToken(") +
    "\nresetQuotaTimer(); resetCurrentAccountQuotaTimer(); refreshOverdueQuotaCountdowns", context,
  );
  return { context, calls, run, advance: (ms: number) => { now += ms; } };
}

test("360 天间隔不提前触发，唤醒后同时到期的账号只刷新一次", async () => {
  const { calls, run, advance, context } = quotaFixture();
  const delay = 360 * 86_400_000;
  const first = context.nextQuotaRefreshAt.value;
  advance(delay - 1);
  await run();
  assert.deepEqual(calls, []);
  advance(1);
  context.refreshingAllQuotas.value = true;
  await run();
  assert.deepEqual(calls, []);
  context.refreshingAllQuotas.value = false;
  await Promise.all([run(), run()]);
  await run();
  assert.deepEqual(calls, ["current", "failed", "other", "reload"]);
  assert.equal(context.quotaRefreshingId.value, "");
  assert.equal(context.nextQuotaRefreshAt.value, first + delay);
  assert.equal(context.nextCurrentAccountRefreshAt.value, first + delay);
});

test("刷新中改设置或离开应用时不覆盖新时间、不继续发请求", async () => {
  const { context, calls, run, advance } = quotaFixture();
  advance(360 * 86_400_000);
  const changed = context.nextQuotaRefreshAt.value + 120_000;
  context.refreshCodexQuota = async (id) => {
    context.nextQuotaRefreshAt.value = changed;
    return { id };
  };
  await run();
  assert.equal(context.nextQuotaRefreshAt.value, changed);
  advance(120_000);
  context.refreshCodexQuota = async (id) => {
    calls.push(id);
    context.appUnmounted = true;
    return { id };
  };
  await run();
  await run();
  assert.deepEqual(calls, ["reload", "current"]);
  assert.equal(context.nextQuotaRefreshAt.value, changed);
});

test("切换地址、强制刷新或移除账号后，过期的额度请求不能回写", async () => {
  const states = reactive<Record<string, { result: unknown }>>({});
  const pending: ReturnType<typeof Promise.withResolvers<string>>[] = [];
  const load = compile(between("function quotaListBaseUrl(", "function syncQuotaListStates(") +
    "\nloadQuotaListState", {
    quotaListStates: states, isApiKeyAccount: () => true, errorText: String,
    fetchQuotaList() {
      const request = Promise.withResolvers<string>();
      pending.push(request);
      return request.promise;
    },
  });
  const account = { id: "test", api_base_url: "https://one.invalid", quota_list_enabled: true };
  const old = load(account);
  await load(account);
  assert.equal(pending.length, 1);
  account.api_base_url = "https://two.invalid";
  const next = load(account);
  const forced = load(account, true);
  assert.equal(pending.length, 3);
  pending[2].resolve("fresh");
  await forced;
  pending[1].reject(new Error("old"));
  pending[0].resolve("stale");
  await Promise.all([old, next]);
  assert.equal(states.test.result, "fresh");
  account.api_base_url = "https://three.invalid";
  const removed = load(account);
  assert.equal(states.test.result, null);
  await load({ ...account, quota_list_enabled: false });
  pending[3].resolve("deleted");
  await removed;
  assert.equal(states.test, undefined);
});

test("导出 PDF 时拒绝重复、倒退和无效的分页位置，正常翻页仍会去重", async () => {
  const modal = readFileSync(new URL("../src/components/SessionContentModal.vue", import.meta.url), "utf8");
  const source = between("async function loadAllTurnsForPdf(", "async function loadPdfImageAssets(", modal);
  const pages: (number | null)[] = [];
  const load = compile(source + "\nloadAllTurnsForPdf", {
    exportProgress: { value: "" }, props: { instanceId: "default" }, t: String,
    async listSessionContent() {
      if (!pages.length) throw new Error("unexpected request");
      return { turns: [{ id: "turn" }], nextCursor: pages.shift() };
    },
  });
  for (const bad of [50, 0, -1, 3.5, Number.NaN]) {
    pages.splice(0, pages.length, 50, bad);
    await assert.rejects(load({ id: "test" }), /会话分页游标没有继续前进/);
  }
  pages.push(50, 100, null);
  assert.equal((await load({ id: "test" })).length, 1);
  assert.equal(pages.length, 0);
});

test("插件当前账号和列表为空时，直接进入下一周期", async () => {
  const panel = readFileSync(new URL("../src/components/PlatformAccountsPanel.vue", import.meta.url), "utf8");
  const nextRefreshAt = { current: 100, list: 100 };
  const idle = { value: false };
  let scans = 0;
  const run = compile(
    between("function scheduleQuotaRefresh(", "function openRefreshSettings(", panel) +
    between("async function refreshDueQuotas(", "function togglePin(", panel) + "\nrefreshDueQuotas", {
      nextRefreshAt, mounted: true, platformRefreshScopes: ["current", "list"],
      preferences: { refreshMinutes: { current: 1, list: 2 } },
      loading: idle, busy: idle, scheduledScopes: { value: [] },
      editing: idle, dialog: idle, refreshSettingsVisible: idle, batchImportVisible: idle,
      rowsForRefresh() { scans++; return []; },
    });
  await run(100);
  await run(1100);
  assert.equal(scans, 2);
  assert.deepEqual(nextRefreshAt, { current: 60_100, list: 120_100 });
});

test("用量页手动加载不被后台刷新打断，旧请求结束后不再加载年度统计", async () => {
  const panel = readFileSync(new URL("../src/components/UsagePanel.vue", import.meta.url), "utf8");
  const responses = [Promise.withResolvers<object>(), Promise.withResolvers<object>()];
  let requests = 0;
  let activityLoads = 0;
  const context = {
    disposed: false, silentLoadInFlight: false, presetRefreshPending: false, loadSerial: 0,
    loading: { value: false }, page: { value: 1 }, pageSize: { value: 20 },
    resolveRange: () => ({}), usageInstanceQuery: () => ({}),
    getCodexUsageDashboard: () => responses[requests++].promise,
    async getCodexUsageActivity() { activityLoads++; return {}; },
    dashboard: { value: null }, activity: { value: null }, lastLoadedAt: { value: 0 },
    pricingLoaded: { value: true },
  };
  const run = compile(between("async function loadUsage(", "async function loadPricing(", panel)
    + "\nloadUsage", context);
  const old = run();
  await run(false, { silent: true });
  assert.equal(requests, 1);
  const latest = run();
  responses[0].resolve({ errors: [] });
  await old;
  assert.equal(activityLoads, 0);
  assert.equal(context.loading.value, true);
  const expected = { errors: [] };
  responses[1].resolve(expected);
  await latest;
  assert.equal(activityLoads, 1);
  assert.equal(context.dashboard.value, expected);
  assert.equal(context.loading.value, false);
});
