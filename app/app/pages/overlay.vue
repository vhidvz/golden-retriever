<script setup lang="ts">
import DogCanvas from "~/components/DogCanvas.vue";

definePageMeta({ layout: "overlay" });

// The fixture is a development aid only; a generated release has no /dog-fixture.
const devFixture = import.meta.dev;
</script>

<template>
  <DogCanvas :dev-fixture="devFixture" />
</template>
