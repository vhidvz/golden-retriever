import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatDate, formatNumber, formatPercent } from "~/lib/i18n";
import App from "~/app.vue";

// The page reaches the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  aboutYou: vi.fn(),
  memoryForget: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    aboutYou: apiMock.aboutYou,
    memoryForget: apiMock.memoryForget,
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

/** Local-time Unix seconds, so the date shown is the test machine's calendar either way. */
function at(day: number, hour: number, minute = 0): number {
  return Math.floor(new Date(2026, 4, day, hour, minute).getTime() / 1000);
}

const ABOUT = {
  memories: [{ id: 7, ts: at(12, 14, 5), text: "I work late", language: "en", source: "told" }],
  taught: [{ cue: "bang", trick: "roll_over", strength: 0.55, source: "taught" as const, rewards: 2, corrections: 1 }],
  habits: [
    {
      key: "terminal > editor > browser",
      apps: ["terminal", "editor", "browser"],
      times: 6,
      days: 3,
      accepted: 2,
      declined: 1,
      standing_yes: false,
      never: false,
      last_seen: at(12, 9),
    },
  ],
  routines: [
    {
      id: 1,
      name: "Morning",
      apps: ["terminal", "editor", "docs"],
      steps: 3,
      created_at: at(10, 8),
      last_run: at(12, 8, 30),
      runs: 2,
      successes: 1,
      failures: 1,
      standing_yes: false,
      never: false,
    },
  ],
  together: { days: 14, sessions: 9, pets: 12, name_calls: 5 },
};

const EMPTY = { memories: [], taught: [], habits: [], routines: [], together: { days: 0, sessions: 1, pets: 0, name_calls: 0 } };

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
  apiMock.aboutYou.mockResolvedValue(ABOUT);
  apiMock.memoryForget.mockResolvedValue(true);
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("About you", () => {
  it("shows what he was told and what he noticed, in plain words", async () => {
    const wrapper = await mountSuspended(App, { route: "/about" });
    await flushPromises();

    expect(apiMock.aboutYou).toHaveBeenCalledTimes(1);

    const text = wrapper.text();
    expect(text).toContain("What I know about you");
    // The time together uses the reader's digits.
    expect(text).toContain(
      `You have been together ${formatNumber("en", 14)} days, across ${formatNumber("en", 9)} visits. You have petted him ${formatNumber("en", 12)} times and called his name ${formatNumber("en", 5)} times.`,
    );

    // The memory: the person's own words, the date and a way to forget it.
    expect(text).toContain("I work late");
    expect(text).toContain(formatDate("en", ABOUT.memories[0]!.ts));

    // The noticed habit: the app order in order, the counts and the person's answers.
    expect(text).toContain("terminal → editor → browser");
    expect(text).toContain("seen 6 times on 3 days");
    expect(text).toContain("You said yes 2 times and not now 1 times.");
    // The internal habit key never reaches the page.
    expect(text).not.toContain("terminal > editor > browser");

    // The saved routine: its name, its steps and its replay history.
    expect(text).toContain("Morning");
    expect(text).toContain("3 steps:");
    expect(text).toContain("2 runs · 1 worked · 1 didn't");
    expect(text).toContain("last ran");

    // The taught word: the person's cue, the trick's friendly name and its strength.
    expect(text).toContain("“bang” means Roll over");
    expect(text).toContain(`strength ${formatPercent("en", 0.55)}`);
    // The internal trick id never reaches the page.
    expect(text).not.toContain("roll_over");

    // The privacy note says where the page's knowledge comes from.
    expect(text).toContain("Nothing here comes from your conversations");

    wrapper.unmount();
  });

  it("forgets a memory on request and removes it from the page", async () => {
    const wrapper = await mountSuspended(App, { route: "/about" });
    await flushPromises();

    expect(wrapper.find(".about-memories .memories li").exists()).toBe(true);
    await wrapper.find(".about-memories .forget").trigger("click");
    await flushPromises();

    expect(apiMock.memoryForget).toHaveBeenCalledWith(7);
    expect(wrapper.find(".about-memories .memories li").exists()).toBe(false);
    expect(wrapper.text()).toContain("You haven't asked him to remember anything yet.");
    expect(wrapper.find(".about-memories [role='alert']").exists()).toBe(false);

    wrapper.unmount();
  });

  it("keeps the memory and says why when forgetting fails", async () => {
    apiMock.memoryForget.mockRejectedValue({ code: "internal" });
    const wrapper = await mountSuspended(App, { route: "/about" });
    await flushPromises();

    await wrapper.find(".about-memories .forget").trigger("click");
    await flushPromises();

    expect(wrapper.find(".about-memories .memories li").exists()).toBe(true);
    expect(wrapper.find(".about-memories [role='alert']").text()).toBe("That could not be forgotten. Try again in a moment.");

    wrapper.unmount();
  });

  it("says each section is empty in its own words", async () => {
    apiMock.aboutYou.mockResolvedValue(EMPTY);
    const wrapper = await mountSuspended(App, { route: "/about" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("You haven't asked him to remember anything yet.");
    expect(text).toContain("He hasn't noticed a routine yet.");
    expect(text).toContain("No routines saved yet.");
    expect(text).toContain("He only knows his instinct words so far.");
    expect(wrapper.findAll(".card ul")).toHaveLength(0);

    wrapper.unmount();
  });

  it("says a failed read failed, instead of staying on loading", async () => {
    apiMock.aboutYou.mockRejectedValue({ code: "internal" });
    const wrapper = await mountSuspended(App, { route: "/about" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("What he knows about you could not be read. Try again in a moment.");
    expect(text).not.toContain("Loading…");

    wrapper.unmount();
  });

  it("shows the labels and digits in Persian, right to left", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });

    const wrapper = await mountSuspended(App, { route: "/about" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const text = wrapper.text();
    expect(text).toContain("آنچه از تو می‌دانم");
    expect(text).toContain("آنچه خواستید به یاد بسپارد");
    expect(text).toContain("روال‌هایی که متوجه شده");
    expect(text).toContain("واژه‌هایی که یادش دادید");
    expect(text).toContain(formatNumber("fa", 14));
    expect(text).toMatch(/[۰-۹]/);
    expect(text).not.toContain("What I know about you");
    wrapper.unmount();

    await setLanguage("English");
  });
});
