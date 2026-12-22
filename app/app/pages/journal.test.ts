import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatDate, formatNumber } from "~/lib/i18n";
import App from "~/app.vue";

// The page reaches the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  journalList: vi.fn(),
  journalDaily: vi.fn(),
  exportData: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    journalList: apiMock.journalList,
    journalDaily: apiMock.journalDaily,
    exportData: apiMock.exportData,
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
  },
  errorCode: () => "internal",
}));

const SETUP = {
  settings_file: "",
  settings_file_exists: false,
  model_gateway: { state: "configured" },
  payment_gateway: { state: "configured" },
  identity: { state: "configured" },
  language: "en",
};

/** Local-time Unix seconds, so the day grouping is the test machine's calendar either way. */
function at(day: number, hour: number, minute = 0): number {
  return Math.floor(new Date(2026, 4, day, hour, minute).getTime() / 1000);
}

const ROWS = [
  { id: 0, ts: at(12, 14, 5), kind: "fed" },
  { id: 1, ts: at(12, 9, 2), kind: "sent_to_sleep" },
  { id: 2, ts: at(11, 20, 15), kind: "petted" },
];

const EXPORTED = { path: "/tmp/buddy/exports/buddy-2026-12-14.json" };

/** Local midnights for today and yesterday, matching what the shell reports. */
function localMidnight(daysAgo: number): number {
  const now = new Date();
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo).getTime() / 1000;
}

const EMPTY_DAY = {
  watched: false,
  petted: 0,
  praised: 0,
  treated: 0,
  fed: 0,
  watered: 0,
  played: 0,
  self_fed: 0,
  self_drank: 0,
  napped: 0,
  park: 0,
  taught: [],
};

/** Sets the shared language through the Settings page, as a person would. */
async function setLanguage(label: "English" | "فارسی"): Promise<void> {
  const settings = await mountSuspended(App, { route: "/settings" });
  await flushPromises();
  const radio = settings.findAll("button[role='radio']").find((r) => r.text() === label);
  expect(radio).toBeDefined();
  await radio!.trigger("click");
  await flushPromises();
  settings.unmount();
}

beforeEach(() => {
  vi.clearAllMocks();
  apiMock.setupInfo.mockResolvedValue(SETUP);
  apiMock.journalList.mockResolvedValue(ROWS);
  apiMock.journalDaily.mockResolvedValue([]);
  apiMock.exportData.mockResolvedValue(EXPORTED);
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("Journal", () => {
  it("asks for the last sixty events and renders every one", async () => {
    const rows = Array.from({ length: 60 }, (_, index) => ({
      id: index,
      ts: at(12, 22) - index * 3_600,
      kind: index % 2 === 0 ? "petted" : "praised",
    }));
    apiMock.journalList.mockResolvedValue(rows);

    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    expect(apiMock.journalList).toHaveBeenCalledWith(60);
    expect(wrapper.findAll(".day li")).toHaveLength(60);

    wrapper.unmount();
  });

  it("groups the events by day, each kind in plain words and the time in the reader's digits", async () => {
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    const days = wrapper.findAll(".day");
    expect(days).toHaveLength(2);
    // The person's calendar, through the shared date formatter.
    expect(days[0]!.find("h3").text()).toBe(formatDate("en", ROWS[0]!.ts));
    expect(days[1]!.find("h3").text()).toBe(formatDate("en", ROWS[2]!.ts));

    const text = wrapper.text();
    expect(text).toContain("You fed him");
    expect(text).toContain("You sent him to sleep");
    expect(text).toContain("You petted him");
    // The clock, literally: two-digit hours and minutes in the reader's digits.
    expect(text).toContain("14:05");
    expect(text).toContain("20:15");
    // The core's raw kind never reaches the interface.
    expect(text).not.toContain("sent_to_sleep");

    wrapper.unmount();
  });

  it("states the retention policy in one line, with the locale's digits", async () => {
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("last 5,000 events");
    expect(text).toContain(formatNumber("en", 5_000));

    wrapper.unmount();
  });

  it("shows a neutral word for a kind this version does not know, never the raw key", async () => {
    apiMock.journalList.mockResolvedValue([{ id: 0, ts: at(12, 14, 5), kind: "future_kind" }]);

    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Something happened");
    expect(text).not.toContain("future_kind");

    wrapper.unmount();
  });

  it("exports everything and shows where it was saved", async () => {
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    // The polite region is in the page before the export runs, so its result is announced.
    const live = wrapper.find(".export [aria-live='polite']");
    expect(live.exists()).toBe(true);
    expect(live.text()).toBe("");

    await wrapper.find(".export button").trigger("click");
    await flushPromises();

    expect(apiMock.exportData).toHaveBeenCalledTimes(1);
    expect(wrapper.find(".saved").text()).toContain(EXPORTED.path);
    // The written path reaches the persistent polite region.
    expect(wrapper.find(".export [aria-live='polite']").text()).toContain(EXPORTED.path);
    expect(wrapper.find(".export [role='alert']").exists()).toBe(false);

    wrapper.unmount();
  });

  it("says the export failed, and leaves the action usable", async () => {
    apiMock.exportData.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    await wrapper.find(".export button").trigger("click");
    await flushPromises();

    // The failure is the export result: announced politely, and stated on the page.
    const words = "The export could not be written. Try again in a moment.";
    expect(wrapper.find(".export [aria-live='polite']").text()).toBe(words);
    expect(wrapper.find(".export .warn").text()).toBe(words);
    expect(wrapper.find(".export button").attributes("disabled")).toBeUndefined();

    wrapper.unmount();
  });

  it("keeps the announced path left-to-right and hides the duplicate visible result", async () => {
    apiMock.exportData.mockResolvedValue(EXPORTED);
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();
    await wrapper.find(".export button").trigger("click");
    await flushPromises();

    const live = wrapper.find(".export [aria-live='polite']");
    expect(live.text()).toContain(EXPORTED.path);
    // The path keeps its left-to-right direction in the announcement.
    expect(live.find("span[dir='ltr']").text()).toBe(EXPORTED.path);
    expect(wrapper.find(".export .saved").attributes("aria-hidden")).toBe("true");
    wrapper.unmount();
  });

  it("shows the empty state when he has lived nothing yet", async () => {
    apiMock.journalList.mockResolvedValue([]);

    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    expect(wrapper.text()).toContain("Nothing has happened yet.");
    expect(wrapper.findAll(".day")).toHaveLength(0);

    wrapper.unmount();
  });

  it("says a failed journal read failed, instead of staying on loading", async () => {
    apiMock.journalList.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("His journal could not be read. Try again in a moment.");
    expect(text).not.toContain("Loading…");

    wrapper.unmount();
  });

  it("shows the labels and digits in Persian, right to left", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });

    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const text = wrapper.text();
    expect(text).toContain("دفترچه");
    expect(text).toContain("به او غذا دادید");
    expect(text).toContain("نوازشش کردید");
    expect(text).toContain(formatNumber("fa", 5_000));
    expect(text).toContain("۱۴:۰۵");
    expect(text).toMatch(/[۰-۹]/);
    expect(text).not.toContain("You fed him");
    wrapper.unmount();

    await setLanguage("English");
  });
  it("tells today in his own words from the day's counts and taught words", async () => {
    const today = localMidnight(0);
    const yesterday = localMidnight(1);
    apiMock.journalDaily.mockResolvedValue([
      {
        ...EMPTY_DAY,
        day: today,
        watched: true,
        petted: 2,
        fed: 1,
        played: 1,
        napped: 2,
        park: 1,
        taught: [{ cue: "invoice", trick: "sit" }],
      },
      { ...EMPTY_DAY, day: yesterday },
    ]);
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    expect(apiMock.journalDaily).toHaveBeenCalledWith(7);
    const daily = wrapper.find(".card.daily");
    expect(daily.text()).toContain("In his own words");
    expect(daily.text()).toContain("No model was asked");
    const lines = daily.findAll(".daily-line").map((line) => line.text());
    expect(lines[0]).toBe(
      "Today I guarded your desk, went to the park, took 2 naps, had a meal from you, played with you, got 2 pats from you, and learned that “invoice” means Sit.",
    );
    expect(lines[1]).toBe("That day I had a quiet day by your desk.");
    // The date headings use the reader's calendar.
    expect(daily.findAll("h3").map((heading) => heading.text())).toEqual([formatDate("en", today), formatDate("en", yesterday)]);
    wrapper.unmount();
  });

  it("writes the daily line in Persian with Persian digits", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.journalDaily.mockResolvedValue([
      {
        ...EMPTY_DAY,
        day: localMidnight(0),
        watched: true,
        petted: 2,
        napped: 2,
        taught: [{ cue: "invoice", trick: "sit" }],
      },
    ]);
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const daily = wrapper.find(".card.daily");
    expect(daily.text()).toContain("به زبان خودش");
    const line = daily.find(".daily-line").text();
    expect(line).toContain("امروز کنار میزت نگهبانی دادم، ۲ چرت زدم، از تو ۲ نوازش گرفتم و یاد گرفتم که «invoice» یعنی");
    expect(line).toMatch(/[۰-۹]/);
    expect(line).not.toContain("Today I");
    wrapper.unmount();
    await setLanguage("English");
  });

  it("says the daily lines failed without breaking the rest of the journal", async () => {
    apiMock.journalDaily.mockRejectedValue({ code: "internal" });
    const wrapper = await mountSuspended(App, { route: "/journal" });
    await flushPromises();

    expect(wrapper.find(".card.daily [role='alert']").text()).toBe("His days could not be read. Try again in a moment.");
    expect(wrapper.text()).toContain("You fed him");
    wrapper.unmount();
  });

});
