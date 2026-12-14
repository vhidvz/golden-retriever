<script setup lang="ts">
import { useI18n } from "~/composables/useI18n";

const { t } = useI18n();
</script>

<template>
  <header class="page-head">
    <h1>{{ t.talk.title }}</h1>
    <p class="muted">{{ t.talk.intro }}</p>
  </header>
</template>
