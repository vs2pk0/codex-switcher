import type { Snapshot } from "../../opencodex-engine/acp/types";

const storageKey = "acp-local";
let token = location.hash.slice(1);
try {
  if (token) sessionStorage.setItem(storageKey, token);
  else token = sessionStorage.getItem(storageKey) ?? "";
} catch { /* Some embedded browsers disallow third-party storage. */ }
history.replaceState(null, "", location.pathname);

export class AccessExpiredError extends Error {}

async function request(path: string, init?: RequestInit) {
  if (!token) throw new AccessExpiredError("请从主程序的「在浏览器打开」进入会话");
  const response = await fetch("/api/" + path, {
    ...init, headers: { ...init?.headers, Authorization: "Bearer " + token },
    cache: "no-store", redirect: "error", credentials: "omit", signal: AbortSignal.timeout(20_000),
  }).catch(() => { throw new Error("与本机服务的连接已断开，请在主程序中检查 ACP 会话"); });
  if (response.status === 401) throw new AccessExpiredError("访问已失效，请从主程序重新打开网页");
  if (!response.ok) {
    const error = await response.json().catch(() => null);
    throw new Error(error?.error || "请求未完成，请检查附件大小和服务状态");
  }
  return response;
}

export async function load(thread: string, revision: number): Promise<Snapshot | null> {
  const response = await request("state?thread=" + encodeURIComponent(thread) + "&since=" + revision);
  return response.status === 204 ? null : response.json();
}

export async function command(action: string, id = "", value = "") {
  await request("command", { method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action, id, value }) });
}

export async function send(thread: string, text: string, draw: boolean, files: File[], model: string, account: string): Promise<string> {
  const body = new FormData();
  body.set("thread", thread);
  body.set("model", model);
  body.set("account", account);
  body.set("text", text);
  body.set("draw", draw ? "yes" : "no");
  for (const file of files) body.append("file", file);
  const response = await request("send", { method: "POST", body });
  return (await response.json()).thread;
}

export async function readFile(id: string) {
  const res = await request("file?id=" + encodeURIComponent(id));
  return res.blob();
}
