// Offline ACP peer. All reads and writes are scoped to the test profile.
import { createInterface } from "node:readline";
import { realpathSync } from "node:fs";
import { join, basename } from "node:path";

const home = process.env.CODEX_HOME!;
if (home !== join(process.env.HOME!, "codex") || process.cwd() !== realpathSync(join(process.env.HOME!, "workspace"))
    || process.env.OPENAI_API_KEY || process.env.CODEX_API_KEY || process.env.OPENAI_BASE_URL) {
  process.exit(9);
}
const supportsReasoning = !basename(process.env.HOME!).startsWith("b");
let model = "standard";
function options(current = model) {
  return { configOptions: [{ id: "model", type: "select", currentValue: current,
    options: [{ value: "standard", name: "Standard" },
      ...(supportsReasoning ? [{ value: "reasoning", name: "Reasoning" }] : [])] }] };
}
const email = "profile-" + basename(process.env.HOME!).slice(0, 6) + "@example.test";
const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
let resumed = false;
let reads = 0;
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  const send = (data: object) => console.log(JSON.stringify({ jsonrpc: "2.0", ...data }));
  const respond = (result: object) => send({ id, result });
  const update = (update: object) => send({ method: "session/update", params: { sessionId: params.sessionId, update } });
  const chunk = (text: string) => update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } });
  switch (method) {
    case "initialize": respond({ protocolVersion: 1 }); break;
    case "auth/status": {
      const status = { state: "authenticated", accounts: [{ label: email, email, active: true }] };
      const notify = () => send({ method: "auth/status_update", params: status });
      reads++;
      switch (process.env.CODEX_PATH) {
        case "free":
          status.accounts[0].label = "ChatGPT Free";
          respond(status);
          break;
        case "slow":
          respond({ state: "unknown" });
          setTimeout(notify, 160);
          break;
        case "race":
          notify();
          respond({ state: "unknown" });
          break;
        case "poll": respond(reads === 1 ? { state: "unknown" } : status); break;
        case "pending": respond({ state: "unknown" }); break;
        case "signed-out": respond({ state: "unauthenticated" }); break;
        case "mismatch":
          respond({ state: "authenticated", accounts: [{ email: "someone-else@example.test", active: true }] });
          break;
        default: respond(status);
      }
      break;
    }
    case "quota/status":
      respond({ pools: [{ poolId: "codex", meters: [{ usedPercent: 10 }, { usedPercent: 27 }] }] });
      break;
    case "session/options":
      respond(options("standard"));
      if (process.env.CODEX_PATH === "exit") setTimeout(() => process.exit(0), 180);
      break;
    case "session/new":
      resumed = false;
      model = "standard";
      respond({ sessionId: crypto.randomUUID(), ...options() });
      break;
    case "session/set_config_option":
      if (params.configId !== "model" || !options().configOptions[0].options.some(m => m.value === params.value)) process.exit(10);
      model = params.value;
      respond(options());
      break;
    case "session/resume":
      if (params.sessionId === "missing") send({ id, error: { code: -32002 } });
      else { resumed = true; model = "reasoning"; chunk("replay"); respond(options()); }
      break;
    case "session/prompt": {
      const text = params.prompt.at(-1).text;
      if (text === "reject") {
        send({ id, error: { code: -32003, message: "sensitive error data" } });
        break;
      }
      chunk(text === "model?" ? model : "收到");
      if (text === "wait") break;
      if (text.includes("内置 ImageGen")) {
        const content = { type: "image", mimeType: "image/png", data: png };
        update({ sessionUpdate: "tool_call_update", content: [{ type: "content", content }] });
        update({ sessionUpdate: "agent_message_chunk", content });
      }
      await Bun.sleep(30);
      chunk((resumed ? " · 继续" : " · 新建") + " · " + params.prompt.map((b: any) => b.type).join(","));
      respond({ stopReason: "end_turn" });
      break;
    }
    case "session/cancel": break;
    case "session/close": respond({}); break;
    case "session/delete": respond({}); break;
    default: send({ id, error: { code: -32601 } });
  }
}
