<script setup lang="ts">
import type { RemoteModel } from "~/lib/api";
import { fill, formatMicroUsd } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

defineProps<{ models: RemoteModel[] }>();
const { lang, t } = useI18n();

/** Gateway prices arrive as dollars per million tokens; the formatter takes micro-dollars. */
function price(value: number | null): string {
  return value === null ? "–" : formatMicroUsd(lang.value, Math.round(value * 1_000_000));
}
</script>

<template>
  <ul v-if="models.length > 0" class="models">
    <li v-for="m in models" :key="m.id">
      <strong dir="ltr">{{ m.name }}</strong>
      <span v-if="m.access === 'metered'" class="muted small">
        {{
          fill(t.models.priceLine, {
            prompt: price(m.prompt_per_million),
            completion: price(m.completion_per_million),
          })
        }}
      </span>
    </li>
  </ul>
</template>
