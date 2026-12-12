<script setup lang="ts">
import { computed } from "vue";
import { t } from "../i18n";
import { formatWallTime } from "../timeZone";
import type { PlatformWarmupState } from "../services/extensions";

const props = defineProps<{
  platformId: string;
  platformLabel: string;
  accountName: string;
  state?: PlatformWarmupState;
  pending?: "run" | "save";
  error: string;
  nowMs: number;
}>();

const emit = defineEmits<{
  close: [];
  run: [];
  automatic: [value: boolean];
}>();

const status = computed(() => {
  if (props.error) return { type: "error", text: props.error } as const;
  if (props.pending === "run") {
    return { type: "info", text: "正在连接 ACP 并预热额度…" } as const;
  }
  switch (props.state?.result) {
    case "success":
      return { type: "success", text: "预热完成，额度已刷新。" } as const;
    case "quota_pending":
      return { type: "info", text: "预热消息已发送，暂未获取到周额度重置时间。" } as const;
    case "unavailable":
      return {
        type: "warning",
        text: props.platformId === "antigravity"
          ? "请安装支持 ACP 的 Antigravity CLI（agy）后重试。"
          : "请安装支持 ACP 的 Devin CLI 或 Devin 桌面版后重试。",
      } as const;
    case "authorization":
      return { type: "warning", text: "ACP 未能验证此账号，请重新授权后重试。" } as const;
    case "failed":
      return { type: "error", text: "预热未完成，请检查网络和客户端后重试。" } as const;
    case "interrupted":
      return { type: "info", text: "最近一次预热尚未确认结果。" } as const;
    case "cancelled":
      return { type: "info", text: "预热已取消。" } as const;
    default:
      return null;
  }
});
</script>

<template>
  <a-modal
    :visible="true"
    :mask-closable="false"
    width="min(480px, 94vw)"
    :body-style="{ padding: '16px clamp(16px, 4vw, 24px) 20px' }"
    role="dialog"
    aria-modal="true"
    :aria-label="t('额度预热')"
    @cancel="emit('close')"
  >
    <template #title>
      <span class="warmup-title"><icon-fire aria-hidden="true" />{{ t("额度预热") }}</span>
    </template>
    <p class="warmup-account">
      <span>{{ platformLabel }}</span>
      <strong :title="accountName">{{ accountName }}</strong>
    </p>
    <p class="warmup-description">
      {{ t("通过 ACP 发送一句简短消息来启动每周额度周期，再刷新额度。预热会消耗少量额度。") }}
      <template v-if="platformId === 'antigravity'"> {{ t("反重力预热使用 Gemini 模型。") }}</template>
    </p>

    <div class="warmup-settings">
      <label class="warmup-setting" for="platform-warmup-auto">
        <strong>{{ t("自动预热") }}</strong>
        <span>{{ t("Codex Switcher 运行时，在周额度重置后预热一次。未开始的周期会先预热。") }}</span>
      </label>
      <a-switch
        id="platform-warmup-auto"
        :model-value="state?.automatic === true"
        :disabled="!!pending"
        :loading="pending === 'save'"
        :aria-label="t('自动预热')"
        @change="emit('automatic', $event === true)"
      />
    </div>

    <dl class="warmup-timing">
      <div>
        <dt>{{ t("上次预热") }}</dt>
        <dd>{{ state?.lastAt ? formatWallTime(state.lastAt) : t("尚未预热") }}</dd>
      </div>
      <div v-if="state?.automatic">
        <dt>{{ t("下次检查") }}</dt>
        <dd>{{ state.nextAt && state.nextAt > nowMs ? formatWallTime(state.nextAt) : t("等待预热") }}</dd>
      </div>
    </dl>

    <a-alert v-if="status" :type="status.type" role="status">{{ t(status.text) }}</a-alert>
    <template #footer>
      <a-button @click="emit('close')">{{ t("关闭") }}</a-button>
      <a-button type="primary" :loading="pending === 'run'" :disabled="!!pending" @click="emit('run')">
        {{ t("立即预热") }}
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.warmup-title {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.warmup-title > svg {
  color: rgb(var(--orange-6));
}
.warmup-account {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
  margin: 0 0 8px;
  color: var(--color-text-2);
}
.warmup-account span {
  flex: 0 0 auto;
  font-size: 12px;
}
.warmup-account strong {
  overflow: hidden;
  color: var(--color-text-1);
  text-overflow: ellipsis;
  white-space: nowrap;
}
.warmup-description {
  margin: 0 0 16px;
  color: var(--color-text-2);
  line-height: 1.6;
}
.warmup-settings {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 12px 14px;
  border: 1px solid var(--color-border-2);
  border-radius: 8px;
  background: var(--color-fill-1);
}
.warmup-setting {
  display: grid;
  gap: 4px;
  color: var(--color-text-1);
}
.warmup-setting span {
  color: var(--color-text-2);
  font-size: 12px;
  line-height: 1.5;
}
.warmup-settings :deep(.arco-switch) {
  flex-shrink: 0;
}
.warmup-timing {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 24px;
  margin: 14px 0;
}
.warmup-timing > div {
  display: grid;
  gap: 3px;
}
.warmup-timing dt {
  color: var(--color-text-2);
  font-size: 12px;
}
.warmup-timing dd {
  margin: 0;
  color: var(--color-text-1);
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
</style>
