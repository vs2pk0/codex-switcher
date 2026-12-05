import { invoke } from "@tauri-apps/api/core";
import { ref } from "vue";

export const usagePricingRevision = ref(0);

export interface CodexUsageDashboard {
  summary: CodexUsageSummary;
  trends: CodexUsageTrendPoint[];
  logs: CodexUsageLog[];
  totalLogs: number;
  providerStats: CodexUsageProviderStat[];
  modelStats: CodexUsageModelStat[];
  filesScanned: number;
  errors: string[];
  cachePath: string;
  pricingConfigs: CodexUsagePricingConfig[];
}

export interface CodexUsageSummary {
  totalRequests: number;
  totalCost: string;
  totalInputTokens: number;
  totalOutputTokens: number;
  totalCacheReadTokens: number;
  totalCacheCreationTokens: number;
  realTotalTokens: number;
  cacheHitRate: number;
}

export interface CodexUsageActivity {
  summary: CodexUsageActivitySummary;
  days: CodexUsageActivityDay[];
  hours: CodexUsageActivityHour[];
}

export interface CodexUsageActivitySummary {
  totalTokens: number;
  peakDayTokens: number;
  longestTaskSeconds: number;
  currentStreakDays: number;
  longestStreakDays: number;
}

export interface CodexUsageActivityDay {
  date: string;
  timestamp: number;
  tokens: number;
  requests: number;
}

export interface CodexUsageActivityHour {
  hour: number;
  label: string;
  timestamp: number;
  tokens: number;
  requests: number;
}

export interface CodexUsageTrendPoint {
  timestamp: number;
  label: string;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  totalCost: string;
}

export interface CodexUsageLog {
  requestId: string;
  providerName: string;
  model: string;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  totalCost: string;
  statusCode: number;
  createdAt: number;
  dataSource: string;
  latencyMs: number;
  firstTokenMs: number | null;
}

export interface CodexUsageModelStat {
  model: string;
  requestCount: number;
  totalTokens: number;
  totalCost: string;
  avgCostPerRequest: string;
  estSpeedOutputTokens: number;
  estSpeedDurationMs: number;
}

export interface CodexUsageProviderStat {
  providerId: string;
  providerName: string;
  requestCount: number;
  totalTokens: number;
  totalCost: string;
  successRate: number;
  avgLatencyMs: number;
  estSpeedOutputTokens: number;
  estSpeedDurationMs: number;
}

export interface CodexUsageQuery {
  startDate?: number | null;
  endDate?: number | null;
  page?: number;
  pageSize?: number;
  refresh?: boolean;
  instanceId?: string | null;
  allInstances?: boolean;
}

export interface CodexUsagePricing {
  modelId: string;
  displayName: string;
  inputCostPerMillion: string;
  outputCostPerMillion: string;
  cacheReadCostPerMillion: string;
  cacheCreationCostPerMillion: string;
}

export interface CodexUsagePricingConfig {
  app: string;
  multiplier: string;
  pricingModelSource: "request" | "response" | string;
}

export function getCodexUsageDashboard(
  query: CodexUsageQuery = {},
): Promise<CodexUsageDashboard> {
  return invoke("codex_get_usage_dashboard", {
    startDate: query.startDate ?? null,
    endDate: query.endDate ?? null,
    page: query.page ?? 1,
    pageSize: query.pageSize ?? 20,
    refresh: query.refresh ?? false,
    instanceId: query.instanceId ?? null,
    allInstances: query.allInstances ?? false,
  });
}

export function getCodexUsageActivity(
  query: Pick<CodexUsageQuery, "refresh" | "instanceId" | "allInstances"> = {},
): Promise<CodexUsageActivity> {
  return invoke("codex_get_usage_activity", {
    refresh: query.refresh ?? false,
    instanceId: query.instanceId ?? null,
    allInstances: query.allInstances ?? false,
  });
}

export function listModelPricing(): Promise<CodexUsagePricing[]> {
  return invoke("codex_list_model_pricing");
}

export async function updateModelPricing(pricing: CodexUsagePricing): Promise<void> {
  await invoke("codex_update_model_pricing", { pricing });
  usagePricingRevision.value++;
}

export async function updateModelPricingBatch(prices: CodexUsagePricing[]): Promise<number> {
  const changed = await invoke<number>("codex_update_model_pricing_batch", { prices });
  if (changed > 0) usagePricingRevision.value++;
  return changed;
}

export async function deleteModelPricing(modelId: string): Promise<void> {
  await invoke("codex_delete_model_pricing", { modelId });
  usagePricingRevision.value++;
}

export async function resetModelPricing(): Promise<CodexUsagePricing[]> {
  const pricing = await invoke<CodexUsagePricing[]>("codex_reset_model_pricing");
  usagePricingRevision.value++;
  return pricing;
}

export function getPricingConfig(): Promise<CodexUsagePricingConfig[]> {
  return invoke("codex_get_pricing_config");
}

export function updatePricingConfig(
  configs: CodexUsagePricingConfig[],
): Promise<CodexUsagePricingConfig[]> {
  return invoke("codex_update_pricing_config", { configs });
}
