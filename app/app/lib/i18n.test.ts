import { describe, expect, it } from "vitest";
import { attemptStates, requestStates, settlements } from "./api";
import { dictionaries, fill, formatCents, formatDate, formatDuration, formatMicroUsd, formatNumber, formatPercent, formatTime } from "./i18n";

// Brand names the interface must never show (requirements NFR-BRAND-1). The same list is
// enforced over the source tree by the superrepo's .scripts/gates/check-ui-brands.mjs.
const FORBIDDEN = [/stripe/i, /open\s*router/i, /ollama/i];

function leaves(value: unknown, path = ""): Array<[string, string]> {
  if (typeof value === "string") return [[path, value]];
  if (value && typeof value === "object") {
    return Object.entries(value).flatMap(([k, v]) => leaves(v, path ? `${path}.${k}` : k));
  }
  return [];
}

describe("locales", () => {
  it("have the same keys in English and Persian", () => {
    const keys = (d: unknown) => leaves(d).map(([k]) => k).sort();
    expect(keys(dictionaries.fa)).toEqual(keys(dictionaries.en));
  });

  it("never name the payment or model-routing vendors", () => {
    for (const [lang, dict] of Object.entries(dictionaries)) {
      for (const [key, text] of leaves(dict)) {
        for (const pattern of FORBIDDEN) {
          expect(pattern.test(text), `${lang}.${key}: ${text}`).toBe(false);
        }
      }
    }
  });

  it("keep the same placeholders in both languages", () => {
    const en = new Map(leaves(dictionaries.en));
    for (const [key, text] of leaves(dictionaries.fa)) {
      const names = (s: string) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();
      expect(names(text), key).toEqual(names(en.get(key) ?? ""));
    }
  });

  // Every purchase attempt state a row can show is worded in both languages. `failed` is a
  // delayed payment that did not go through (SC-06, T2.6).
  it("every attempt state has words in both languages", () => {
    for (const lang of ["en", "fa"] as const) {
      for (const state of attemptStates) {
        expect(dictionaries[lang].account.attempt[state], `${lang}: ${state}`).toBeTruthy();
      }
    }
    expect(dictionaries.en.account.attempt.failed).toBe("The payment did not go through.");
    expect(dictionaries.fa.account.attempt.failed).toBe("پرداخت انجام نشد.");
  });

  // Every request state and every settlement the usage store can hold is shown to a person,
  // in both languages (D-017; T1.8).
  it("every usage state has words in both languages", () => {
    for (const lang of ["en", "fa"] as const) {
      for (const state of requestStates) {
        expect(dictionaries[lang].usage.requestStates[state], `${lang}: ${state}`).toBeTruthy();
      }
      for (const settlement of settlements) {
        expect(dictionaries[lang].usage.settlement[settlement], `${lang}: ${settlement}`).toBeTruthy();
      }
    }
  });
});

describe("formatting", () => {
  it("fills placeholders and leaves unknown ones visible", () => {
    expect(fill("{a} and {b}", { a: 1 })).toBe("1 and {b}");
  });

  it("uses Persian digits for Persian", () => {
    expect(formatCents("fa", 1250)).toMatch(/[۰-۹]/);
    expect(formatCents("en", 1250)).toBe("$12.50");
  });

  it("writes percentages with each language's digits and sign", () => {
    expect(formatPercent("en", 0.456)).toBe("46%");
    expect(formatPercent("fa", 0.456)).toMatch(/^[۰-۹]+٪$/u);
  });

  // The pass allowance's reset is a date: the reader's calendar and digits (D-016, OQ-10).
  it("writes the reset date in the Persian calendar and digits", () => {
    const unix = 1_800_000_000;
    const persian = formatDate("fa", unix);
    expect(persian).toMatch(/[۰-۹]/);
    expect(persian).not.toMatch(/\d/);
    expect(persian).toContain("۱۴۰۵");
    expect(persian).not.toBe(formatDate("en", unix));
    expect(formatDate("en", unix)).toContain("2027");
  });

  it("writes the time of day with two-digit hours and minutes in each language", () => {
    // Built in local time, so the parts are the same on any machine's zone.
    const at = Math.floor(new Date(2026, 4, 12, 14, 5).getTime() / 1000);
    expect(formatTime("en", at)).toBe("14:05");
    expect(formatTime("fa", at)).toBe("۱۴:۰۵");
  });

  it("keeps sub-cent usage costs visible", () => {
    expect(formatMicroUsd("en", 1234)).toBe("$0.001234");
    expect(formatMicroUsd("en", 2_500_000)).toBe("$2.50");
  });

  // The Models and Account pages put durations, amounts and counts in front of a Persian
  // reader; those paths must render Persian digits and the Persian decimal mark.
  it("uses Persian digits for Persian durations, usage costs and counts", () => {
    expect(formatDuration("fa", 259_200)).toBe("۳ روز");
    expect(formatMicroUsd("fa", 5_000_000)).toMatch(/[۰-۹]/);
    expect(formatMicroUsd("fa", 5_000_000)).toContain("٫");
    expect(formatMicroUsd("fa", 5_000_000)).not.toBe(formatMicroUsd("en", 5_000_000));
    expect(formatNumber("fa", 30)).toBe("۳۰");
  });
});
