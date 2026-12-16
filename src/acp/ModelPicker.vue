<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { IconCheck, IconDown, IconLoading, IconRefresh } from "@arco-design/web-vue/es/icon";
import type { ModelList } from "../../opencodex-engine/acp/types";

const props = defineProps<{
  value: string;
  catalog: ModelList | null;
  account: string;
  busy: boolean;
  notice?: string;
}>();
const emit = defineEmits<{ load: []; accounts: []; select: [id: string] }>();
const visible = ref(false);
const root = ref<HTMLElement>();
const trigger = ref<HTMLButtonElement>();
const selected = computed(() => props.catalog?.models.find(m => m.id === props.value));
const title = computed(() => selected.value?.name || props.value || "默认模型");
const defaultName = computed(() => props.catalog?.models.find(m => m.id === props.catalog?.current)?.name);

function toggle() {
  if (!props.account) return emit("accounts");
  visible.value = !visible.value;
  if (visible.value && !props.catalog) emit("load");
}
function close() {
  visible.value = false;
  trigger.value?.focus();
}
function choose(id: string) {
  visible.value = false;
  emit("select", id);
}
function outside(event: Event) {
  if (!root.value?.contains(event.target as Node)) visible.value = false;
}
onMounted(() => {
  document.addEventListener("pointerdown", outside);
  document.addEventListener("focusin", outside);
});
onUnmounted(() => {
  document.removeEventListener("pointerdown", outside);
  document.removeEventListener("focusin", outside);
});
</script>

<template>
  <div class="model" ref="root" @keydown.esc.stop="close">
    <button type="button" ref="trigger" aria-label="选择模型" :title="title" :aria-expanded="visible"
      :disabled="busy && !visible" @click="toggle"><span>{{ title }}</span><IconDown /></button>
    <div v-if="visible" class="model-menu" role="group" aria-label="可用模型">
      <div class="for-account">
        <span :title="account">{{ account || '请先选择账号' }}</span>
        <button type="button" title="刷新模型" :disabled="busy || !account" @click="emit('load')"><IconRefresh /></button>
      </div>
      <div class="choices">
        <button type="button" :aria-pressed="!value" @click="choose('')">
          <span>默认模型<small v-if="defaultName"> · {{ defaultName }}</small></span>
          <IconCheck v-if="!value" />
        </button>
        <small v-if="busy"><IconLoading class="spin" /> 正在读取可用模型…</small>
        <template v-else-if="catalog">
          <small v-if="value && !selected" class="problem">此账号不支持已选模型，请重新选择</small>
          <button v-for="m in catalog.models" type="button" :key="m.id" :title="m.id"
            :aria-pressed="value === m.id" @click="choose(m.id)">
            <span>{{ m.name }}</span><IconCheck v-if="value === m.id" />
          </button>
        </template>
        <small v-else class="problem">{{ notice || '暂无可用模型' }}</small>
        <button v-if="!busy && !catalog" type="button" @click="emit('load')">
          重新检查实例并加载模型<IconRefresh />
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.model { position: relative; margin-left: auto; min-width: 0; }
.model button span, .for-account span { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.model > button { max-width: min(100%, 230px); gap: 5px; }
.model > button .arco-icon { font-size: 11px; }
.model-menu { position: absolute; right: 0; bottom: calc(100% + 6px); width: min(274px, 100vw - 82px); z-index: 2;
  background: var(--canvas); border: 1px solid var(--line); border-radius: 15px; padding: 6px; box-shadow: 0 5px 28px #0002; }
.for-account { display: flex; align-items: center; justify-content: space-between; padding-left: 10px; font-size: 12px; color: var(--dim); }
.choices { max-height: min(27vh, 265px); overflow-y: auto; }
.choices button { width: 100%; justify-content: space-between; color: var(--ink); border-radius: 9px; }
.choices button[aria-pressed="true"] { background: var(--soft); }
.choices > small { display: block; padding: 10px; }
</style>
