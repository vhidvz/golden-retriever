<script setup lang="ts">
import { useI18n } from "~/composables/useI18n";

const { t } = useI18n();
</script>

<template>
  <header class="page-head">
    <h1>{{ t.journal.title }}</h1>
    <p class="muted">{{ t.journal.intro }}</p>
  </header>
</template>
