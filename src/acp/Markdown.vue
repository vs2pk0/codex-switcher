<script setup lang="ts">
import { computed } from "vue";
import { Marked } from "marked";
import DOMPurify from "dompurify";

const props = defineProps<{ text: string }>();
// Only display generated image bytes explicitly returned by the adapter.
// Avoid automatic requests to third-party URLs, even from raw model HTML.
const markdown = new Marked({ renderer: {
  html: () => "",
  image: () => "",
} });
const safe = computed(() => DOMPurify.sanitize(markdown.parse(props.text, { async: false }), {
  ALLOWED_TAGS: ["p", "br", "strong", "em", "del", "code", "pre", "h1", "h2", "h3", "h4", "h5", "h6",
    "blockquote", "ul", "ol", "li", "hr", "table", "thead", "tbody", "tr", "th", "td", "a"],
  ALLOWED_ATTR: ["href"], ALLOWED_URI_REGEXP: /^https?:\/\//i,
}));
function openLink(event: MouseEvent) {
  const link = (event.target as Element).closest("a");
  if (!link) return;
  event.preventDefault();
  if (link.href) window.open(link.href, "_blank", "noopener,noreferrer");
}
</script>
<template><div class="markdown" v-html="safe" @click="openLink" /></template>
