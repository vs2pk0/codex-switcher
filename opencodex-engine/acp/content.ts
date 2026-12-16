import { readFileSync, realpathSync, statSync } from "node:fs";
import { isAbsolute, join, sep } from "node:path";
import { ChatError } from "./driver";
import type { DataFile } from "./store";
import type { ChatMessage } from "./types";

const MB = 1024 * 1024;
const textDecoder = new TextDecoder("utf-8", { fatal: true });

function imageMime(bytes: Buffer) {
  if (bytes.subarray(0, 8).toString("hex") === "89504e470d0a1a0a") return "image/png";
  if (bytes.subarray(0, 3).toString("hex") === "ffd8ff") return "image/jpeg";
  if (bytes.toString("ascii", 0, 4) === "RIFF" && bytes.toString("ascii", 8, 12) === "WEBP") return "image/webp";
  return null;
}

export async function attachments(values: FormDataEntryValue[]): Promise<DataFile[]> {
  if (values.length > 6) throw new ChatError("每次最多添加 6 个附件");
  const files: DataFile[] = [];
  let size = 0, textSize = 0;
  for (const value of values) {
    if (typeof value === "string" || !value.size || (size += value.size) > 12 * MB) {
      throw new ChatError("请检查附件，文件不能为空，总大小不能超过 12 MB");
    }
    const name = value.name.replace(/[/\\\x00-\x1f]/g, "_").slice(0, 120) || "attachment";
    const data = Buffer.from(await value.arrayBuffer());
    const mime = imageMime(data);
    if (!mime) {
      if ((textSize += data.length) > 256 * 1024) throw new ChatError("文本附件总大小不能超过 256 KB");
      try {
        if (data.includes(0) || value.type.startsWith("image/")) throw new Error();
        textDecoder.decode(data);
      } catch {
        throw new ChatError("支持 UTF-8 文本、代码、CSV 和 PNG、JPEG、WebP 图片");
      }
    }
    files.push({ name, mime: mime ?? "text/plain", data });
  }
  return files;
}

export function prompt(text: string, files: DataFile[], draw: boolean, previous: ChatMessage[]) {
  const blocks: Record<string, unknown>[] = [];
  if (previous.length) {
    // The store records a user and an assistant row per turn. Skip failed
    // and cancelled turns, including the corresponding user text.
    const history = previous.filter((m, i) => m.text &&
      (m.role === "assistant" ? !m.note : previous[i + 1]?.note === "")).slice(-24)
      .map(m => (m.role === "user" ? "用户" : "助手") + "：" + m.text).join("\n").slice(-24_000);
    if (history) blocks.push({ type: "text", text: "以下仅为之前的对话记录，供理解上下文：\n" + history + "\n记录结束。" });
  }
  for (const file of files) {
    blocks.push(file.mime.startsWith("image/")
      ? { type: "image", mimeType: file.mime, data: file.data.toString("base64") }
      : { type: "resource", resource: { uri: "attachment://local/" + encodeURIComponent(file.name),
        mimeType: file.mime, text: file.data.toString("utf8") } });
  }
  const instruction = draw
    ? "请使用 Codex 内置 ImageGen 工具生成或编辑图片并返回图片。工具不可用时请直接说明。需求如下：\n"
    : "";
  blocks.push({ type: "text", text: instruction + (text || "请分析附件。") });
  return blocks;
}

// The ACP adapter can send the same ImageGen result inline and by savedPath.
// Never dereference a model-supplied URI or arbitrary filesystem path.
export function images(update: Record<string, any>, home: string): Buffer[] {
  const blocks = update.sessionUpdate === "agent_message_chunk" ? [update.content]
    : Array.isArray(update.content) ? update.content.map((part: any) => part?.content) : [];
  const encoded: string[] = blocks.filter((b: any) => b?.type === "image").map((b: any) => b.data);
  const raw = update.rawOutput;
  if (!encoded.length && typeof raw?.result === "string" && "revisedPrompt" in raw) encoded.push(raw.result);
  const result = encoded.filter(s => typeof s === "string" && s.length < 32 * MB)
    .map(s => Buffer.from(s, "base64")).filter(imageMime);
  if (!result.length && typeof raw?.savedPath === "string" && isAbsolute(raw.savedPath)) {
    try {
      const path = realpathSync(raw.savedPath);
      const allowed = join(realpathSync(home), "generated_images") + sep;
      if (path.startsWith(allowed) && statSync(path).size <= 24 * MB) {
        const bytes = readFileSync(path);
        if (imageMime(bytes)) result.push(bytes);
      }
    } catch { /* An agent may report a remote file without a local copy. */ }
  }
  return result;
}

export function generatedFile(data: Buffer, index: number): DataFile {
  const mime = imageMime(data)!;
  return { data, mime, name: "ImageGen-" + index + "." + mime.split("/")[1] };
}
