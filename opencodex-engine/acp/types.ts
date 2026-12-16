export type Strategy = "manual" | "roundRobin" | "quota" | "expiry";

export const imageGenNotice = "当前版本的 Codex 不支持 FREE 账号使用 ImageGen。";

export interface AccountChoice {
  id: string;
  label: string;
  plan: string;
  badgeClass: string;
  tags: string[];
  current: boolean;
  pinned: boolean;
  imageGenBlocked: boolean;
  available: boolean;
  remaining: number | null;
  checked: number;
  until: number | null;
}

export interface Profile extends AccountChoice {
  enabled: boolean;
}

export interface ModelList {
  profile: string;
  current: string;
  models: { id: string; name: string }[];
}

export interface Attachment {
  id: string;
  name: string;
  mime: string;
  size: number;
}

export interface ChatMessage {
  id: string;
  role: "user" | "assistant";
  text: string;
  at: number;
  profile: string;
  files: Attachment[];
  note: string;
}

export interface Snapshot {
  revision: number;
  strategy: Strategy;
  selected: string;
  next: string;
  model: string;
  catalog: ModelList | null;
  profiles: Profile[];
  threads: { id: string; title: string; updated: number }[];
  messages: ChatMessage[];
  logs: { id: number; at: number; event: string; thread: string | null }[];
  busy: null | { thread: string; step: string; id: string };
  notice: string;
}
