<script setup lang="ts">
import { formatAppDateTime } from "../timeZone";
import { computed, ref, watch } from "vue";
import { Message, Modal } from "@arco-design/web-vue";
import DOMPurify from "dompurify";
import html2canvas from "html2canvas";
import { jsPDF } from "jspdf";
import { createPdfAssembler, pdfCaptureSlices, type PdfAssembler } from "../sessionPdfWorker";
import { marked, Renderer } from "marked";
import { t } from "../i18n";
import { SESSION_MESSAGE_PREVIEW_CHARS, sessionMessagePreview, sessionPreviewPageSize } from "../sessionPreview";
import ExportDownloadModal from "./ExportDownloadModal.vue";
import type { ExportDownloadResult } from "../services/codex";
import {
  deleteSessionMessages,
  deleteSessionTurn,
  getSessionAsset,
  exportSessionMarkdown,
  saveSessionPdf,
  type SessionMarkdownExportResult,
  listSessionContent,
  openPathInFileManager,
  restoreSessionTurnBackup,
  type CodexSessionAttachment,
  type CodexSessionMessage,
  type CodexSessionRecord,
  type CodexSessionTurn,
} from "../services/session";

const props = defineProps<{
  visible: boolean;
  session: CodexSessionRecord | null;
  instanceId: string;
}>();

const emit = defineEmits<{
  (event: "update:visible", value: boolean): void;
  (event: "session-updated"): void;
}>();

const turns = ref<CodexSessionTurn[]>([]);
const nextCursor = ref<number | null>(null);
const loading = ref(false);
const loadingMore = ref(false);
const deletingTurnIds = ref<Set<string>>(new Set());
const deletingMessageIds = ref<Set<string>>(new Set());
const restoring = ref(false);
const exportingPdf = ref(false);
const exportingMd = ref(false);
const exporting = computed(() => exportingPdf.value || exportingMd.value);
const exportResult = ref<
  | { format: "pdf"; file: ExportDownloadResult }
  | { format: "md"; file: SessionMarkdownExportResult }
  | null
>(null);
const openingExportFolder = ref(false);
const exportProgress = ref("");
const searchQuery = ref("");
const sortDirection = ref<"asc" | "desc">("desc");
const renderMarkdownEnabled = ref(true);
const messagePreviewLimits = ref<Record<string, number>>({});
const pageSize = computed(() => sessionPreviewPageSize(props.session?.sizeBytes));
const assetUrls = ref<Record<string, string>>({});
const assetLoadingIds = ref<Set<string>>(new Set());
const lastBackupId = ref("");
const skillDetail = ref<SessionSkillDetail | null>(null);
const markdownCache = new Map<string, { source: string; assetKey: string; html: string }>();
let requestSequence = 0;

interface SessionSkillDetail {
  name: string;
  label: string;
  request: string;
  payload: CodexSessionMessage;
}

interface SessionMessageEntry {
  id: string;
  message: CodexSessionMessage;
  messageIds: string[];
  skill: SessionSkillDetail | null;
}

const visibleTurns = computed(() => {
  const keyword = searchQuery.value.trim().toLocaleLowerCase();
  const entries = turns.value.map((turn, index) => ({ turn, sequence: index + 1 }));
  const filtered = keyword
    ? entries.filter(({ turn }) =>
        turn.messages.some((message) =>
          [
            message.text,
            ...message.attachments.flatMap((attachment) => [attachment.name, attachment.sourcePath || ""]),
          ].some((value) => value.toLocaleLowerCase().includes(keyword)),
        ),
      )
    : entries;
  return filtered;
});

const attachmentCount = computed(() =>
  turns.value.reduce(
    (total, turn) => total + turn.messages.reduce((sum, message) => sum + message.attachments.length, 0),
    0,
  ),
);

watch(
  () => [props.visible, props.session?.id, props.instanceId] as const,
  ([visible]) => {
    requestSequence += 1;
    resetState();
    if (visible && props.session) void loadFirstPage();
  },
);

function resetState(): void {
  turns.value = [];
  nextCursor.value = null;
  loading.value = false;
  loadingMore.value = false;
  deletingTurnIds.value = new Set();
  deletingMessageIds.value = new Set();
  restoring.value = false;
  exportingPdf.value = false;
  exportProgress.value = "";
  searchQuery.value = "";
  sortDirection.value = "desc";
  renderMarkdownEnabled.value = true;
  messagePreviewLimits.value = {};
  assetUrls.value = {};
  assetLoadingIds.value = new Set();
  lastBackupId.value = "";
  skillDetail.value = null;
  markdownCache.clear();
}

function skillDisplayName(name: string): string {
  if (name.toLocaleLowerCase() === "imagegen") return "Image Gen";
  return name
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((part) => `${part.charAt(0).toLocaleUpperCase()}${part.slice(1)}`)
    .join(" ");
}

function parseSkillInvocation(text: string): { name: string; request: string } | null {
  const markdown = text.match(
    /^\s*\[\$?([A-Za-z][\w-]*)\]\([^\n)]*SKILL\.md[^\n)]*\)\s*([\s\S]*)$/i,
  );
  if (markdown) return { name: markdown[1], request: markdown[2].trim() };
  const plain = text.match(/^\s*\$([A-Za-z][\w-]*)\s*([\s\S]*)$/);
  return plain ? { name: plain[1], request: plain[2].trim() } : null;
}

function parseSkillPayloadName(text: string): string | null {
  const xmlName = text.match(/<name>\s*([^<\n]+?)\s*<\/name>/i)?.[1]?.trim();
  if (xmlName && /<skill\b|<path>[^<\n]*SKILL\.md\s*<\/path>/i.test(text)) return xmlName;
  const frontmatterName = text.match(/(?:^|\n)name:\s*["']?([A-Za-z][\w-]*)["']?\s*(?:\n|$)/i)?.[1];
  if (!frontmatterName) return null;
  return /<skill\b|SKILL\.md|(?:^|\n)#{1,3}\s+.+Skill\s*$/im.test(text)
    ? frontmatterName
    : null;
}

function messageEntries(turn: CodexSessionTurn): SessionMessageEntry[] {
  const entries: SessionMessageEntry[] = [];
  for (let index = 0; index < turn.messages.length; index += 1) {
    const message = turn.messages[index];
    const invocation = parseSkillInvocation(message.text);
    const nextMessage = turn.messages[index + 1];
    const nextSkillName = nextMessage ? parseSkillPayloadName(nextMessage.text) : null;
    if (
      invocation &&
      nextMessage?.role === "user" &&
      nextSkillName?.toLocaleLowerCase() === invocation.name.toLocaleLowerCase()
    ) {
      entries.push({
        id: `${message.id}:skill:${nextMessage.id}`,
        message,
        messageIds: [message.id, nextMessage.id],
        skill: {
          name: invocation.name,
          label: skillDisplayName(invocation.name),
          request: invocation.request,
          payload: nextMessage,
        },
      });
      index += 1;
      continue;
    }
    const payloadName = parseSkillPayloadName(message.text);
    if (payloadName) {
      entries.push({
        id: `${message.id}:skill-payload`,
        message,
        messageIds: [message.id],
        skill: {
          name: payloadName,
          label: skillDisplayName(payloadName),
          request: t("查看技能说明"),
          payload: message,
        },
      });
      continue;
    }
    entries.push({ id: message.id, message, messageIds: [message.id], skill: null });
  }
  return entries;
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#039;");
}

function decodeMarkdownPath(value: string): string {
  try {
    return decodeURIComponent(value).replace(/^file:\/\//, "");
  } catch {
    return value.replace(/^file:\/\//, "");
  }
}

function renderMessageMarkdown(message: CodexSessionMessage): string {
  const assetKey = message.attachments
    .filter((attachment) => Boolean(assetUrls.value[attachment.id]))
    .map((attachment) => attachment.id)
    .join("|");
  const cached = markdownCache.get(message.id);
  if (cached?.source === message.text && cached.assetKey === assetKey) return cached.html;

  const renderer = new Renderer();
  renderer.image = ({ href, text }) => {
    const normalizedHref = decodeMarkdownPath(href);
    const attachment = message.attachments.find(
      (candidate) => candidate.sourcePath === normalizedHref || candidate.sourcePath === href || candidate.name === normalizedHref,
    );
    const source = attachment ? assetUrls.value[attachment.id] : "";
    if (source) {
      return `<img src="${escapeHtml(source)}" alt="${escapeHtml(text)}" loading="lazy">`;
    }
    return `<span class="session-markdown-image-reference">${escapeHtml(text || t("图片附件"))}</span>`;
  };
  renderer.link = function ({ href, title, tokens }) {
    const label = this.parser.parseInline(tokens);
    const titleAttribute = title ? ` title="${escapeHtml(title)}"` : "";
    return `<a href="${escapeHtml(href)}" target="_blank" rel="noopener noreferrer"${titleAttribute}>${label}</a>`;
  };

  const parsed = marked.parse(message.text, { async: false, breaks: true, gfm: true, renderer });
  const html = DOMPurify.sanitize(parsed, {
    ADD_ATTR: ["target", "rel", "loading"],
    FORBID_ATTR: ["style", "srcset"],
    FORBID_TAGS: ["style"],
  });
  markdownCache.set(message.id, { source: message.text, assetKey, html });
  return html;
}

function previewText(message: CodexSessionMessage): string {
  return sessionMessagePreview(message.text, messagePreviewLimits.value[message.id]);
}

function showMoreMessage(message: CodexSessionMessage): void {
  messagePreviewLimits.value = {
    ...messagePreviewLimits.value,
    [message.id]: (messagePreviewLimits.value[message.id] ?? SESSION_MESSAGE_PREVIEW_CHARS) + SESSION_MESSAGE_PREVIEW_CHARS,
  };
}

function handleMarkdownClick(event: MouseEvent): void {
  const element = event.target instanceof Element ? event.target.closest("a") : null;
  const href = element?.getAttribute("href")?.trim() || "";
  if (!href || (!href.startsWith("/") && !href.startsWith("file://") && !/^[A-Za-z]:[\\/]/.test(href))) return;
  event.preventDefault();
  void openPathInFileManager(decodeMarkdownPath(href)).catch((error) => {
    Message.error(`${t("打开附件失败")}：${String(error)}`);
  });
}

function updateVisible(visible: boolean): void {
  if (!deletingTurnIds.value.size && !deletingMessageIds.value.size && !restoring.value && !exporting.value) {
    emit("update:visible", visible);
  }
}

function openSkillDetail(detail: SessionSkillDetail): void {
  skillDetail.value = detail;
}

function updateSkillDetailVisible(visible: boolean): void {
  if (!visible) skillDetail.value = null;
}

async function loadFirstPage(): Promise<void> {
  const session = props.session;
  if (!session) return;
  const sequence = ++requestSequence;
  loading.value = true;
  try {
    const page = await listSessionContent(
      session.id,
      null,
      pageSize.value,
      sortDirection.value,
      props.instanceId,
    );
    if (sequence !== requestSequence || props.session?.id !== session.id) return;
    turns.value = page.turns;
    nextCursor.value = page.nextCursor ?? null;
  } catch (error) {
    if (sequence === requestSequence) Message.error(`${t("读取会话内容失败")}：${String(error)}`);
  } finally {
    if (sequence === requestSequence) loading.value = false;
  }
}

async function loadMore(): Promise<void> {
  const session = props.session;
  const cursor = nextCursor.value;
  if (!session || cursor === null || loadingMore.value) return;
  const sequence = requestSequence;
  loadingMore.value = true;
  try {
    const page = await listSessionContent(
      session.id,
      cursor,
      pageSize.value,
      sortDirection.value,
      props.instanceId,
    );
    if (sequence !== requestSequence || props.session?.id !== session.id) return;
    const knownIds = new Set(turns.value.map((turn) => turn.id));
    turns.value = [...turns.value, ...page.turns.filter((turn) => !knownIds.has(turn.id))];
    nextCursor.value = page.nextCursor ?? null;
  } catch (error) {
    if (sequence === requestSequence) Message.error(`${t("读取更多会话内容失败")}：${String(error)}`);
  } finally {
    if (sequence === requestSequence) loadingMore.value = false;
  }
}

async function changeSortDirection(value: string | number | boolean): Promise<void> {
  const direction = value === "desc" ? "desc" : "asc";
  if (direction === sortDirection.value) return;
  sortDirection.value = direction;
  turns.value = [];
  nextCursor.value = null;
  await loadFirstPage();
}

function setInProgress(target: typeof deletingTurnIds, id: string, active: boolean): void {
  const next = new Set(target.value);
  if (active) next.add(id);
  else next.delete(id);
  target.value = next;
}

async function loadAsset(attachment: CodexSessionAttachment): Promise<void> {
  const session = props.session;
  if (!session || assetUrls.value[attachment.id] || assetLoadingIds.value.has(attachment.id)) return;
  const sequence = requestSequence;
  setInProgress(assetLoadingIds, attachment.id, true);
  try {
    const asset = await getSessionAsset(session.id, attachment.id, props.instanceId);
    if (sequence !== requestSequence || props.session?.id !== session.id) return;
    assetUrls.value = { ...assetUrls.value, [attachment.id]: asset.dataUrl };
  } catch (error) {
    if (sequence === requestSequence) Message.error(`${t("加载附件失败")}：${String(error)}`);
  } finally {
    if (sequence === requestSequence) setInProgress(assetLoadingIds, attachment.id, false);
  }
}

async function openAttachment(attachment: CodexSessionAttachment): Promise<void> {
  if (!attachment.sourcePath) return;
  try {
    await openPathInFileManager(attachment.sourcePath);
  } catch (error) {
    Message.error(`${t("打开附件失败")}：${String(error)}`);
  }
}

function confirmDelete(turn: CodexSessionTurn): void {
  const session = props.session;
  if (!session || exporting.value || deletingTurnIds.value.has(turn.id)) return;
  Modal.confirm({
    title: t("删除这轮对话"),
    content: t("将删除这一轮中的用户消息、回复和附件引用。操作前会自动备份会话，可在本窗口撤销。"),
    okText: t("确认删除"),
    cancelText: t("取消"),
    okButtonProps: { status: "danger" },
    async onOk() {
      if (exporting.value) return;
      setInProgress(deletingTurnIds, turn.id, true);
      try {
        const result = await deleteSessionTurn(session.id, turn.id, props.instanceId);
        lastBackupId.value = result.backupId;
        Message.success(`${t("已删除这轮对话")}，${t("已释放空间")} ${formatFileSize(result.removedBytes)}`);
        if (result.warnings.length) Message.warning(result.warnings.join("；"));
        emit("session-updated");
        await loadFirstPage();
      } catch (error) {
        Message.error(`${t("删除会话内容失败")}：${String(error)}`);
      } finally {
        setInProgress(deletingTurnIds, turn.id, false);
      }
    },
  });
}

async function writeClipboardText(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    return;
  } catch {
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    const copied = document.execCommand("copy");
    textarea.remove();
    if (!copied) throw new Error(t("无法访问系统剪贴板"));
  }
}

async function copyMessage(entry: SessionMessageEntry): Promise<void> {
  try {
    await writeClipboardText(entry.message.text);
    Message.success(t("消息已复制"));
  } catch (error) {
    Message.error(`${t("复制消息失败")}：${String(error)}`);
  }
}

function confirmDeleteMessages(turn: CodexSessionTurn, entry: SessionMessageEntry): void {
  const session = props.session;
  if (!session || exporting.value || deletingMessageIds.value.has(entry.id)) return;
  const groupedSkill = entry.messageIds.length > 1;
  Modal.confirm({
    title: groupedSkill ? t("删除技能调用") : t("删除这条消息"),
    content: groupedSkill
      ? t("将删除这次技能调用及其折叠的技能说明。操作前会自动备份会话，可在本窗口撤销。")
      : t("将只删除这条消息及其重复历史记录。操作前会自动备份会话，可在本窗口撤销。"),
    okText: t("确认删除"),
    cancelText: t("取消"),
    okButtonProps: { status: "danger" },
    async onOk() {
      if (exporting.value) return;
      setInProgress(deletingMessageIds, entry.id, true);
      try {
        const result = await deleteSessionMessages(
          session.id,
          turn.id,
          entry.messageIds,
          props.instanceId,
        );
        lastBackupId.value = result.backupId;
        if (skillDetail.value && entry.messageIds.includes(skillDetail.value.payload.id)) {
          skillDetail.value = null;
        }
        Message.success(`${t("消息已删除")}，${t("已释放空间")} ${formatFileSize(result.removedBytes)}`);
        if (result.warnings.length) Message.warning(result.warnings.join("；"));
        emit("session-updated");
        await loadFirstPage();
      } catch (error) {
        Message.error(`${t("删除消息失败")}：${String(error)}`);
      } finally {
        setInProgress(deletingMessageIds, entry.id, false);
      }
    },
  });
}

function confirmRestore(): void {
  const session = props.session;
  const backupId = lastBackupId.value;
  if (!session || !backupId || restoring.value || exporting.value) return;
  Modal.confirm({
    title: t("撤销上次删除"),
    content: t("将从自动备份恢复删除前的完整会话内容，当前文件也会先创建回滚备份。"),
    okText: t("确认恢复"),
    cancelText: t("取消"),
    async onOk() {
      if (exporting.value) return;
      restoring.value = true;
      try {
        const result = await restoreSessionTurnBackup(
          session.id,
          backupId,
          props.instanceId,
        );
        lastBackupId.value = "";
        Message.success(t("会话内容已恢复"));
        if (result.warnings.length) Message.warning(result.warnings.join("；"));
        emit("session-updated");
        await loadFirstPage();
      } catch (error) {
        Message.error(`${t("恢复会话内容失败")}：${String(error)}`);
      } finally {
        restoring.value = false;
      }
    },
  });
}

async function loadAllTurnsForPdf(session: CodexSessionRecord): Promise<CodexSessionTurn[]> {
  const allTurns: CodexSessionTurn[] = [];
  const knownIds = new Set<string>();
  let cursor: number | null = null;
  let pageNumber = 0;
  do {
    pageNumber += 1;
    exportProgress.value = `${t("正在读取全部会话内容")}（${pageNumber}）`;
    const page = await listSessionContent(session.id, cursor, 50, "asc", props.instanceId);
    for (const turn of page.turns) {
      if (!knownIds.has(turn.id)) {
        knownIds.add(turn.id);
        allTurns.push(turn);
      }
    }
    const next: number | null = page.nextCursor ?? null;
    if (next !== null && (!Number.isSafeInteger(next) || next <= (cursor ?? 0))) {
      throw new Error(t("会话分页游标没有继续前进"));
    }
    cursor = next;
  } while (cursor !== null);
  return allTurns;
}

async function loadPdfImageAssets(allTurns: CodexSessionTurn[], sessionId: string): Promise<void> {
  const attachments = allTurns
    .flatMap((turn) => turn.messages)
    .flatMap((message) => message.attachments)
    .filter((attachment) => attachment.kind === "image" && attachment.available);
  const unique = [...new Map(attachments.map((attachment) => [attachment.id, attachment])).values()];
  const urls = { ...assetUrls.value };
  for (let index = 0; index < unique.length; index += 4) {
    exportProgress.value = `${t("正在加载 PDF 图片")}（${Math.min(index + 4, unique.length)}/${unique.length}）`;
    const batch = unique.slice(index, index + 4);
    await Promise.all(
      batch.map(async (attachment) => {
        if (urls[attachment.id]) return;
        try {
          const asset = await getSessionAsset(sessionId, attachment.id, props.instanceId);
          urls[attachment.id] = asset.dataUrl;
        } catch {
          // 单张图片不可用时保留附件名称，不中断整份 PDF。
        }
      }),
    );
    assetUrls.value = { ...urls };
  }
  markdownCache.clear();
}

function createPdfTitleBlock(session: CodexSessionRecord): HTMLElement {
  const block = document.createElement("section");
  block.className = "session-pdf-title";
  const title = document.createElement("h1");
  title.textContent = session.title || t("未命名会话");
  const path = document.createElement("p");
  path.textContent = session.projectPath || t("未归属项目");
  block.append(title, path);
  return block;
}

function createPdfTurnHeader(turn: CodexSessionTurn, sequence: number): HTMLElement {
  const block = document.createElement("section");
  block.className = "session-pdf-turn-header";
  const title = document.createElement("strong");
  title.textContent = `${t("对话轮次")} ${sequence}`;
  const time = document.createElement("span");
  time.textContent = formatTime(turn.timestamp);
  block.append(title, time);
  return block;
}

function createPdfMessageBlock(entry: SessionMessageEntry): HTMLElement {
  const block = document.createElement("section");
  block.className = `session-pdf-message is-${entry.message.role}`;
  const meta = document.createElement("header");
  const role = document.createElement("strong");
  role.textContent = t(entry.message.role === "user" ? "用户" : "助手");
  const time = document.createElement("span");
  time.textContent = formatTime(entry.message.timestamp);
  meta.append(role, time);
  block.append(meta);

  if (entry.skill) {
    const skill = document.createElement("div");
    skill.className = "session-pdf-skill";
    skill.textContent = `${entry.skill.label} · ${entry.skill.request || t("查看技能说明")}`;
    block.append(skill);
  } else if (entry.message.text) {
    const content = document.createElement("div");
    content.className = "session-message-markdown";
    content.innerHTML = renderMessageMarkdown(entry.message);
    block.append(content);
  }

  for (const attachment of entry.message.attachments) {
    const source = assetUrls.value[attachment.id];
    if (attachment.kind === "image" && source) {
      const image = document.createElement("img");
      image.className = "session-pdf-image";
      image.src = source;
      image.alt = attachment.name;
      block.append(image);
    } else {
      const file = document.createElement("div");
      file.className = "session-pdf-file";
      file.textContent = `${attachment.name} · ${attachment.mimeType || t("文件")}`;
      block.append(file);
    }
  }
  return block;
}

async function waitForPdfBlock(block: HTMLElement): Promise<void> {
  await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  const images = [...block.querySelectorAll("img")];
  images.forEach((image) => {
    image.loading = "eager";
  });
  await Promise.all(images.map((image) => image.decode().catch(() => undefined)));
}

function appendCanvasToPdf(
  pdf: jsPDF,
  canvas: HTMLCanvasElement,
  state: { y: number },
  gapAfter = true,
): void {
  const margin = 28;
  const gap = 8;
  const pageWidth = pdf.internal.pageSize.getWidth();
  const pageHeight = pdf.internal.pageSize.getHeight();
  const contentWidth = pageWidth - margin * 2;
  const pointScale = contentWidth / canvas.width;
  let sourceY = 0;
  while (sourceY < canvas.height) {
    let availablePoints = pageHeight - margin - state.y;
    if (availablePoints < 80) {
      pdf.addPage();
      state.y = margin;
      availablePoints = pageHeight - margin * 2;
    }
    const sliceHeight = Math.min(
      canvas.height - sourceY,
      Math.max(1, Math.floor(availablePoints / pointScale)),
    );
    const slice = document.createElement("canvas");
    slice.width = canvas.width;
    slice.height = sliceHeight;
    slice
      .getContext("2d")
      ?.drawImage(canvas, 0, sourceY, canvas.width, sliceHeight, 0, 0, canvas.width, sliceHeight);
    const renderedHeight = sliceHeight * pointScale;
    pdf.addImage(slice.toDataURL("image/jpeg", 0.9), "JPEG", margin, state.y, contentWidth, renderedHeight);
    state.y += renderedHeight;
    sourceY += sliceHeight;
    if (sourceY < canvas.height) {
      pdf.addPage();
      state.y = margin;
    }
  }
  if (gapAfter) state.y += gap;
}

async function exportMarkdown(): Promise<void> {
  const session = props.session;
  if (!session || exporting.value) return;
  exportingMd.value = true;
  exportProgress.value = t("正在导出 Markdown 和附件…");
  try {
    const file = await exportSessionMarkdown(session.id, session.title || t("未命名会话"), props.instanceId);
    exportResult.value = { format: "md", file };
  } catch (error) {
    Message.error(`${t("导出 Markdown 失败")}: ${error}`);
  } finally {
    exportingMd.value = false;
  }
}

async function openExportFolder(): Promise<void> {
  if (!exportResult.value || openingExportFolder.value) return;
  openingExportFolder.value = true;
  try {
    await openPathInFileManager(exportResult.value.file.path);
  } catch (error) {
    Message.error(`${t("打开文件夹失败")}: ${error}`);
  } finally {
    openingExportFolder.value = false;
  }
}

async function exportSessionPdf(): Promise<void> {
  const session = props.session;
  if (!session || exporting.value) return;
  exportingPdf.value = true;
  exportProgress.value = t("正在准备 PDF");
  const stage = document.createElement("div");
  stage.className = "session-pdf-stage";
  document.body.appendChild(stage);
  let assembler: PdfAssembler | null = null;
  let pendingAssembly: Promise<void> = Promise.resolve();
  try {
    const allTurns = await loadAllTurnsForPdf(session);
    if (!allTurns.length) throw new Error(t("此会话暂无可导出的内容"));
    await loadPdfImageAssets(allTurns, session.id);
    await document.fonts.ready;

    assembler = await createPdfAssembler();
    const pdf = assembler ? null : new jsPDF({ orientation: "portrait", unit: "pt", format: "a4", compress: true });
    const pdfState = { y: 28 };
    const blocks: HTMLElement[] = [createPdfTitleBlock(session)];
    allTurns.forEach((turn, index) => {
      blocks.push(createPdfTurnHeader(turn, index + 1));
      blocks.push(...messageEntries(turn).map(createPdfMessageBlock));
    });
    for (let index = 0; index < blocks.length;) {
      // 合批减少 html2canvas 复制文档与解析样式的次数；限制高度和数量控制峰值内存。
      const batch = document.createElement("div");
      batch.style.width = "724px";
      batch.style.display = "flex";
      batch.style.flexDirection = "column";
      batch.style.gap = "11px";
      stage.replaceChildren(batch);
      let count = 0;
      while (index < blocks.length && count < 12) {
        const block = blocks[index];
        batch.appendChild(block);
        await Promise.all([...block.querySelectorAll("img")].map(image => image.decode().catch(() => undefined)));
        if (count > 0 && batch.offsetHeight > 1400) {
          block.remove();
          break;
        }
        index += 1;
        count += 1;
      }
      exportProgress.value = `${t("正在生成 PDF")}（${index}/${blocks.length}）`;
      await waitForPdfBlock(batch);
      for (const slice of pdfCaptureSlices(batch.getBoundingClientRect().height)) {
        const canvas = await html2canvas(batch, {
          backgroundColor: "#ffffff",
          logging: false,
          scale: 1.5,
          useCORS: true,
          y: slice.y,
          height: slice.height,
        });
        // 至多一张截图在后台编码，同时主线程渲染下一张，按原顺序写入。
        try {
          await pendingAssembly;
          if (assembler) {
            pendingAssembly = assembler.append(canvas, slice.last).finally(() => { canvas.width = canvas.height = 0; });
            // 提前注册错误处理，避免渲染下一批期间产生未处理的 rejection。
            void pendingAssembly.catch(() => undefined);
          } else if (pdf) {
            appendCanvasToPdf(pdf, canvas, pdfState, slice.last);
            canvas.width = canvas.height = 0;
          }
        } catch (error) {
          canvas.width = canvas.height = 0;
          throw error;
        }
      }
    }
    await pendingAssembly;
    exportProgress.value = t("正在保存 PDF");
    const content = assembler ? await assembler.finish() : pdf!.output("arraybuffer");
    const file = await saveSessionPdf(content, session.title || t("未命名会话"));
    exportResult.value = { format: "pdf", file };
  } catch (error) {
    Message.error(`${t("PDF 导出失败")}：${String(error)}`);
  } finally {
    assembler?.dispose();
    stage.remove();
    exportingPdf.value = false;
    exportProgress.value = "";
  }
}

function formatFileSize(bytes?: number | null): string {
  const safeBytes = typeof bytes === "number" && Number.isFinite(bytes) ? bytes : 0;
  if (safeBytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = safeBytes;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  return `${value.toFixed(value >= 10 || unitIndex === 0 ? 0 : 1)} ${units[unitIndex]}`;
}

function formatTime(value?: string | number | null): string {
  if (!value) return "--";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return String(value);
  return formatAppDateTime(date, {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}
</script>

<template>
  <a-modal
    :visible="visible"
    :footer="false"
    :closable="!deletingTurnIds.size && !deletingMessageIds.size && !restoring && !exporting"
    :mask-closable="false"
    width="min(1180px, calc(100vw - 32px))"
    modal-class="session-content-modal"
    unmount-on-close
    @update:visible="updateVisible"
  >
    <template #title>{{ t("会话内容") }}</template>
    <div class="session-content-shell">
      <header class="session-content-summary">
        <div>
          <strong>{{ session?.title || t("未命名会话") }}</strong>
          <span :title="session?.projectPath">{{ session?.projectPath || t("未归属项目") }}</span>
        </div>
        <div class="session-content-summary-stats">
          <span>{{ t("已加载") }} {{ turns.length }} {{ t("轮对话") }}</span>
          <span>{{ attachmentCount }} {{ t("个附件") }}</span>
          <span>{{ formatFileSize(session?.sizeBytes) }}</span>
        </div>
      </header>

      <div class="session-content-toolbar">
        <a-input v-model="searchQuery" allow-clear :placeholder="t('搜索已加载的对话内容')">
          <template #prefix><icon-search /></template>
        </a-input>
        <a-tooltip :content="t('切换所有消息的 Markdown 预览和原始文本')">
          <div class="session-content-markdown-toggle">
            <span>{{ renderMarkdownEnabled ? t("Markdown 预览") : t("原始文本") }}</span>
            <a-switch v-model="renderMarkdownEnabled" size="small" />
          </div>
        </a-tooltip>
        <a-radio-group
          :model-value="sortDirection"
          type="button"
          class="session-content-sort"
          :disabled="loading || loadingMore"
          @change="changeSortDirection"
        >
          <a-radio value="desc">{{ t("倒序") }}</a-radio>
          <a-radio value="asc">{{ t("正序") }}</a-radio>
        </a-radio-group>
        <a-button
          type="primary"
          :loading="exportingPdf"
          :disabled="loading || loadingMore || deletingTurnIds.size > 0 || deletingMessageIds.size > 0 || restoring || exportingMd"
          @click="exportSessionPdf"
        >
          <template #icon><icon-download /></template>{{ t("导出 PDF") }}
        </a-button>
        <a-tooltip :content="t('导出完整会话，图片和文件保存到同级 assets 目录')">
          <a-button
            :loading="exportingMd"
            :disabled="loading || loadingMore || deletingTurnIds.size > 0 || deletingMessageIds.size > 0 || restoring || exportingPdf"
            @click="exportMarkdown"
          >
            <template #icon><icon-download /></template>{{ t("导出 MD") }}
          </a-button>
        </a-tooltip>
        <a-button v-if="lastBackupId" status="warning" :loading="restoring" :disabled="exporting" @click="confirmRestore">
          <template #icon><icon-undo /></template>{{ t("撤销上次删除") }}
        </a-button>
      </div>

      <a-alert type="warning" class="session-content-safety-note">
        {{ t("支持删除单条消息或完整对话轮次；会话仍在生成时将禁止删除。所有删除都会先自动备份。") }}
      </a-alert>
      <a-alert v-if="pageSize < 20" type="info" class="session-content-safety-note">
        {{ t("大文件按需加载对话，图片点击后加载。") }}
      </a-alert>

      <a-spin :loading="loading" dot class="session-content-spin">
        <main class="session-content-list">
          <article v-for="{ turn, sequence } in visibleTurns" :key="turn.id" class="session-turn-card">
            <header class="session-turn-header">
              <div>
                <strong>{{ t("对话轮次") }} {{ sequence }}</strong>
                <span>{{ formatTime(turn.timestamp) }}</span>
                <small v-if="turn.technicalItemCount">{{ turn.technicalItemCount }} {{ t("条技术记录已折叠") }}</small>
              </div>
              <a-tooltip :content="turn.canDelete ? t('删除这轮对话') : t('当前对话尚未结束，不能删除')">
                <a-button
                  size="small"
                  status="danger"
                  :loading="deletingTurnIds.has(turn.id)"
                  :disabled="!turn.canDelete || deletingTurnIds.size > 0 || deletingMessageIds.size > 0 || restoring || exporting"
                  @click="confirmDelete(turn)"
                >
                  <template #icon><icon-delete /></template>{{ t("删除本轮") }}
                </a-button>
              </a-tooltip>
            </header>

            <section class="session-turn-messages">
              <article
                v-for="entry in messageEntries(turn)"
                :key="entry.id"
                class="session-message"
                :class="[`is-${entry.message.role}`, { 'is-skill-call': entry.skill }]"
              >
                <div class="session-message-meta">
                  <div>
                    <strong>{{ t(entry.message.role === "user" ? "用户" : "助手") }}</strong>
                    <span v-if="entry.message.phase">{{ entry.message.phase }}</span>
                    <span>{{ formatTime(entry.message.timestamp) }}</span>
                  </div>
                  <div class="session-message-actions">
                    <a-tooltip :content="t('复制消息')">
                      <a-button size="mini" type="text" :aria-label="t('复制消息')" @click="copyMessage(entry)">
                        <template #icon><icon-copy /></template>
                      </a-button>
                    </a-tooltip>
                    <a-tooltip :content="turn.canDelete ? t('删除这条消息') : t('当前对话尚未结束，不能删除')">
                      <a-button
                        size="mini"
                        type="text"
                        status="danger"
                        :aria-label="t('删除这条消息')"
                        :loading="deletingMessageIds.has(entry.id)"
                        :disabled="!turn.canDelete || deletingTurnIds.size > 0 || deletingMessageIds.size > 0 || restoring || exporting"
                        @click="confirmDeleteMessages(turn, entry)"
                      >
                        <template #icon><icon-delete /></template>
                      </a-button>
                    </a-tooltip>
                  </div>
                </div>
                <button
                  v-if="entry.skill"
                  type="button"
                  class="session-skill-call"
                  @click="openSkillDetail(entry.skill)"
                >
                  <span class="session-skill-call-icon"><icon-image v-if="entry.skill.name.toLowerCase() === 'imagegen'" /><icon-code v-else /></span>
                  <strong>{{ entry.skill.label }}</strong>
                  <span>{{ entry.skill.request || t("查看技能说明") }}</span>
                  <icon-right />
                </button>
                <div
                  v-else-if="entry.message.text && renderMarkdownEnabled && entry.message.text.length <= SESSION_MESSAGE_PREVIEW_CHARS"
                  class="session-message-markdown"
                  v-html="renderMessageMarkdown(entry.message)"
                  @click="handleMarkdownClick"
                ></div>
                <pre v-else-if="entry.message.text" class="session-message-text">{{ previewText(entry.message) }}</pre>
                <div v-if="!entry.skill && entry.message.text.length > SESSION_MESSAGE_PREVIEW_CHARS">
                  <small>{{ t("长消息以纯文本分段显示，导出包含完整内容。") }}</small>
                  <a-button v-if="previewText(entry.message).length < entry.message.text.length" size="small" type="text" @click="showMoreMessage(entry.message)">
                    {{ t("继续展开消息") }}
                  </a-button>
                </div>
                <div v-if="entry.message.attachments.length" class="session-attachment-grid">
                  <article
                    v-for="attachment in entry.message.attachments"
                    :key="attachment.id"
                    class="session-attachment-card"
                    :class="`is-${attachment.kind}`"
                  >
                    <a-image
                      v-if="attachment.kind === 'image' && assetUrls[attachment.id]"
                      :src="assetUrls[attachment.id]"
                      :title="attachment.name"
                      fit="contain"
                    />
                    <button
                      v-else-if="attachment.kind === 'image' && attachment.inline"
                      type="button"
                      class="session-image-placeholder"
                      :disabled="assetLoadingIds.has(attachment.id)"
                      @click="loadAsset(attachment)"
                    >
                      <icon-image />
                      <span>{{ assetLoadingIds.has(attachment.id) ? t("正在加载图片") : t("加载图片预览") }}</span>
                    </button>
                    <div v-else class="session-file-icon"><icon-file-image v-if="attachment.kind === 'image'" /><icon-file v-else /></div>
                    <div class="session-attachment-info">
                      <strong :title="attachment.name">{{ attachment.name }}</strong>
                      <span>{{ attachment.mimeType || t("文件") }} · {{ formatFileSize(attachment.sizeBytes) }}</span>
                      <small v-if="attachment.sourcePath" :title="attachment.sourcePath">{{ attachment.sourcePath }}</small>
                    </div>
                    <a-button
                      v-if="attachment.sourcePath"
                      size="mini"
                      type="text"
                      :disabled="!attachment.available"
                      @click="openAttachment(attachment)"
                    >
                      <template #icon><icon-folder /></template>{{ attachment.available ? t("在文件夹中显示") : t("源文件不可用") }}
                    </a-button>
                  </article>
                </div>
              </article>
            </section>
          </article>

          <div v-if="!loading && !visibleTurns.length" class="session-content-empty">
            <icon-message />
            <strong>{{ searchQuery ? t("没有匹配的已加载内容") : t("此会话暂无可显示的消息") }}</strong>
          </div>

          <a-button
            v-if="nextCursor !== null && !searchQuery"
            long
            :loading="loadingMore"
            class="session-content-load-more"
            @click="loadMore"
          >
            {{ sortDirection === "desc" ? t("加载更早对话") : t("加载更多对话") }}
          </a-button>
        </main>
      </a-spin>
      <div v-if="exporting" class="session-pdf-loading">
        <a-spin dot />
        <strong>{{ exportProgress }}</strong>
        <span>{{ t("会话较大或图片较多时可能需要较长时间，请勿关闭窗口") }}</span>
      </div>
    </div>
  </a-modal>

  <ExportDownloadModal
    :result="exportResult?.file ?? null"
    :opening="openingExportFolder"
    @close="exportResult = null"
    @open-folder="openExportFolder"
  >
    <template v-if="exportResult?.format === 'md'">
      <p>{{ t("Markdown 与 assets 附件目录请一起移动或分享。") }}</p>
      <a-alert v-if="exportResult.file.missingAttachmentCount" type="warning">
        {{ t("部分附件无法读取，已在文档中注明") }}（{{ exportResult.file.missingAttachmentCount }}）
      </a-alert>
    </template>
  </ExportDownloadModal>

  <a-modal
    :visible="Boolean(skillDetail)"
    :footer="false"
    width="min(920px, calc(100vw - 32px))"
    modal-class="session-skill-detail-modal"
    unmount-on-close
    @update:visible="updateSkillDetailVisible"
  >
    <template #title>{{ skillDetail?.label || t("技能说明") }}</template>
    <div v-if="skillDetail" class="session-skill-detail">
      <header>
        <span class="session-skill-call-icon"><icon-image v-if="skillDetail.name.toLowerCase() === 'imagegen'" /><icon-code v-else /></span>
        <div>
          <strong>{{ skillDetail.label }}</strong>
          <span>{{ skillDetail.request || t("技能说明") }}</span>
        </div>
      </header>
      <div
        v-if="renderMarkdownEnabled && skillDetail.payload.text.length <= SESSION_MESSAGE_PREVIEW_CHARS"
        class="session-message-markdown"
        v-html="renderMessageMarkdown(skillDetail.payload)"
        @click="handleMarkdownClick"
      ></div>
      <pre v-else class="session-message-text">{{ previewText(skillDetail.payload) }}</pre>
      <div v-if="skillDetail.payload.text.length > SESSION_MESSAGE_PREVIEW_CHARS">
        <small>{{ t("长消息以纯文本分段显示，导出包含完整内容。") }}</small>
        <a-button v-if="previewText(skillDetail.payload).length < skillDetail.payload.text.length" size="small" type="text" @click="showMoreMessage(skillDetail.payload)">
          {{ t("继续展开消息") }}
        </a-button>
      </div>
    </div>
  </a-modal>
</template>
