import { invoke } from "@tauri-apps/api/core";
import grokBuildIcon from "../assets/grok-build.png?inline";

export interface ExtensionPlatform {
  id: string;
  label: string;
  login: "browser" | "browser_callback" | "code";
  loginOptions: string[];
  iconPng?: string;
  localImport?: boolean;
  acpWarmup?: boolean;
}

export interface InstalledExtension {
  id: string;
  name: string;
  version: string;
  enabled?: boolean;
  accountActions?: boolean;
  accountJsonEditing?: boolean;
  usage: boolean;
  usageAppDiscovery?: boolean;
  usageIcons?: Record<string, string>;
  platforms: ExtensionPlatform[];
}

export const usageAppNames: Record<string, string> = {
  claude: "Claude Code",
  codex: "Codex",
  gemini: "Gemini CLI",
  grokbuild: "Grok Build",
  opencode: "OpenCode",
  pi: "Pi",
  omp: "Oh My Pi",
  mcode: "MiniMax Code",
  kimi: "Kimi Code",
  dsh: "DeepSeek Harness",
  agy: "Antigravity",
  copilot: "GitHub Copilot CLI",
  workbuddy: "WorkBuddy",
};

export interface PlatformAccount {
  id: string;
  /** Stable Grok Build user key. The wire name is shared with older plugins. */
  cursorUserKey?: string;
  name: string | null;
  email: string | null;
  plan: string | null;
  tags: string[];
  nickname?: string;
  phone?: string;
  pinned?: boolean;
  hidden?: boolean;
  current?: boolean;
  /** Unix timestamp in milliseconds. Older workers may omit it. */
  createdAt?: number | null;
  /** Unix timestamp in milliseconds. */
  updatedAt: number | null;
  quotaError: boolean;
  quotaIssue?: "unauthorized" | "reauthorize" | "network" | "forbidden" | "rate_limited";
  quotaSummaryStale?: boolean;
  warmup?: PlatformWarmupState;
  quotas: PlatformQuota[];
}

export interface PlatformWarmupState {
  automatic: boolean;
  changedAt: number;
  nextAt?: number;
  lastAt?: number;
  result?: "success" | "quota_pending" | "unavailable" | "authorization" | "failed" | "interrupted" | "cancelled";
}

export interface PlatformWarmupUpdate {
  extensionId: string;
  platformId: string;
  revision: string;
  account: PlatformAccount;
}

export interface PlatformQuota {
  id?: string;
  windowMinutes?: number;
  label: string;
  used: number | null;
  limit: number | null;
  balance: number | null;
  remainingPercent: number | null;
  /** Unix timestamp in milliseconds. */
  resetAt: number | null;
  unit: string | null;
  unlimited: boolean;
}

export interface PlatformLogin {
  loginId: string;
  url: string;
  userCode?: string | null;
}

export interface PlatformSwitchResult {
  account: PlatformAccount;
  warning?: string | null;
}

type AccountAction =
  | { operation: "list" }
  | { operation: "import_current" }
  | { operation: "import"; json: string }
  | { operation: "refresh" | "remove" | "switch" | "export" | "read_json"; account_id: string }
  | { operation: "warmup_run"; account_id: string }
  | { operation: "warmup_set"; account_id: string; automatic: boolean }
  | { operation: "edit"; account_id: string; nickname: string; tags: string[]; hidden?: boolean }
  | { operation: "save_json"; account_id: string; json: string; revision: string }
  | { operation: "set_phone"; account_id: string; phone: string }
  | { operation: "set_pinned"; account_id: string; pinned: boolean }
  | { operation: "login_start"; option?: string }
  | { operation: "login_finish"; login_id: string; code?: string }
  | { operation: "login_callback"; login_id: string; code: string }
  | { operation: "login_cancel"; login_id: string };

interface UsageTotals {
  requests: number;
  cost: number;
  unpriced: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  tokens: number;
  cacheHitRate: number | null;
}

export interface UsageRequest {
  id: string;
  provider: string;
  app: string;
  model: string;
  createdAt: number;
  status: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  cost: number | null;
  durationMs: number | null;
  firstTokenMs: number | null;
  tokensPerSecond: number | null;
}

export interface ExtensionUsage {
  summary: UsageTotals;
  timeline: (UsageTotals & { start: number })[];
  providers: (UsageTotals & { key: string })[];
  models: (UsageTotals & { key: string })[];
  requests: UsageRequest[];
  pageSize: number;
  providerOptions: string[];
  providerApplications?: Record<string, string[]>;
  modelOptions: string[];
  statusOptions: number[];
}

export interface UsageFilter {
  start: number;
  end: number;
  buckets: number[];
  page: number;
  app?: string;
  provider?: string;
  model?: string;
  status?: number;
}

export interface UsageSyncResult {
  imported: number;
  deferred: number;
  failed: number;
  completedAt: number;
  applications?: string[];
  sources?: { app: string; deferred: number; failed: number; missingParent?: number }[];
}

export interface ExtensionReport {
  installed: InstalledExtension[];
  failed: { file: string; error: string }[];
}

// Older signed packages still advertise the previous name and artwork.
// Update only the display data returned by the host, keeping all storage IDs.
function applyPlatformBranding(report: ExtensionReport): ExtensionReport {
  const iconPng = grokBuildIcon.split(",")[1];
  for (const extension of report.installed) {
    if (extension.id === "platform-accounts") {
      const desktop = extension.platforms.find(({ id }) => id === "cursor");
      if (desktop && desktop.label !== usageAppNames.grokbuild) {
        desktop.label = usageAppNames.grokbuild;
        desktop.iconPng = iconPng;
      }
    } else if (extension.id === "platform-usage" && /^1\.0\.[0-5]$/.test(extension.version)) {
      extension.usageIcons = { ...extension.usageIcons, grokbuild: iconPng };
    }
  }
  return report;
}

export function listExtensions(): Promise<ExtensionReport> {
  return invoke<ExtensionReport>("extension_list").then(applyPlatformBranding);
}

export function importExtensions(paths?: string[]): Promise<ExtensionReport> {
  return invoke<ExtensionReport>("extension_import", { paths }).then(applyPlatformBranding);
}

export function setExtensionEnabled(extensionId: string, enabled: boolean): Promise<void> {
  return invoke("extension_set_enabled", { extensionId, enabled });
}

export function uninstallExtension(extensionId: string): Promise<void> {
  return invoke("extension_uninstall", { extensionId });
}

export function callPlatform<T>(extensionId: string, platform: string, action: AccountAction): Promise<T> {
  return invoke("extension_call", { extensionId, platform, action });
}

export function extensionUsage(extensionId: string, filter: UsageFilter): Promise<ExtensionUsage> {
  const query = { operation: "dashboard", ...filter };
  return invoke("extension_call", { extensionId, action: { operation: "usage", query } });
}

export function syncExtensionUsage(extensionId: string): Promise<UsageSyncResult> {
  const query = { operation: "sync" };
  return invoke("extension_call", { extensionId, action: { operation: "usage", query } });
}

export function listExtensionUsageApps(extensionId: string): Promise<string[]> {
  const query = { operation: "applications" };
  return invoke("extension_call", { extensionId, action: { operation: "usage", query } });
}
