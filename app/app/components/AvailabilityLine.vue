<script setup lang="ts">
import { computed } from "vue";
import type { Availability } from "~/lib/api";
import { useI18n } from "~/composables/useI18n";

const props = defineProps<{ availability: Availability }>();
const { t } = useI18n();

const blocked = computed(() =>
  props.availability.state === "blocked" ? t.value.routes.blocked[props.availability.blocker] : null,
);
</script>

<template>
  <p v-if="blocked === null" class="ok">{{ t.routes.ready }}</p>
  <p v-else class="muted">{{ blocked }}</p>
</template>
