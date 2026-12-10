import { useCallback, useEffect, useState } from "react";
import { api, errorCode, type AccountOverview, type Attempt } from "../../lib/api";
import { fill, formatCents, formatDuration, formatMicroUsd, formatNumber, useI18n } from "../../lib/i18n";

function AttemptRow({ attempt, onChange }: { attempt: Attempt; onChange: (a: Attempt) => void }) {
  const { t, lang } = useI18n();
  const what = attempt.purchase.kind === "time_pass" ? t.account.pass : `${t.account.credit} ${formatCents(lang, attempt.purchase.amount_cents)}`;
  const reference = "session_id" in attempt ? attempt.session_id : attempt.id;
  return (
    <li>
      <strong>{what}</strong> — {t.account.attempt[attempt.state]}
      {(attempt.state === "awaiting_payment" || attempt.state === "creating") && (
        <button className="link" onClick={() => api.resumePurchase(attempt.id).then(onChange).catch(() => {})}>
          {attempt.state === "creating" ? t.common.retry : t.account.reopen}
        </button>
      )}
      <div className="muted small" dir="ltr">
        {fill(t.account.reference, { id: reference })}
      </div>
    </li>
  );
}

export function Account() {
  const { t, lang } = useI18n();
  const [view, setView] = useState<AccountOverview | null>(null);
  const [amount, setAmount] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(() => {
    api.accountOverview().then(setView).catch(() => setError("internal"));
  }, []);

  useEffect(() => {
    load();
    api.accountRefresh().then(setView).catch(() => {});
  }, [load]);

  // While a payment page may be open, read its outcome every few seconds.
  useEffect(() => {
    const open = view?.attempts.filter((a) => a.state === "awaiting_payment") ?? [];
    if (open.length === 0) return;
    const timer = window.setInterval(() => {
      Promise.allSettled(open.map((a) => api.pollPurchase(a.id))).then(load);
    }, 5000);
    return () => window.clearInterval(timer);
  }, [view, load]);

  if (!view) return <p>{t.common.loading}</p>;

  const paymentsReady = view.payments.state === "configured";
  const canBuy = view.signed_in && paymentsReady && !busy;
  const e = view.entitlements;
  const age = e.age_secs === null ? null : e.age_secs < 120 ? fill(t.common.secondsAgo, { n: formatNumber(lang, Math.round(e.age_secs)) }) : fill(t.common.minutesAgo, { n: formatNumber(lang, Math.round(e.age_secs / 60)) });

  const purchase = (run: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    run()
      .then(load)
      .catch((err) => setError(errorCode(err)))
      .finally(() => setBusy(false));
  };

  return (
    <>
      <header className="page-head">
        <h1>{t.account.title}</h1>
        {view.signed_in ? <p className="muted" dir="auto">{fill(t.account.signedInAs, { id: view.account_id ?? "" })}</p> : <p className="warn">{t.account.notSignedIn}</p>}
        {view.payments.state === "not_configured" && <p className="muted">{t.account.paymentsNotReady}</p>}
        {view.payments.state === "invalid" && <p className="warn">{t.account.paymentsInvalid}</p>}
        <button onClick={() => api.accountRefresh().then(setView).catch((err) => setError(errorCode(err)))}>{t.common.refresh}</button>
      </header>

      <section className="card">
        <h2>{t.account.pass}</h2>
        <p>
          {e.time_pass.state === "active" && e.pass_seconds_left !== null
            ? fill(t.account.passActive, { left: formatDuration(lang, e.pass_seconds_left) })
            : e.time_pass.state === "unknown"
              ? t.account.passUnknown
              : t.account.passInactive}
          {age && <span className="muted small"> · {fill(t.common.asOf, { age })}</span>}
        </p>
        <h3>{t.account.plans}</h3>
        <div className="plans">
          {view.plans.map((p) => (
            <div key={p.key} className="plan">
              <div>{p.months === 1 ? t.account.planLabelOne : fill(t.account.planLabel, { months: formatNumber(lang, p.months) })}</div>
              <div className="price">{formatCents(lang, p.price_cents)}</div>
              <button disabled={!canBuy || !p.offered} onClick={() => purchase(() => api.buyPlan(p.key))}>
                {p.offered || !paymentsReady ? t.account.buy : t.account.notOffered}
              </button>
            </div>
          ))}
        </div>
      </section>

      <section className="card">
        <h2>{t.account.credit}</h2>
        <p>{e.credits.state === "balance" ? fill(t.account.balance, { amount: formatMicroUsd(lang, e.credits.remaining) }) : t.account.balanceUnknown}</p>
        <form
          className="inline"
          onSubmit={(ev) => {
            ev.preventDefault();
            purchase(() => api.topUp(amount));
          }}
        >
          <input value={amount} inputMode="decimal" placeholder={t.account.topUpPlaceholder} onChange={(ev) => setAmount(ev.target.value)} dir="ltr" />
          <button type="submit" disabled={!canBuy || !view.top_up.offered || !amount.trim()}>
            {view.top_up.offered || !paymentsReady ? t.account.topUp : t.account.notOffered}
          </button>
        </form>
        <p className="muted small">
          {fill(t.account.topUpHint, { min: formatCents(lang, view.top_up.min_cents), max: formatCents(lang, view.top_up.max_cents) })}
        </p>
      </section>

      <p className="muted small">{t.account.independent}</p>
      {error && <p role="alert" className="warn">{t.errors[error] ?? t.errors.internal}</p>}

      {view.attempts.length > 0 && (
        <section className="card">
          <h2>{t.account.purchases}</h2>
          <ul className="attempts">
            {view.attempts.map((a) => (
              <AttemptRow key={a.id} attempt={a} onChange={load} />
            ))}
          </ul>
        </section>
      )}
    </>
  );
}
