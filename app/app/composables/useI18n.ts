import { computed } from "vue";
import { api, type Language } from "~/lib/api";
import { dictionaries } from "~/lib/i18n";

/**
 * The panel's current language, shared through Nuxt state so the shell and every page read
 * the same value. `setLanguage` switches immediately and tells the Rust side to persist it.
 */
export function useI18n() {
  const lang = useState<Language>("lang", () => "en");
  const t = computed(() => dictionaries[lang.value]);

  const setLanguage = (next: Language): void => {
    lang.value = next;
    api.setLanguage(next).catch(() => {});
  };

  return { lang, t, setLanguage };
}

/**
 * Adopts the language saved on disk. Called once from the panel layout after mount; the
 * `initialized` state keeps a remount from asking twice.
 */
export function initialize(): void {
  const lang = useState<Language>("lang", () => "en");
  const initialized = useState<boolean>("lang-initialized", () => false);
  if (initialized.value) return;
  initialized.value = true;
  api
    .setupInfo()
    .then((info) => {
      lang.value = info.language;
    })
    .catch(() => {});
}
