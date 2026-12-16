<script setup lang="ts">
import { nextTick, ref } from "vue";

type Question = { title: string; message?: string; action: string; initial?: string; danger?: boolean };
const dialog = ref<HTMLDialogElement>();
const question = ref<Question>();
const field = ref<HTMLInputElement>();
const value = ref("");
let resolve: ((answer: string | null) => void) | undefined;

async function ask(options: Question) {
  if (resolve) return null;
  question.value = options;
  value.value = options.initial ?? "";
  await nextTick();
  dialog.value!.showModal();
  field.value?.select();
  return new Promise<string | null>(done => { resolve = done; });
}
function finish(answer: string | null) {
  dialog.value?.close();
  resolve?.(answer);
  resolve = undefined;
}
function accept() {
  if (question.value?.initial === undefined) finish("ok");
  else if (value.value.trim()) finish(value.value.trim());
}
defineExpose({ ask });
</script>

<template>
  <dialog ref="dialog" aria-labelledby="question-title" @cancel.prevent="finish(null)">
    <template v-if="question">
      <b id="question-title">{{ question.title }}</b>
      <p v-if="question.message">{{ question.message }}</p>
      <input v-if="question.initial !== undefined" ref="field" v-model="value" maxlength="80"
        :aria-label="question.title" @keydown.enter.prevent="!$event.isComposing && accept()" />
      <footer>
        <button @click="finish(null)">取消</button>
        <button class="primary" :class="{ destructive: question.danger }" @click="accept"
          :disabled="question.initial !== undefined && !value.trim()">{{ question.action }}</button>
      </footer>
    </template>
  </dialog>
</template>

<style scoped>
dialog { width: min(400px, 92%); padding: 22px; }
b { font-size: 16px; }
p { color: var(--dim); margin-top: 9px; line-height: 1.7; }
input { margin-top: 14px; width: 100%; border: 1px solid var(--line); padding: 8px 10px; border-radius: 9px; }
input:focus { border-color: var(--blue); }
footer { display: flex; justify-content: flex-end; gap: 8px; margin-top: 20px; }
.primary { font-size: 14px; padding: 7px 15px; }
.primary.destructive, .primary.destructive:hover:not(:disabled) { color: white; background: #c63434; }
</style>
