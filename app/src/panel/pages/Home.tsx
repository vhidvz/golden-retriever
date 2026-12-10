import { useCallback, useEffect, useState } from "react";
import { api, errorCode, type LifeAction, type LifeStatus, type Needs } from "../../lib/api";
import { fill, formatNumber, formatPercent, useI18n } from "../../lib/i18n";

const NEED_KEYS: Array<keyof Needs> = ["hunger", "thirst", "fatigue", "boredom", "social", "itch", "stiffness"];

export function Home() {
  const { t, lang } = useI18n();
  const [status, setStatus] = useState<LifeStatus | null>(null);
  const [offline, setOffline] = useState(false);
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    api
      .lifeStatus()
      .then((s) => {
        setStatus(s);
        setOffline(false);
      })
      .catch(() => setOffline(true));
  }, []);

  useEffect(() => {
    load();
    const timer = window.setInterval(load, 2000);
    return () => window.clearInterval(timer);
  }, [load]);

  const act = (action: LifeAction) => {
    setError(null);
    api.lifeAction(action).then(setStatus).catch((e) => setError(errorCode(e)));
  };

  const rename = () => {
    setError(null);
    api
      .rename(name)
      .then((s) => {
        setStatus(s);
        setName("");
      })
      .catch((e) => setError(errorCode(e)));
  };

  if (offline && !status) {
    return (
      <section className="card">
        <p role="alert">{t.common.offline}</p>
        <button onClick={load}>{t.common.retry}</button>
      </section>
    );
  }
  if (!status) return <p>{t.common.loading}</p>;

  const s = status.state;
  const activity = t.activities[s.activity] ?? s.activity;
  const asleep = s.activity === "sleep" || status.asleep_by_user;

  return (
    <>
      <header className="page-head">
        <h1>{fill(t.home.title, { name: s.name, activity })}</h1>
        <p className="muted">{fill(t.home.age, { days: formatNumber(lang, Math.floor(s.age_days)), stage: t.stages[s.stage] ?? s.stage })}</p>
        {offline && <p role="alert" className="warn">{t.common.offline}</p>}
      </header>

      <section className="card">
        <h2>{t.home.needs}</h2>
        <ul className="needs">
          {NEED_KEYS.map((k) => (
            <li key={k}>
              <span>{t.needs[k]}</span>
              <span className="meter">
                <meter min={0} max={1} low={0.4} high={0.7} optimum={0} value={status.needs[k]} aria-label={t.needs[k]} />
                <span className="value">{formatPercent(lang, status.needs[k])}</span>
              </span>
            </li>
          ))}
        </ul>
      </section>

      <section className="card">
        <h2>{t.home.actions}</h2>
        <div className="actions">
          {(["pet", "praise", "feed", "water", "play"] as const).map((a) => (
            <button key={a} onClick={() => act(a)}>
              {t.actions[a]}
            </button>
          ))}
          <button onClick={() => act(asleep ? "wake" : "sleep")}>{asleep ? t.actions.wake : t.actions.sleep}</button>
          <button onClick={() => act(s.hidden ? "show" : "hide")}>{s.hidden ? t.actions.show : t.actions.hide}</button>
        </div>
        <div className="toggles">
          <label>
            <input type="checkbox" checked={s.quiet} onChange={(e) => act(e.target.checked ? "quiet_on" : "quiet_off")} />
            {t.home.quiet}
          </label>
          <label>
            <input type="checkbox" checked={s.privacy} onChange={(e) => act(e.target.checked ? "privacy_on" : "privacy_off")} />
            {t.home.privacy}
          </label>
        </div>
        <form
          className="inline"
          onSubmit={(e) => {
            e.preventDefault();
            rename();
          }}
        >
          <input value={name} maxLength={40} placeholder={t.home.renamePlaceholder} onChange={(e) => setName(e.target.value)} dir="auto" />
          <button type="submit" disabled={!name.trim()}>
            {t.home.rename}
          </button>
        </form>
        {error && <p role="alert" className="warn">{t.errors[error] ?? t.errors.internal}</p>}
      </section>

      <p className="muted small">{fill(t.home.dataDir, { path: status.data_dir })}</p>
    </>
  );
}
