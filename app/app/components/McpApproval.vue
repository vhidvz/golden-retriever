<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import type { PendingMcpCall } from "~/lib/api";
import { fill } from "~/lib/i18n";
import { spokenLines, spokenName } from "~/lib/spoken";
import { useI18n } from "~/composables/useI18n";

const props = defineProps<{ call: PendingMcpCall; busy: boolean }>();
const emit = defineEmits<{ (event: "answer", allow: boolean): void }>();
const { lang, t } = useI18n();

const card = ref<HTMLElement | null>(null);
const lines = computed(() => spokenLines(props.call.arguments ?? {}, lang.value, t.value.apps.approval.values));
/** The exact data and the tool's own name, behind a deliberate step. */
const exact = computed(() => `${props.call.tool} ${JSON.stringify(props.call.arguments ?? {}, null, 2)}`);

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
    <p>{{ fill(t.apps.approval.intro, { server: call.server, tool: spokenName(call.tool) }) }}</p>
    <p v-if="call.destructive" role="alert" class="warn">{{ t.apps.approval.destructive }}</p>
    <h3>{{ t.apps.approval.arguments }}</h3>
    <p v-if="lines.length === 0" class="muted">{{ t.apps.approval.noArguments }}</p>
    <dl v-else class="spoken">
      <div v-for="(line, index) in lines" :key="index" :style="{ paddingInlineStart: `${line.depth * 18}px` }">
        <dt><bdi>{{ line.label }}</bdi></dt>
        <dd v-if="line.value"><bdi :data-verbatim="line.verbatim || undefined">{{ line.value }}</bdi></dd>
      </div>
    </dl>
    <template v-if="call.description">
      <p class="muted small">{{ t.apps.approval.untrusted }}</p>
      <blockquote><bdi data-verbatim>{{ call.description }}</bdi></blockquote>
    </template>
    <details>
      <summary class="small">{{ t.apps.approval.exact }}</summary>
      <pre dir="ltr" data-verbatim>{{ exact }}</pre>
    </details>
    <div class="actions">
      <button :disabled="busy" @click="emit('answer', true)">{{ t.apps.approval.allow }}</button>
      <button class="refuse" :disabled="busy" @click="emit('answer', false)">{{ t.apps.approval.deny }}</button>
    </div>
  </section>
</template>
