import { useCallback, useEffect, useMemo, useState } from "react";
import { api, type Language } from "../lib/api";
import { dictionaries, direction, I18nContext, type I18n } from "../lib/i18n";
import { Account } from "./pages/Account";
import { Home } from "./pages/Home";
import { Models } from "./pages/Models";
import { Settings } from "./pages/Settings";

type Page = "home" | "models" | "account" | "settings";
const PAGES: Page[] = ["home", "models", "account", "settings"];

export function App() {
  const [lang, setLang] = useState<Language>("en");
  const [page, setPage] = useState<Page>("home");

  useEffect(() => {
    api.setupInfo().then((info) => setLang(info.language)).catch(() => {});
  }, []);

  useEffect(() => {
    document.documentElement.lang = lang;
    document.documentElement.dir = direction(lang);
    document.title = dictionaries[lang].appName;
  }, [lang]);

  const setLanguage = useCallback((next: Language) => {
    setLang(next);
    api.setLanguage(next).catch(() => {});
  }, []);

  const i18n = useMemo<I18n>(() => ({ lang, t: dictionaries[lang], setLanguage }), [lang, setLanguage]);
  const t = i18n.t;

  return (
    <I18nContext.Provider value={i18n}>
      <div className="shell">
        <nav className="sidebar" aria-label={t.appName}>
          <div className="brand">{t.appName}</div>
          {PAGES.map((p) => (
            <button key={p} className={p === page ? "nav active" : "nav"} aria-current={p === page ? "page" : undefined} onClick={() => setPage(p)}>
              {t.nav[p]}
            </button>
          ))}
        </nav>
        <main className="content">
          {page === "home" && <Home />}
          {page === "models" && <Models />}
          {page === "account" && <Account />}
          {page === "settings" && <Settings />}
        </main>
      </div>
    </I18nContext.Provider>
  );
}
