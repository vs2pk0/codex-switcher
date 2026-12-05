<script setup lang="ts">
import { currentLocale, t } from "../i18n";
import type { TokenDisplayUnit } from "../usageDisplay";

defineProps<{ wanYi?: boolean }>();
const unit = defineModel<TokenDisplayUnit>({ required: true });
</script>

<template>
  <a-select v-model="unit" size="mini" class="usage-token-unit" :aria-label="t('Token 显示单位')">
    <a-option value="compact">K / M / B</a-option>
    <a-option :value="wanYi ? 'wanYi' : 'localized'">
      {{ wanYi ? (currentLocale() === 'zh-TW' ? '萬 / 億' : '万 / 亿') : t("万 / 亿") }}
    </a-option>
    <a-option value="full">{{ t("完整数字") }}</a-option>
  </a-select>
</template>
