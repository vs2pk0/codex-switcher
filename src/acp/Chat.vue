<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef } from "vue";
import {
  IconArrowUp, IconAttachment, IconCheck, IconClockCircle, IconClose, IconCode,
  IconCommand, IconCopy, IconDelete, IconDown, IconEdit, IconFile, IconHistory,
  IconImage, IconLoading, IconMenu, IconMessage, IconPlus, IconRefresh, IconSearch,
  IconSwap, IconUser, IconUserGroup,
} from "@arco-design/web-vue/es/icon";
import * as api from "./api";
import { matchingAccounts } from "../acpSelection";
import AccountBadges from "../components/AccountBadges.vue";
import ActionDialog from "./ActionDialog.vue";
import ChatFile from "./ChatFile.vue";
import Markdown from "./Markdown.vue";
import ModelPicker from "./ModelPicker.vue";
import { imageGenNotice, type Snapshot, type Strategy } from "../../opencodex-engine/acp/types";

const state = shallowRef<Snapshot>();
const strategies = { manual: "固定账号", roundRobin: "顺序轮询", quota: "额度优先", expiry: "到期优先" };
const strategyHelp = {
  manual: "每次都使用指定账号。额度未知时，可手动选择并发送。",
  roundRobin: "按首页的账号顺序，每发一条消息换到下一个可用账号。",
  quota: "优先使用剩余额度最多的账号，按各时间窗口中最低的剩余比例计算。",
  expiry: "优先使用订阅最早到期的账号，跳过没有到期日的账号。",
};
const embedded = window.parent !== window;
const accountQuery = ref("");
const current = ref("");
const loadedThread = ref("");
const draftModel = ref<string>();
const model = computed(() => draftModel.value ?? (current.value && loadedThread.value === current.value ? state.value?.model ?? "" : ""));
const query = ref("");
const sidebar = ref(innerWidth > 720);
const panel = ref<"profiles" | "logs">("profiles");
const modal = ref<HTMLDialogElement>();
const question = ref<InstanceType<typeof ActionDialog>>();
const input = ref<HTMLTextAreaElement>();
const picker = ref<HTMLInputElement>();
const feed = ref<HTMLElement>();
const draft = ref("");
const draw = ref(false);
const dragging = ref(false);
const files = ref<File[]>([]);
const drafts = new Map<string, { text: string; draw: boolean; files: File[]; model?: string }>();
const submitting = ref(false);
const connection = ref("");
const accessExpired = ref(false);
const error = ref("");
const copied = ref("");
const selected = computed(() => state.value?.profiles.find(p => p.id === state.value?.selected));
const next = computed(() => state.value?.profiles.find(p => p.id === state.value?.next));
const drawBlocked = computed(() => draw.value && next.value?.imageGenBlocked);
const manualChoice = computed(() => next.value?.id ?? state.value?.profiles.find(p => p.available)?.id);
const profiles = computed(() => matchingAccounts(state.value?.profiles ?? [], accountQuery.value));
const strategy = computed(() => state.value?.strategy ?? "manual");
const ready = computed(() => !!next.value);
const accountText = computed(() => !state.value?.profiles.length ? "选择会话账号" : strategy.value === "manual"
  ? selected.value?.label ?? "选择账号" : strategies[strategy.value] + " · " + (next.value?.label ?? "暂无可用账号"));
const matching = computed(() => state.value?.threads.filter(t => t.title.toLowerCase().includes(query.value.trim().toLowerCase())));
const thread = computed(() => state.value?.threads.find(t => t.id === current.value));
const busy = computed(() => state.value?.busy);
const locked = computed(() => accessExpired.value || submitting.value || !!busy.value || current.value !== loadedThread.value);
const format = (ts: number) => new Date(ts).toLocaleString("zh-CN", {
  month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false,
});
const message = (e: unknown) => e instanceof Error ? e.message : "请求失败";

let seq = 0, timer: number | undefined, dead = false;
function scrollEnd() {
  const el = feed.value;
  if (el) el.scrollTop = el.scrollHeight;
}
async function sync(force = false) {
  if (dead || accessExpired.value) return;
  const n = ++seq;
  clearTimeout(timer);
  try {
    const data = await api.load(current.value, force || current.value !== loadedThread.value ? -1 : state.value?.revision ?? -1);
    if (n !== seq || dead) return;
    connection.value = "";
    if (data) {
      const el = feed.value;
      const scroll = force || !el || el.scrollHeight - el.offsetHeight - el.scrollTop < 90;
      const ids = new Set(data.threads.map(t => t.id));
      for (const id of drafts.keys()) if (id && !ids.has(id)) drafts.delete(id);
      if (current.value && !ids.has(current.value)) restoreDraft("");
      loadedThread.value = current.value;
      state.value = data;
      if (scroll) await nextTick(scrollEnd);
    }
  } catch (e) {
    if (n !== seq || dead) return;
    connection.value = message(e);
    accessExpired.value = e instanceof api.AccessExpiredError;
  } finally {
    if (n === seq && !dead && !accessExpired.value) {
      const wait = connection.value ? 6000 : document.hidden ? 5000 : busy.value ? 280 : 2300;
      timer = window.setTimeout(() => void sync(), wait);
    }
  }
}
function wake() { if (!document.hidden) void sync(); }
onMounted(() => {
  void sync(true);
  document.addEventListener("visibilitychange", wake);
});
onUnmounted(() => {
  dead = true;
  clearTimeout(timer);
  document.removeEventListener("visibilitychange", wake);
});

function open(which: "profiles" | "logs") {
  accountQuery.value = "";
  panel.value = which;
  modal.value?.showModal();
}
function restoreDraft(id: string) {
  const saved = drafts.get(id);
  current.value = id;
  draft.value = saved?.text ?? "";
  files.value = saved?.files ?? [];
  draw.value = saved?.draw ?? false;
  draftModel.value = saved?.model;
  drafts.delete(id);
  void nextTick(resizeInput);
}
function select(id: string) {
  if (submitting.value || accessExpired.value) return;
  if (current.value !== id) {
    if (draft.value || files.value.length || draw.value || draftModel.value !== undefined) {
      drafts.set(current.value, { text: draft.value, files: files.value, draw: draw.value, model: draftModel.value });
    }
    restoreDraft(id);
    if (state.value) state.value = { ...state.value, messages: [] };
  }
  error.value = "";
  if (innerWidth <= 720) sidebar.value = false;
  void sync(true);
  input.value?.focus();
}
async function act(action: string, id = "", value = "") {
  if (submitting.value || accessExpired.value) return;
  error.value = "";
  submitting.value = true;
  try {
    await api.command(action, id, value);
    await sync(true);
  } catch (e) { error.value = message(e); }
  finally { submitting.value = false; }
}
async function configure(mode: Strategy, id = mode === "manual" ? manualChoice.value : state.value?.selected) {
  if (mode === "manual" && !id) return;
  if (mode !== "manual" && strategy.value === "manual" && !await question.value?.ask({
    title: "开启自动选择？", action: "开启",
    message: "发送时只使用勾选的账号。切换账号时会带上最近 24 条对话文字（最多 2.4 万字符），不会自动带上旧附件。",
  })) return;
  void act("configure", id, mode);
}
async function rename(id: string, old: string) {
  const name = await question.value?.ask({ title: "会话名称", action: "保存", initial: old });
  if (name && name !== old) void act("rename", id, name);
}
async function remove(id: string) {
  if (await question.value?.ask({ title: "删除会话？", action: "删除", danger: true,
    message: "将删除本机会话、附件和相关日志，并请求归档已选账号中的 Codex 记录。此操作无法撤销。",
  })) void act("delete", id);
}
function manageAccounts() {
  modal.value?.close();
  window.parent.postMessage("acp.chooseAccounts", "*");
}
async function clearLogs() {
  if (await question.value?.ask({ title: "清空全部操作日志？", action: "清空", danger: true,
    message: "会话和附件将保留。",
  })) void act("clearLogs");
}
function addFiles(list: FileList | null | undefined) {
  if (!list?.length || submitting.value) return;
  dragging.value = false;
  const next = files.value.concat(Array.from(list));
  if (next.length > 6 || next.reduce((sum, f) => sum + f.size, 0) > 12 * 1024 * 1024) {
    error.value = "一次最多添加 6 个附件，总大小不超过 12 MB";
    return;
  }
  files.value = next;
  error.value = "";
}
function paste(event: ClipboardEvent) {
  if (event.clipboardData?.files.length) {
    event.preventDefault();
    addFiles(event.clipboardData.files);
  }
}
function chooseModel(id: string) {
  draftModel.value = id;
  input.value?.focus();
}
function resizeInput() {
  if (!input.value) return;
  input.value.style.height = "auto";
  input.value.style.height = Math.min(200, input.value.scrollHeight) + "px";
}
function keydown(event: KeyboardEvent) {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
    event.preventDefault();
    void submit();
  }
}
async function submit() {
  if (locked.value || drawBlocked.value) return;
  if (!ready.value) return open("profiles");
  if (!draft.value.trim() && !files.value.length) return;
  submitting.value = true;
  error.value = "";
  try {
    current.value = await api.send(current.value, draft.value, draw.value, files.value, model.value, state.value!.next);
    draftModel.value = undefined;
    draft.value = "";
    files.value = [];
    draw.value = false;
    await sync(true);
    resizeInput();
  } catch (e) {
    error.value = message(e);
    await sync(true);
  }
  finally {
    submitting.value = false;
    void nextTick(() => input.value?.focus());
  }
}
async function copy(id: string, text: string) {
  try {
    await navigator.clipboard.writeText(text);
    copied.value = id;
    window.setTimeout(() => { copied.value = ""; }, 1500);
  } catch { error.value = "浏览器未允许复制，请直接选中文字复制"; }
}
</script>

<template>
  <main :class="{ expanded: sidebar }">
    <button v-if="sidebar" class="scrim" aria-label="收起侧栏" @click="sidebar = false"></button>
    <aside v-if="sidebar">
      <div class="brand"><span class="logo"><IconCommand /></span>Codex <span>ACP</span>
        <button class="icon" title="收起侧栏" @click="sidebar = false"><IconMenu /></button>
      </div>
      <button class="compose" @click="select('')"><IconEdit />新建会话</button>
      <label class="search"><IconSearch /><input v-model="query" placeholder="搜索会话" /></label>
      <div class="eyebrow">最近会话</div>
      <nav>
        <div v-for="t in matching" :key="t.id" class="row" :class="{ active: current === t.id }">
          <button class="thread" :title="t.title" @click="select(t.id)">
            <IconLoading v-if="busy?.thread === t.id" class="spin" />
            <span>{{ t.title }}</span>
          </button>
          <div class="row-buttons">
            <button class="icon" title="重命名" :disabled="locked" @click="rename(t.id, t.title)"><IconEdit /></button>
            <button class="icon danger" title="删除会话" :disabled="locked" @click="remove(t.id)"><IconDelete /></button>
          </div>
        </div>
        <p v-if="!matching?.length" class="muted">{{ query ? "没有匹配的会话" : "会话将自动保存在这里。" }}</p>
      </nav>
      <button class="nav-item" @click="open('logs')"><IconHistory />操作日志</button>
      <button class="nav-item" @click="open('profiles')"><IconUserGroup />账号与策略</button>
    </aside>

    <section class="workspace" @dragover.prevent="dragging = true" @drop.prevent="addFiles($event.dataTransfer?.files)">
      <header>
        <button v-if="!sidebar" class="icon" title="展开侧栏" @click="sidebar = true"><IconMenu /></button>
        <button v-if="!sidebar" class="icon" title="新建会话" @click="select('')"><IconEdit /></button>
        <b>{{ thread?.title ?? "新会话" }}</b>
        <button class="account" @click="open('profiles')">
          <IconUser v-if="strategy === 'manual'" /><IconSwap v-else />
          <span>{{ accountText }}</span><IconDown />
        </button>
      </header>
      <div v-if="connection || error || state?.notice" class="warning">
        {{ connection || error || state?.notice }}
        <button v-if="error && !connection" class="icon" @click="error = ''"><IconClose /></button>
      </div>
      <div v-if="busy && (!busy.thread || busy.thread !== current)" class="activity">
        <IconLoading class="spin" /> {{ busy.step }}
        <button v-if="busy.thread" @click="select(busy.thread)">查看会话</button>
        <button @click="act('cancel', busy.id)">停止</button>
      </div>
      <div v-if="current" ref="feed" class="feed">
        <div class="column">
          <article v-for="m in state?.messages" :key="m.id" :class="m.role">
            <div v-if="m.role === 'assistant'" class="author">
              <IconCommand /> Codex <small>{{ m.profile }}</small>
            </div>
            <div v-if="m.files.length" class="files">
              <ChatFile v-for="file in m.files" :key="file.id" :file="file" />
            </div>
            <div v-if="m.role === 'user' && m.text" class="bubble">{{ m.text }}</div>
            <Markdown v-else-if="m.text" :text="m.text" />
            <div v-if="m.note === '生成中'" class="progress"><IconLoading class="spin" />{{ busy?.step }}</div>
            <small v-else-if="m.note" :class="{ problem: m.role === 'assistant' }">{{ m.note }}</small>
            <div class="meta">
              {{ format(m.at) }}
              <button v-if="m.text" class="icon" title="复制内容" @click="copy(m.id, m.text)">
                <IconCheck v-if="copied === m.id" /><IconCopy v-else />
              </button>
            </div>
          </article>
        </div>
      </div>
      <section class="writing" :class="{ start: !current }">
        <div class="column">
          <div v-if="!current" class="greeting">
            <h1>{{ draw ? "想画一张什么样的图？" : "今天想做点什么？" }}</h1>
            <p v-if="!ready"><button @click="open('profiles')">选择可用的会话账号</button> 后开始对话，主账号保持不变。</p>
          </div>
          <form @submit.prevent="submit">
            <div v-if="files.length" class="files pending">
              <button v-for="(f, i) in files" :key="i" type="button" @click="files.splice(i, 1)">
                <IconFile /><span>{{ f.name }}</span><IconClose />
              </button>
            </div>
            <textarea ref="input" v-model="draft" rows="2" maxlength="32000" :disabled="submitting"
              :placeholder="draw ? '描述画面，或添加图片并说明想改的地方' : '给 Codex 发送消息…'"
              @paste="paste" @keydown="keydown" @input="resizeInput"></textarea>
            <div v-if="drawBlocked" class="image-notice" role="status">
              {{ imageGenNotice }}请关闭绘图或<button type="button" @click="open('profiles')">选择其他账号</button>。
            </div>
            <div class="tools">
              <input ref="picker" type="file" multiple hidden @change="addFiles(picker?.files); if (picker) picker.value = ''" />
              <button class="icon" type="button" title="添加文本、代码或图片" @click="picker?.click()"><IconPlus /></button>
              <button class="draw" :class="{ chosen: draw }" :aria-pressed="draw" type="button" @click="draw = !draw">
                <IconImage />ImageGen
              </button>
              <ModelPicker :value="model" :catalog="state?.catalog ?? null" :account="next?.label ?? ''"
                :busy="locked" :notice="state?.notice" @accounts="open('profiles')" @load="act('models')" @select="chooseModel" />
              <button v-if="busy?.thread === current && current" type="button" class="send" title="停止回复" @click="act('cancel', busy.id)">
                <span class="square"></span>
              </button>
              <button v-else class="send" title="发送" type="submit" :disabled="locked || drawBlocked || (!draft.trim() && !files.length)"><IconArrowUp /></button>
            </div>
          </form>
          <div v-if="!current" class="shortcuts">
            <button @click="picker?.click()"><IconAttachment />上传文件</button>
            <button @click="draw = true; input?.focus()"><IconImage />生成图片</button>
            <button @click="draft = draft || '请帮我审查以下代码，找出问题并给出修改建议。'; input?.focus()"><IconCode />审查代码</button>
          </div>
          <p class="hint">{{ !current ? '可拖入文本、代码、CSV，或粘贴 PNG、JPEG、WebP 图片。' : 'Enter 发送 · Shift + Enter 换行' }}</p>
        </div>
      </section>
      <div v-if="dragging" class="dropzone" @dragleave="dragging = false" @drop="dragging = false">松开以添加附件</div>
    </section>

    <dialog ref="modal" :class="{ 'account-sheet': panel === 'profiles' }" @click.self="modal?.close()">
      <div class="sheet">
        <header><b>{{ panel === 'profiles' ? "账号与策略" : "操作日志" }}</b>
          <button class="icon" title="关闭" @click="modal?.close()"><IconClose /></button>
        </header>
        <div v-if="error || state?.notice" class="warning">{{ error || state?.notice }}</div>
        <div v-if="busy" class="activity"><IconLoading class="spin" />{{ busy.step }}
          <button :disabled="submitting" @click="act('cancel', busy.id)">停止</button>
        </div>
        <div v-if="panel === 'profiles'" class="body">
          <div class="tabs">
            <button v-for="(name, mode) in strategies" :key="mode" :class="{ chosen: strategy === mode }"
              :disabled="locked || (mode === 'manual' && !manualChoice)"
              @click="configure(mode)">{{ name }}</button>
          </div>
          <p class="muted">{{ strategyHelp[strategy] }}{{ strategy === 'manual' ? '' : ' 自动跳过授权异常、已到期、额度未知或耗尽的账号。' }}</p>
          <div class="subhead">会话账号 · {{ state?.profiles.length || 0 }}
            <button v-if="embedded" class="primary" :disabled="locked" @click="manageAccounts">管理账号</button>
            <small v-else>在主程序中管理账号</small>
          </div>
          <label v-if="state?.profiles.length" class="search"><IconSearch /><input v-model="accountQuery" placeholder="搜索会话账号、标签或套餐" /></label>
          <div v-if="!profiles.length" class="empty"><IconUserGroup />
            <b>{{ accountQuery ? '没有匹配的账号' : '请在主程序中勾选会话账号' }}</b>
          </div>
          <div class="pool">
            <div v-for="p in profiles" :key="p.id" class="profile">
              <input v-if="strategy !== 'manual'" type="checkbox" :checked="p.enabled" :disabled="locked || !p.available"
                :aria-label="'自动选择 ' + p.label" @change="act('enable', p.id, p.enabled ? 'no' : 'yes')" />
              <div class="profile-details">
                <div class="identity">
                  <strong :title="p.label">{{ p.label }}</strong>
                  <small v-if="p.available">剩余 {{ p.remaining == null ? '未知' : p.remaining + '%' }} · {{ p.until ? format(p.until) + ' 到期' : '未提供到期日' }}</small>
                  <small v-else>请在主程序更新授权</small>
                </div>
                <AccountBadges :account="p" />
              </div>
              <div class="profile-actions">
                <button v-if="strategy === 'manual'" :disabled="locked || !p.available || p.id === selected?.id"
                  @click="configure('manual', p.id)">{{ p.id === selected?.id ? '已指定' : '使用' }}</button>
                <small v-else-if="p.id === next?.id" class="up-next">下一条</small>
                <button class="icon" title="刷新额度" :disabled="locked || !p.available" @click="act('refresh', p.id)"><IconRefresh /></button>
              </div>
            </div>
          </div>
          <p class="muted">切换账号时会带上最近 24 条对话文字，最多 2.4 万字符。旧附件需重新添加。失败的消息不会自动重发。</p>
        </div>
        <div v-else class="body">
          <div class="subhead">最近 200 条操作<button :disabled="locked || !state?.logs.length" @click="clearLogs">清空日志</button></div>
          <div v-if="!state?.logs.length" class="empty"><IconClockCircle />暂无操作记录</div>
          <div v-for="item in state?.logs" :key="item.id" class="log">
            <small>{{ format(item.at) }}</small><span>{{ item.event }}</span>
            <button v-if="item.thread" class="icon" title="打开会话" @click="select(item.thread); modal?.close()"><IconMessage /></button>
            <button class="icon danger" title="删除日志" :disabled="locked" @click="act('deleteLog', String(item.id))"><IconDelete /></button>
          </div>
        </div>
      </div>
    </dialog>
    <ActionDialog ref="question" />
  </main>
</template>
