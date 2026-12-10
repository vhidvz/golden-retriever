import { useEffect, useState } from "react";
import { api, type Language, type SetupInfo } from "../../lib/api";
import { fill, useI18n } from "../../lib/i18n";

const LANGUAGES: Array<{ code: Language; label: string }> = [
  { code: "en", label: "English" },
  { code: "fa", label: "فارسی" },
];

export function Settings() {
  const { t, lang, setLanguage } = useI18n();
  const [info, setInfo] = useState<SetupInfo | null>(null);

  useEffect(() => {
    api.setupInfo().then(setInfo).catch(() => {});
  }, []);

  return (
    <>
      <header className="page-head">
        <h1>{t.settings.title}</h1>
      </header>

      <section className="card">
        <h2>{t.settings.language}</h2>
        <div className="actions" role="radiogroup" aria-label={t.settings.language}>
          {LANGUAGES.map((l) => (
            <button key={l.code} role="radio" aria-checked={l.code === lang} className={l.code === lang ? "active" : ""} onClick={() => setLanguage(l.code)}>
              {l.label}
            </button>
          ))}
        </div>
      </section>

      {info && (
        <section className="card">
          <h2>{t.settings.connections}</h2>
          <dl className="facts">
            <dt>{t.settings.modelGateway}</dt>
            <dd>{t.settings.setup[info.model_gateway.state]}</dd>
            <dt>{t.settings.paymentGateway}</dt>
            <dd>{t.settings.setup[info.payment_gateway.state]}</dd>
          </dl>
          <p className="muted small" dir="auto">
            {fill(t.settings.settingsFile, { path: info.settings_file })} {!info.settings_file_exists && t.settings.settingsFileMissing}
          </p>
        </section>
      )}
    </>
  );
}
