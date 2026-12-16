<script setup lang="ts">
import { IconPushpin } from "@arco-design/web-vue/es/icon";
import PlanBadge from "./PlanBadge.vue";

defineProps<{
  account: { plan: string; badgeClass: string; tags?: string[]; current?: boolean; pinned?: boolean };
}>();
</script>

<template>
  <span class="account-badges">
    <span v-if="account.pinned" class="pin" title="首页已置顶" aria-label="首页已置顶"><IconPushpin /></span>
    <span v-if="account.current" class="current-account-pill" title="首页当前账号">当前</span>
    <span v-if="account.tags?.length" class="account-tag-list" :title="account.tags.join('、')">
      <span v-for="tag in account.tags.slice(0, 2)" :key="tag" class="account-tag-pill">{{ tag }}</span>
      <span v-if="account.tags.length > 2" class="account-tag-pill more">+{{ account.tags.length - 2 }}</span>
    </span>
    <PlanBadge v-if="account.plan" :label="account.plan" :badge-class="account.badgeClass" />
  </span>
</template>

<style scoped>
.account-badges { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; min-width: 0; max-width: 100%; }
.pin { display: inline-flex; color: #b45309; background: #fffbeb; padding: 4px; border-radius: 7px; }
.account-tag-pill { display: block; min-width: 0; max-width: 90px; overflow: hidden; text-overflow: ellipsis; line-height: 20px; }
.account-badges :deep(.plan-badge) { max-width: 100%; }
.account-badges :deep(.plan-badge-label) { overflow: hidden; text-overflow: ellipsis; }
</style>
