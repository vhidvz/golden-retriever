<script setup lang="ts">
import { computed } from "vue";
import type { SpendingQuoteView } from "~/lib/api";
import { fill, formatMicroUsd } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

// The one plain sentence and buttons shown before a paid request would cross the person's
// local pocket-money ceiling (D-068). The free local model is offered first; raising the
// ceiling is one tap; cancelling leaves the request unsent.
const props = defineProps<{ quote: SpendingQuoteView; localAvailable: boolean; busy?: boolean }>();
const emit = defineEmits<{ (e: "local"): void; (e: "raise"): void; (e: "cancel"): void }>();

const { lang, t } = useI18n();

const words = computed(() => {
  const q = props.quote;
  const period = t.value.spending.blocked.periods[q.period] ?? q.period;
  const spent = formatMicroUsd(lang.value, q.spent_micro);
  const limit = formatMicroUsd(lang.value, q.limit_micro ?? 0);
  if (q.cost_micro === null) {
    return fill(t.value.spending.blocked.sentenceUnknown, { period, spent, limit });
  }
  return fill(t.value.spending.blocked.sentence, {
    period,
    spent,
    limit,
    cost: formatMicroUsd(lang.value, q.cost_micro),
  });
});

const raiseWords = computed(() => {
  const target = props.quote.raise_to_micro;
  return target === null ? null : fill(t.value.spending.blocked.raise, { amount: formatMicroUsd(lang.value, target) });
});
</script>

<template>
  <section class="card spending-block" role="alert">
    <h2>{{ t.spending.blocked.title }}</h2>
    <p>{{ words }}</p>
    <div class="actions">
      <button v-if="localAvailable" :disabled="busy" @click="emit('local')">{{ t.spending.blocked.useLocal }}</button>
      <button v-if="raiseWords" :disabled="busy" :class="localAvailable ? 'link' : ''" @click="emit('raise')">{{ raiseWords }}</button>
      <button class="link" :disabled="busy" @click="emit('cancel')">{{ t.spending.blocked.cancel }}</button>
    </div>
    <p v-if="!raiseWords" class="muted small">{{ t.spending.blocked.atMaximum }}</p>
    <p v-if="!localAvailable" class="muted small">{{ t.spending.blocked.noLocal }}</p>
  </section>
</template>
