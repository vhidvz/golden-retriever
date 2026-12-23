import { describe, expect, it } from "vitest";
import { spokenLines, spokenName } from "./spoken";
import { dictionaries } from "./i18n";

const en = dictionaries.en.apps.approval.values;
const fa = dictionaries.fa.apps.approval.values;

describe("what another program sends, in words", () => {
  it("reads an internal name as words", () => {
    expect(spokenName("delete_event")).toBe("delete event");
    expect(spokenName("notifyGuests")).toBe("notify guests");
    expect(spokenName("search")).toBe("search");
    expect(spokenName("files/read-HTML_page")).toBe("files read HTML page");
  });

  it("says each value instead of printing it", () => {
    const lines = spokenLines({ notify_guests: false, keep: true, note: null, title: "Lunch", count: 1200, tags: [] }, "en", en);
    expect(lines.map((line) => [line.label, line.value])).toEqual([
      ["notify guests", "no"],
      ["keep", "yes"],
      ["note", "nothing"],
      ["title", "Lunch"],
      ["count", "1,200"],
      ["tags", "nothing"],
    ]);
    // Only the other program's own words are marked as written by it.
    expect(lines.filter((line) => line.verbatim).map((line) => line.value)).toEqual(["Lunch"]);
  });

  it("uses the reader's words and digits", () => {
    const lines = spokenLines({ keep: false, count: 1200 }, "fa", fa);
    expect(lines.map((line) => line.value)).toEqual(["خیر", "۱٬۲۰۰"]);
  });

  it("reads a full machine date as a date and a time, with the zone it was sent in", () => {
    const [line] = spokenLines({ when: "2026-12-24T09:30:00Z" }, "en", en);
    expect(line!.value).toContain("2026");
    expect(line!.value).not.toContain("T09");
    // A date that only looks like one stays as it was written.
    expect(spokenLines({ when: "2026-13-45T99:00:00Z" }, "en", en)[0]!.value).toBe("2026-13-45T99:00:00Z");
    expect(spokenLines({ code: "2026" }, "en", en)[0]!.value).toBe("2026");
  });

  it("keeps a reference whole, and says that it is one", () => {
    const id = "8f14e45f-ceea-467f-a8d2-1c9e2b7d0a11";
    expect(spokenLines({ event_id: id }, "en", en)[0]!.value).toBe(`a reference: ${id}`);
  });

  it("puts a list in one line and what is inside something under it", () => {
    const lines = spokenLines({ guests: ["Sara", "علی"], place: { city: "Tehran", floor: 2 }, steps: [{ at: "a" }, { at: "b" }] }, "en", en);
    expect(lines.map((line) => [line.depth, line.label, line.value])).toEqual([
      [0, "guests", "Sara, علی"],
      [0, "place", ""],
      [1, "city", "Tehran"],
      [1, "floor", "2"],
      [0, "steps", ""],
      [1, "1", ""],
      [2, "at", "a"],
      [1, "2", ""],
      [2, "at", "b"],
    ]);
  });
});
