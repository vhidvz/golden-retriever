import { describe, expect, it } from "vitest";
import { dictionaries, fill, formatCents, formatMicroUsd, formatPercent } from "./i18n";

// Brand names the interface must never show (requirements NFR-BRAND-1). The same list is
// enforced over the source tree by scripts/check-ui-brands.mjs.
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

  it("keeps sub-cent usage costs visible", () => {
    expect(formatMicroUsd("en", 1234)).toBe("$0.001234");
    expect(formatMicroUsd("en", 2_500_000)).toBe("$2.50");
  });
});
