<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { Message, Modal } from "@arco-design/web-vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { currentLanguage, formatLocalizedCount, formatTranslatedText, t } from "../i18n";
import { antigravityQuotaGroups, formatQuotaRefreshCountdown } from "../quota";
import { calendarDateKey, formatWallTime } from "../timeZone";
import { accountGridLayout } from "../services/accountLayout";
import { openExternalUrl, type CodexSwitcherSettings } from "../services/codex";
import {
  callPlatform,
  type InstalledExtension,
  type PlatformAccount,
  type PlatformLogin,
  type PlatformQuota,
  type PlatformSwitchResult,
  type PlatformWarmupUpdate,
} from "../services/extensions";
import {
  exportPlatformAccountJson,
  parsePlatformAccountImport,
  type PlatformAccountJson,
} from "../services/platformAccountJson";
import {
  isPlatformAccountHidden,
  matchesPlatformAccountCategory,
  normalizePlatformRefreshMinutes,
  normalizePlatformSubscriptionDate,
  platformPageSizes,
  platformQuotaFailure,
  platformRefreshMaxMinutes,
  platformRefreshScopes,
  platformSortLabels,
  readPlatformAccountPreferences,
  savePlatformAccountPreferences,
  sortPlatformAccountRows,
  visibleCursorAccounts,
  type PlatformRefreshScope,
} from "../services/platformAccounts";
import AntigravityQuotaSummary from "./AntigravityQuotaSummary.vue";
import PhoneModal from "./PhoneModal.vue";
import PlanBadge from "./PlanBadge.vue";
import PlatformPicker from "./PlatformPicker.vue";
import PlatformQuotaList from "./PlatformQuotaList.vue";
import PlatformWarmupModal from "./PlatformWarmupModal.vue";

const props = defineProps<{
  active: boolean;
  extensions: InstalledExtension[];
  displayText?: (value: string) => string;
  settings: Pick<CodexSwitcherSettings, "maxColumns" | "badgeStyle" | "badgeStyles">;
  viewportWidth: number;
  expandedLayout: boolean;
  statusClockMs: number;
  nowMs: number;
  downloadExport: (content: string, filename: string) => Promise<void>;
}>();

const emit = defineEmits<{
  (event: "toggle-privacy"): void;
  (event: "open-badge-style"): void;
}>();

const choices = computed(() => props.extensions.flatMap((extension) =>
  extension.platforms.map((platform) => ({
    ...platform,
    extensionId: extension.id,
    key: `${extension.id}:${platform.id}`,
    revision: extension.version,
    accountActions: extension.accountActions === true,
    accountJsonEditing: extension.accountJsonEditing === true,
    iconUrl: platform.iconPng ? `data:image/png;base64,${platform.iconPng}` : null,
  })),
));
type Choice = (typeof choices.value)[number];
const selection = ref("");
const platform = computed(() => choices.value.find(({ key }) => key === selection.value));
const readChoices = computed(() => choices.value.filter(({ localImport }) => localImport));
const saved = ref(new Map<string, { revision: string; rows: PlatformAccount[] }>());
const loading = ref(false);
const updating = ref<{ key: string; action: string } | null>(null);
const readingCurrent = ref(false);
const refreshing = reactive(new Set<string>());
const transferring = ref<"import" | "export" | "delete" | null>(null);
const busy = computed(() => updating.value !== null || readingCurrent.value || refreshing.size > 0 || transferring.value !== null);
const lastRead = ref(new Map<string, { revision: string; ids: Set<string> }>());
const editing = ref<{ target: Choice; account: PlatformAccount; kind: "edit" | "phone" } | null>(null);
const warmupSelection = ref<{ target: Choice; id: string } | null>(null);
const warmupDialog = computed(() => {
  const selected = warmupSelection.value;
  if (!props.active || !selected || !isInstalled(selected.target)) return null;
  const { target, id } = selected;
  const account = platformRows(target).find((row) => row.id === id);
  return account ? { target, account, key: accountKey(target, id) } : null;
});
const pendingWarmups = reactive(new Map<string, "run" | "save">());
const warmupError = ref("");
let unlistenWarmup: UnlistenFn | undefined;
const quotaDetailsKey = ref<string | null>(null);
const quotaScroll = ref<HTMLElement | null>(null);
let quotaTrigger: HTMLElement | null = null;
const detailsForm = reactive({ nickname: "", tags: [] as string[], phone: "", subscriptionDate: "", hidden: false });
const detailsTab = ref("form");
const detailsJson = reactive({ text: "", revision: "", loading: false, error: "" });
const tagOptions = computed(() => editing.value ? [...new Set(
  platformRows(editing.value.target).flatMap(({ tags }) => tags),
)] : []);
const keyword = ref("");
const filter = ref("all");
const preferences = reactive(readPlatformAccountPreferences());
const currentPage = ref(1);
const refreshSettingsVisible = ref(false);
const refreshDraft = reactive({ current: 0, list: 0 });
const nextRefreshAt = reactive({ current: 0, list: 0 });
const scheduledScopes = ref<PlatformRefreshScope[]>([]);
const canTransfer = computed(() => !loading.value && !busy.value && !scheduledScopes.value.length);
const selectedKeys = reactive(new Set<string>());
const batchImportVisible = ref(false);
const batchImportPlatform = ref("");
const batchImportText = ref("");
const batchImportFiles = ref<File[]>([]);
const batchFileInput = ref<HTMLInputElement | null>(null);
const batchImportIssues = ref<string[]>([]);
const refreshLabels = { current: "当前账号", list: "当前页" } as const;
const refreshSettingLabels = { current: "当前账号刷新", list: "当前页刷新" } as const;
const filterLabels: Record<string, string> = {
  all: "全部", current: "当前账号", error: "异常账号", valid: "有效账号", hidden: "已隐藏",
};
const dialog = ref<"add" | "read" | null>(null);
const reauthorizing = ref<PlatformAccount | null>(null);
const dialogSelection = ref("");
const showPlatformPicker = ref(false);
const dialogChoices = computed(() => dialog.value === "read" ? readChoices.value : choices.value);
const dialogPlatform = computed(() => dialogChoices.value.find(({ key }) => key === dialogSelection.value));
const method = ref<"login" | "json">("login");
const jsonInput = ref("");
const loginOption = ref("");
const login = ref<PlatformLogin | null>(null);
const code = ref("");
const error = ref("");
const loadErrors = ref<string[]>([]);
const starting = ref(false);
const completing = ref(false);
const submitting = ref(false);
let loadVersion = 0;
let listReloadPending = false;
let loginVersion = 0;
let mounted = true;

function display(value: string | null): string {
  return value ? (props.displayText?.(value) ?? value) : "";
}

function storedRows(target: Choice): PlatformAccount[] {
  const entry = saved.value.get(target.key);
  return entry?.revision === target.revision ? entry.rows : [];
}

function platformRows(target: Choice): PlatformAccount[] {
  const rows = storedRows(target);
  return target.id === "cursor" ? visibleCursorAccounts(rows) : rows;
}

function accountKey(target: Choice, id: string): string {
  return JSON.stringify([target.key, id]);
}

function subscriptionDate(target: Choice, account: PlatformAccount): string | null {
  return preferences.subscriptionDates[accountKey(target, account.id)] ?? null;
}

function isHidden(target: Choice, account: PlatformAccount): boolean {
  return isPlatformAccountHidden(account, preferences.hiddenAccounts[accountKey(target, account.id)]);
}

function hasMembership(plan: string | null): boolean {
  return !!plan && !/\b(free|unknown|none|unsubscribed)\b/i.test(plan.replace(/[_-]/g, " "));
}

function canRefresh(key: string): boolean {
  return !loading.value && !updating.value && !readingCurrent.value && !transferring.value && !refreshing.has(key);
}

const inlineQuotaLimit = 2;

function groupQuotas(quotas: PlatformQuota[]) {
  const metrics: PlatformQuota[] = [];
  const balances: PlatformQuota[] = [];
  for (const quota of quotas) {
    const balanceOnly = quota.balance !== null && quota.remainingPercent === null &&
      quota.resetAt === null && quota.used === null && quota.limit === null;
    (balanceOnly ? balances : metrics).push(quota);
  }
  return { metrics, balances };
}

function quotaStatus(account: PlatformAccount, summary: ReturnType<typeof antigravityQuotaGroups> | null) {
  if (account.quotaError) {
    const hasCachedQuota = (summary ?? account.quotas).length > 0;
    if (!account.quotaIssue && hasCachedQuota) return t("未能刷新额度，显示上次结果");
    const reason = t(platformQuotaFailure(account.quotaIssue));
    return hasCachedQuota ? reason + " · " + t("显示上次同步的额度") : reason;
  }
  if (summary) {
    if (summary.length) return account.quotaSummaryStale ? t("显示上次同步的额度") : "";
    return t(account.quotaSummaryStale === undefined && account.quotas.length
      ? "更新账号插件以查看分组额度"
      : "暂无分组额度");
  }
  return account.quotas.length ? "" : t("暂无额度数据");
}

const accounts = computed(() => {
  const selected = platform.value;
  const targets = selected ? [selected] : choices.value;
  const { sortMode, sortDirection } = preferences;
  const now = sortMode === "quota_reset_countdown" ? props.statusClockMs : 0;
  const rows = targets.flatMap((target) =>
    platformRows(target).map((account) => {
      const name = accountName(account);
      const email = display(account.email?.trim() || null);
      const summary = target.id === "antigravity" ? antigravityQuotaGroups(account.quotas) : null;
      const hasLongQuotaList = target.id !== "cursor" && account.quotas.length > inlineQuotaLimit;
      return {
        target,
        account,
        key: accountKey(target, account.id),
        name,
        email: email === name ? "" : email,
        subscriptionDate: subscriptionDate(target, account),
        hidden: isHidden(target, account),
        summary,
        inlineQuotas: !summary && account.quotas.length && !hasLongQuotaList ? groupQuotas(account.quotas) : null,
        showQuotaDetails: !summary && hasLongQuotaList,
        quotaStatusText: quotaStatus(account, summary),
      };
    }),
  );
  return sortPlatformAccountRows(rows, sortMode, sortDirection, currentLanguage.value, now);
});
type AccountRow = (typeof accounts.value)[number];
const visibleAccounts = computed(() => accounts.value.filter((row) => !row.hidden));
const hiddenAccounts = computed(() => accounts.value.filter((row) => row.hidden));
const currentRows = computed(() => choices.value.flatMap((target) =>
  platformRows(target).filter((account) => isCurrent(target, account)).map((account) => ({
    target, account, key: accountKey(target, account.id),
  })),
));

function filterValues({ target, account }: AccountRow): string[] {
  const values = [account.quotaError ? "error" : "valid"];
  if (isCurrent(target, account)) values.push("current");
  if (account.plan) values.push(`plan:${account.plan}`);
  for (const tag of new Set(account.tags)) values.push(`tag:${tag}`);
  return values;
}

const filterOptions = computed(() => {
  const counts = new Map([
    ["all", visibleAccounts.value.length],
    ["current", 0],
    ["error", 0],
    ["valid", 0],
    ["hidden", hiddenAccounts.value.length],
  ]);
  for (const row of visibleAccounts.value) {
    for (const value of filterValues(row)) counts.set(value, (counts.get(value) ?? 0) + 1);
  }
  if (!counts.has(filter.value)) counts.set(filter.value, 0);
  const options = [...counts].map(([value, count]) => {
    const label = value.startsWith("plan:") ? `${t("套餐")} · ${value.slice(5).toUpperCase()}`
      : value.startsWith("tag:") ? `${t("标签")} · ${display(value.slice(4))}`
        : t(filterLabels[value]);
    return { value, label: `${label} (${count})` };
  });
  return [...options.slice(0, 5), ...options.slice(5).sort((a, b) =>
    a.label.localeCompare(b.label, currentLanguage.value),
  )];
});

const filtered = computed(() => {
  const query = keyword.value.trim().toLocaleLowerCase();
  return accounts.value.filter((row) => {
    if (!matchesPlatformAccountCategory(filter.value, row.hidden, filterValues(row))) return false;
    const { target, account } = row;
    return !query || target.label.toLocaleLowerCase().includes(query) ||
      [account.nickname, account.name, account.email, account.plan, ...account.tags]
        .some((part) => display(part ?? null).toLocaleLowerCase().includes(query));
  });
});
const pageCount = computed(() => Math.max(1, Math.ceil(filtered.value.length / preferences.pageSize)));
const pageRows = computed(() => {
  const start = (currentPage.value - 1) * preferences.pageSize;
  return filtered.value.slice(start, start + preferences.pageSize);
});
const selectableRows = computed(() => filtered.value.filter(({ target }) => target.accountActions));
const selectablePageRows = computed(() => pageRows.value.filter(({ target }) => target.accountActions));
const selectedRows = computed(() => selectableRows.value.filter(({ key }) => selectedKeys.has(key)));
const allSelected = computed(() =>
  selectablePageRows.value.length > 0 && selectablePageRows.value.every(({ key }) => selectedKeys.has(key)),
);
const pageHasSelection = computed(() => selectablePageRows.value.some(({ key }) => selectedKeys.has(key)));
const today = computed(() => calendarDateKey(props.statusClockMs));
const viewModeLabel = computed(() => t(preferences.viewMode === "card" ? "卡片视图" : "列表视图"));
const privacyLabel = computed(() => t(props.displayText ? "已隐藏" : "隐私"));
watch([selection, filter, keyword, () => preferences.pageSize], () => { currentPage.value = 1; });
watch(pageCount, (count) => { currentPage.value = Math.min(currentPage.value, count); });
watch(selectableRows, (rows) => {
  const visible = new Set(rows.map(({ key }) => key));
  for (const key of selectedKeys) {
    if (!visible.has(key)) selectedKeys.delete(key);
  }
});
const abnormalCount = computed(() => visibleAccounts.value.filter(({ account }) => account.quotaError).length);
const refreshStatus = computed(() => platformRefreshScopes.flatMap((scope) => {
  if (!nextRefreshAt[scope] || !rowsForRefresh(scope).length) return [];
  const countdown = scheduledScopes.value.includes(scope) ? t("正在刷新") :
    formatQuotaRefreshCountdown(nextRefreshAt[scope] - props.nowMs);
  return [{ scope, countdown }];
}));
const gridLayout = computed(() =>
  accountGridLayout(props.settings.maxColumns, props.viewportWidth, props.expandedLayout),
);
const hasBalance = computed(() =>
  pageRows.value.some(({ inlineQuotas }) => inlineQuotas?.balances.length),
);
const quotaDetails = computed(() => {
  if (quotaDetailsKey.value === null) return;
  const row = pageRows.value.find(({ key, showQuotaDetails }) => key === quotaDetailsKey.value && showQuotaDetails);
  return row && { ...row, quotas: groupQuotas(row.account.quotas) };
});

watch(quotaDetails, (row) => {
  if (!row) quotaDetailsKey.value = null;
});

function openQuotaDetails(key: string, event: MouseEvent): void {
  quotaTrigger = event.currentTarget as HTMLElement;
  quotaDetailsKey.value = key;
}

function restoreQuotaFocus(): void {
  quotaTrigger?.focus({ preventScroll: true });
  quotaTrigger = null;
}

function isInstalled(target: Choice): boolean {
  return mounted && choices.value.some(({ key, revision }) => key === target.key && revision === target.revision);
}

function isCurrent(target: Choice, account: PlatformAccount): boolean {
  if (account.current !== undefined) return account.current;
  const entry = lastRead.value.get(target.key);
  return entry?.revision === target.revision && entry.ids.has(account.id);
}

function saveRows(target: Choice, rows: PlatformAccount[]): void {
  if (!isInstalled(target)) return;
  const previous = new Map(storedRows(target).map((row) => [row.id, row]));
  const reconciled = rows.map((row) => {
    const prior = previous.get(row.id);
    if (!prior?.warmup || prior.warmup.changedAt <= (row.warmup?.changedAt ?? 0)) return row;
    return { ...row, ...newerWarmupQuota(row, prior), warmup: prior.warmup };
  });
  saved.value.set(target.key, { revision: target.revision, rows: reconciled });
}

function newerWarmupQuota(current: PlatformAccount, incoming: PlatformAccount): Partial<PlatformAccount> {
  if (incoming.updatedAt == null || incoming.updatedAt < (current.updatedAt ?? 0)) return {};
  return {
    updatedAt: incoming.updatedAt,
    quotaError: incoming.quotaError,
    quotaIssue: incoming.quotaIssue,
    quotaSummaryStale: incoming.quotaSummaryStale,
    quotas: incoming.quotas,
  };
}

function applyWarmupUpdate(target: Choice, row: PlatformAccount): void {
  if (!row.warmup || !isInstalled(target)) return;
  const latest = platformRows(target).find(({ id }) => id === row.id);
  if (!latest || (latest.warmup?.changedAt ?? 0) >= row.warmup.changedAt) return;
  mergeRows(target, [{ ...latest, ...newerWarmupQuota(latest, row), warmup: row.warmup }]);
}

function openWarmup(target: Choice, account: PlatformAccount): void {
  warmupError.value = "";
  warmupSelection.value = { target, id: account.id };
}

function closeWarmup(): void {
  warmupSelection.value = null;
  warmupError.value = "";
}

async function updateWarmup(automatic?: boolean): Promise<void> {
  const selected = warmupDialog.value;
  if (!selected || pendingWarmups.has(selected.key)) return;
  const { target, account, key } = selected;
  const manual = automatic === undefined;
  warmupError.value = "";
  pendingWarmups.set(key, manual ? "run" : "save");
  try {
    const row = await callPlatform<PlatformAccount>(target.extensionId, target.id, manual
      ? { operation: "warmup_run", account_id: account.id }
      : { operation: "warmup_set", account_id: account.id, automatic });
    applyWarmupUpdate(target, row);
  } catch (cause) {
    if (warmupDialog.value?.key === key) warmupError.value = t(String(cause));
  } finally {
    pendingWarmups.delete(key);
  }
}

function mergeRows(target: Choice, rows: PlatformAccount[], replaceCurrent = false): void {
  const currentIds = replaceCurrent
    ? new Set(rows.filter(({ current }) => current !== false).map(({ id }) => id))
    : undefined;
  if (currentIds?.size) lastRead.value.set(target.key, { revision: target.revision, ids: currentIds });
  const byId = new Map(storedRows(target).map((row) =>
    [row.id, currentIds?.size && row.current && !currentIds.has(row.id) ? { ...row, current: false } : row],
  ));
  for (const row of rows) byId.set(row.id, row);
  saveRows(target, [...byId.values()]);
}

function listRows(target: Choice): Promise<PlatformAccount[]> {
  return callPlatform(target.extensionId, target.id, { operation: "list" });
}

async function load(): Promise<void> {
  if (busy.value || scheduledScopes.value.length) {
    listReloadPending = true;
    return;
  }
  listReloadPending = false;
  const targets = choices.value;
  const version = ++loadVersion;
  loading.value = true;
  loadErrors.value = [];
  const results = await Promise.allSettled(targets.map(listRows));
  if (version !== loadVersion) return;
  for (const [index, result] of results.entries()) {
    const target = targets[index];
    if (result.status === "fulfilled") saveRows(target, result.value);
    else loadErrors.value.push(`${target.label} · ${t(String(result.reason))}`);
  }
  loading.value = false;
}

function openRead(): void {
  if (busy.value || loading.value || !readChoices.value.length) return;
  if (platform.value?.localImport) {
    void readCurrent([platform.value]);
  } else {
    dialogSelection.value = "";
    showPlatformPicker.value = true;
    dialog.value = "read";
  }
}

async function readCurrent(targets: Choice[]): Promise<void> {
  if (!targets.length || busy.value || loading.value) return;
  if (dialog.value === "read") closeDialog();
  readingCurrent.value = true;
  const singleTarget = targets.length === 1 ? targets[0] : null;
  const cursorRefreshes: { target: Choice; account: PlatformAccount }[] = [];
  let count = 0;
  const failed: string[] = [];
  try {
    for (const target of targets) {
      if (!isInstalled(target) || !target.localImport) continue;
      try {
        const rows = await callPlatform<PlatformAccount[]>(target.extensionId, target.id, { operation: "import_current" });
        if (!isInstalled(target) || !rows.length) continue;
        mergeRows(target, rows, true);
        if (target.id === "cursor") {
          for (const account of rows) {
            // A new desktop login can come with cached quota from the previous session.
            cursorRefreshes.push({ target, account });
          }
        }
        count += rows.length;
      } catch (cause) {
        if (isInstalled(target)) failed.push(singleTarget ? t(String(cause)) : target.label);
      }
    }
    if (!mounted) return;
    if (count) {
      if (platform.value) selection.value = singleTarget?.key ?? "";
      keyword.value = "";
      filter.value = "all";
      scheduleQuotaRefresh("current", props.nowMs);
      Message.success(singleTarget ? t("当前账号已保存") : formatTranslatedText("已读取 {count} 个本机账号", { count }));
    }
    if (singleTarget && failed.length) {
      Message.error(failed[0]);
    } else if (failed.length) {
      Message.warning(formatTranslatedText("未能读取这些平台的当前账号：{platforms}", { platforms: failed.join(" · ") }));
    } else if (!count) {
      Message.warning(t("未在本机找到登录账号，请先登录对应客户端。"));
    }
  } finally {
    readingCurrent.value = false;
  }
  for (const { target, account } of cursorRefreshes) void refresh(target, account, true);
}

async function updateAccount(
  target: Choice,
  id: string,
  action: string,
  apply: () => Promise<void>,
): Promise<boolean> {
  if (!isInstalled(target) || busy.value || loading.value) return false;
  updating.value = { key: accountKey(target, id), action };
  try {
    await apply();
    return true;
  } catch (cause) {
    if (isInstalled(target)) Message.error(t(String(cause)));
    return false;
  } finally {
    updating.value = null;
  }
}

function actionLoading(key: string, action: string): boolean {
  return updating.value?.key === key && updating.value.action === action;
}

async function refresh(target: Choice, account: PlatformAccount, silent = false): Promise<void> {
  const key = accountKey(target, account.id);
  if (!isInstalled(target) || !canRefresh(key)) return;
  refreshing.add(key);
  try {
    const row = await callPlatform<PlatformAccount>(target.extensionId, target.id, {
      operation: "refresh",
      account_id: account.id,
    });
    if (isInstalled(target)) {
      mergeRows(target, [row]);
      if (row.quotaError && !silent) Message.warning(t(platformQuotaFailure(row.quotaIssue)));
    }
  } catch (cause) {
    if (!isInstalled(target)) return;
    const latest = storedRows(target).find(({ id }) => id === account.id);
    if (latest) mergeRows(target, [{ ...latest, quotaError: true, quotaIssue: undefined }]);
    if (!silent) Message.error(t(String(cause)));
  } finally {
    refreshing.delete(key);
  }
}

function rowsForRefresh(scope: PlatformRefreshScope): Pick<AccountRow, "target" | "account" | "key">[] {
  return scope === "current" ? currentRows.value : pageRows.value;
}

function scheduleQuotaRefresh(scope: PlatformRefreshScope, now: number): void {
  const minutes = preferences.refreshMinutes[scope];
  nextRefreshAt[scope] = minutes > 0 ? now + minutes * 60_000 : 0;
}

function openRefreshSettings(): void {
  Object.assign(refreshDraft, preferences.refreshMinutes);
  refreshSettingsVisible.value = true;
}

function saveRefreshSettings(): void {
  for (const scope of platformRefreshScopes) {
    const minutes = normalizePlatformRefreshMinutes(refreshDraft[scope]);
    if (minutes === preferences.refreshMinutes[scope]) continue;
    preferences.refreshMinutes[scope] = minutes;
    scheduleQuotaRefresh(scope, props.nowMs);
  }
  refreshSettingsVisible.value = false;
}

async function refreshDueQuotas(now: number): Promise<void> {
  if (!mounted || loading.value || busy.value || scheduledScopes.value.length ||
      editing.value || dialog.value || refreshSettingsVisible.value || batchImportVisible.value) return;
  const cycles = platformRefreshScopes.flatMap((scope) => {
    const deadline = nextRefreshAt[scope];
    if (!deadline || deadline > now) return [];
    const rows = new Map(rowsForRefresh(scope).map((row) => [row.key, row]));
    if (!rows.size) {
      scheduleQuotaRefresh(scope, now);
      return [];
    }
    return [{ scope, deadline, rows }];
  });
  if (!cycles.length) return;
  const rows = [...new Map(cycles.flatMap((cycle) => [...cycle.rows])).values()];
  scheduledScopes.value = cycles.map(({ scope }) => scope);
  try {
    for (let start = 0; mounted && start < rows.length; start += 3) {
      await Promise.all(rows.slice(start, start + 3).map(({ key, target, account }) => {
        if (account.quotaIssue === "reauthorize") return;
        if (cycles.some(({ scope, deadline, rows }) => nextRefreshAt[scope] === deadline && rows.has(key))) {
          return refresh(target, account, true);
        }
      }));
    }
  } finally {
    for (const { scope, deadline } of cycles) {
      if (nextRefreshAt[scope] === deadline) scheduleQuotaRefresh(scope, props.nowMs);
    }
    scheduledScopes.value = [];
  }
}

function togglePin(target: Choice, account: PlatformAccount): void {
  void updateAccount(target, account.id, "pin", async () => {
    const updated = await callPlatform<PlatformAccount>(target.extensionId, target.id, {
      operation: "set_pinned", account_id: account.id, pinned: !account.pinned,
    });
    mergeRows(target, [updated]);
  });
}

function openDetails(target: Choice, account: PlatformAccount, kind: "edit" | "phone"): void {
  resetDetailsJson();
  detailsForm.nickname = account.nickname ?? "";
  detailsForm.tags = [...account.tags];
  detailsForm.phone = account.phone ?? "";
  detailsForm.subscriptionDate = subscriptionDate(target, account) ?? "";
  detailsForm.hidden = isHidden(target, account);
  editing.value = { target, account, kind };
}

function resetDetailsJson(): void {
  detailsTab.value = "form";
  Object.assign(detailsJson, { text: "", revision: "", loading: false, error: "" });
}

function closeDetails(): void {
  if (updating.value) return;
  editing.value = null;
  resetDetailsJson();
}

async function loadDetailsJson(): Promise<void> {
  const entry = editing.value;
  if (!entry?.target.accountJsonEditing || !isInstalled(entry.target) || detailsJson.loading) return;
  const { target, account } = entry;
  detailsJson.loading = true;
  detailsJson.error = "";
  try {
    const result = await callPlatform<{ text: string; revision: string }>(target.extensionId, target.id, {
      operation: "read_json", account_id: account.id,
    });
    if (editing.value === entry && isInstalled(target)) {
      detailsJson.text = result.text;
      detailsJson.revision = result.revision;
    }
  } catch (cause) {
    if (editing.value === entry) detailsJson.error = String(cause);
  } finally {
    if (editing.value === entry) detailsJson.loading = false;
  }
}

function changeDetailsTab(key: string | number): void {
  detailsTab.value = String(key);
  if (key === "json" && !detailsJson.revision) void loadDetailsJson();
}

async function saveDetails(): Promise<boolean> {
  const entry = editing.value;
  if (!entry || !isInstalled(entry.target)) return true;
  const { target, account, kind } = entry;
  const saveJson = kind === "edit" && detailsTab.value === "json";
  if (saveJson && (!detailsJson.revision || detailsJson.loading)) return false;
  const saveForm = kind === "edit" && !saveJson;
  const date = normalizePlatformSubscriptionDate(detailsForm.subscriptionDate);
  if (saveForm && detailsForm.subscriptionDate && !date) {
    Message.error(t("请输入有效的会员到期日。"));
    return false;
  }
  const saved = await updateAccount(target, account.id, kind, async () => {
    const action = kind === "phone"
      ? { operation: "set_phone", phone: detailsForm.phone } as const
      : saveJson
        ? { operation: "save_json", json: detailsJson.text, revision: detailsJson.revision } as const
        : { operation: "edit", nickname: detailsForm.nickname, tags: detailsForm.tags, hidden: detailsForm.hidden } as const;
    const updated = await callPlatform<PlatformAccount>(target.extensionId, target.id, {
      ...action, account_id: account.id,
    });
    mergeRows(target, [updated]);
    if (saveForm && isInstalled(target)) {
      const key = accountKey(target, account.id);
      if (date) preferences.subscriptionDates[key] = date;
      else delete preferences.subscriptionDates[key];
      if (updated.hidden !== undefined) {
        delete preferences.hiddenAccounts[key];
      } else if (detailsForm.hidden) {
        preferences.hiddenAccounts[key] = true;
      } else {
        delete preferences.hiddenAccounts[key];
      }
    }
  });
  if (saved) closeDetails();
  return saved;
}

function switchAccount(target: Choice, account: PlatformAccount): void {
  Modal.confirm({
    title: t("切换账号"),
    content: `${target.label} · ${accountName(account)}。 ${t("切换会更新该客户端的本机登录账号，应用可能重启。")}`,
    okText: t("切换"),
    onBeforeOk: () => updateAccount(target, account.id, "switch", async () => {
      const result = await callPlatform<PlatformSwitchResult>(target.extensionId, target.id, {
        operation: "switch", account_id: account.id,
      });
      if (!isInstalled(target)) return;
      mergeRows(target, [result.account], true);
      if (result.warning) Message.warning(t(result.warning));
      else Message.success(t("账号已切换"));
    }),
  });
}

function exportAccount(target: Choice, account: PlatformAccount): void {
  void updateAccount(target, account.id, "export", async () => {
    const json = await callPlatform<string>(target.extensionId, target.id, {
      operation: "export", account_id: account.id,
    });
    await props.downloadExport(json, `${target.id}-account.json`);
  });
}

function selectAccount(key: string, checked: boolean): void {
  if (checked) selectedKeys.add(key);
  else selectedKeys.delete(key);
}

function selectAllAccounts(checked: boolean): void {
  for (const { key } of selectablePageRows.value) selectAccount(key, checked);
}

async function exportBatch(): Promise<void> {
  if (!canTransfer.value) return;
  const rows = selectedRows.value.length ? selectedRows.value : selectableRows.value;
  if (!rows.length) return;
  transferring.value = "export";
  const accounts: PlatformAccountJson[] = [];
  try {
    for (const { target, account } of rows) {
      if (!mounted) return;
      if (!isInstalled(target)) continue;
      try {
        const json = await callPlatform<string>(target.extensionId, target.id, {
          operation: "export", account_id: account.id,
        });
        const payload = parsePlatformAccountImport(json);
        if (isInstalled(target) && payload.kind === "provider" && payload.count === 1) {
          accounts.push({ extensionId: target.extensionId, platform: target.id, json: payload.json });
        }
      } catch {
        // Other selected accounts can still be exported.
      }
    }
    if (!mounted) return;
    if (accounts.length) {
      await props.downloadExport(exportPlatformAccountJson(accounts), "platform-accounts.json");
    }
    if (mounted && accounts.length < rows.length) {
      Message.warning(formatTranslatedText("有 {count} 个账号无法导出。", {
        count: rows.length - accounts.length,
      }));
    }
  } catch (cause) {
    if (mounted) Message.error(t(String(cause)));
  } finally {
    transferring.value = null;
  }
}

function openBatchImport(): void {
  if (!canTransfer.value) return;
  batchImportPlatform.value = platform.value?.key ?? (choices.value.length === 1 ? choices.value[0].key : "");
  batchImportIssues.value = [];
  batchImportVisible.value = true;
}

function closeBatchImport(): void {
  if (transferring.value === "import") return;
  batchImportVisible.value = false;
  batchImportFiles.value = [];
  batchImportText.value = "";
  batchImportIssues.value = [];
}

function chooseBatchFiles(event: Event): void {
  const input = event.target as HTMLInputElement;
  if (input.files?.length) {
    batchImportFiles.value = Array.from(input.files);
    batchImportText.value = "";
    batchImportIssues.value = [];
  }
  input.value = "";
}

async function importBatch(): Promise<void> {
  if (!canTransfer.value) return;
  const sources = batchImportFiles.value.length ? batchImportFiles.value : [batchImportText.value.trim()].filter(Boolean);
  if (!sources.length) return;
  const targets = choices.value;
  const selectedTarget = targets.find(({ key }) => key === batchImportPlatform.value);
  const imported = new Set<string>();
  const retryFiles: File[] = [];
  let retryText = "";
  transferring.value = "import";
  batchImportIssues.value = [];
  try {
    for (const source of sources) {
      if (!mounted) return;
      const name = typeof source === "string" ? t("粘贴的 JSON") : source.name;
      const issues = new Set<string>();
      let importedFromSource = false;
      try {
        const text = typeof source === "string" ? source : await source.text().catch(() => {
          throw new Error("无法读取 JSON 文件。");
        });
        const payload = parsePlatformAccountImport(text);
        const jobs = payload.kind === "provider"
          ? [{ target: selectedTarget, json: payload.json, count: payload.count }]
          : payload.accounts.map(({ extensionId, platform, json }) => ({
              target: targets.find((target) => target.extensionId === extensionId && target.id === platform),
              json,
              count: 1,
            }));
        for (const { target, json, count } of jobs) {
          if (!mounted) return;
          if (!target || !isInstalled(target)) {
            issues.add(payload.kind === "provider" ? "请先选择这些账号所属的平台。" : "部分账号所属的平台未安装或未启用。");
            continue;
          }
          listReloadPending = true;
          try {
            const rows = await callPlatform<PlatformAccount[]>(target.extensionId, target.id, { operation: "import", json });
            if (!isInstalled(target)) continue;
            for (const row of rows) imported.add(accountKey(target, row.id));
            importedFromSource ||= rows.length > 0;
            if (rows.length < count) issues.add("有账号未能导入，请检查 JSON 和登录凭据。");
          } catch {
            issues.add("有账号未能导入，请检查 JSON 和登录凭据。");
          }
        }
      } catch (cause) {
        issues.add(cause instanceof Error ? cause.message : "请输入有效的账号 JSON。");
      }
      if (issues.size) {
        batchImportIssues.value.push(`${name} · ${[...issues].map(t).join(" ")}`);
        if (!importedFromSource) {
          if (typeof source === "string") retryText = source;
          else retryFiles.push(source);
        }
      }
    }
    if (!mounted) return;
    batchImportFiles.value = retryFiles;
    batchImportText.value = retryText;
    if (imported.size) {
      Message.success(formatTranslatedText("已导入 {count} 个账号", { count: imported.size }));
    }
  } finally {
    transferring.value = null;
  }
  if (mounted && !batchImportIssues.value.length) closeBatchImport();
}

async function removeAccount(target: Choice, account: PlatformAccount): Promise<void> {
  await callPlatform(target.extensionId, target.id, { operation: "remove", account_id: account.id });
  if (!isInstalled(target)) return;
  saveRows(target, storedRows(target).filter(({ id }) => id !== account.id));
  const key = accountKey(target, account.id);
  selectedKeys.delete(key);
  delete preferences.subscriptionDates[key];
  delete preferences.hiddenAccounts[key];
  lastRead.value.get(target.key)?.ids.delete(account.id);
}

function remove(target: Choice, account: PlatformAccount): void {
  Modal.confirm({
    title: t("删除账号"),
    content: `${target.label} · ${accountName(account)}`,
    okText: t("删除"),
    okButtonProps: { status: "danger" },
    onBeforeOk: () => !isInstalled(target) || updateAccount(target, account.id, "remove", () => removeAccount(target, account)),
  });
}

function confirmBatchRemove(): void {
  const rows = selectedRows.value;
  if (!canTransfer.value || !rows.length) return;
  Modal.confirm({
    title: t("批量删除"),
    content: formatTranslatedText("确定从插件中删除已选的 {count} 个账号吗？", { count: rows.length }),
    okText: t("删除"),
    okButtonProps: { status: "danger" },
    onBeforeOk: async () => {
      if (!canTransfer.value) return false;
      transferring.value = "delete";
      let failed = 0;
      try {
        for (const { target, account } of rows) {
          if (!mounted) return true;
          if (!isInstalled(target)) {
            failed += 1;
            continue;
          }
          try {
            await removeAccount(target, account);
          } catch {
            failed += 1;
          }
        }
      } finally {
        transferring.value = null;
      }
      if (!mounted) return true;
      if (failed) {
        Message.warning(formatTranslatedText("已删除 {count} 个账号，{failed} 个未能删除。", {
          count: rows.length - failed, failed,
        }));
        void load();
      } else {
        Message.success(formatTranslatedText("已删除 {count} 个账号", { count: rows.length }));
      }
      return true;
    },
  });
}

function cancelLogin(target: Choice, loginId: string): void {
  void callPlatform(target.extensionId, target.id, { operation: "login_cancel", login_id: loginId })
    .catch(() => undefined);
}

function clearLogin(target: Choice | null | undefined = dialogPlatform.value): void {
  loginVersion += 1;
  if (target && login.value) cancelLogin(target, login.value.loginId);
  login.value = null;
  code.value = "";
  error.value = "";
  starting.value = false;
  completing.value = false;
  submitting.value = false;
}

for (const scope of platformRefreshScopes) scheduleQuotaRefresh(scope, props.nowMs);
watch(preferences, savePlatformAccountPreferences);
watch(() => props.nowMs, refreshDueQuotas);
watch([busy, scheduledScopes], ([isBusy, scopes]) => {
  if (listReloadPending && !isBusy && !scopes.length) void load();
});
watch(() => props.active, (active) => {
  // A browser login reloads its platform after completion. An earlier list
  // request can otherwise replace the newly authorized account with stale data.
  if (active && !dialog.value && !busy.value && !loading.value) void load();
  if (!active) closeWarmup();
});

watch(() => JSON.stringify(choices.value.map(({ key, revision }) => [key, revision])), () => {
  if (!platform.value) selection.value = "";
  if (editing.value && !isInstalled(editing.value.target)) {
    editing.value = null;
    resetDetailsJson();
  }
  void load();
}, { immediate: true });
watch(dialogPlatform, (target, previous) => {
  if (previous?.key === target?.key && previous?.revision === target?.revision) return;
  clearLogin(previous ?? null);
  loginOption.value = target?.loginOptions[0] ?? "";
  jsonInput.value = "";
});

onMounted(() => {
  void listen<PlatformWarmupUpdate>("extension:warmup", ({ payload }) => {
    const target = choices.value.find(({ extensionId, id, revision }) =>
      extensionId === payload.extensionId && id === payload.platformId && revision === payload.revision,
    );
    if (target) applyWarmupUpdate(target, payload.account);
  }).then((unlisten) => {
    if (mounted) unlistenWarmup = unlisten;
    else unlisten();
  }).catch(() => undefined);
});

onBeforeUnmount(() => {
  mounted = false;
  unlistenWarmup?.();
  loadVersion += 1;
  editing.value = null;
  resetDetailsJson();
  clearLogin();
});

function openAdd(target = platform.value, account: PlatformAccount | null = null): void {
  if (busy.value || loading.value) return;
  method.value = "login";
  reauthorizing.value = account;
  dialogSelection.value = target?.key ?? "";
  showPlatformPicker.value = !target;
  dialog.value = "add";
}

function changeAddMethod(key: string | number): void {
  clearLogin();
  method.value = key === "json" ? "json" : "login";
}

function closeDialog(): void {
  clearLogin();
  reauthorizing.value = null;
  dialog.value = null;
  dialogSelection.value = "";
  jsonInput.value = "";
}

async function openLoginPage(current: PlatformLogin): Promise<void> {
  const url = new URL(current.url);
  if (url.protocol !== "https:" || url.username || url.password) {
    throw new Error(t("授权链接无效"));
  }
  await openExternalUrl(url.href);
}

async function startLogin(): Promise<void> {
  const target = dialogPlatform.value;
  if (!target || starting.value || login.value) return;
  const version = ++loginVersion;
  starting.value = true;
  error.value = "";
  try {
    const result = await callPlatform<PlatformLogin>(target.extensionId, target.id, {
      operation: "login_start",
      option: loginOption.value || undefined,
    });
    if (version !== loginVersion || dialog.value !== "add") {
      cancelLogin(target, result.loginId);
      return;
    }
    login.value = result;
    try {
      await openLoginPage(result);
    } catch {
      if (version === loginVersion) error.value = t("无法打开浏览器，请重试");
    }
    if (version === loginVersion && target.login !== "code") void finishLogin();
  } catch (cause) {
    if (version === loginVersion) error.value = String(cause);
  } finally {
    if (version === loginVersion) starting.value = false;
  }
}

async function reopenLogin(): Promise<void> {
  const current = login.value;
  if (!current) return;
  try {
    await openLoginPage(current);
    if (login.value === current) error.value = "";
  } catch {
    if (login.value === current) error.value = t("无法打开浏览器，请重试");
  }
}

async function finishLogin(): Promise<void> {
  const target = dialogPlatform.value;
  const current = login.value;
  if (!target || !current || completing.value) return;
  const version = loginVersion;
  completing.value = true;
  try {
    const result = await callPlatform<{ accountId: string }>(target.extensionId, target.id, {
      operation: "login_finish",
      login_id: current.loginId,
      code: code.value.trim() || undefined,
    });
    if (!isInstalled(target)) return;
    if (version === loginVersion) {
      login.value = null;
      const renewed = !!reauthorizing.value;
      closeDialog();
      Message.success(t(renewed ? "授权成功" : "账号已添加"));
    }
    if (loading.value || busy.value) {
      void load();
      return;
    }
    const updated = await updateAccount(target, result.accountId, "login", async () => {
      saveRows(target, await listRows(target));
    });
    const account = storedRows(target).find(({ id }) => id === result.accountId);
    if (updated && account) void refresh(target, account);
  } catch (cause) {
    if (version === loginVersion) {
      error.value = String(cause);
      if (target.login !== "code") {
        cancelLogin(target, current.loginId);
        login.value = null;
      }
    }
  } finally {
    if (version === loginVersion) completing.value = false;
  }
}

async function submitCallback(): Promise<void> {
  const target = dialogPlatform.value;
  const current = login.value;
  if (!target || !current || !code.value.trim() || submitting.value) return;
  const version = loginVersion;
  submitting.value = true;
  error.value = "";
  try {
    await callPlatform(target.extensionId, target.id, {
      operation: "login_callback",
      login_id: current.loginId,
      code: code.value.trim(),
    });
    if (version === loginVersion) {
      code.value = "";
      void finishLogin();
    }
  } catch (cause) {
    if (version === loginVersion) error.value = String(cause);
  } finally {
    if (version === loginVersion) submitting.value = false;
  }
}

async function copyDeviceCode(value: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(value);
    Message.success(t("已复制"));
  } catch {
    Message.error(t("复制失败"));
  }
}

async function importJson(): Promise<void> {
  const target = dialogPlatform.value;
  if (!target || !jsonInput.value.trim() || submitting.value || !canTransfer.value) return;
  const version = loginVersion;
  submitting.value = true;
  transferring.value = "import";
  error.value = "";
  try {
    const rows = await callPlatform<PlatformAccount[]>(target.extensionId, target.id, { operation: "import", json: jsonInput.value });
    if (!rows.length) {
      if (version === loginVersion) error.value = "有账号未能导入，请检查 JSON 和登录凭据。";
      return;
    }
    mergeRows(target, rows);
    if (version === loginVersion) {
      closeDialog();
      Message.success(t("账号已导入"));
    }
  } catch (cause) {
    if (version === loginVersion) error.value = String(cause);
  } finally {
    transferring.value = null;
    if (version === loginVersion) submitting.value = false;
  }
}

function accountName(account: PlatformAccount): string {
  return display(account.nickname?.trim() || account.email?.trim() || account.name?.trim() || null) || t("账号");
}

function accountId(id: string): string {
  const value = props.displayText ? display(id) : id;
  return value.length <= 8 ? value : `${value.slice(0, 3)}****${value.slice(-3)}`;
}

function badgeClass(plan: string): string {
  const normalized = plan.toLowerCase().replace(/[_-]/g, " ");
  const key = /\b(free|trial|basic)\b/.test(normalized) ? "free"
    : /\bplus\b/.test(normalized) ? "plus"
      : /\b(pro|max|super|ultra)\b/.test(normalized) ? "proMax" : "team";
  const tone = key === "proMax" ? "pro-max" : key;
  const style = props.settings.badgeStyles?.[key] || props.settings.badgeStyle || "classic";
  return `${tone} badge-${style}`;
}

</script>

<template>
  <template v-if="choices.length">
    <header
      class="account-ops platform-toolbar"
      :class="{ 'platform-toolbar-long-copy': currentLanguage === 'en' || currentLanguage === 'ru' }"
      :aria-label="t('其他平台')"
    >
      <div class="platform-toolbar-row platform-toolbar-actions" role="group" :aria-label="t('操作')">
        <div class="platform-toolbar-status">
          <div class="status-line">
            <a-tag color="arcoblue">{{ t("全部") }} {{ visibleAccounts.length }}</a-tag>
            <a-tag v-if="abnormalCount" color="red" :title="`${t('异常账号')} ${abnormalCount}`">
              <span class="platform-alert-label">{{ t("异常账号") }}</span>
              <icon-exclamation-circle class="platform-alert-icon" aria-hidden="true" />
              {{ abnormalCount }}
            </a-tag>
          </div>
          <div v-if="refreshStatus.length" class="quota-countdown-group">
            <span
              v-for="{ scope, countdown } in refreshStatus"
              :key="scope"
              class="quota-countdown"
              :class="{ primary: scope === 'current' }"
              :title="`${t(refreshLabels[scope])} · ${countdown}`"
              :aria-label="t(refreshLabels[scope])"
              role="timer"
            >
              <icon-user-group v-if="scope === 'current'" aria-hidden="true" />
              <icon-list v-else aria-hidden="true" />
              <span class="platform-countdown-label" aria-hidden="true">{{ t(refreshLabels[scope]) }}</span>
              {{ countdown }}
            </span>
          </div>
        </div>
        <div class="account-batch-actions">
          <a-button
            v-if="choices.some(({ accountActions }) => accountActions)"
            class="batch-action batch-delete"
            status="danger"
            :aria-label="t('批量删除')"
            :title="t('批量删除')"
            :disabled="!canTransfer || !selectedRows.length"
            :loading="transferring === 'delete'"
            @click="confirmBatchRemove"
          >
            <template #icon><icon-delete /></template>
            <span class="platform-batch-label">{{ t("批量删除") }}</span>
          </a-button>
          <a-button
            class="batch-action batch-export"
            :aria-label="t('批量导出')"
            :title="t(selectedRows.length ? '导出已选账号' : '导出当前筛选结果')"
            :disabled="!canTransfer || !selectableRows.length"
            :loading="transferring === 'export'"
            @click="exportBatch"
          >
            <template #icon><icon-download /></template>
            <span class="platform-batch-label">{{ t("批量导出") }}{{ selectedRows.length ? ` (${selectedRows.length})` : "" }}</span>
          </a-button>
          <a-button
            class="batch-action batch-import"
            :aria-label="t('批量导入 JSON')"
            :title="t('批量导入 JSON')"
            :disabled="!canTransfer"
            @click="openBatchImport"
          >
            <template #icon><icon-import /></template>
            <span class="platform-batch-label">{{ t("批量导入 JSON") }}</span>
          </a-button>
          <a-button
            class="batch-action"
            :aria-label="t('额度自动刷新')"
            :title="t('额度自动刷新')"
            @click="openRefreshSettings"
          >
            <template #icon><icon-settings /></template>
            <span class="platform-batch-label">{{ t("额度自动刷新") }}</span>
          </a-button>
        </div>
        <div class="command-actions">
          <a-button
            class="command-button command-quota"
            :aria-label="t('刷新列表')"
            :title="t('刷新列表')"
            :loading="loading"
            :disabled="busy"
            @click="load()"
          >
            <template #icon><icon-refresh /></template>
            <span class="platform-refresh-label">{{ t("刷新列表") }}</span>
          </a-button>
          <a-button
            v-if="readChoices.length"
            class="command-button command-detect"
            :aria-label="t('读取当前账号')"
            :title="t('读取当前账号')"
            :loading="readingCurrent"
            :disabled="loading || busy"
            @click="openRead"
          >
            <template #icon><icon-scan /></template>
            <span class="platform-refresh-label">{{ t("读取当前账号") }}</span>
          </a-button>
          <a-button
            class="command-button command-privacy"
            :class="{ 'is-active': displayText }"
            :aria-label="privacyLabel"
            :title="privacyLabel"
            :aria-pressed="!!displayText"
            @click="emit('toggle-privacy')"
          >
            <template #icon>
              <icon-eye-invisible v-if="displayText" />
              <icon-eye v-else />
            </template>
            <span class="platform-preference-label">{{ privacyLabel }}</span>
          </a-button>
          <a-button
            class="command-button command-badge"
            :aria-label="t('徽章样式')"
            :title="t('徽章样式')"
            @click="emit('open-badge-style')"
          >
            <template #icon><icon-palette /></template>
            <span class="platform-preference-label">{{ t("徽章样式") }}</span>
          </a-button>
          <a-button type="primary" class="command-button command-add" :disabled="loading || busy" @click="openAdd()">
            <template #icon><icon-plus /></template>
            {{ t("添加账号") }}
          </a-button>
        </div>
      </div>

      <div class="account-ops-left platform-toolbar-row platform-toolbar-filters" role="group" :aria-label="t('筛选账号')">
        <a-checkbox
          v-if="choices.some(({ accountActions }) => accountActions)"
          :model-value="allSelected"
          :indeterminate="!allSelected && pageHasSelection"
          :disabled="!canTransfer || !selectablePageRows.length"
          @change="selectAllAccounts(Boolean($event))"
        >{{ t("全选") }}</a-checkbox>
        <PlatformPicker v-model="selection" :choices="choices" allow-all class="sort-select" />
        <a-select
          v-model="filter"
          class="platform-filter-select"
          :options="filterOptions"
          :aria-label="t('筛选账号')"
          :trigger-props="{ autoFitPopupWidth: false, autoFitPopupMinWidth: true }"
          allow-search
        />
        <a-input
          v-model="keyword"
          class="account-search-input"
          :placeholder="t('筛选邮箱 / 昵称 / 标签')"
          :input-attrs="{ 'aria-label': t('筛选邮箱 / 昵称 / 标签') }"
          allow-clear
        >
          <template #prefix><icon-search /></template>
        </a-input>
        <div class="platform-sort-controls">
          <a-select
            v-model="preferences.sortMode"
            class="sort-select"
            :aria-label="t('排序方式')"
            :title="t(platformSortLabels[preferences.sortMode])"
            :trigger-props="{ contentClass: 'account-filter-dropdown account-sort-dropdown' }"
            @change="preferences.sortDirection = preferences.sortMode === 'tags' || preferences.sortMode === 'quota_reset_countdown' ? 'asc' : 'desc'"
          >
            <a-option v-for="(label, mode) in platformSortLabels" :key="mode" :value="mode">{{ t(label) }}</a-option>
          </a-select>
          <a-radio-group v-model="preferences.sortDirection" type="button" :aria-label="t('排序方向')">
            <a-radio value="desc">{{ t("倒序") }}</a-radio>
            <a-radio value="asc">{{ t("正序") }}</a-radio>
          </a-radio-group>
        </div>
        <a-select v-model="preferences.pageSize" class="page-size-select" :aria-label="t('每页')">
          <a-option v-for="size in platformPageSizes" :key="size" :value="size">{{ t("每页") }} {{ size }}</a-option>
        </a-select>
        <a-button
          class="account-view-icon-button"
          :title="`${t('切换视图')} · ${viewModeLabel}`"
          :aria-label="`${t('切换视图')} · ${viewModeLabel}`"
          :aria-pressed="preferences.viewMode === 'list'"
          @click="preferences.viewMode = preferences.viewMode === 'card' ? 'list' : 'card'"
        >
          <template #icon><icon-list v-if="preferences.viewMode === 'card'" /><icon-apps v-else /></template>
        </a-button>
      </div>
    </header>

    <section class="accounts-page-content">
      <a-alert v-for="(message, index) in loadErrors" :key="index" type="error">{{ message }}</a-alert>
      <a-spin :loading="loading" class="accounts-spin" dot>
        <section
          v-if="filtered.length"
          class="account-grid"
          :class="preferences.viewMode === 'list'
            ? 'platform-account-list'
            : [gridLayout.classes, { 'platform-grid-with-balance': hasBalance }]"
          :style="preferences.viewMode === 'card' ? gridLayout.style : undefined"
        >
          <a-card
            v-for="{ target, account, key, name, email, subscriptionDate, hidden, summary, inlineQuotas, showQuotaDetails, quotaStatusText } in pageRows"
            :key="key"
            class="account-card platform-account-card"
            :class="{ active: isCurrent(target, account), pinned: account.pinned, 'platform-card-legacy': !target.accountActions }"
            :bordered="false"
          >
            <div class="account-head">
              <div class="account-identity-card">
                <span class="account-check-zone platform-account-icon" aria-hidden="true">
                  <img v-if="target.iconUrl" :src="target.iconUrl" alt="" />
                  <icon-apps v-else />
                </span>
                <div class="account-title">
                  <div class="account-title-main">
                    <span class="account-name" :title="name">{{ name }}</span>
                    <a-checkbox
                      v-if="target.accountActions"
                      class="account-check platform-account-check"
                      :model-value="selectedKeys.has(key)"
                      :disabled="!canTransfer"
                      @change="selectAccount(key, Boolean($event))"
                    >
                      <span class="platform-selection-label">{{ t("选择账号") }} {{ name }}</span>
                    </a-checkbox>
                  </div>
                  <div class="account-action-meta">
                    <small :title="`${t('账号 ID')} · ${accountId(account.id)}`">{{ t("账号 ID") }}: {{ accountId(account.id) }}</small>
                    <a-tooltip v-if="isCurrent(target, account)" :content="t('最近读取或切换的账号')">
                      <span class="current-account-pill identity-current-pill">{{ t("当前") }}</span>
                    </a-tooltip>
                    <span v-if="hidden" class="platform-hidden-pill">{{ t("已隐藏") }}</span>
                    <a-tooltip v-if="account.tags.length" :content="account.tags.map(display).join(' / ')">
                      <span class="account-tag-list">
                        <span v-for="(tag, index) in account.tags.slice(0, 2)" :key="index" class="account-tag-pill">{{ display(tag) }}</span>
                        <span v-if="account.tags.length > 2" class="account-tag-pill more">+{{ account.tags.length - 2 }}</span>
                      </span>
                    </a-tooltip>
                    <PlanBadge v-if="account.plan" :label="account.plan.toUpperCase()" :badge-class="badgeClass(account.plan)" />
                  </div>
                  <span v-if="email" class="platform-account-email" :title="email">{{ email }}</span>
                  <div class="platform-account-caption">
                    <span class="platform-account-label" :title="target.label">{{ target.label }}</span>
                    <small
                      v-if="subscriptionDate || hasMembership(account.plan)"
                      class="platform-subscription"
                      :class="{ 'is-expired': subscriptionDate && subscriptionDate < today }"
                      :title="subscriptionDate ? `${t('手动记录的会员到期日')} · ${subscriptionDate}` : t('会员到期日未提供')"
                    >
                      <icon-calendar />
                      <span>{{ subscriptionDate ? t(subscriptionDate < today ? "会员已到期" : "会员到期") : t("会员到期日未提供") }}</span>
                      <time v-if="subscriptionDate" :datetime="subscriptionDate">{{ subscriptionDate }}</time>
                    </small>
                  </div>
                </div>
              </div>
            </div>

            <div class="account-health">
              <AntigravityQuotaSummary v-if="summary?.length" :groups="summary" :status-clock-ms="statusClockMs" />
              <PlatformQuotaList
                v-else-if="inlineQuotas"
                v-bind="inlineQuotas"
                :status-clock-ms="statusClockMs"
                :hide-amounts="!!displayText"
              />
              <button
                v-if="showQuotaDetails"
                class="platform-quota-trigger"
                type="button"
                aria-haspopup="dialog"
                :aria-expanded="quotaDetailsKey === key"
                @click="openQuotaDetails(key, $event)"
              >
                <icon-bar-chart />
                <span>{{ t("额度详情") }}</span>
                <small>{{ formatLocalizedCount(account.quotas.length, "项") }}</small>
                <icon-right />
              </button>
              <div
                v-if="quotaStatusText && !(target.id === 'cursor' && refreshing.has(key) && account.quotaError)"
                class="platform-quota-status"
                :class="{
                  'quota-error': account.quotaError,
                  actionable: account.quotaIssue === 'unauthorized' || account.quotaIssue === 'reauthorize',
                }"
              >
                <span>{{ quotaStatusText }}</span>
                <a-button
                  v-if="account.quotaIssue === 'unauthorized'"
                  size="mini"
                  :disabled="!canRefresh(key)"
                  :loading="refreshing.has(key)"
                  @click="refresh(target, account)"
                >{{ t("刷新额度") }}</a-button>
                <a-button
                  v-else-if="account.quotaIssue === 'reauthorize'"
                  size="mini"
                  status="danger"
                  :disabled="busy || loading"
                  @click="openAdd(target, account)"
                >{{ t("重新授权") }}</a-button>
              </div>
            </div>

            <footer class="card-footer">
              <div class="footer-meta">
                <small class="account-last-used" :title="t('更新时间')">
                  {{ account.updatedAt === null ? "—" : formatWallTime(account.updatedAt) }}
                </small>
                <button
                  v-if="target.accountActions && account.phone"
                  class="footer-phone"
                  type="button"
                  :disabled="loading || busy"
                  :aria-label="t('绑定手机')"
                  @click="openDetails(target, account, 'phone')"
                >
                  <icon-phone />
                  <span>{{ display(account.phone) }}</span>
                </button>
                <button
                  v-if="target.acpWarmup"
                  class="footer-warmup"
                  :class="{ 'is-automatic': account.warmup?.automatic }"
                  type="button"
                  aria-haspopup="dialog"
                  :title="t(account.warmup?.automatic ? '自动预热已开启' : '额度预热')"
                  :aria-label="t(account.warmup?.automatic ? '自动预热已开启' : '额度预热')"
                  @click="openWarmup(target, account)"
                >
                  <icon-loading v-if="pendingWarmups.get(key) === 'run'" aria-hidden="true" />
                  <icon-fire v-else aria-hidden="true" />
                  {{ t("预热") }}
                  <span v-if="account.warmup?.automatic" class="warmup-dot" aria-hidden="true"></span>
                </button>
              </div>
              <div class="card-actions">
                <template v-if="target.accountActions">
                  <a-tooltip :content="t(account.pinned ? '取消置顶' : '置顶账号')">
                    <a-button
                      size="small"
                      :aria-label="t(account.pinned ? '取消置顶' : '置顶账号')"
                      :class="{ 'action-active': account.pinned }"
                      :loading="actionLoading(key, 'pin')"
                      :disabled="loading || busy"
                      @click="togglePin(target, account)"
                    >
                      <template #icon><icon-pushpin /></template>
                    </a-button>
                  </a-tooltip>
                  <a-tooltip :content="t('绑定手机')">
                    <a-button
                      size="small"
                      :aria-label="t('绑定手机')"
                      :disabled="loading || busy"
                      @click="openDetails(target, account, 'phone')"
                    >
                      <template #icon><icon-phone /></template>
                    </a-button>
                  </a-tooltip>
                  <a-tooltip :content="t('编辑')">
                    <a-button
                      size="small"
                      :aria-label="t('编辑')"
                      :disabled="loading || busy"
                      @click="openDetails(target, account, 'edit')"
                    >
                      <template #icon><icon-edit /></template>
                    </a-button>
                  </a-tooltip>
                  <a-tooltip :content="t('切换账号')">
                    <a-button
                      size="small"
                      :aria-label="t('切换账号')"
                      :loading="actionLoading(key, 'switch')"
                      :disabled="loading || busy"
                      @click="switchAccount(target, account)"
                    >
                      <template #icon><icon-play-arrow /></template>
                    </a-button>
                  </a-tooltip>
                </template>
                <a-tooltip :content="t('刷新额度')">
                  <a-button
                    size="small"
                    :aria-label="t('刷新额度')"
                    :loading="refreshing.has(key)"
                    :disabled="!canRefresh(key)"
                    @click="refresh(target, account)"
                  >
                    <template #icon><icon-refresh /></template>
                  </a-button>
                </a-tooltip>
                <a-tooltip v-if="target.accountActions" :content="t('导出')">
                  <a-button
                    size="small"
                    :aria-label="t('导出')"
                    :loading="actionLoading(key, 'export')"
                    :disabled="loading || busy"
                    @click="exportAccount(target, account)"
                  >
                    <template #icon><icon-download /></template>
                  </a-button>
                </a-tooltip>
                <a-tooltip :content="t('删除账号')">
                  <a-button
                    size="small"
                    :aria-label="t('删除账号')"
                    :loading="actionLoading(key, 'remove')"
                    :disabled="loading || busy"
                    @click="remove(target, account)"
                  >
                    <template #icon><icon-delete /></template>
                  </a-button>
                </a-tooltip>
              </div>
            </footer>
          </a-card>
        </section>

        <section v-else-if="!loading && (filter !== 'all' || keyword.trim())" class="account-filter-empty">
          <a-empty :description="t('没有匹配的账号')" />
        </section>

        <section v-else-if="!loading && hiddenAccounts.length" class="account-filter-empty">
          <a-empty :description="t('当前账号均已隐藏，可在筛选类别中选择「已隐藏」查看')" />
          <a-button size="small" @click="filter = 'hidden'">{{ t("查看已隐藏账号") }}</a-button>
        </section>

        <section v-else-if="!loading && !loadErrors.length" class="empty-wrap">
          <div class="empty-panel">
            <div class="empty-copy">
              <span class="empty-kicker">{{ platform?.label ?? t("全部平台") }}</span>
              <h2>{{ t("暂无账号") }}</h2>
              <p>{{ t("可在浏览器授权，或导入该平台的账号 JSON。") }}</p>
              <div class="empty-actions">
                <a-button type="primary" size="large" :disabled="busy" @click="openAdd()">
                  <template #icon><icon-plus /></template>
                  {{ t("添加账号") }}
                </a-button>
                <a-button size="large" :disabled="!canTransfer" @click="openBatchImport">
                  <template #icon><icon-import /></template>
                  {{ t("批量导入 JSON") }}
                </a-button>
              </div>
            </div>
            <div class="empty-preview" aria-hidden="true">
              <div class="preview-card preview-card-main">
                <div class="preview-head">
                  <span class="preview-dot" />
                  <span class="preview-line short" />
                </div>
                <div class="preview-line wide" />
                <div class="preview-line" />
                <div class="preview-footer"><span /><span /></div>
              </div>
              <div class="preview-card preview-card-back">
                <div class="preview-head">
                  <span class="preview-dot muted" />
                  <span class="preview-line short" />
                </div>
                <div class="preview-line wide" />
                <div class="preview-line short" />
              </div>
            </div>
          </div>
        </section>
      </a-spin>
      <div v-if="pageCount > 1 || selectedRows.length" class="pagination-bar platform-pagination">
        <div class="pagination-selection">
          <span>{{ t("已选择") }} {{ selectedRows.length }} {{ t("个账号") }}</span>
          <a-button
            v-if="selectedRows.length"
            size="mini"
            type="text"
            :disabled="!canTransfer"
            @click="selectedKeys.clear()"
          >{{ t("清空选择") }}</a-button>
        </div>
        <a-pagination
          v-if="pageCount > 1"
          v-model:current="currentPage"
          :total="filtered.length"
          :page-size="preferences.pageSize"
          :simple="viewportWidth < 760"
        />
        <div class="pagination-summary">{{ t("共") }} {{ filtered.length }} {{ t("条") }}</div>
      </div>
    </section>

    <a-modal
      v-model:visible="refreshSettingsVisible"
      :title="t('额度自动刷新')"
      :ok-text="t('保存')"
      :cancel-text="t('取消')"
      width="min(520px, 94vw)"
      unmount-on-close
      @ok="saveRefreshSettings"
    >
      <p class="platform-refresh-hint">{{ t("打开插件页后开始计时。当前账号刷新覆盖各平台的当前账号，当前页刷新只更新这一页。填 0 可关闭。") }}</p>
      <div v-for="scope in platformRefreshScopes" :key="scope" class="platform-refresh-setting">
        <label :for="`platform-refresh-${scope}`">{{ t(refreshSettingLabels[scope]) }}</label>
        <a-input-number
          v-model="refreshDraft[scope]"
          :input-attrs="{ id: `platform-refresh-${scope}` }"
          :min="0"
          :max="platformRefreshMaxMinutes"
          :precision="0"
          mode="button"
        >
          <template #suffix>{{ t("分钟") }}</template>
        </a-input-number>
      </div>
    </a-modal>

    <PlatformWarmupModal
      v-if="warmupDialog"
      :platform-id="warmupDialog.target.id"
      :platform-label="warmupDialog.target.label"
      :account-name="accountName(warmupDialog.account)"
      :state="warmupDialog.account.warmup"
      :pending="pendingWarmups.get(warmupDialog.key)"
      :error="warmupError"
      :now-ms="nowMs"
      @close="closeWarmup"
      @run="updateWarmup()"
      @automatic="updateWarmup"
    />

    <a-modal
      :visible="!!quotaDetails"
      :title="t('额度详情')"
      :ok-text="t('关闭')"
      :hide-cancel="true"
      width="min(600px, 94vw)"
      :body-style="{ padding: '16px clamp(16px, 4vw, 28px) 22px' }"
      role="dialog"
      aria-modal="true"
      :aria-label="t('额度详情')"
      unmount-on-close
      @update:visible="!$event && (quotaDetailsKey = null)"
      @open="quotaScroll?.focus()"
      @close="restoreQuotaFocus"
    >
      <template v-if="quotaDetails">
        <p class="platform-quota-context">{{ quotaDetails.target.label }} · {{ accountName(quotaDetails.account) }}</p>
        <div ref="quotaScroll" class="platform-quota-scroll" tabindex="0">
          <PlatformQuotaList
            v-bind="quotaDetails.quotas"
            :status-clock-ms="statusClockMs"
            :hide-amounts="!!displayText"
          />
          <p
            v-if="quotaDetails.quotaStatusText"
            class="platform-quota-status"
            :class="{ 'quota-error': quotaDetails.account.quotaError }"
          >{{ quotaDetails.quotaStatusText }}</p>
        </div>
      </template>
    </a-modal>

    <a-modal
      :visible="editing?.kind === 'edit'"
      :title="t('编辑账号')"
      :ok-text="t('保存')"
      :width="editing?.target.accountJsonEditing ? 'min(760px, 94vw)' : undefined"
      :mask-closable="false"
      :on-before-ok="saveDetails"
      :ok-button-props="{ disabled: busy || loading || (detailsTab === 'json' && !detailsJson.revision) }"
      unmount-on-close
      @cancel="closeDetails"
    >
      <a-tabs
        v-if="editing?.target.accountJsonEditing"
        :active-key="detailsTab"
        hide-content
        @change="changeDetailsTab"
      >
        <a-tab-pane key="form" :title="t('表单')" />
        <a-tab-pane key="json" title="JSON" />
      </a-tabs>
      <div v-if="detailsTab === 'json'">
        <a-spin v-if="detailsJson.loading" :tip="t('正在读取账号 JSON…')" />
        <a-alert v-else-if="detailsJson.error" type="error">
          {{ t(detailsJson.error) }}
          <a-button size="small" @click="loadDetailsJson">{{ t('重新读取') }}</a-button>
        </a-alert>
        <a-textarea
          v-else
          v-model="detailsJson.text"
          class="token-textarea json-edit-area"
          :auto-size="{ minRows: 12, maxRows: 20 }"
          :textarea-attrs="{ 'aria-label': t('账号 JSON'), spellcheck: false, autocomplete: 'off', autocapitalize: 'off' }"
        />
      </div>
      <a-form v-else :model="detailsForm" layout="vertical">
        <a-form-item :label="t('账号名称')">
          <a-input
            v-model="detailsForm.nickname"
            :placeholder="editing ? accountName(editing.account) : ''"
            :max-length="120"
            :input-attrs="{ 'aria-label': t('账号名称') }"
          />
        </a-form-item>
        <a-form-item :label="t('标签')">
          <a-select
            v-model="detailsForm.tags"
            :placeholder="t('选择或输入标签')"
            :aria-label="t('标签')"
            multiple
            allow-create
            allow-clear
          >
            <a-option v-for="tag in tagOptions" :key="tag" :value="tag">{{ tag }}</a-option>
          </a-select>
        </a-form-item>
        <a-form-item :label="t('会员到期日')">
          <input
            v-model="detailsForm.subscriptionDate"
            type="date"
            class="platform-subscription-input"
            min="1000-01-01"
            max="9999-12-31"
            :aria-label="t('会员到期日')"
          />
          <template #extra>{{ t("按会员页面填写，留空可清除。") }}</template>
        </a-form-item>
        <a-form-item :label="t('隐藏账号')">
          <div class="platform-hidden-switch">
            <a-switch v-model="detailsForm.hidden" :aria-label="t('隐藏账号')" />
            <span>{{ t("在默认列表中隐藏此账号") }}</span>
          </div>
          <template #extra>{{ t("开启后不会在默认列表显示，可在筛选类别中选择「已隐藏」查看。") }}</template>
        </a-form-item>
      </a-form>
    </a-modal>

    <PhoneModal
      :visible="editing?.kind === 'phone'"
      :account-name="editing ? accountName(editing.account) : ''"
      :phone-form="detailsForm"
      :max-length="60"
      :saving="busy"
      @update:visible="!$event && closeDetails()"
      @save="saveDetails"
    />

    <a-modal
      :visible="batchImportVisible"
      :title="t('批量导入 JSON')"
      width="min(560px, calc(100vw - 32px))"
      :mask-closable="false"
      :esc-to-close="transferring !== 'import'"
      :closable="transferring !== 'import'"
      unmount-on-close
      @cancel="closeBatchImport"
    >
      <div class="platform-dialog">
        <p class="platform-batch-hint">{{ t("批量导出的 JSON 会自动匹配平台。导入其他 JSON 时，请选择所属平台。") }}</p>
        <PlatformPicker v-model="batchImportPlatform" :choices="choices" :disabled="transferring === 'import'" allow-clear />
        <div class="platform-batch-file-actions">
          <input
            ref="batchFileInput"
            type="file"
            class="hidden-file-input"
            accept=".json,application/json"
            multiple
            @change="chooseBatchFiles"
          />
          <a-button :disabled="transferring === 'import'" @click="batchFileInput?.click()">
            <template #icon><icon-folder /></template>
            {{ t("选择 JSON 文件") }}
          </a-button>
          <a-button
            v-if="batchImportFiles.length"
            type="text"
            :disabled="transferring === 'import'"
            @click="batchImportFiles = []; batchImportIssues = []"
          >{{ t("清空选择") }}</a-button>
        </div>
        <ul v-if="batchImportFiles.length" class="platform-batch-file-list">
          <li v-for="(file, index) in batchImportFiles" :key="index">{{ file.name }}</li>
        </ul>
        <a-textarea
          v-else
          v-model="batchImportText"
          :rows="7"
          :disabled="transferring === 'import'"
          :placeholder="t('也可以粘贴账号 JSON')"
          :aria-label="t('粘贴的 JSON')"
          spellcheck="false"
          @input="batchImportIssues = []"
        />
        <a-alert v-if="batchImportIssues.length" type="warning">
          <ul class="platform-batch-file-list">
            <li v-for="(issue, index) in batchImportIssues" :key="index">{{ issue }}</li>
          </ul>
        </a-alert>
      </div>
      <template #footer>
        <a-button :disabled="transferring === 'import'" @click="closeBatchImport">{{ t("取消") }}</a-button>
        <a-button
          type="primary"
          :loading="transferring === 'import'"
          :disabled="!canTransfer || (!batchImportFiles.length && !batchImportText.trim())"
          @click="importBatch"
        >{{ t("导入") }}</a-button>
      </template>
    </a-modal>

    <a-modal
      :visible="dialog !== null"
      :title="t(dialog === 'read' ? '读取当前账号' : method === 'json' ? '导入 JSON' : reauthorizing ? '重新授权账号' : '添加账号')
        + (dialogPlatform && !showPlatformPicker ? ` · ${dialogPlatform.label}` : '')"
      :footer="false"
      :mask-closable="false"
      @cancel="closeDialog"
    >
      <PlatformPicker
        v-if="showPlatformPicker"
        v-model="dialogSelection"
        :choices="dialogChoices"
        :allow-all="dialog === 'read'"
        :disabled="starting || submitting || !!login"
        class="platform-dialog-picker"
      />
      <a-button
        v-if="dialog === 'read'"
        type="primary"
        :disabled="busy || loading || (!!dialogSelection && !dialogPlatform)"
        @click="readCurrent(dialogPlatform ? [dialogPlatform] : readChoices)"
      >{{ t("读取当前账号") }}</a-button>
      <a-tabs v-else-if="dialogPlatform" :active-key="method" @change="changeAddMethod">
        <a-tab-pane key="login" :title="t('浏览器授权')">
          <div class="platform-dialog">
            <strong v-if="reauthorizing">{{ accountName(reauthorizing) }}</strong>
            <a-select v-if="dialogPlatform.loginOptions.length && !login" v-model="loginOption" :aria-label="t('授权方式')">
              <a-option v-for="option in dialogPlatform.loginOptions" :key="option" :value="option">
                {{ ({ en: 'Global', cn: '中国', zai: 'Z.AI', bigmodel: 'BigModel' })[option] ?? option }}
              </a-option>
            </a-select>
            <a-button v-if="!login" type="primary" :loading="starting" @click="startLogin">{{ t("打开浏览器授权") }}</a-button>
            <template v-else>
              <div v-if="login.userCode" class="platform-device">
                <span>{{ t("设备验证码") }}</span><code>{{ login.userCode }}</code>
                <a-button size="small" @click="copyDeviceCode(login.userCode)">{{ t("复制") }}</a-button>
              </div>
              <span v-if="completing && dialogPlatform.login !== 'code'">{{ t("正在等待浏览器授权") }}</span>
              <div class="platform-login-actions">
                <a-button type="outline" @click="reopenLogin">{{ t("重新打开授权页") }}</a-button>
                <a-button @click="copyDeviceCode(login.url)">{{ t("复制链接") }}</a-button>
              </div>
              <a-input
                v-if="dialogPlatform.login !== 'browser'"
                v-model="code"
                :placeholder="t(dialogPlatform.login === 'code' ? '粘贴授权码' : '也可以粘贴授权回调地址')"
                :input-attrs="{ autocomplete: 'off', spellcheck: false }"
              />
              <a-button
                v-if="dialogPlatform.login !== 'browser'"
                type="primary"
                :disabled="!code.trim()"
                :loading="dialogPlatform.login === 'code' ? completing : submitting"
                @click="dialogPlatform.login === 'code' ? finishLogin() : submitCallback()"
              >{{ t("提交授权") }}</a-button>
            </template>
          </div>
        </a-tab-pane>
        <a-tab-pane v-if="!reauthorizing" key="json" :title="t('导入 JSON')">
          <div class="platform-dialog">
            <a-textarea v-model="jsonInput" :rows="7" :max-length="500000" :placeholder="t('粘贴该平台导出的账号 JSON')" />
            <a-button type="primary" :loading="submitting" :disabled="!jsonInput.trim()" @click="importJson">{{ t("导入") }}</a-button>
          </div>
        </a-tab-pane>
      </a-tabs>
      <a-alert v-if="error" type="error" class="platform-error">{{ t(error) }}</a-alert>
    </a-modal>
  </template>
</template>

<style scoped>
.platform-toolbar.account-ops {
  display: block;
  padding: 0;
  container: platform-toolbar / inline-size;
}
.platform-toolbar-row {
  display: flex;
  align-items: center;
  flex-wrap: nowrap;
  gap: 8px;
  padding: 9px 12px;
}
.platform-toolbar-row + .platform-toolbar-row {
  border-top: 1px solid var(--line);
}
.platform-toolbar-actions .platform-toolbar-status,
.platform-toolbar-actions .status-line,
.platform-toolbar-actions .quota-countdown-group,
.platform-toolbar-actions .account-batch-actions,
.platform-toolbar-actions .command-actions {
  display: flex;
  align-items: center;
  flex: 0 0 auto;
  flex-wrap: nowrap;
  gap: 6px;
  width: auto;
  white-space: nowrap;
}
.platform-toolbar-actions .account-batch-actions {
  margin-inline-start: auto;
}
.platform-toolbar-actions .command-actions {
  padding-inline-start: 8px;
  border-inline-start: 1px solid var(--line);
}
.platform-toolbar-actions .command-actions .arco-btn,
.platform-toolbar-actions .account-batch-actions .arco-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  height: 34px;
  min-width: 34px;
  padding: 0 8px;
}
.platform-toolbar-actions :deep(.arco-btn .arco-btn-icon) {
  margin: 0;
}
.platform-alert-icon {
  display: none;
}
.platform-toolbar-actions .quota-countdown {
  gap: 5px;
  padding-inline: 9px;
  font-variant-numeric: tabular-nums;
}
.platform-toolbar-filters :deep(.sort-select),
.platform-toolbar-filters :deep(.platform-filter-select) {
  flex: 1 1 168px;
  width: auto;
  min-width: 100px;
  max-width: 190px;
}
.platform-toolbar:not(.platform-toolbar-long-copy) .platform-toolbar-filters :deep(.sort-select) {
  min-width: 130px;
}
.platform-toolbar-filters :deep(.account-search-input) {
  flex: 2 1 300px;
  width: auto;
  min-width: 130px;
  max-width: none;
}
.platform-sort-controls {
  display: flex;
  align-items: center;
  flex: 1 1 290px;
  min-width: min-content;
  max-width: 310px;
  gap: 6px;
}
.platform-sort-controls :deep(.sort-select) {
  width: 0;
}
.platform-toolbar-filters :deep(.page-size-select .arco-select-view-value) {
  overflow: hidden;
  text-overflow: ellipsis;
}
@container platform-toolbar (max-width: 2400px) {
  .platform-toolbar-long-copy .platform-batch-label {
    display: none;
  }
}
@container platform-toolbar (max-width: 1800px) {
  .platform-toolbar-long-copy :is(.platform-preference-label, .platform-countdown-label) {
    display: none;
  }
}
@container platform-toolbar (max-width: 1630px) {
  .platform-batch-label {
    display: none;
  }
}
@container platform-toolbar (max-width: 1350px) {
  .platform-toolbar-long-copy .platform-refresh-label {
    display: none;
  }
}
@container platform-toolbar (max-width: 1270px) {
  .platform-preference-label,
  .platform-countdown-label {
    display: none;
  }
}
@container platform-toolbar (max-width: 1040px) {
  .platform-refresh-label,
  .platform-alert-label {
    display: none;
  }
  .platform-alert-icon {
    display: inline-block;
  }
}
@container platform-toolbar (max-width: 840px) {
  .platform-toolbar-row {
    overflow-x: auto;
  }
}
.platform-refresh-hint {
  margin: 0 0 12px;
  color: var(--text-soft);
}
.platform-refresh-setting {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 8px 16px;
  padding: 12px 0;
}
.platform-refresh-setting + .platform-refresh-setting {
  border-top: 1px solid var(--line);
}
.platform-refresh-setting :deep(.arco-input-number) {
  width: 180px;
}
.platform-grid-with-balance {
  --additional-quota-height: 46px;
}
.account-grid .account-card.platform-account-card {
  height: auto;
}
.account-grid .account-card.platform-account-card :deep(.arco-card-body) {
  min-height: 100%;
  border: 0;
}
.account-grid .platform-account-card .account-health {
  padding-bottom: 14px;
}
.platform-account-list.account-grid {
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
}
.platform-account-list .account-card.platform-account-card,
.account-grid.platform-account-list .platform-account-card .account-health,
.platform-account-list .card-footer {
  min-height: 0;
}
.account-grid.platform-account-list .platform-account-card .account-health {
  min-width: 0;
  padding: 10px 14px;
}
.platform-account-list .card-actions {
  flex-wrap: wrap;
}
.accounts-page-content .platform-pagination {
  flex-wrap: wrap;
  gap: 8px 14px;
  margin-top: 12px;
}
@media (min-width: 1120px) {
  .account-grid.platform-account-list .platform-account-card :deep(.arco-card-body) {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr) minmax(0, 0.85fr);
    align-items: center;
  }
  .platform-account-list .platform-account-card .account-identity-card {
    border-bottom: 0;
    background: transparent;
  }
  .platform-account-list .card-footer {
    border-top: 0;
  }
  .platform-account-list .account-health :deep(.quota-panel) {
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr));
  }
}
.platform-account-icon {
  border-radius: 8px;
  color: #4e6280;
  background: #eff4fb;
  font-size: 17px;
}
.platform-account-icon img {
  width: 24px;
  height: 24px;
  object-fit: contain;
}
.platform-account-card .account-title-main {
  gap: 6px;
}
.platform-account-card .platform-account-check {
  padding-inline-start: 0;
}
.platform-selection-label {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}
.platform-account-caption {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-width: 0;
  color: var(--text-soft);
  white-space: nowrap;
}
.platform-account-email,
.platform-account-label,
.platform-subscription > span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.platform-account-email {
  max-width: 100%;
  color: var(--text-soft);
  font-size: 12px;
}
.platform-account-label {
  min-width: 0;
  font-size: 11px;
  font-weight: 600;
}
.platform-subscription {
  display: inline-flex;
  align-items: center;
  min-width: 0;
  gap: 5px;
  padding-inline-start: 8px;
  border-inline-start: 1px solid var(--line);
  font-size: 12px;
}
.platform-subscription > svg,
.platform-subscription > time {
  flex: none;
}
.platform-subscription.is-expired {
  color: #b42318;
}
.platform-subscription-input {
  width: 100%;
  min-height: 32px;
  min-width: 0;
  padding: 4px 10px;
  border: 1px solid var(--line);
  border-radius: 4px;
  background: var(--surface-strong);
  color: var(--text-main);
}
.platform-subscription-input:focus-visible {
  outline: 2px solid var(--blue);
  outline-offset: 1px;
}
.platform-account-card .account-action-meta small {
  flex: 1 1 0;
}
.platform-account-card .account-action-meta :deep(.plan-badge) {
  flex-shrink: 1;
  min-width: 0;
  max-width: 46%;
}
.platform-account-card .account-tag-list {
  flex: 0 1 auto;
  min-width: 0;
  max-width: 45%;
  overflow: hidden;
}
.platform-account-card :deep(.plan-badge-label),
.platform-account-card .account-tag-pill {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
}
.platform-account-card .account-tag-pill {
  display: block;
  max-width: 8em;
  line-height: 20px;
}
.platform-account-card .account-tag-pill:only-child {
  max-width: 100%;
}
.empty-preview .preview-head .preview-line {
  height: 11px;
  margin-top: 0;
}
.platform-quota-trigger {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-height: 44px;
  padding: 8px 12px;
  border: 1px solid var(--line);
  border-radius: 8px;
  background: #f5f8fc;
  color: var(--blue);
  font-size: 13px;
  font-weight: 720;
  text-align: start;
  cursor: pointer;
}
.platform-quota-trigger:hover {
  border-color: var(--line-strong);
  background: #edf4ff;
}
.platform-quota-trigger span {
  flex: 1;
}
.platform-quota-trigger small {
  flex: 0 0 auto;
  color: var(--text-soft);
  font-size: 11px;
  font-weight: 650;
}
.platform-quota-trigger > svg {
  flex: 0 0 auto;
}
.platform-quota-context {
  margin: 0 0 12px;
  color: var(--text-soft);
  overflow-wrap: anywhere;
}
.platform-quota-scroll {
  max-height: min(54vh, 520px);
  overflow-y: auto;
  overscroll-behavior: contain;
}
.platform-quota-scroll:deep(.quota-metrics) {
  grid-auto-rows: minmax(70px, auto);
}
.platform-quota-scroll:deep(.quota-window-label > span) {
  white-space: normal;
  overflow-wrap: anywhere;
}
.platform-quota-status {
  margin: 8px 0 0;
  color: var(--text-soft);
  font-size: 12px;
}
.platform-quota-status.quota-error {
  color: #b42318;
}
.footer-warmup {
  display: inline-flex;
  flex-shrink: 0;
  align-items: center;
  gap: 4px;
  padding: 4px 8px;
  border: 1px solid var(--color-border-2);
  border-radius: 999px;
  background: var(--color-fill-1);
  color: var(--color-text-2);
  font-size: 12px;
  font-weight: 650;
  white-space: nowrap;
  cursor: pointer;
}
.footer-warmup > svg {
  font-size: 14px;
}
.footer-warmup:hover,
.footer-warmup.is-automatic {
  border-color: var(--color-warning-light-3);
  background: var(--color-warning-light-1);
  color: rgb(var(--orange-7));
}
.footer-warmup:focus-visible {
  outline: 2px solid var(--blue);
  outline-offset: 2px;
}
.warmup-dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: currentColor;
}
.account-grid .account-card.platform-card-legacy .card-actions {
  justify-content: flex-start;
  gap: 8px;
}
.platform-dialog { display: grid; gap: 10px; }
.platform-dialog-picker { margin-bottom: 12px; }
.platform-batch-hint { margin: 0; color: var(--text-soft); }
.platform-batch-file-actions { display: flex; flex-wrap: wrap; gap: 8px; }
.platform-batch-file-list {
  max-height: 140px;
  margin: 0;
  padding-inline-start: 18px;
  overflow: auto;
  overflow-wrap: anywhere;
}
.platform-device { display: flex; gap: 10px; align-items: center; }
.platform-login-actions { display: flex; flex-wrap: wrap; gap: 8px; }
.platform-hidden-switch { display: inline-flex; align-items: center; gap: 10px; }
.platform-hidden-pill {
  display: inline-flex;
  align-items: center;
  padding: 0 7px;
  height: 20px;
  border-radius: 999px;
  background: var(--color-fill-2);
  color: var(--text-soft);
  font-size: 11px;
  font-weight: 600;
}
.platform-error { margin-top: 12px; }
</style>
