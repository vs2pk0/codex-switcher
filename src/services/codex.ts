import type { AccountColumnsSetting } from "./accountLayout";
import type { ApiModelSettings } from "./apiModelSettings";
import { invoke } from "@tauri-apps/api/core";
import type { CodexAccount } from "../types/codex";
import type { CodexSessionVisibilityRepairSummary } from "./session";

export type CodexExportFormat =
  | "switcher_json"
  | "token_json"
  | "cockpit_tools"
  | "sub2api"
  | "cpa";

export interface CodexOAuthLoginStartResponse {
  loginId: string;
  authUrl: string;
  listenerWarning?: string;
}

export interface CodexResetCreditConsumeResult {
  quotaRefreshError?: string;
}

export interface CodexSwitcherSettings {
  apiModelSettings: ApiModelSettings;
  resetConfigOnAccountSwitch: boolean;
  repairSessionsOnAccountSwitch: boolean;
  monitorQuota: boolean;
  quotaRefreshMinutes: number;
  currentAccountRefreshMinutes: number;
  quotaNextRefreshAt?: number;
  currentAccountNextRefreshAt?: number;
  sortMode: string;
  sortDirection: "asc" | "desc";
  customOrder: string[];
  pinnedAccountIds: string[];
  accountTypeFilter: string;
  pageSize: number;
  accountViewMode: "card" | "compact" | "table";
  sidebarEnabled: boolean;
  acpMenuEnabled: boolean;
  pluginManagementUnlocked: boolean;
  pluginManagementEnabled: boolean;
  showQuotaCountdowns: boolean;
  showAdditionalQuotaWindows: boolean;
  tokenKeeperEnabled: boolean;
  badgeStyle: string;
  badgeStyles: Record<string, string>;
  maxColumns: AccountColumnsSetting;
  language: string;
  timeZone: string;
}

export interface CodexSwitcherPaths {
  appDir: string;
  accountsJson: string;
  settingsJson: string;
  backupDir: string;
  accountDir: string;
  sessionDir: string;
  statisticsDir: string;
  dataDir: string;
  codexHome: string;
}

export type CodexConfigFileKind = "auth" | "config";

export interface CodexConfigFileContent {
  kind: CodexConfigFileKind;
  name: "auth.json" | "config.toml";
  path: string;
  content: string;
  exists: boolean;
}

export interface CodexApiKeyModel {
  id: string;
  ownedBy?: string;
}

export interface CodexApiKeyBalance {
  provider: string;
  balanceKind: "wallet" | "key_quota" | "subscription" | "unlimited";
  availableAmount?: number | null;
  usedAmount?: number | null;
  totalAmount?: number | null;
  currency: string;
  unlimited: boolean;
  planName?: string | null;
}

export type CodexApiKeyBalanceStatus = "loading" | "success" | "error" | "consent_required";

export interface CodexApiKeyBalanceState {
  status: CodexApiKeyBalanceStatus;
  balance?: CodexApiKeyBalance;
  error?: string;
  fetchedAt: number;
}

export interface CodexSwitcherBackupFile {
  name: string;
  path: string;
  createdAt: string;
  sizeBytes: number;
  sourceInstanceId?: string | null;
  sourceInstanceName?: string | null;
  manual: boolean;
}

export interface CodexSwitcherBackupProgressEvent {
  taskId: string;
  status: "running" | "completed" | "failed";
  progress: number;
  message: string;
  backupFile?: CodexSwitcherBackupFile | null;
}

export interface CodexSessionRestoreResult {
  restored: boolean;
  visibilityRepaired: boolean;
  visibility?: CodexSessionVisibilityRepairSummary | null;
  warning?: string | null;
}

export interface CodexAccountSwitchResult {
  account: CodexAccount;
  synchronizedSessionProviderCount: number;
  warning?: string | null;
}

export interface CodexSessionModelCompatibilityRepairSummary {
  targetProvider: string;
  repairedRolloutFileCount: number;
  rewrittenRolloutModelFieldCount: number;
  synchronizedRolloutProviderCount: number;
  removedEncryptedReasoningItemCount: number;
  removedEncryptedCompactionItemCount: number;
  repairedItemIdCount: number;
  repairedCompactionMetadataCount: number;
  rebuiltProtocolContextCount: number;
  reducedProtocolContextCount: number;
  repairedThreadCount: number;
  synchronizedCatalogRowCount: number;
  repairedDatabaseCount: number;
  backupDirs: string[];
  warnings?: string[];
}

export async function reloadCodexAfterSessionVisibilityRepair(
  summary: Pick<CodexSessionVisibilityRepairSummary, "desktopReloadRequired">,
  restart: () => Promise<string> = restartCodexApp,
): Promise<string | null> {
  if (summary.desktopReloadRequired !== true) return null;
  return restart();
}

export function listCodexAccounts(): Promise<CodexAccount[]> {
  return invoke("list_codex_accounts");
}

export function getCurrentCodexAccount(): Promise<CodexAccount | null> {
  return invoke("get_current_codex_account");
}

export function detectCurrentCodexAccount(): Promise<CodexAccount | null> {
  return invoke("detect_current_codex_account");
}

export function importCodexFromJson(jsonContent: string): Promise<CodexAccount[]> {
  return invoke("import_codex_from_json", { jsonContent });
}

export function importCodexFromLocal(): Promise<CodexAccount[]> {
  return invoke("import_codex_from_local");
}

export function startCodexOAuthLogin(): Promise<CodexOAuthLoginStartResponse> {
  return invoke("codex_oauth_login_start");
}

export function openCodexOAuthBrowser(loginId: string): Promise<void> {
  return invoke("codex_oauth_open_browser", { loginId });
}

export function submitCodexOAuthCallbackUrl(input: {
  loginId: string;
  callbackUrl: string;
}): Promise<void> {
  return invoke("codex_oauth_submit_callback_url", {
    loginId: input.loginId,
    callbackUrl: input.callbackUrl,
  });
}

export function completeCodexOAuthLogin(loginId: string): Promise<CodexAccount> {
  return invoke("codex_oauth_login_completed", { loginId });
}

export function cancelCodexOAuthLogin(loginId?: string): Promise<void> {
  return invoke("codex_oauth_login_cancel", { loginId: loginId || null });
}

export function openExternalUrl(url: string): Promise<void> {
  return invoke("open_external_url", { url });
}

export function addCodexAccountWithApiKey(input: {
  apiKey: string;
  apiBaseUrl?: string;
  apiProviderName?: string;
  apiOfficialUrl?: string;
  accountName?: string;
  boundOauthAccountId?: string;
  boundOauthUseLocalGateway?: boolean;
}): Promise<CodexAccount> {
  return invoke("add_codex_account_with_api_key", {
    apiKey: input.apiKey,
    apiBaseUrl: input.apiBaseUrl || null,
    apiProviderName: input.apiProviderName || null,
    apiOfficialUrl: input.apiOfficialUrl || null,
    apiOfficialURL: input.apiOfficialUrl || null,
    api_official_url: input.apiOfficialUrl || null,
    accountName: input.accountName || null,
    boundOauthAccountId: input.boundOauthAccountId || null,
    boundOauthUseLocalGateway: input.boundOauthUseLocalGateway ?? false,
  });
}

export function updateCodexApiKeyCredentials(input: {
  accountId: string;
  apiKey: string;
  apiBaseUrl?: string;
  apiProviderName?: string;
  apiOfficialUrl?: string;
  accountName?: string;
  tags?: string[];
  isHidden?: boolean;
  quotaListEnabled?: boolean;
  quotaListStacked?: boolean;
}): Promise<CodexAccount> {
  return invoke("update_codex_api_key_credentials", {
    input: {
      accountId: input.accountId,
      apiKey: input.apiKey,
      apiBaseUrl: input.apiBaseUrl || null,
      apiProviderName: input.apiProviderName || null,
      apiOfficialUrl: input.apiOfficialUrl || null,
      accountName: input.accountName || null,
      tags: input.tags || [],
      isHidden: Boolean(input.isHidden),
      quotaListEnabled: input.quotaListEnabled ?? null,
      quotaListStacked: input.quotaListStacked ?? null,
    },
  });
}

export function fetchCodexApiKeyModels(accountId: string): Promise<CodexApiKeyModel[]> {
  return invoke("fetch_codex_api_key_models", { accountId });
}

export function fetchCodexApiKeyBalance(
  accountId: string,
  approvedInsecureHttpOrigin?: string,
): Promise<CodexApiKeyBalance> {
  return invoke("fetch_codex_api_key_balance", {
    accountId,
    approvedInsecureHttpOrigin: approvedInsecureHttpOrigin || null,
  });
}

export function checkCodexApiKeyModelAccess(accountId: string): Promise<boolean> {
  return invoke("check_codex_api_key_model_access", { accountId });
}

export function setCodexApiKeyDefaultModel(input: {
  accountId: string;
  modelId: string;
}): Promise<CodexAccount> {
  return invoke("set_codex_api_key_default_model", {
    accountId: input.accountId,
    modelId: input.modelId,
  });
}

export function updateCodexAccountProfile(input: {
  accountId: string;
  accountName?: string;
  tags?: string[];
  isHidden?: boolean;
}): Promise<CodexAccount> {
  return invoke("update_codex_account_profile", {
    accountId: input.accountId,
    accountName: input.accountName || null,
    tags: input.tags || [],
    isHidden: Boolean(input.isHidden),
  });
}

export function completeCodexHiddenAccountCleanup(accountId: string): Promise<CodexAccount> {
  return invoke("complete_codex_hidden_account_cleanup", { accountId });
}

export function updateCodexAccountFromJson(input: {
  accountId: string;
  jsonContent: string;
}): Promise<CodexAccount> {
  return invoke("update_codex_account_from_json", {
    accountId: input.accountId,
    jsonContent: input.jsonContent,
  });
}

export function updateCodexApiKeyBoundOAuthAccount(input: {
  accountId: string;
  boundOauthAccountId?: string | null;
  boundOauthUseLocalGateway?: boolean;
}): Promise<CodexAccount> {
  return invoke("update_codex_api_key_bound_oauth_account", {
    accountId: input.accountId,
    boundOauthAccountId: input.boundOauthAccountId || null,
    boundOauthUseLocalGateway: input.boundOauthUseLocalGateway ?? false,
  });
}

export function updateCodexAccountPhone(input: {
  accountId: string;
  phone: string;
}): Promise<CodexAccount> {
  return invoke("update_codex_account_phone", {
    accountId: input.accountId,
    phone: input.phone,
  });
}

export function exportCodexAccounts(
  accountIds: string[],
  format: CodexExportFormat = "switcher_json",
): Promise<string> {
  return invoke("export_codex_accounts", { accountIds, format });
}

export interface ExportDownloadResult {
  fileName: string;
  path: string;
}

export function downloadCodexExport(content: string, filename: string): Promise<ExportDownloadResult> {
  return invoke("download_codex_export", { content, filename });
}

export function deleteCodexAccount(accountId: string): Promise<void> {
  return invoke("delete_codex_account", { accountId });
}

export function switchCodexAccount(
  accountId: string,
  instanceId = "default",
): Promise<CodexAccountSwitchResult> {
  return invoke("switch_codex_account", { accountId, instanceId });
}

/** API Key 账号「同步配置」的进度事件；payload 为 { step }：0 关闭实例并同步配置，1 修复切号会话，2 恢复完整历史，3 重新打开实例。 */
export const API_KEY_ACCOUNT_SYNC_PROGRESS_EVENT = "codex-api-key-account-sync-progress";

export interface ApiKeyAccountSyncSummary {
  instanceId: string;
  instanceName: string;
  account: CodexAccount;
  synchronizedSessionProviderCount: number;
  sessionCount: number;
  repairMessage: string;
  message: string;
  warning?: string | null;
}

/** API Key 账号「启动」：停止实例 → 重置并写入 Provider 路由与模型目录 → 一键修复会话 → 重新打开实例。 */
export function syncApiKeyAccountToInstance(
  accountId: string,
  instanceId = "default",
): Promise<ApiKeyAccountSyncSummary> {
  return invoke("sync_api_key_account_to_instance", { accountId, instanceId });
}

export function restartCodexApp(instanceId = "default"): Promise<string> {
  return invoke("restart_codex_app", { instanceId });
}

export function repairCodexSessionModelCompatibility(
  instanceId = "default",
): Promise<CodexSessionModelCompatibilityRepairSummary> {
  return invoke("repair_codex_session_model_compatibility", { instanceId });
}

/** 「一键修复」结果：切号会话修复 + 当前实例全部会话的完整历史修复；实例修复后保持关闭。 */
export interface CodexSessionOneClickRepairSummary {
  instanceId: string;
  instanceName: string;
  instanceWasRunning: boolean;
  sessionCount: number;
  modelCompatibility: CodexSessionModelCompatibilityRepairSummary;
  visibility: CodexSessionVisibilityRepairSummary;
  warnings: string[];
  message: string;
}

export function oneClickRepairCodexSessions(
  instanceId = "default",
): Promise<CodexSessionOneClickRepairSummary> {
  return invoke("codex_one_click_repair_sessions", { instanceId });
}

/** 接入 Codex 实例的本地服务类型（与 Rust `ServiceKind` 的 kebab-case 序列化一致）。 */
export type ServiceOauthBindingKind = "opencodex" | "api-service";

/** 某个实例上服务当前绑定的 OAuth 账号。 */
export interface ServiceOauthBinding {
  kind: ServiceOauthBindingKind;
  instanceId: string;
  boundAccountId: string | null;
  boundAccountLabel: string | null;
  warning?: string | null;
}

/** 面板向 App 发起「绑定 OAuth」的请求参数。 */
export interface ServiceOauthBindingRequest {
  kind: ServiceOauthBindingKind;
  instanceId: string;
  instanceName: string;
  /** 绑定更新成功后的回调，供面板刷新自身显示。 */
  onUpdated?: (binding: ServiceOauthBinding) => void;
}

export function getServiceOauthBinding(
  kind: ServiceOauthBindingKind,
  instanceId = "default",
): Promise<ServiceOauthBinding> {
  return invoke("codex_get_service_oauth_binding", { kind, instanceId });
}

/** 更换 / 取消服务绑定的 OAuth 账号；实例运行中时会自动重启以使登录态生效。 */
export function updateServiceOauthBinding(input: {
  kind: ServiceOauthBindingKind;
  instanceId: string;
  oauthAccountId: string | null;
}): Promise<ServiceOauthBinding> {
  return invoke("codex_update_service_oauth_binding", input);
}

export function getCodexSwitcherSettings(): Promise<CodexSwitcherSettings> {
  return invoke("get_codex_switcher_settings");
}

export function updateCodexSwitcherSettings(
  settings: CodexSwitcherSettings,
): Promise<CodexSwitcherSettings> {
  return invoke("update_codex_switcher_settings", { settings });
}

export function getCodexSwitcherPaths(instanceId = "default"): Promise<CodexSwitcherPaths> {
  return invoke("get_codex_switcher_paths", { instanceId });
}

export function readCodexConfigFile(
  fileKind: CodexConfigFileKind,
  instanceId = "default",
): Promise<CodexConfigFileContent> {
  return invoke("read_codex_config_file", { fileKind, instanceId });
}

export function formatCodexConfigFile(
  fileKind: CodexConfigFileKind,
  content: string,
): Promise<string> {
  return invoke("format_codex_config_file", { fileKind, content });
}

export function writeCodexConfigFile(
  fileKind: CodexConfigFileKind,
  content: string,
  instanceId = "default",
): Promise<CodexConfigFileContent> {
  return invoke("write_codex_config_file", { fileKind, content, instanceId });
}

export function exportCodexSwitcherBackup(): Promise<CodexSwitcherBackupFile> {
  return invoke("export_codex_switcher_backup");
}

export function startCodexSwitcherBackup(taskId: string): Promise<string> {
  return invoke("start_codex_switcher_backup", { taskId });
}

export function startCodexSwitcherSessionBackup(
  taskId: string,
  instanceId = "default",
): Promise<string> {
  return invoke("start_codex_switcher_session_backup", { taskId, instanceId });
}

export function listCodexSwitcherBackups(): Promise<CodexSwitcherBackupFile[]> {
  return invoke("list_codex_switcher_backups");
}

export function listCodexSwitcherSessionBackups(): Promise<CodexSwitcherBackupFile[]> {
  return invoke("list_codex_switcher_session_backups");
}

export function restoreCodexSwitcherBackup(backupPath: string): Promise<CodexAccount[]> {
  return invoke("restore_codex_switcher_backup", { backupPath });
}

export function restoreCodexSwitcherSessionBackup(
  backupPath: string,
  instanceId = "default",
): Promise<CodexSessionRestoreResult> {
  return invoke("restore_codex_switcher_session_backup", { backupPath, instanceId });
}

export function deleteCodexSwitcherBackup(backupPath: string): Promise<void> {
  return invoke("delete_codex_switcher_backup", { backupPath });
}

export function importCodexSwitcherBackup(jsonContent: string): Promise<CodexAccount[]> {
  return invoke("import_codex_switcher_backup", { jsonContent });
}

export function refreshCodexQuota(accountId: string, forceSubscriptionRefresh = false): Promise<CodexAccount> {
  return invoke("refresh_codex_quota", { accountId, forceSubscriptionRefresh });
}

export function consumeCodexResetCredit(accountId: string): Promise<CodexResetCreditConsumeResult> {
  return invoke("consume_codex_reset_credit", { accountId });
}

export function refreshCodexAccountToken(accountId: string): Promise<CodexAccount> {
  return invoke("refresh_codex_account_token", { accountId });
}

export function refreshAllCodexQuotas(): Promise<number> {
  return invoke("refresh_all_codex_quotas");
}

export function resetCodexConfigToml(instanceId = "default"): Promise<CodexConfigFileContent> {
  return invoke("reset_codex_config_toml", { instanceId });
}

export function deleteCodexConfigToml(instanceId = "default"): Promise<boolean> {
  return invoke("delete_codex_config_toml", { instanceId });
}
