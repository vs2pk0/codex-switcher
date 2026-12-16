import { createHash } from "node:crypto";
import { ChatError, Driver, prepareProfile, publicError, type Options } from "./driver";
import { generatedFile, images, prompt } from "./content";
import { Store, type DataFile } from "./store";
import { imageGenNotice, type AccountChoice, type ModelList, type Profile, type Snapshot, type Strategy } from "./types";

export function quotaRemaining(snapshot: any): number | null {
  const pool = snapshot?.pools?.find((p: any) => p.poolId === "codex");
  if (!pool) return null;
  if (pool.state === "exhausted") return 0;
  const readings = (pool.meters ?? []).map((meter: any) => meter.usedPercent).filter(Number.isFinite);
  return readings.length ? Math.max(0, 100 - Math.max(0, ...readings)) : null;
}

export function choose(profiles: Profile[], strategy: Strategy, selected: string, now = Date.now()) {
  const allowed = (p: Profile) => p.available && (p.until === null || p.until > now) && p.remaining !== 0;
  if (strategy === "manual") return profiles.find(p => p.id === selected && allowed(p));
  // Rotate the full list first, so a disabled/exhausted previous account still anchors the cursor.
  const start = profiles.findIndex(p => p.id === selected) + 1;
  const available = [...profiles.slice(start), ...profiles.slice(0, start)]
    .filter(p => p.enabled && allowed(p) && p.remaining !== null && p.remaining > 0
      && (strategy !== "expiry" || p.until !== null));
  if (strategy === "roundRobin") return available[0];
  return available.sort((a, b) =>
    (strategy === "expiry" ? a.until! - b.until! : 0) || b.remaining! - a.remaining!)[0];
}

function modelList(profile: string, options: any): ModelList {
  const model = options?.configOptions?.find((o: any) => o.id === "model" && o.type === "select");
  const models: ModelList["models"] = [];
  for (const option of model?.options ?? []) {
    for (const item of option.options ?? [option]) {
      if (typeof item.value === "string" && item.value && item.value.length <= 180) {
        models.push({ id: item.value, name: String(item.name || item.value) });
      }
    }
  }
  return { profile, models, current: String(model?.currentValue ?? "") };
}

function requireModel(catalog: ModelList, value: string) {
  if (!catalog.models.some(m => m.id === value)) {
    throw new ChatError("当前账号不支持所选模型，请重新选择。本次未发送");
  }
}

export class Chat {
  readonly store: Store;
  revision = 1;
  private accounts: AccountChoice[] = [];
  private catalog: ModelList | null = null;
  private controller?: AbortController;
  private activeId?: string;
  private busy: Snapshot["busy"] = null;
  private notice = "";
  private task?: Promise<void>;
  private driver?: Driver;
  private session?: string;
  private cancelled = false;

  constructor(private options: Options) {
    this.store = new Store(options.root);
    // Older builds selected a separate login profile by UUID.
    const { strategy, selected } = this.store.preferences();
    if (strategy === "manual" && !/^[a-f0-9]{64}$/.test(selected)) this.store.configure("roundRobin", "");
  }

  sync(rows: AccountChoice[]) {
    this.accounts = rows;
    if (this.activeId && !this.allowed(this.activeId)) this.cancel();
    if (this.driver && !this.allowed(this.driver.profile)) this.disconnect();
    if (this.catalog && !this.allowed(this.catalog.profile)) this.catalog = null;
    // Preserve a fixed selection when the account disappears. Never silently
    // substitute a different account for a manual choice.
    this.revision++;
  }

  private allowed(id: string) {
    return this.accounts.some(p => p.id === id && p.available);
  }
  private profiles() {
    const profiles = this.store.profiles(this.accounts);
    if (this.driver?.imageGenBlocked) {
      const active = profiles.find(p => p.id === this.driver?.profile);
      if (active) active.imageGenBlocked = true;
    }
    return profiles;
  }
  private next() {
    const { strategy, selected } = this.store.preferences();
    const profile = choose(this.profiles(), strategy, selected);
    if (!profile) throw new ChatError(strategy === "expiry"
      ? "没有已知订阅到期日且有剩余额度的账号，请换一种策略"
      : "请先在主程序中选择可用账号，或在账号与策略中刷新额度");
    return profile;
  }

  snapshot(thread: string): Snapshot {
    const pref = this.store.preferences(), profiles = this.profiles();
    const next = choose(profiles, pref.strategy, pref.selected)?.id ?? "";
    return {
      revision: this.revision, strategy: pref.strategy,
      selected: profiles.some(p => p.id === pref.selected) ? pref.selected : "",
      profiles, next, model: this.store.model(thread),
      catalog: this.catalog?.profile === next ? this.catalog : null,
      threads: this.store.threads(), messages: thread ? this.store.messages(thread) : [],
      logs: this.store.logs(), busy: this.busy, notice: this.notice,
    };
  }

  private checkIdle() {
    if (this.busy) throw new ChatError("已有任务进行中，请等待完成或先停止");
  }
  private step(step: string) {
    if (this.busy) this.busy.step = step;
    this.revision++;
  }
  private checkCancelled() {
    if (this.cancelled) throw new ChatError("已停止");
  }
  private run(thread: string, step: string, work: () => Promise<void>) {
    this.busy = { id: crypto.randomUUID(), thread, step };
    this.cancelled = false;
    this.notice = "";
    this.revision++;
    this.task = work().catch(error => {
      this.notice = publicError(error);
      this.store.log(this.notice, thread || null);
    }).finally(() => {
      this.busy = null;
      this.revision++;
    });
  }

  private async using(id: string, operation: (driver: Driver) => Promise<void>) {
    this.checkCancelled();
    if (!this.allowed(id) || !this.options.prepare) throw new ChatError("请在主程序中选择会话账号");
    if (this.driver && this.driver.profile !== id) this.disconnect();
    this.activeId = id;
    this.controller = new AbortController();
    this.options.onInstance?.("checking");
    let verified = false;
    try {
      prepareProfile(this.options, id);
      const expected = await this.options.prepare(id, this.controller.signal);
      this.checkCancelled();
      if (!this.driver) {
        const started = this.driver = new Driver(this.options, id);
        started.onClose = () => {
          if (this.driver !== started || this.cancelled) return;
          this.driver = undefined;
          this.catalog = null;
          this.options.onInstance?.("failed");
          if (!this.busy) this.notice = "ACP 多开实例已退出，刷新模型可重新连接";
          this.revision++;
        };
        await started.initialize();
      }
      this.checkCancelled();
      const driver = this.driver;
      if (!driver) throw new ChatError("ACP 多开实例已退出，请重新连接");
      const status = await driver.accountStatus();
      this.checkCancelled();
      if (status.state === "unauthenticated") {
        throw new ChatError("此账号未登录，请在主程序的账号列表中更新授权", -32000);
      }
      const active = status.accounts?.find((a: any) => a.active);
      const email = active?.email?.trim().toLowerCase();
      if (status.state !== "authenticated" || !email) {
        throw new ChatError("Codex 未返回当前账号的邮箱，请重新检查实例");
      }
      if (createHash("sha256").update(email).digest("hex") !== expected) {
        throw new ChatError("多开实例与所选账号不一致，请在主程序中重新选择账号");
      }
      verified = true;
      // codex-acp 2.15 exposes the active plan in the account label.
      driver.imageGenBlocked = active.label === "ChatGPT Free";
      this.options.onInstance?.("ready", driver.pid);
      await operation(driver);
      this.checkCancelled();
      if (this.session) {
        // Release the turn's subscription without deleting its resumable history.
        driver.onUpdate = undefined;
        await driver.call("session/close", { sessionId: this.session }, 3000).catch(() => this.disconnect());
      }
    } catch (error) {
      if (this.cancelled) throw new ChatError("已停止");
      if (!verified || (error instanceof ChatError && error.code === -32000)) this.disconnect("failed");
      else if (this.session) this.disconnect();
      if (error instanceof ChatError && error.code === -32003) this.store.quota(id, 0);
      throw error;
    } finally {
      if (this.driver) this.driver.onUpdate = undefined;
      this.controller = undefined;
      this.activeId = undefined;
      this.session = undefined;
    }
  }

  private disconnect(state: "idle" | "failed" = "idle") {
    const driver = this.driver;
    this.driver = undefined;
    driver?.close();
    this.catalog = null;
    this.options.onInstance?.(state);
    this.revision++;
  }

  private cancel() {
    this.cancelled = true;
    this.controller?.abort();
    this.driver?.cancel(this.session);
    this.disconnect();
  }

  async close() {
    this.cancel();
    await this.task;
    this.store.close();
  }

  private async readModels(driver: Driver, id: string) {
    const result = await driver.call("session/options", { cwd: driver.cwd });
    const catalog = modelList(id, result);
    if (!catalog.models.length) throw new ChatError("未获取到可用模型，可以继续使用默认模型");
    this.catalog = catalog;
    this.revision++;
    return catalog;
  }

  checkInstance() {
    this.checkIdle();
    this.run("", "正在检查 ACP 多开实例", async () => {
      let profile: Profile;
      try {
        profile = this.next();
      } catch (error) {
        this.disconnect();
        throw error;
      }
      await this.using(profile.id, async driver => {
        this.step("正在读取可用模型");
        await this.readModels(driver, profile.id);
      });
    });
  }

  send(request: { thread: string; text: string; draw: boolean; files: DataFile[]; model: string; account: string }) {
    this.checkIdle();
    const { text, draw, files, model } = request;
    if (model.length > 180 || /[\x00-\x1f]/.test(model)) throw new ChatError("模型编号无效");
    if (request.thread && !this.store.threads().some(t => t.id === request.thread)) throw new ChatError("会话已被删除");
    if (!text && !files.length) throw new ChatError("请输入内容或添加附件");
    if (text.length > 32_000) throw new ChatError("消息过长，请改用文本附件");
    const pref = this.store.preferences();
    const profile = this.next();
    if (request.account !== profile.id) throw new ChatError("待用账号已变化，请确认后再发送");
    if (draw && profile.imageGenBlocked) throw new ChatError(imageGenNotice);
    if (model && this.catalog?.profile === profile.id) requireModel(this.catalog, model);
    const thread = request.thread || crypto.randomUUID();
    const previous = this.store.messages(thread);
    const bot = this.store.begin(thread, text, files, draw);
    this.run(thread, "正在准备会话账号", async () => {
      let answer = "", label = "", note = "", lastWrite = 0;
      const seen = new Set<string>();
      try {
        label = profile.label;
        this.step("正在连接 Codex");
        this.store.reply(bot, "", label);
        await this.using(profile.id, async driver => {
          if (draw && driver.imageGenBlocked) throw new ChatError(imageGenNotice);
          if (pref.strategy !== "manual" && Date.now() - profile.checked > 120_000) {
            this.step("正在核对额度");
            const remaining = quotaRemaining(await driver.call("quota/status", {}, 15_000));
            this.store.quota(profile.id, remaining);
            if (remaining === null || remaining <= 0) throw new ChatError("无法确认剩余额度，本次未发送，请刷新额度");
          }
          const last = this.store.links(thread)[0];
          let resume = last?.profile === profile.id;
          const params = { cwd: driver.cwd, mcpServers: [] };
          let session;
          if (resume) {
            try {
              session = await driver.call("session/resume", { ...params, sessionId: last.session });
              this.session = last.session;
            } catch (error) {
              if (!(error instanceof ChatError) || error.code !== -32002) throw error;
              resume = false;
            }
          }
          if (!resume) {
            if (model && this.catalog?.profile !== profile.id) {
              requireModel(await this.readModels(driver, profile.id), model);
            }
            session = await driver.call("session/new", params);
            if (!session.sessionId) throw new ChatError("没有收到 ACP 会话编号");
            this.session = session.sessionId;
          }
          const offered = modelList(profile.id, session);
          // A resumed thread can retain a previous override. Restore the actual
          // account default when the user goes back to the default option.
          let target = model;
          if (!target && resume && this.store.model(thread)) {
            target = (await this.readModels(driver, profile.id)).current;
            if (!target) throw new ChatError("无法确认账号默认模型，请手动选择");
          }
          if (target) {
            const supported = offered.models.length ? offered : await this.readModels(driver, profile.id);
            requireModel(supported, target);
            const changed = await driver.call("session/set_config_option", {
              sessionId: this.session, configId: "model", value: target,
            });
            if (modelList(profile.id, changed).current !== target) throw new ChatError("模型切换未生效，本次未发送");
          }
          this.checkCancelled();
          const latest = this.profiles().find(p => p.id === profile.id);
          if (!latest || !choose([latest], pref.strategy, profile.id)) {
            throw new ChatError("账号状态已变化，本次未发送，请重新选择");
          }
          if (draw && latest.imageGenBlocked) throw new ChatError(imageGenNotice);
          if (!resume) this.store.link(thread, profile.id, this.session!);
          this.store.setModel(thread, model);
          this.store.configure(pref.strategy, profile.id);
          this.store.log(resume ? "继续对话" : last?.profile === profile.id ? "从本机记录恢复对话"
            : last ? "切换账号并携带近期文字" : "新建对话", thread);
          this.step(draw ? "ImageGen 正在绘图" : "正在回复");
          driver.onUpdate = (method, data) => {
            if (method === "quota/status_update") {
              this.store.quota(profile.id, quotaRemaining(data));
              this.revision++;
            }
            if (method !== "session/update" || data.sessionId !== this.session) return;
            const u = data.update;
            if (u?.sessionUpdate === "agent_message_chunk" && u.content?.type === "text") {
              answer += u.content.text;
              if (answer.length > 2_000_000) throw new ChatError("回复过长，已停止接收");
              if (Date.now() - lastWrite >= 160) {
                lastWrite = Date.now();
                this.store.reply(bot, answer, label);
                this.revision++;
              }
            }
            for (const bytes of images(u, driver.codexHome)) {
              const hash = createHash("sha256").update(bytes).digest("hex");
              if (seen.has(hash) || seen.size >= 8) continue;
              seen.add(hash);
              this.store.attach(bot, generatedFile(bytes, seen.size));
              this.revision++;
            }
          };
          const result = await driver.call("session/prompt", {
            sessionId: this.session, prompt: prompt(text, files, draw, resume ? [] : previous),
          }, 600_000);
          if (result.stopReason === "cancelled") throw new ChatError("已停止");
          if (draw && !seen.size) note = "本次未收到 ImageGen 图片，请检查账号的绘图权限和所选模型";
          else if (!answer && !seen.size) note = "Codex 没有返回内容";
          else if (result.stopReason !== "end_turn") note = "回复提前结束";
        });
        this.store.log(note || "回复完成", thread);
      } catch (error) {
        note = publicError(error);
        this.store.log(note, thread);
      } finally {
        this.store.reply(bot, answer, label, note);
      }
    });
    return thread;
  }

  command(action: string, id: string, value: string) {
    if (action === "cancel") {
      if (this.busy?.id !== id) return;
      this.cancel();
      return;
    }
    this.checkIdle();
    this.notice = "";
    this.revision++;
    const p = this.profiles().find(row => row.id === id);
    if (action === "clearLogs") return this.store.clearLogs();
    if (action === "deleteLog" && /^\d+$/.test(id)) return this.store.clearLogs(Number(id));
    if (action === "configure" && ["manual", "roundRobin", "quota", "expiry"].includes(value)) {
      if (value === "manual" && !p?.available) throw new ChatError("请选择可用账号");
      const cursor = value === "manual" ? p!.id : this.store.preferences().selected;
      return this.store.configure(value as Strategy, cursor);
    }
    if (action === "models") return this.checkInstance();
    if (p && action === "refresh") {
      return this.run("", "正在刷新额度", () => this.using(p.id, async driver => {
        const remaining = quotaRemaining(await driver.call("quota/status", {}, 15_000));
        this.store.quota(p.id, remaining);
        if (remaining === null) throw new ChatError("没有获取到额度，请在主程序中刷新");
      }));
    }
    if (p && action === "enable") return this.store.enable(p.id, value === "yes");
    if (this.store.threads().some(t => t.id === id)) {
      if (action === "rename" && value.trim()) return this.store.rename(id, value.trim().slice(0, 80));
      if (action === "delete") {
        const links = this.store.links(id).filter(link => this.allowed(link.profile));
        this.store.deleteThread(id);
        this.run("", "正在归档会话记录", async () => {
          let failed = 0;
          for (const { profile, session } of links) {
            this.checkCancelled();
            try {
              await this.using(profile, async driver => {
                await driver.call("session/delete", { sessionId: session });
              });
            } catch (error) {
              this.checkCancelled();
              if (!(error instanceof ChatError) || error.code !== -32002) failed++;
            }
          }
          if (failed) throw new ChatError("本机会话已删除，部分 Codex 记录未能归档");
        });
        return;
      }
    }
    throw new ChatError("操作无效或记录已经不存在");
  }
}
