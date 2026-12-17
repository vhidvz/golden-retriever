<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import type { PendingMcpCall } from "~/lib/api";
import { fill } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const props = defineProps<{ call: PendingMcpCall; busy: boolean }>();
const emit = defineEmits<{ (event: "answer", allow: boolean): void }>();
const { t } = useI18n();

const card = ref<HTMLElement | null>(null);
const argumentsText = computed(() => JSON.stringify(props.call.arguments ?? {}, null, 2));

// Each new request takes focus so a keyboard or screen-reader user is not left waiting on a
// card they did not notice; nothing runs until they answer it.
watch(
  () => props.call.id,
  async () => {
    await nextTick();
    card.value?.focus();
  },
  { immediate: true },
);
</script>

<template>
  <section ref="card" class="card approval" role="alertdialog" aria-labelledby="mcp-approval-title" tabindex="-1">
    <h2 id="mcp-approval-title">{{ t.apps.approval.title }}</h2>
    <p>{{ fill(t.apps.approval.intro, { server: call.server, tool: call.tool }) }}</p>
    <template v-if="call.description">
      <p class="muted small">{{ t.apps.approval.untrusted }}</p>
      <blockquote dir="auto">{{ call.description }}</blockquote>
    </template>
    <p v-if="call.destructive" role="alert" class="warn">{{ t.apps.approval.destructive }}</p>
    <h3>{{ t.apps.approval.arguments }}</h3>
    <pre dir="ltr">{{ argumentsText }}</pre>
    <div class="actions">
      <button :disabled="busy" @click="emit('answer', true)">{{ t.apps.approval.allow }}</button>
      <button :disabled="busy" @click="emit('answer', false)">{{ t.apps.approval.deny }}</button>
    </div>
  </section>
</template>
