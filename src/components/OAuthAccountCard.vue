<script setup lang="ts">
import { t } from "../i18n";
import type { OAuthAccountOption } from "../types/ui";
import AccountBadges from "./AccountBadges.vue";

defineProps<{
  option: OAuthAccountOption;
  selected: boolean;
  disabled?: boolean;
}>();
</script>

<template>
  <button type="button" class="oauth-bind-card" :class="{ selected }" :aria-pressed="selected" :disabled="disabled">
    <span class="oauth-bind-check"><icon-check v-if="selected" /></span>
    <div class="oauth-bind-option">
      <div class="oauth-bind-option-head">
        <div class="oauth-bind-option-title">
          <strong :title="option.label">{{ option.label }}</strong>
          <span :title="option.email">OAuth · {{ option.email }}<slot /></span>
        </div>
        <AccountBadges :account="option" />
      </div>
      <div v-if="option.quotas.length" class="oauth-bind-quota">
        <div v-for="(quota, index) in option.quotas" :key="index">
          <span>
            <icon-calendar v-if="quota.long" />
            <icon-clock-circle v-else />
            {{ quota.long ? t("长周期") : t("短周期") }}
          </span>
          <strong :style="{ color: quota.color }">{{ quota.percentage }}%</strong>
          <small>{{ quota.window }}</small>
          <em :title="quota.reset">{{ quota.reset }}</em>
        </div>
      </div>
      <div v-if="option.warning" class="oauth-bind-quota-error">{{ option.warning }}</div>
    </div>
  </button>
</template>

<style scoped>
.oauth-bind-option-head { display: flex; flex-wrap: wrap; gap: 8px; }
.oauth-bind-option-title { flex: 1 1 190px; }
.oauth-bind-card:disabled { cursor: not-allowed; opacity: .68; }
.oauth-bind-card:focus-visible { outline: 2px solid rgb(var(--primary-6)); outline-offset: -2px; }
@media (max-width: 620px) {
  .oauth-bind-card { padding: 10px; grid-template-columns: 22px minmax(0, 1fr); gap: 8px; }
  .oauth-bind-quota > div { grid-template-columns: auto auto 1fr; }
  .oauth-bind-quota em { grid-column: 1 / -1; text-align: left; }
}
</style>
