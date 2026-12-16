<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { IconDownload, IconFile } from "@arco-design/web-vue/es/icon";
import { readFile } from "./api";
import type { Attachment } from "../../opencodex-engine/acp/types";

const props = defineProps<{ file: Attachment }>();
const src = ref("");
const failed = ref(false);
const loading = ref(false);
const isImage = props.file.mime.startsWith("image/");
let alive = true;
async function load() {
  if (!alive || loading.value || src.value) return;
  loading.value = true;
  failed.value = false;
  try {
    const blob = await readFile(props.file.id);
    if (alive) src.value = URL.createObjectURL(blob);
  } catch {
    failed.value = true;
  } finally {
    loading.value = false;
  }
}
onMounted(() => { if (isImage) void load(); });
onUnmounted(() => {
  alive = false;
  if (src.value) URL.revokeObjectURL(src.value);
});
async function download() {
  if (!src.value) await load();
  if (!alive || !src.value) return;
  const a = document.createElement("a");
  a.href = src.value;
  a.download = props.file.name;
  a.click();
}
</script>

<template>
  <button class="attachment" :class="{ picture: isImage }" :disabled="loading" :title="'下载 ' + file.name" @click="download">
    <img v-if="isImage && src" :src="src" :alt="file.name" />
    <span><IconFile v-if="!isImage" />{{ failed ? "重新加载" : file.name }} <IconDownload /></span>
  </button>
</template>
