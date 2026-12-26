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

describe("locale", () => {
  it("never names the payment or model-routing vendors", () => {
    for (const [key, text] of leaves(dictionaries.en)) {
      for (const pattern of FORBIDDEN) {
        expect(pattern.test(text), `en.${key}: ${text}`).toBe(false);
      }
    }
  });

  // Every purchase attempt state a row can show is worded. `failed` is a delayed payment
  // that did not go through (SC-06, T2.6).
  it("every attempt state has words", () => {
    for (const state of attemptStates) {
      expect(dictionaries.en.account.attempt[state], state).toBeTruthy();
    }
    expect(dictionaries.en.account.attempt.failed).toBe("The payment did not go through.");
  });

  // Every request state and every settlement the usage store can hold is shown to a person
  // (D-017; T1.8).
  it("every usage state has words", () => {
    for (const state of requestStates) {
      expect(dictionaries.en.usage.requestStates[state], state).toBeTruthy();
    }
    for (const settlement of settlements) {
      expect(dictionaries.en.usage.settlement[settlement], settlement).toBeTruthy();
    }
  });
});

describe("formatting", () => {
  it("fills placeholders and leaves unknown ones visible", () => {
    expect(fill("{a} and {b}", { a: 1 })).toBe("1 and {b}");
  });

  it("writes dollars and percentages in English", () => {
    expect(formatCents("en", 1250)).toBe("$12.50");
    expect(formatPercent("en", 0.456)).toBe("46%");
  });

  // The pass allowance's reset is a date in English.
  it("writes the reset date in English", () => {
    const unix = 1_800_000_000;
    expect(formatDate("en", unix)).toContain("2027");
  });

  it("writes the time of day with two-digit hours and minutes", () => {
    // Built in local time, so the parts are the same on any machine's zone.
    const at = Math.floor(new Date(2026, 4, 12, 14, 5).getTime() / 1000);
    expect(formatTime("en", at)).toBe("14:05");
  });

  it("keeps sub-cent usage costs visible", () => {
    expect(formatMicroUsd("en", 1234)).toBe("$0.001234");
    expect(formatMicroUsd("en", 2_500_000)).toBe("$2.50");
  });

  it("writes durations and counts in English", () => {
    expect(formatDuration("en", 259_200)).toBe("3 days");
    expect(formatNumber("en", 30)).toBe("30");
  });
});
