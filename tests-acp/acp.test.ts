import { expect, test, beforeEach, afterEach } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { serve } from "../opencodex-engine/acp/server";
import { Store } from "../opencodex-engine/acp/store";
import { choose, quotaRemaining } from "../opencodex-engine/acp/chat";
import { attachments, images, prompt } from "../opencodex-engine/acp/content";
import type { AccountChoice, Profile } from "../opencodex-engine/acp/types";

let root: string;
let accounts: AccountChoice[];
let service: ReturnType<typeof serve>;
beforeEach(() => {
  accounts = [];
  root = mkdtempSync(join(tmpdir(), "acp-test-"));
  start();
});
afterEach(async () => {
  if (service) await service.close();
  rmSync(root, { recursive: true, force: true });
});
const statuses: { state: string; pid?: number }[] = [];
function start(cli = "offline-test") {
  statuses.length = 0;
  service = serve({ root, cli, adapter: join(import.meta.dir, "fixture.ts"),
    onInstance: (state, pid) => statuses.push({ state, pid }),
    prepare: async id => createHash("sha256").update("profile-" + id.slice(0, 6) + "@example.test").digest("hex"),
  });
}
function request(path: string, init: RequestInit = {}) {
  return fetch("http://127.0.0.1:" + service.port + path, {
    ...init, headers: { authorization: "Bearer " + service.token, ...init.headers },
  });
}
function command(action: string, id = "", value = "") {
  return request("/api/command", { method: "POST", body: JSON.stringify({ action, id, value }) });
}
const state = (t = "") => service.chat.snapshot(t);
async function idle(thread = "", timeout = 3000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    if (!state(thread).busy) return state(thread);
    await Bun.sleep(15);
  }
  throw new Error("ACP did not finish");
}
const badge = { plan: "PLUS", badgeClass: "plus badge-classic", tags: [], current: false, pinned: false, imageGenBlocked: false };
function addProfile() {
  const letter = String.fromCharCode(97 + accounts.length);
  const account = { ...badge, id: letter.repeat(64), label: "Work " + letter, available: true,
    remaining: 73, checked: Date.now(), until: null };
  accounts = [...accounts, account];
  service.chat.sync(accounts);
  return account;
}
function send(text: string, thread = "", draw = false, model = "", account = state(thread).next) {
  const body = new FormData();
  body.set("model", model);
  body.set("account", account);
  body.set("text", text);
  body.set("thread", thread);
  if (draw) {
    body.set("draw", "yes");
    body.append("file", new File(["hello"], "hello.txt"));
    body.append("file", new File([Buffer.from("89504e470d0a1a0a", "hex")], "image.png"));
  }
  return request("/api/send", { method: "POST", body });
}

test("manual, highest minimum quota and first unexpired subscription are deterministic", () => {
  const a: Profile = { ...badge, id: "a", label: "", enabled: true, available: true, checked: 200, remaining: 73, until: 800 };
  const b = { ...a, id: "b", remaining: 20, until: 300 };
  const list = [a, b, { ...a, remaining: 99, enabled: false }, { ...a, remaining: 95, available: false },
    { ...a, remaining: 93, until: 200 }, { ...a, remaining: 0, until: 220 }, { ...a, remaining: null, until: 210 }];
  expect(choose(list, "manual", "b", 200)).toEqual(b);
  expect(choose(list, "quota", "b", 200)).toEqual(a);
  expect(choose(list, "expiry", "a", 200)).toEqual(b);
  expect(choose(list, "expiry", "a", 900)).toBeUndefined();
  expect(choose([{ ...a, until: null }], "expiry", "", 200)).toBeUndefined();
  expect(quotaRemaining({ pools: [{ poolId: "credits", meters: [{ usedPercent: 15 }] }] })).toBeNull();
  expect(quotaRemaining({ pools: [{ poolId: "codex", state: "exhausted", meters: [] }] })).toBe(0);
});

test("loopback API authenticates every request, limits public assets and enforces same origin", async () => {
  expect(state().profiles).toHaveLength(0);
  expect((await command("add")).status).toBe(400);
  expect((await command("login")).status).toBe(400);
  expect(() => serve({ root, cli: "offline-test" }, service.port)).toThrow();
  expect(existsSync(join(root, "instances"))).toBe(false);
  expect((await request("/")).status).toBe(200);
  expect((await request("/api/state", { headers: { authorization: "" } })).status).toBe(401);
  expect((await request("/api/state", { headers: { origin: "https://elsewhere.invalid" } })).status).toBe(403);
  expect((await request("/adapter.mjs")).status).toBe(404);
  expect((await request("/api/state?since=" + state().revision)).status).toBe(204);
  expect((await command("remove", "../../invalid")).status).toBe(400);
  expect((await send("no login")).status).toBe(400);
  expect(images({ rawOutput: { savedPath: import.meta.path } }, root)).toEqual([]);
});

test("the home order and badges survive rotation, quota sorting, and a new desktop order", async () => {
  const a = addProfile(), b = addProfile();
  const pinned = { ...b, pinned: true, current: true, remaining: 25, tags: ["design", "review"] };
  service.chat.sync([pinned, a]);
  const profiles = [{ ...pinned, enabled: true }, { ...a, enabled: true }];
  expect(state().profiles).toEqual(profiles);
  expect(state().next).toBe(b.id);
  await command("configure", "", "quota");
  expect(state().next).toBe(a.id);
  expect(state().profiles).toEqual(profiles);
  service.chat.sync([a, { ...pinned, pinned: false, tags: [] }]);
  expect(state().profiles.map(p => p.id)).toEqual([a.id, b.id]);
  expect(state().profiles[1].tags).toEqual([]);
});

test("known FREE blocks ImageGen before saving or advancing, while text still works", async () => {
  const a = addProfile(), b = addProfile();
  service.chat.sync([{ ...a, plan: "FREE", badgeClass: "free badge-classic", imageGenBlocked: true }, b]);
  const result = await send("draw", "", true);
  expect(result.status).toBe(400);
  expect((await result.json()).error).toContain("FREE");
  expect(state().threads).toHaveLength(0);
  expect(state().next).toBe(a.id);
  expect(statuses).toHaveLength(0);
  const { thread } = await (await send("hello")).json();
  const s = await idle(thread);
  expect(s.messages[1].profile).toBe(a.label);
  expect(s.next).toBe(b.id);
  expect(s.profiles.map(p => p.id)).toEqual([a.id, b.id]);
});

test("a live Free plan stops a stale paid selection before the prompt and only affects its own instance", async () => {
  await service.close();
  start("free");
  const a = addProfile();
  addProfile();
  const { thread } = await (await send("draw", "", true)).json();
  const s = await idle(thread);
  expect(s.messages[1].note).toContain("FREE");
  expect(s.messages[1].text).toBe("");
  expect(s.messages[1].files).toHaveLength(0);
  expect(s.profiles.map(p => p.imageGenBlocked)).toEqual([true, false]);
  expect(s.next).toBe(a.id);
  expect((await send("draw", thread, true)).status).toBe(400);
});

test("thread snapshots keep attachments ordered, scoped to each message and free of binary data", () => {
  const store = new Store(join(root, "history"));
  const file = (name: string) => ({ name, mime: "text/plain", data: Buffer.from(name) });
  try {
    const reply = store.begin("first", "", [file("z.txt"), file("a.txt")], false);
    store.begin("other", "", [file("other.txt")], false);
    store.attach(reply, file("reply.txt"));
    store.begin("first", "text only", [], false);
    const messages = store.messages("first");
    expect(messages.map(m => m.files.map(f => f.name))).toEqual([["z.txt", "a.txt"], ["reply.txt"], [], []]);
    expect(messages[0].files[0]).toEqual({ id: expect.any(String), name: "z.txt", mime: "text/plain", size: 5 });
    expect(store.messages("missing")).toEqual([]);
  } finally {
    store.close();
  }
});

test("approved accounts, imagegen, attachments, resume, switching, restart and deletion", async () => {
  const a = addProfile();
  const b = addProfile();
  service.chat.sync([a, { ...b, until: Date.now() + 60000 }]);
  await command("configure", a.id, "manual");
  const { thread } = await (await send("draw", "", true)).json();
  let s = await idle(thread);
  expect(s.messages.map(m => m.text)).toEqual(["draw", "收到 · 新建 · resource,image,text"]);
  expect(s.messages[0].files.length).toBe(2);
  expect(s.messages[1].files.length).toBe(1);
  const file = "/api/file?id=" + s.messages[1].files[0].id;
  expect((await request(file)).headers.get("Content-Type")).toBe("image/png");
  expect((await request(file, { headers: { authorization: "" } })).status).toBe(401);
  expect(JSON.stringify(s.logs)).not.toContain("draw");
  await send("next", thread);
  expect((await idle(thread)).messages.at(-1)?.text).toBe("收到 · 继续 · text");
  await command("configure", a.id, "expiry");
  await send("change", thread);
  s = await idle(thread);
  expect(s.messages.at(-1)?.profile).toBe(b.label);
  expect(s.messages.at(-1)?.text).toBe("收到 · 新建 · text,text");
  expect(prompt("test", [], false, s.messages)[0].text).toContain("next");
  await command("configure", b.id, "manual");
  await command("rename", thread, "Project");
  const oldToken = service.token;
  await service.close();
  start();
  expect((await request("/api/state", { headers: { authorization: "Bearer " + oldToken } })).status).toBe(401);
  expect(state().profiles).toHaveLength(0);
  service.chat.sync(accounts);
  expect(state().next).toBe(b.id);
  expect(state(thread).threads[0].title).toBe("Project");
  expect(state(thread).messages.length).toBe(6);
  expect((await request(file)).status).toBe(200);
  await command("delete", thread);
  expect((await idle(thread)).messages.length).toBe(0);
  expect((await request(file)).status).toBe(404);
  expect((await send("stale", thread)).status).toBe(400);
  expect(state().logs.every(item => item.thread !== thread)).toBe(true);
  service.chat.sync([b]);
  expect(state().profiles.length).toBe(1);
  await command("clearLogs");
  expect(state().logs.length).toBe(0);
});

test("stop a partial answer, reject duplicate sends and do not retry failures", async () => {
  addProfile();
  const { thread } = await (await send("wait")).json();
  for (let i = 0; i < 100 && !state(thread).messages.at(-1)?.text; i++) await Bun.sleep(15);
  expect(state(thread).messages.at(-1)?.text).toBe("收到");
  expect((await send("duplicate", thread)).status).toBe(400);
  await command("cancel", state().busy!.id);
  expect((await idle(thread)).messages.at(-1)?.note).toBe("已停止");
  await send("reject", thread);
  const s = await idle(thread);
  expect(s.messages.length).toBe(4);
  expect(s.messages[3].note).toContain("额度不足");
  expect(s.profiles[0].remaining).toBe(0);
  expect(prompt("new", [], false, s.messages)).toEqual([{ type: "text", text: "new" }]);
  expect(JSON.stringify(s)).not.toContain("sensitive error data");
});

test("new session after a missing conversation or removed profile uses only recent completed turns", async () => {
  const a = addProfile();
  const b = addProfile();
  await command("configure", a.id, "manual");
  const { thread } = await (await send("first")).json();
  await idle(thread);
  service.chat.store.link(thread, a.id, "missing");
  await send("second", thread);
  const restored = await idle(thread);
  expect(restored.messages).toHaveLength(4);
  expect(restored.messages.at(-1)?.text).toBe("收到 · 新建 · text,text");
  await command("configure", b.id, "manual");
  await send("third", thread);
  await idle(thread);
  service.chat.sync([a]);
  expect(state().next).toBe("");
  await command("configure", a.id, "manual");
  await send("fourth", thread);
  const last = await idle(thread);
  expect(last.messages.at(-1)?.profile).toBe(a.label);
  expect(last.messages.at(-1)?.text).toBe("收到 · 新建 · text,text");
  await command("delete", thread);
  await idle();
  expect(existsSync(join(root, "instances", b.id, "codex/config.toml"))).toBe(true);
});

test("startup checks one isolated instance and reuses it without starting or rotating a conversation", async () => {
  const a = addProfile(), b = addProfile();
  service.chat.checkInstance();
  expect(state().busy?.step).toContain("多开实例");
  expect((await command("models")).status).toBe(400);
  const ready = await idle();
  expect(statuses.map(s => s.state)).toEqual(["checking", "ready"]);
  const pid = statuses.at(-1)?.pid;
  expect(pid).toBeGreaterThan(0);
  expect(ready.catalog?.profile).toBe(a.id);
  expect(ready.next).toBe(a.id);
  expect(ready.threads).toEqual([]);
  expect(existsSync(join(root, "instances", a.id, "codex/config.toml"))).toBe(true);
  expect(existsSync(join(root, "instances", b.id))).toBe(false);
  await command("models");
  await idle();
  expect(statuses.at(-1)?.pid).toBe(pid);
  service.chat.sync([b]);
  expect(statuses.at(-1)?.state).toBe("idle");
  expect(state().catalog).toBeNull();
  await command("models");
  expect((await idle()).catalog?.profile).toBe(b.id);
  expect(statuses.at(-1)?.pid).not.toBe(pid);
});

test("a stopped instance invalidates stale models and model refresh starts a new instance", async () => {
  await service.close();
  start("exit");
  const a = addProfile();
  service.chat.checkInstance();
  expect((await idle()).catalog?.profile).toBe(a.id);
  const pid = statuses.at(-1)?.pid;
  for (let i = 0; i < 100 && state().catalog; i++) await Bun.sleep(20);
  expect(state().catalog).toBeNull();
  expect(state().notice).toContain("已退出");
  expect(statuses.at(-1)?.state).toBe("failed");
  await command("models");
  expect((await idle()).catalog?.profile).toBe(a.id);
  expect(statuses.at(-1)?.pid).not.toBe(pid);
});

test("unknown status has a bounded wait and never opens a conversation", async () => {
  await service.close();
  start("pending");
  const a = addProfile();
  service.chat.checkInstance();
  const s = await idle("", 8500);
  expect(s.notice).toContain("暂未返回账号信息");
  expect(s.catalog).toBeNull();
  expect(s.next).toBe(a.id);
  expect(s.threads).toHaveLength(0);
  expect(statuses.at(-1)?.state).toBe("failed");
}, 10_000);

for (const scenario of ["slow", "race", "poll"]) {
  test("inconclusive auth read completes without losing the selected model account: " + scenario, async () => {
    await service.close();
    start(scenario);
    const a = addProfile();
    addProfile();
    service.chat.checkInstance();
    const s = await idle();
    expect(s.notice).toBe("");
    expect(s.catalog?.models).toHaveLength(2);
    expect(s.profiles[0].remaining).toBe(73);
    expect(s.next).toBe(a.id);
    expect(s.threads).toHaveLength(0);
  });
}

for (const scenario of ["signed-out", "mismatch", "pending"]) {
  test("unverified identities cannot list models and never overwrite quota: " + scenario, async () => {
    await service.close();
    start(scenario);
    const a = addProfile();
    addProfile();
    service.chat.checkInstance();
    if (scenario === "pending") {
      await Bun.sleep(100);
      await command("cancel", state().busy!.id);
    }
    const s = await idle();
    expect(s.notice).toContain(scenario === "pending" ? "已停止" : scenario === "signed-out" ? "未登录" : "不一致");
    expect(s.catalog).toBeNull();
    expect(s.profiles[0].remaining).toBe(a.remaining);
    expect(s.next).toBe(a.id);
    expect(statuses.some(row => row.state === "ready")).toBe(false);
    expect(JSON.stringify(s)).not.toContain("someone-else");
  });
}

test("model lookup is read-only, and the chosen model and default apply on resume", async () => {
  const a = addProfile();
  const b = addProfile();
  expect(state().strategy).toBe("roundRobin");
  expect((await command("models")).status).toBe(200);
  const listed = await idle();
  expect(listed.catalog?.profile).toBe(a.id);
  expect(listed.catalog?.models.map(m => m.id)).toEqual(["standard", "reasoning"]);
  expect(listed.next).toBe(a.id);
  expect(listed.threads).toHaveLength(0);
  expect((await send("stale", "", false, "", b.id)).status).toBe(400);
  const { thread } = await (await send("model?", "", false, "reasoning")).json();
  let s = await idle(thread);
  expect(s.model).toBe("reasoning");
  expect(s.messages.at(-1)?.text).toBe("reasoning · 新建 · text");
  expect(s.next).toBe(b.id);
  expect(s.catalog).toBeNull();
  await service.close();
  start();
  service.chat.sync(accounts);
  expect(state(thread).model).toBe("reasoning");
  expect(state().next).toBe(b.id);
  await send("model?", thread, false, "reasoning");
  s = await idle(thread);
  expect(s.messages.at(-1)?.note).toContain("不支持所选模型");
  expect(s.messages.at(-1)?.text).toBe("");
  expect(s.next).toBe(b.id);
  expect(service.chat.store.links(thread)).toHaveLength(1);
  await command("configure", a.id, "manual");
  await send("model?", thread);
  s = await idle(thread);
  expect(s.messages.at(-1)?.text).toBe("standard · 继续 · text");
  expect(s.model).toBe("");
  expect(state().model).toBe("");
});

test("round robin rotates after sending, skips disabled accounts and stops on revocation", async () => {
  const a = addProfile();
  const b = addProfile();
  const c = addProfile();
  await command("enable", c.id, "no");
  const { thread } = await (await send("one")).json();
  expect((await idle(thread)).next).toBe(b.id);
  await send("two", thread);
  expect((await idle(thread)).next).toBe(a.id);
  await send("wait", thread);
  service.chat.sync([b, c]);
  const s = await idle(thread);
  expect(s.messages.at(-1)?.note).toBe("已停止");
  expect(s.next).toBe(b.id);
  expect((await command("refresh", a.id)).status).toBe(400);
  expect((await command("configure", a.id, "manual")).status).toBe(400);
});

test("legacy unknown quota is rechecked after restart, depleted quota is still excluded", async () => {
  const a = addProfile(), b = addProfile();
  const rows = [a, b].map(p => ({ ...p, remaining: 86, checked: Date.now() - 5000 }));
  service.chat.sync(rows);
  service.chat.store.quota(a.id, null);
  service.chat.store.quota(b.id, 0);
  expect(state().next).toBe("");
  await service.close();
  await Bun.sleep(5);
  start();
  service.chat.sync(rows);
  expect(state().profiles[0].checked).toBe(0);
  expect(state().next).toBe(a.id);
  expect(state().profiles[1].remaining).toBe(0);
  await send("hello");
  const s = await idle();
  expect(s.notice).toBe("");
  expect(s.profiles[0].remaining).toBe(73);
  expect(s.profiles[0].checked).toBeGreaterThan(rows[0].checked);
});

test("unknown quotas require refresh or manual selection, expired accounts are never used", async () => {
  const a = addProfile();
  const b = addProfile();
  service.chat.sync([{ ...a, until: Date.now() - 1000 }, { ...b, remaining: null, checked: 0 }]);
  expect(state().next).toBe("");
  await command("refresh", b.id);
  expect((await idle()).next).toBe(b.id);
  service.chat.sync([]);
  expect(state().next).toBe("");
  expect((await send("no accounts")).status).toBe(400);
});

test("reject invalid or oversized attachments before creating a turn", async () => {
  await expect(attachments([new File(["bad"], "bad.png", { type: "image/png" })])).rejects.toThrow("支持");
  await expect(attachments([new File(["a".repeat(256 * 1024 + 1)], "big.txt")])).rejects.toThrow("256 KB");
  const body = new FormData();
  body.append("file", new File([new Uint8Array([0, 1, 2])], "invalid"));
  expect((await request("/api/send", { method: "POST", body })).status).toBe(400);
  expect(state().threads).toHaveLength(0);
});
