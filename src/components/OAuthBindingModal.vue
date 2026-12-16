<script setup lang="ts">
import { t } from "../i18n";
import type { OAuthAccountOption } from "../types/ui";
import OAuthAccountCard from "./OAuthAccountCard.vue";

withDefaults(
  defineProps<{
    visible: boolean;
    bindingForm: { boundOauthAccountId: string };
    saving: boolean;
    oauthAccounts: OAuthAccountOption[];
    /** 弹窗标题 / 说明 / 「不绑定」选项文案，服务绑定场景可覆盖默认的 API Key 文案。 */
    title?: string;
    description?: string;
    unlinkTitle?: string;
    unlinkHint?: string;
  }>(),
  {
    title: "绑定 OAuth 账号",
    description: "API Key 账号绑定 OAuth 后，切换时会同时写入 OAuth Token 与 API Key 配置，便于修复会话身份。",
    unlinkTitle: "不绑定 OAuth",
    unlinkHint: "切换时仅写入 API Key 配置",
  },
);

defineEmits<{
  (event: "update:visible", value: boolean): void;
  (event: "save"): void;
}>();
</script>

<template>
  <a-modal
    :visible="visible"
    :title="t(title)"
    :footer="false"
    width="840px"
    @update:visible="$emit('update:visible', $event)"
  >
    <div class="modal-form">
      <a-typography-paragraph>
        {{ t(description) }}
      </a-typography-paragraph>
      <div class="oauth-bind-list">
        <button
          type="button"
          class="oauth-bind-card unlink"
          :class="{ selected: !bindingForm.boundOauthAccountId }"
          @click="bindingForm.boundOauthAccountId = ''"
        >
          <span class="oauth-bind-check">
            <icon-check v-if="!bindingForm.boundOauthAccountId" />
          </span>
          <div class="oauth-bind-option-title">
            <strong>{{ t(unlinkTitle) }}</strong>
            <span>{{ t(unlinkHint) }}</span>
          </div>
        </button>

        <OAuthAccountCard
          v-for="oauth in oauthAccounts"
          :key="oauth.id"
          :option="oauth"
          :selected="bindingForm.boundOauthAccountId === oauth.id"
          @click="bindingForm.boundOauthAccountId = oauth.id"
        />
        <a-empty v-if="!oauthAccounts.length" :description="t('暂无可绑定的 OAuth 账号')" />
      </div>
      <div class="form-actions">
        <a-button @click="$emit('update:visible', false)">{{ t("取消") }}</a-button>
        <a-button type="primary" :loading="saving" @click="$emit('save')">
          <template #icon><icon-save /></template>
          {{ t("保存") }}
        </a-button>
      </div>
    </div>
  </a-modal>
</template>
