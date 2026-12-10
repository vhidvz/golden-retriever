import { useEffect, useRef, useState } from "react";
import { api, errorCode, type AiOverview, type Availability, type RemoteModel } from "../../lib/api";
import { fill, formatMicroUsd, formatNumber, useI18n } from "../../lib/i18n";

type Target = { route: "local" | "remote"; model: string };

function AvailabilityLine({ availability }: { availability: Availability }) {
  const { t } = useI18n();
  if (availability.state === "ready") return <p className="ok">{t.routes.ready}</p>;
  return <p className="muted">{t.routes.blocked[availability.blocker]}</p>;
}

function RemoteList({ models }: { models: RemoteModel[] }) {
  const { t, lang } = useI18n();
  if (models.length === 0) return null;
  const price = (v: number | null) => (v === null ? "–" : formatMicroUsd(lang, Math.round(v * 1_000_000)));
  return (
    <ul className="models">
      {models.map((m) => (
        <li key={m.id}>
          <strong dir="ltr">{m.name}</strong>
          {m.access === "metered" && (
            <span className="muted small">{fill(t.models.priceLine, { prompt: price(m.prompt_per_million), completion: price(m.completion_per_million) })}</span>
          )}
        </li>
      ))}
    </ul>
  );
}

export function Models() {
  const { t, lang } = useI18n();
  const [overview, setOverview] = useState<AiOverview | null>(null);
  const [busy, setBusy] = useState(false);
  const [target, setTarget] = useState<string>("");
  const [prompt, setPrompt] = useState("");
  const [answer, setAnswer] = useState("");
  const [usage, setUsage] = useState<string | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const request = useRef<string | null>(null);
  const [running, setRunning] = useState(false);

  const refresh = () => {
    setBusy(true);
    api
      .aiRefresh()
      .then(setOverview)
      .catch(() => setFailure("internal"))
      .finally(() => setBusy(false));
  };

  useEffect(() => {
    api.aiOverview().then(setOverview).catch(() => setFailure("internal"));
    refresh();
  }, []);

  if (!overview) return <p>{t.common.loading}</p>;

  const localModels = overview.local.models.filter((m) => !m.remote);
  const remoteListed = overview.local.models.filter((m) => m.remote);
  const cloudModels = overview.gateway.models.filter((m) => m.access === "time_pass");
  const providerModels = overview.gateway.models.filter((m) => m.access === "metered");

  const targets: Array<{ key: string; label: string; target: Target }> = [
    ...(overview.routes.local.state === "ready" ? localModels.map((m) => ({ key: `local:${m.name}`, label: `${t.models.local} · ${m.name}`, target: { route: "local" as const, model: m.name } })) : []),
    ...(overview.routes.time_pass.state === "ready" ? cloudModels.map((m) => ({ key: `remote:${m.id}`, label: `${t.models.cloud} · ${m.name}`, target: { route: "remote" as const, model: m.id } })) : []),
    ...(overview.routes.metered.state === "ready" ? providerModels.map((m) => ({ key: `remote:${m.id}`, label: `${t.models.providers} · ${m.name}`, target: { route: "remote" as const, model: m.id } })) : []),
  ];

  const send = () => {
    const chosen = targets.find((x) => x.key === target);
    if (!chosen || !prompt.trim()) return;
    setAnswer("");
    setUsage(null);
    setFailure(null);
    setRunning(true);
    api
      .aiChat(chosen.target, prompt, (event) => {
        switch (event.type) {
          case "delta":
            setAnswer((a) => a + event.text);
            break;
          case "usage": {
            const tokens = fill(t.models.usage, { prompt: formatNumber(lang, event.prompt_tokens), completion: formatNumber(lang, event.completion_tokens) });
            const cost = chosen.target.route === "local" ? "" : event.cost_micro_usd === null ? ` · ${t.models.costUnknown}` : ` · ${fill(t.models.cost, { amount: formatMicroUsd(lang, event.cost_micro_usd) })}`;
            setUsage(tokens + cost);
            break;
          }
          case "failed":
            setFailure(event.code);
            setRunning(false);
            break;
          case "finished":
            setRunning(false);
            break;
          case "started":
            break;
        }
      })
      .then((id) => {
        request.current = id;
      })
      .catch((e) => {
        setFailure(errorCode(e));
        setRunning(false);
      });
  };

  const stop = () => {
    if (request.current) api.aiCancel(request.current).catch(() => {});
  };

  return (
    <>
      <header className="page-head">
        <h1>{t.models.title}</h1>
        <p className="muted">{t.models.intro}</p>
        <button onClick={refresh} disabled={busy}>
          {busy ? t.common.loading : t.common.refresh}
        </button>
      </header>

      <section className="card">
        <h2>{t.models.local}</h2>
        <p className="muted">{t.models.localFree}</p>
        <p className="small" dir="ltr">{fill(t.models.localUrl, { url: overview.local.url })}</p>
        {overview.local.running === false && <p className="warn">{t.models.localNotRunning}</p>}
        {overview.local.running && <p className="ok">{fill(t.models.localRunning, { version: overview.local.version ?? t.common.unknown })}</p>}
        {overview.local.running && localModels.length === 0 && <p className="muted">{t.models.localNoModels}</p>}
        <ul className="models">
          {localModels.map((m) => (
            <li key={m.name}>
              <strong dir="ltr">{m.name}</strong> <span className="muted small" dir="ltr">{[m.parameter_size, m.quantization].filter(Boolean).join(" · ")}</span>
            </li>
          ))}
          {remoteListed.map((m) => (
            <li key={m.name} className="muted">
              <span dir="ltr">{m.name}</span> — <span className="small">{t.models.remoteListed}</span>
            </li>
          ))}
        </ul>
      </section>

      <section className="card">
        <h2>{t.models.cloud}</h2>
        <p className="muted">{t.models.cloudInfo}</p>
        <AvailabilityLine availability={overview.routes.time_pass} />
        <RemoteList models={cloudModels} />
      </section>

      <section className="card">
        <h2>{t.models.providers}</h2>
        <p className="muted">{t.models.providersInfo}</p>
        <AvailabilityLine availability={overview.routes.metered} />
        <RemoteList models={providerModels} />
      </section>

      <section className="card">
        <h2>{t.models.tryIt}</h2>
        <select value={target} onChange={(e) => setTarget(e.target.value)} aria-label={t.models.pick}>
          <option value="">{t.models.pick}</option>
          {targets.map((x) => (
            <option key={x.key} value={x.key}>
              {x.label}
            </option>
          ))}
        </select>
        <textarea value={prompt} rows={3} placeholder={t.models.promptPlaceholder} onChange={(e) => setPrompt(e.target.value)} dir="auto" />
        <div className="actions">
          <button onClick={send} disabled={running || !target || !prompt.trim()}>
            {t.common.send}
          </button>
          <button onClick={stop} disabled={!running}>
            {t.common.cancel}
          </button>
        </div>
        {answer && (
          <pre className="answer" dir="auto">
            {answer}
          </pre>
        )}
        {usage && <p className="muted small">{usage}</p>}
        {failure && <p role="alert" className="warn">{t.errors[failure] ?? t.errors.internal}</p>}
      </section>
    </>
  );
}
