import type { CodexSessionRecord } from "../services/session";

export type AcpInstanceStatus =
  | { state: "idle" | "checking" | "failed" }
  | { state: "ready"; pid: number };

export interface OAuthAccountOption {
  id: string;
  label: string;
  email: string;
  plan: string;
  badgeClass: string;
  quotas: {
    long: boolean;
    percentage: number;
    color: string;
    window: string;
    reset: string;
  }[];
  warning?: string;
}

export type ActiveView =
  | "accounts"
  | "platforms"
  | "acp"
  | "resets"
  | "sessions"
  | "usage"
  | "apiService"
  | "openCodex"
  | "instances"
  | "settings"
  | "plugins"
  | "pushSettings"
  | "about";

export interface SessionGroup {
  key: string;
  projectName: string;
  sessions: CodexSessionRecord[];
  latestUpdatedAt: number;
  approximateTokens: number;
  sizeBytes: number;
}
