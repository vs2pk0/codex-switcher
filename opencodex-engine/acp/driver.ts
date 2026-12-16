import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { lstatSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";

export class ChatError extends Error {
  constructor(message: string, readonly code?: number) { super(message); }
}
export const publicError = (error: unknown) =>
  error instanceof ChatError ? error.message : "操作未完成，请检查本地存储和 Codex 服务";

export type Options = {
  root: string; cli: string; adapter?: string;
  prepare?: (id: string, signal: AbortSignal) => Promise<string>;
  onInstance?: (state: "checking" | "ready" | "idle" | "failed", pid?: number) => void;
};
type Packet = Record<string, any>;
type Pending = {
  resolve: (value: Packet) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
};

function environment(home: string, cli: string) {
  // Do not inherit the desktop's API keys, gateway, auth overrides, or plugin paths.
  const env: NodeJS.ProcessEnv = {};
  for (const key of ["PATH", "Path", "PATHEXT", "SystemRoot", "WINDIR", "COMSPEC", "TMPDIR",
    "TEMP", "TMP", "LANG", "LC_ALL", "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
    "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY", "https_proxy", "http_proxy", "no_proxy"]) {
    if (process.env[key]) env[key] = process.env[key];
  }
  return {
    ...env, HOME: home, USERPROFILE: home, APPDATA: join(home, "roaming"),
    LOCALAPPDATA: join(home, "local"), XDG_CONFIG_HOME: join(home, "config"),
    CODEX_HOME: join(home, "codex"), CODEX_PATH: cli, INITIAL_AGENT_MODE: "read-only",
    CODEX_ACP_PROMPT_SUGGESTIONS: "false",
  };
}

const profileConfig = `cli_auth_credentials_store = "file"
sandbox_mode = "read-only"
approval_policy = "never"
web_search = "disabled"
[history]
persistence = "none"
[features]
shell_tool = false
unified_exec = false
apps = false
computer_use = false
browser_use = false
image_generation = true
`;

export function prepareProfile(options: Options, profile: string) {
  if (!/^[a-f0-9]{64}$/.test(profile)) throw new ChatError("会话账号编号无效");
  const base = join(options.root, "instances");
  const home = join(base, profile);
  const env = environment(home, options.cli);
  const cwd = join(home, "workspace");
  for (const dir of [options.root, base, home, cwd, env.CODEX_HOME]) {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    if (lstatSync(dir).isSymbolicLink()) throw new ChatError("会话目录不可用");
  }
  try {
    writeFileSync(join(env.CODEX_HOME, "config.toml"), profileConfig, { flag: "wx", mode: 0o600 });
  } catch (err: any) {
    if (err.code !== "EEXIST") throw err;
  }
  return { cwd, env };
}

// A driver belongs to exactly one isolated Codex home for its entire lifetime.
export class Driver {
  readonly cwd: string;
  readonly codexHome: string;
  imageGenBlocked = false;
  private child: ChildProcessWithoutNullStreams;
  private seq = 0;
  private pending = new Map<number, Pending>();
  private closed = false;
  private authUpdate?: (status: Packet | null) => void;
  onClose?: () => void;
  onUpdate?: (method: string, params: Packet) => void;
  get pid() { return this.child.pid; }

  constructor(options: Options, readonly profile: string) {
    const { cwd, env } = prepareProfile(options, profile);
    this.cwd = cwd;
    this.codexHome = env.CODEX_HOME;
    this.child = spawn(process.execPath, [options.adapter ?? join(import.meta.dir, "dist/adapter.mjs")], {
      cwd: this.cwd, env, windowsHide: true, stdio: "pipe",
    });
    const failed = () => this.close(new ChatError("ACP 连接中断，请检查 Codex CLI 是否可用"));
    this.child.on("error", failed).on("exit", failed);
    this.child.stdin.on("error", failed);
    this.child.stdout.on("error", failed);
    this.child.stderr.resume(); // Raw diagnostics can include account or prompt data.
    createInterface({ input: this.child.stdout, crlfDelay: Infinity }).on("line", line => {
      if (this.closed) return;
      try {
        this.receive(JSON.parse(line));
      } catch (error) {
        this.close(error instanceof ChatError ? error : new ChatError("ACP 响应格式异常"));
      }
    });
  }

  private receive(packet: Packet) {
    if (packet.method) {
      if (packet.id != null) {
        // No terminal, filesystem, or permission grants from a web client.
        const response = packet.method === "session/request_permission"
          ? { result: { outcome: { outcome: "cancelled" } } }
          : { error: { code: -32601, message: "Unsupported client method" } };
        this.write({ id: packet.id, ...response });
      } else {
        if (packet.method === "auth/status_update") this.authUpdate?.(packet.params);
        this.onUpdate?.(packet.method, packet.params ?? {});
      }
      return;
    }
    const request = this.pending.get(packet.id);
    if (!request) return;
    clearTimeout(request.timer);
    this.pending.delete(packet.id);
    if (!packet.error) return request.resolve(packet.result ?? {});
    const message = ({
      "-32000": "授权已失效，请在主程序的账号列表中更新授权",
      "-32003": "当前账号额度不足，请等待额度重置",
      "-32601": "当前 ACP 适配器不支持这项操作",
    } as Record<string, string>)[packet.error.code];
    request.reject(new ChatError(message ?? "Codex 未完成请求，请检查登录、网络和模型权限", packet.error.code));
  }

  private write(payload: Packet) {
    this.child.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...payload }) + "\n");
  }

  call(method: string, params: Packet = {}, timeout = 30_000): Promise<Packet> {
    if (this.closed) return Promise.reject(new ChatError("ACP 连接已关闭"));
    const id = ++this.seq;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => this.close(new ChatError("ACP 请求超时，请检查网络后重试")), timeout);
      this.pending.set(id, { resolve, reject, timer });
      this.write({ id, method, params });
    });
  }

  async initialize() {
    const result = await this.call("initialize", {
      protocolVersion: 1, clientCapabilities: {},
      clientInfo: { name: "codex-switcher", version: "1" },
    });
    if (result.protocolVersion !== 1) throw new ChatError("ACP 协议版本不兼容");
    return result;
  }

  async accountStatus() {
    // codex-acp can return "unknown" after 100 ms and publish the result
    // separately. Subscribe before asking, including for a same-tick update.
    const observed: { status?: Packet } = {};
    let wake: (() => void) | undefined;
    this.authUpdate = status => {
      observed.status = status && status.state !== "unknown" ? status : undefined;
      if (status?.state !== "unknown") wake?.();
    };
    try {
      // Only retry inconclusive reads, never a rejected login or a prompt.
      for (const delay of [400, 1200, 3500, 0]) {
        const result = await this.call("auth/status", {}, 6000);
        if (result.state !== "unknown") return result;
        if (delay && !this.closed && !observed.status) {
          await new Promise<void>(resolve => {
            const timer = setTimeout(resolve, delay);
            wake = () => { clearTimeout(timer); resolve(); };
          });
          wake = undefined;
        }
        if (this.closed) throw new ChatError("ACP 连接已关闭");
        if (observed.status) return observed.status;
      }
      throw new ChatError("Codex 暂未返回账号信息，请稍后重试");
    } finally {
      this.authUpdate = undefined;
    }
  }

  cancel(sessionId?: string) {
    if (!this.closed && sessionId) this.write({ method: "session/cancel", params: { sessionId } });
    this.close(new ChatError("已停止"));
  }

  close(error = new ChatError("ACP 连接已关闭")) {
    if (this.closed) return;
    this.closed = true;
    this.authUpdate?.(null);
    this.onClose?.();
    for (const request of this.pending.values()) {
      clearTimeout(request.timer);
      request.reject(error);
    }
    this.pending.clear();
    this.child.stdin.end();
    const child = this.child;
    if (child.exitCode === null && !child.signalCode) {
      const timer = setTimeout(() => child.kill(), 1200);
      child.once("exit", () => clearTimeout(timer));
    }
  }
}
