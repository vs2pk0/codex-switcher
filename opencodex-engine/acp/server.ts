import { randomBytes, timingSafeEqual } from "node:crypto";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { Chat } from "./chat";
import { ChatError, publicError, type Options } from "./driver";
import { attachments } from "./content";

const headers = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "Content-Security-Policy": "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; " +
    "connect-src 'self'; base-uri 'none'; form-action 'none'; " +
    "frame-ancestors tauri://localhost http://tauri.localhost https://tauri.localhost http://localhost:5173 http://127.0.0.1:5173",
};
const assets = new Map([
  ["/", "index.html"], ["/app.js", "app.js"], ["/style.css", "style.css"],
]);
const reject = (status: number) => new Response(null, { status, headers });
const json = (value: unknown, status = 200) => Response.json(value, { status, headers });

export function serve(options: Options, port = 0) {
  const token = randomBytes(32).toString("hex");
  const key = Buffer.from("Bearer " + token);
  const server = Bun.serve({
    hostname: "127.0.0.1", port, reusePort: false, development: false, maxRequestBodySize: 13 * 1024 * 1024,
    async fetch(request, server) {
      const url = new URL(request.url);
      const host = "127.0.0.1:" + server.port;
      const origin = request.headers.get("origin");
      if (request.headers.get("host") !== host || (origin && origin !== "http://" + host)) return reject(403);
      const asset = assets.get(url.pathname);
      if (request.method === "GET" && url.pathname === "/favicon.ico") return reject(204);
      if (request.method === "GET" && asset) {
        return new Response(Bun.file(join(import.meta.dir, "dist", asset)), { headers });
      }
      const auth = Buffer.from(request.headers.get("authorization") ?? "");
      if (auth.length !== key.length || !timingSafeEqual(auth, key)) return reject(401);
      try {
        if (request.method === "GET" && url.pathname === "/api/state") {
          if (url.searchParams.get("since") === String(chat.revision)) return reject(204);
          return json(chat.snapshot(url.searchParams.get("thread") ?? ""));
        }
        if (request.method === "GET" && url.pathname === "/api/file") {
          const file = chat.store.file(url.searchParams.get("id") ?? "");
          return file ? new Response(file.data, {
            headers: { ...headers, "Content-Type": file.mime, "Content-Disposition": "attachment" },
          }) : reject(404);
        }
        if (request.method === "POST" && url.pathname === "/api/send") {
          const form = await request.formData();
          const files = await attachments(form.getAll("file"));
          const thread = chat.send({ thread: String(form.get("thread") ?? ""), files,
            text: String(form.get("text") ?? "").trim(), draw: form.get("draw") === "yes",
            model: String(form.get("model") ?? "").trim(), account: String(form.get("account") ?? "") });
          return json({ thread });
        }
        if (request.method === "POST" && url.pathname === "/api/command") {
          const input = await request.json() as Record<string, unknown>;
          chat.command(String(input.action), String(input.id ?? ""), String(input.value ?? ""));
          return json({ ok: true });
        }
        return reject(404);
      } catch (error) {
        return json({ error: publicError(error) }, error instanceof ChatError ? 400 : 500);
      }
    },
  });
  // Bind exclusively before opening the store or recovering interrupted turns.
  let chat: Chat;
  try {
    chat = new Chat(options);
  } catch (error) {
    void server.stop(true);
    throw error;
  }
  return {
    port: server.port!, token, chat,
    async close() {
      await server.stop(true);
      await chat.close();
    },
  };
}

if (import.meta.main) {
  const [root, port, cli] = process.argv.slice(2);
  const executable = cli && Bun.which(cli);
  if (!executable) {
    console.log("missing_cli");
    process.exit(1);
  }
  try {
    // Only one ACP operation runs at a time. Replies from cancelled requests
    // must not release a later operation, even on the same account.
    let seq = 0;
    let pending: { request: number; finish: (identity?: string) => void } | undefined;
    const prepare = (id: string, signal: AbortSignal) => new Promise<string>((resolve, reject) => {
      const request = ++seq;
      const cancel = () => finish();
      const timer = setTimeout(cancel, 35_000);
      const finish = (identity?: string) => {
        clearTimeout(timer);
        signal.removeEventListener("abort", cancel);
        pending = undefined;
        if (identity) resolve(identity);
        else reject(new ChatError(signal.aborted ? "已停止" : "无法启用会话账号，请在主程序中检查授权和账号状态"));
      };
      pending = { request, finish };
      signal.addEventListener("abort", cancel, { once: true });
      console.log(JSON.stringify({ request, prepare: id }));
    });
    const service = serve({
      root, cli: executable, prepare,
      onInstance: (state, pid) => console.log(JSON.stringify({ instance: { state, pid } })),
    }, Number(port));
    console.log(JSON.stringify({ port: service.port, token: service.token }));
    const input = createInterface({ input: process.stdin });
    input.on("line", line => {
      const packet = JSON.parse(line);
      if (Array.isArray(packet.accounts)) {
        service.chat.sync(packet.accounts);
        if (packet.start) service.chat.checkInstance();
      } else if (pending && packet.request === pending.request) pending.finish(packet.identity);
    });
    input.once("close", () => { void service.close(); });
  } catch (err: any) {
    console.log(err?.code === "EADDRINUSE" ? "port_busy" : "unavailable");
    process.exit(1);
  }
}
