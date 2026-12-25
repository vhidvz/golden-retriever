<script setup lang="ts">
import { computed } from "vue";
import { api, type Attempt } from "~/lib/api";
import { fill, formatCents } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const props = defineProps<{ attempt: Attempt }>();
const emit = defineEmits<{ change: [attempt: Attempt] }>();
const { lang, t } = useI18n();

const what = computed(() => {
  const purchase = props.attempt.purchase;
  if (purchase.kind === "time_pass") return t.value.account.pass;
  if (purchase.kind === "top_up") return `${t.value.account.credit} ${formatCents(lang.value, purchase.amount_cents)}`;
  return fill(t.value.account.skillPurchase, { id: purchase.listing_id });
});

// Awaiting, confirmed, expired and failed attempts carry the payment session's reference; a
// creating or refused attempt has none, so the attempt's own id is the reference.
const reference = computed(() => ("session_id" in props.attempt ? props.attempt.session_id : props.attempt.id));

async function resume(): Promise<void> {
  try {
    const next = await api.resumePurchase(props.attempt.id);
    emit("change", next);
  } catch {
    // A failed reopen leaves the attempt as it was; the list reloads on the next poll.
  }
}
</script>

<template>
  <li>
    <strong>{{ what }}</strong> — {{ t.account.attempt[attempt.state] }}
    <button
      v-if="attempt.state === 'awaiting_payment' || attempt.state === 'creating'"
      class="link"
      @click="resume"
    >
      {{ attempt.state === "creating" ? t.common.retry : t.account.reopen }}
    </button>
    <div class="muted small" dir="ltr">{{ fill(t.account.reference, { id: reference }) }}</div>
  </li>
</template>
