<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "@arco-design/web-vue";

import { matchingAccounts, sessionAccounts, type AcpChoice } from "../acpSelection";
import type { AcpInstanceStatus } from "../types/ui";
import OAuthAccountCard from "./OAuthAccountCard.vue";

const props = defineProps<{ accounts: AcpChoice[] }>();
const emit = defineEmits<{ instance: [status: AcpInstanceStatus | null] }>();
const storageKey = "acp.accountIds.v1";
function savedIds(): string[] {
  try {
    const ids = JSON.parse(localStorage.getItem(storageKey) ?? "[]");
    return Array.isArray(ids) ? [...new Set(ids.filter(id => typeof id === "string"))] : [];
  } catch { return []; }
}

const ids = ref(savedIds());
const pool = computed(() => sessionAccounts(props.accounts, ids.value));
const poolKey = computed(() => JSON.stringify(pool.value));
const canStart = computed(() => pool.value.some(a => a.available));
const picker = ref(false);
const search = ref("");
const selection = ref(new Set<string>());
const filtered = computed(() => matchingAccounts(props.accounts, search.value));
const selected = computed(() => props.accounts.filter(a => selection.value.has(a.id)));
const frame = ref<HTMLIFrameElement>();
const launching = ref(false);

function chooseAccounts(start = false) {
  selection.value = new Set(pool.value.map(a => a.id));
  search.value = "";
  launching.value = start;
  picker.value = true;
}
function toggle(id: string) {
  if (selection.value.has(id)) selection.value.delete(id);
  else selection.value.add(id);
}
function selectFiltered(include: boolean) {
  for (const account of filtered.value) {
    if (!include) selection.value.delete(account.id);
    else if (account.available) selection.value.add(account.id);
  }
}
async function saveChoice() {
  ids.value = selected.value.map(a => a.id);
  try { localStorage.setItem(storageKey, JSON.stringify(ids.value)); }
  catch { error.value = "未能记住选择，重新打开主程序后请重新勾选账号"; }
  picker.value = false;
  if (launching.value && canStart.value) await service("start");
}
function onPickerRequest(event: MessageEvent) {
  if (address.value && event.source === frame.value?.contentWindow &&
      event.origin === new URL(address.value).origin && event.data === "acp.chooseAccounts") chooseAccounts();
}
const address = ref("");
const port = ref(0);
const loading = ref("");
const error = ref("");
const origin = computed(() => address.value ? new URL(address.value).host : "");
const instance = ref<AcpInstanceStatus | null>(null);
const statusText = computed(() => {
  switch (instance.value?.state) {
    case "checking": return "正在检查多开实例";
    case "ready": return "多开实例已就绪";
    case "failed": return "多开实例连接失败";
    default: return "多开实例待启动";
  }
});
let timer: number | undefined;
let request = 0;

async function service(action: "start" | "stop" | "status" | "open" | "sync") {
  const current = ++request;
  window.clearTimeout(timer);
  const passive = action === "status" || action === "sync";
  const syncAccounts = action === "start" || action === "sync";
  const sentKey = syncAccounts ? poolKey.value : null;
  if (!passive) {
    error.value = "";
    loading.value = action;
  }
  try {
    const status = await invoke<{ address: string; instance: AcpInstanceStatus } | null>("acp_service", {
      action, port: port.value, accounts: syncAccounts ? pool.value : null,
    });
    if (current !== request) return;
    if (!status && address.value && action === "status") error.value = "本机会话服务已退出，可重新开启。";
    address.value = status?.address ?? "";
    instance.value = status?.instance ?? null;
    emit("instance", instance.value);
    // The first account refresh can finish while the desktop is starting the service.
    if (status && sentKey !== null && sentKey !== poolKey.value) void service("sync");
  } catch (e) {
    if (current === request) error.value = String(e);
  } finally {
    if (!passive) loading.value = "";
    if (current === request && address.value) {
      timer = window.setTimeout(() => void service("status"), instance.value?.state === "checking" ? 450 : 3000);
    }
  }
}

function stop() {
  Modal.confirm({
    title: "关闭 ACP 会话服务？",
    content: "正在进行的回复会停止，网页也会断开。会话和日志仍保存在本机。",
    okText: "关闭服务", cancelText: "取消", onOk: () => service("stop"),
  });
}

watch(poolKey, () => {
  if (address.value && loading.value !== "stop") void service("sync");
});
onMounted(() => {
  window.addEventListener("message", onPickerRequest);
  void service("sync");
});
onUnmounted(() => {
  request++;
  window.removeEventListener("message", onPickerRequest);
  window.clearTimeout(timer);
});
</script>

<template>
  <section class="acp-shell">
    <header>
      <h2><icon-message /> ACP 会话</h2>
      <span v-if="origin" class="online" :class="instance?.state"><i />{{ statusText }} · {{ origin }}</span>
      <span v-else class="offline">未开启</span>
      <a-button :disabled="!!loading" @click="chooseAccounts()">
        <template #icon><icon-user-group /></template>会话账号 · {{ pool.length }}
      </a-button>
      <template v-if="address">
        <a-button :disabled="!!loading" @click="service('open')">
          <template #icon><icon-launch /></template>在浏览器打开
        </a-button>
        <a-button :loading="loading === 'stop'" :disabled="!!loading" @click="stop">关闭服务</a-button>
      </template>
    </header>
    <a-alert v-if="error" type="error" closable @close="error = ''">{{ error }}</a-alert>
    <iframe v-if="address" ref="frame" title="Codex ACP 会话" :src="address" allow="clipboard-write" referrerpolicy="no-referrer" />
    <div v-else class="welcome">
      <div class="intro">
        <div class="mark"><icon-command /></div>
        <h1>与 Codex 对话</h1>
        <p>开启后，在这里或本机浏览器中发送文件、分析图片，也可以用 ImageGen 绘图。</p>
        <ul>
          <li><icon-user-group /><div><b>会话账号</b><p>{{ pool.length ? '已选 ' + pool.length + ' 个账号，开启时自动检查并启动独立多开实例。' : '从现有账号列表中勾选，无需再次登录。' }}</p></div>
            <a-button size="small" @click="chooseAccounts()">{{ pool.length ? '管理账号' : '选择账号' }}</a-button></li>
          <li><icon-swap /><div><b>按消息选择账号</b><p>支持固定账号、顺序轮询、额度优先和到期优先。可在输入框旁选择模型。</p></div></li>
          <li><icon-lock /><div><b>仅限本机访问</b><p>会话和日志保存在本机，可随时删除。仅将消息和附件发给所选账号使用的 Codex 服务。</p></div></li>
        </ul>
        <div class="launch">
          <label>本机端口 <a-input-number v-model="port" :precision="0" :min="0" :max="65535" hide-button /></label>
          <span>0 为自动分配</span>
          <a-button type="primary" :loading="loading === 'start'" :disabled="!!loading" @click="canStart ? service('start') : chooseAccounts(true)">
            <template #icon><icon-play-arrow /></template>开启 ACP 会话
          </a-button>
        </div>
      </div>
    </div>
    <a-modal v-model:visible="picker" width="min(840px, 94vw)" :footer="false" title="选择 ACP 会话账号" :unmount-on-close="true">
      <div class="account-picker">
        <p>仅使用勾选的可见 OAuth 账号，顺序与首页一致。切换账号时会带上最近的对话文字，历史附件需重新添加。</p>
        <a-input v-model="search" placeholder="搜索邮箱、昵称、标签或套餐" allow-clear>
          <template #prefix><icon-search /></template>
        </a-input>
        <div class="picker-meta">
          <span>已选 {{ selected.length }} / {{ accounts.length }}<template v-if="search.trim()"> · 匹配 {{ filtered.length }}</template></span>
          <a-button type="text" size="small" :disabled="!filtered.some(a => a.available)" @click="selectFiltered(true)">全选{{ search.trim() ? '匹配项' : '' }}</a-button>
          <a-button type="text" size="small" :disabled="!filtered.some(a => selection.has(a.id))" @click="selectFiltered(false)">清空{{ search.trim() ? '匹配项' : '' }}</a-button>
        </div>
        <div class="oauth-bind-list account-list">
          <OAuthAccountCard v-for="a in filtered" :key="a.id" :option="a"
            :selected="selection.has(a.id)" :disabled="!a.available && !selection.has(a.id)" @click="toggle(a.id)">
            <template v-if="a.until"> · {{ new Date(a.until).toLocaleDateString('zh-CN') }} 到期</template>
          </OAuthAccountCard>
          <a-empty v-if="!filtered.length" :description="accounts.length ? '没有匹配的账号' : '请先在账号列表添加可用的 Codex 账号'" />
        </div>
        <div class="picker-actions">
          <a-button @click="picker = false">取消</a-button>
          <a-button type="primary" :disabled="launching && !selected.some(a => a.available)" @click="saveChoice">
            <template #icon><icon-save /></template>{{ launching ? '保存并开启' : '保存选择' }}
          </a-button>
        </div>
      </div>
    </a-modal>
  </section>
</template>

<style scoped>
.acp-shell { display: flex; flex-direction: column; min-height: 570px; height: calc(100vh - 62px); overflow: hidden; border: 1px solid var(--color-border-2); background: var(--color-bg-2); border-radius: 14px; box-shadow: 0 14px 40px #1c33500a; }
:global(.sidebar-disabled .acp-shell) { height: calc(100vh - 130px); }
header, h2, .launch, label, li, .online { display: flex; align-items: center; gap: 10px; }
header { padding: 12px 18px; min-height: 56px; border-bottom: 1px solid var(--color-border-2); }
h2 { font-size: 16px; margin: 0; }
h2 .arco-icon { color: rgb(var(--primary-6)); font-size: 19px; }
.online, .offline, .launch span { font-size: 12px; color: var(--color-text-3); margin-right: auto; }
.online { font-variant-numeric: tabular-nums; gap: 6px; }
.online i { width: 7px; height: 7px; border-radius: 100%; background: var(--color-text-3); }
.online.ready i { background: #17ad76; }
.online.checking i { background: #f59e0b; }
.online.failed i { background: #ef4444; }
iframe { width: 100%; flex: 1; border: none; }
.welcome { flex: 1; display: grid; place-items: center; overflow: auto; background: radial-gradient(ellipse at 50% 0, rgba(var(--primary-5), .065), transparent 62%); }
.intro { width: min(520px, 92%); text-align: center; padding: 30px 0; }
.mark { display: grid; place-items: center; font-size: 29px; width: 58px; height: 58px; margin: auto; border-radius: 18px; background: linear-gradient(145deg,#397aff,#4543cc); color: white; box-shadow: 0 7px 20px #4c60ec2d; }
h1 { font-size: 26px; margin: 16px 0 8px; }
p { font-size: 13px; color: var(--color-text-2); margin: 3px 0 0; line-height: 1.65; }
ul { padding: 6px 18px; margin: 24px 0; list-style: none; border: 1px solid var(--color-border-2); border-radius: 14px; background: var(--color-bg-2); }
li { text-align: left; gap: 15px; padding: 13px 0; }
li + li { border-top: 1px solid var(--color-border-1); }
li .arco-icon { color: rgb(var(--primary-6)); font-size: 19px; flex-shrink: 0; }
.launch :deep(.arco-input-wrapper) { width: 85px; border-radius: 7px; }
.launch :deep(.arco-btn) { border-radius: 8px; height: 38px; }
li .arco-btn { margin-left: auto; flex: none; }
.account-picker { display: grid; grid-template-columns: minmax(0, 1fr); gap: 12px; }
.picker-meta, .picker-actions { display: flex; align-items: center; justify-content: flex-end; gap: 8px; }
.picker-meta span { margin-right: auto; color: var(--color-text-2); font-size: 13px; }
.account-list { grid-template-columns: minmax(0, 1fr); max-height: min(54vh, max(150px, 100vh - 358px), 620px); }
.picker-actions { padding-top: 6px; }
@media (max-width: 840px) {
  header { flex-wrap: wrap; }
  .online { flex-basis: 60%; }
}
</style>
