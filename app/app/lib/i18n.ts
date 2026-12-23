// Language, direction and number formatting. Persian is a first-class language: right to
// left, Persian digits, and its own number formatting, never English with Persian words.

import type { Language } from "./api";
import { en, type Dictionary } from "./locales/en";
import { fa } from "./locales/fa";

export const dictionaries: Record<Language, Dictionary> = { en, fa };

export function direction(lang: Language): "ltr" | "rtl" {
  return lang === "fa" ? "rtl" : "ltr";
}

const locales: Record<Language, string> = { en: "en-US", fa: "fa-IR" };

/** Replaces `{name}` placeholders. Unknown placeholders are left visible, not dropped. */
export function fill(template: string, values: Record<string, string | number>): string {
  return template.replace(/\{(\w+)\}/g, (whole, key: string) => (key in values ? String(values[key]) : whole));
}

/** A path, an address or a name inside a sentence: read left to right as written, wherever it stands. */
export function isolate(text: string): string {
  return `\u2066${text}\u2069`;
}

export function formatNumber(lang: Language, value: number, fractionDigits = 0): string {
  return new Intl.NumberFormat(locales[lang], { minimumFractionDigits: fractionDigits, maximumFractionDigits: fractionDigits }).format(value);
}

/** A 0..1 fraction as a whole percentage, with the locale's digits and percent sign: `45%` or `۴۵٪`. */
export function formatPercent(lang: Language, fraction: number): string {
  return new Intl.NumberFormat(locales[lang], { style: "percent", maximumFractionDigits: 0 }).format(fraction);
}

/** US dollars from cents, in the reader's digits: `$12.50` or `‎$۱۲٫۵۰`. */
export function formatCents(lang: Language, cents: number): string {
  return new Intl.NumberFormat(locales[lang], { style: "currency", currency: "USD" }).format(cents / 100);
}

/** An amount as the person would type it, in their digits and decimal mark and without a currency. */
export function formatAmount(lang: Language, micro: number): string {
  return new Intl.NumberFormat(locales[lang], { minimumFractionDigits: 2, maximumFractionDigits: 2, useGrouping: false }).format(micro / 1_000_000);
}

/** US dollars from micro-dollars, keeping sub-cent precision for usage costs. */
export function formatMicroUsd(lang: Language, micro: number): string {
  const digits = Math.abs(micro) < 10_000 && micro !== 0 ? 6 : 2;
  return new Intl.NumberFormat(locales[lang], { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: digits }).format(micro / 1_000_000);
}

/** A Unix time in seconds as a long date in the reader's calendar and digits. */
export function formatDate(lang: Language, unixSeconds: number): string {
  return new Intl.DateTimeFormat(locales[lang], { dateStyle: "long" }).format(new Date(unixSeconds * 1000));
}

/** A Unix time in seconds as the time of day in the reader's digits: `14:05` or `۱۴:۰۵`. */
export function formatTime(lang: Language, unixSeconds: number): string {
  const at = new Date(unixSeconds * 1000);
  // Integer digits, not fraction digits: the minutes keep their leading zero.
  const part = (value: number) => new Intl.NumberFormat(locales[lang], { minimumIntegerDigits: 2, maximumFractionDigits: 0 }).format(value);
  return `${part(at.getHours())}:${part(at.getMinutes())}`;
}

/** A Unix time in seconds as a date and time on this computer's clock, in the reader's calendar. */
export function formatDateTime(lang: Language, unixSeconds: number): string {
  return new Intl.DateTimeFormat(locales[lang], { dateStyle: "long", timeStyle: "short" }).format(new Date(unixSeconds * 1000));
}

/** A duration in the largest sensible unit: "3 days", "5 h", "12 min". */
export function formatDuration(lang: Language, seconds: number): string {
  const unit = (value: number, u: "day" | "hour" | "minute") =>
    new Intl.NumberFormat(locales[lang], { style: "unit", unit: u, unitDisplay: "long", maximumFractionDigits: 0 }).format(value);
  if (seconds >= 2 * 86_400) return unit(Math.floor(seconds / 86_400), "day");
  if (seconds >= 2 * 3_600) return unit(Math.floor(seconds / 3_600), "hour");
  return unit(Math.max(1, Math.floor(seconds / 60)), "minute");
}
