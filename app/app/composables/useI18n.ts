import { computed } from "vue";
import type { Language } from "~/lib/api";
import { dictionaries } from "~/lib/i18n";

/**
 * The panel's text. It speaks English only; `lang` stays for the formatters that take it.
 */
export function useI18n() {
  const lang = computed<Language>(() => "en");
  const t = computed(() => dictionaries[lang.value]);
  return { lang, t };
}
