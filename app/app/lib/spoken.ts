// What another program asks to send, said so that the person can decide. They agree to what they can
// read, so nothing is left out here; the exact data stays one step away on the same card.

import type { Language } from "./api";
import type { Dictionary } from "./locales/en";
import { fill, formatDateTime, formatNumber } from "./i18n";

export interface SpokenLine {
  /** How deep inside another value this one is. */
  depth: number;
  label: string;
  /** Empty for a value whose parts follow. */
  value: string;
  /** The other program's own words, shown as written. */
  verbatim: boolean;
}

type Words = Dictionary["apps"]["approval"]["values"];

const REFERENCE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const MOMENT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:?\d{2})$/;

/** An internal name as words: `delete_event` and `deleteEvent` are both "delete event". */
export function spokenName(name: string): string {
  const words = name
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[\s_\-./]+/)
    .filter(Boolean)
    .map((word) => (/^[A-Z][a-z]+$/.test(word) ? word.toLowerCase() : word));
  return words.join(" ") || name;
}

function simple(value: unknown, lang: Language, words: Words): { text: string; verbatim: boolean } | null {
  if (value === null || value === undefined || value === "") return { text: words.nothing, verbatim: false };
  if (value === true) return { text: words.yes, verbatim: false };
  if (value === false) return { text: words.no, verbatim: false };
  if (typeof value === "number") return { text: formatNumber(lang, value, Number.isInteger(value) ? 0 : 6).replace(/([.٫]\d*?[^0۰])[0۰]+$/, "$1"), verbatim: false };
  if (typeof value !== "string") return null;
  if (REFERENCE.test(value)) return { text: fill(words.reference, { id: value }), verbatim: false };
  if (MOMENT.test(value) && !Number.isNaN(Date.parse(value))) {
    return { text: formatDateTime(lang, Date.parse(value) / 1000), verbatim: false };
  }
  return { text: value, verbatim: true };
}

export function spokenLines(data: Record<string, unknown>, lang: Language, words: Words, depth = 0): SpokenLine[] {
  return Object.entries(data).flatMap(([key, value]) => line(spokenName(key), value, lang, words, depth));
}

function line(label: string, value: unknown, lang: Language, words: Words, depth: number): SpokenLine[] {
  const said = simple(value, lang, words);
  if (said) return [{ depth, label, value: said.text, verbatim: said.verbatim }];
  if (Array.isArray(value)) {
    const items = value.map((item) => simple(item, lang, words));
    if (items.length === 0) return [{ depth, label, value: words.nothing, verbatim: false }];
    if (items.every((item) => item !== null)) {
      const text = items.map((item) => item!.text).join(words.comma);
      return [{ depth, label, value: text, verbatim: items.some((item) => item!.verbatim) }];
    }
    return [
      { depth, label, value: "", verbatim: false },
      ...value.flatMap((item, index) => line(formatNumber(lang, index + 1), item, lang, words, depth + 1)),
    ];
  }
  const inside = spokenLines(value as Record<string, unknown>, lang, words, depth + 1);
  return [{ depth, label, value: inside.length === 0 ? words.nothing : "", verbatim: false }, ...inside];
}
