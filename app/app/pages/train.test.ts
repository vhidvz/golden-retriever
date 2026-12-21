import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatPercent } from "~/lib/i18n";
import App from "~/app.vue";

// The page reaches the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  rename: vi.fn(),
  trainingState: vi.fn(),
  trainingTeach: vi.fn(),
  trainingHear: vi.fn(),
  trainingForget: vi.fn(),
  trainingFeedback: vi.fn(),
  memoriesList: vi.fn(),
  memoryForget: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    rename: apiMock.rename,
    trainingState: apiMock.trainingState,
    trainingTeach: apiMock.trainingTeach,
    trainingHear: apiMock.trainingHear,
    trainingForget: apiMock.trainingForget,
    trainingFeedback: apiMock.trainingFeedback,
    memoriesList: apiMock.memoriesList,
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

const STATUS = {
  state: { name: "Rex" },
  needs: {},
  asleep_by_user: false,
  show_desktop_dog: false,
  data_dir: "/tmp/buddy",
};

/** The two tricks the test needs; a real state carries all sixteen. */
const TRICKS = [
  { id: "sit", name: "Sit", cue: "sit" },
  { id: "roll_over", name: "Roll over", cue: "roll over" },
];

/** One instinct row (the raw snake_case cue) and one taught row (the person's own words). */
const TRAINING = {
  known: [
    { cue: "roll_over", trick: "roll_over", strength: 0.35, source: "instinct", rewards: 0, corrections: 0 },
    { cue: "bang", trick: "sit", strength: 0.55, source: "taught", rewards: 2, corrections: 1 },
  ],
  tricks: TRICKS,
};

const MEMORIES = [
  { id: 7, ts: Math.floor(Date.now() / 1000) - 3 * 86_400, text: "I prefer working late.", language: "en", source: "told" },
];

/** What the core answered to a feedback button. */
function outcome(message: string, over: Record<string, unknown> = {}) {
  return { heard: { kind: "praise" }, trick: null, strength: null, memory: null, message, ...over };
}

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
  apiMock.lifeStatus.mockResolvedValue(STATUS);
  apiMock.rename.mockResolvedValue(STATUS);
  apiMock.trainingState.mockResolvedValue(TRAINING);
  apiMock.trainingTeach.mockResolvedValue(TRAINING);
  apiMock.trainingHear.mockResolvedValue(outcome("obeyed", { heard: { kind: "cue", detail: "bang" }, trick: "sit", strength: 0.55 }));
  apiMock.trainingForget.mockResolvedValue(TRAINING);
  apiMock.trainingFeedback.mockResolvedValue(outcome("praised"));
  apiMock.memoriesList.mockResolvedValue(MEMORIES);
  apiMock.memoryForget.mockResolvedValue(true);
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("Train", () => {
  it("lists what he knows with friendly cue and trick names, strength and source", async () => {
    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    const rows = wrapper.findAll(".known li");
    expect(rows).toHaveLength(2);

    const text = wrapper.text();
    // The friendly names for both the cue and the trick it maps to.
    expect(text).toContain("Roll over");
    expect(text).toContain("Sit");
    // The strength in the reader's digits, and the source word.
    expect(text).toContain(formatPercent("en", 0.35));
    expect(text).toContain(formatPercent("en", 0.55));
    expect(text).toContain("Instinct");
    expect(text).toContain("Taught");
    // The internal snake_case token never reaches the interface.
    expect(text).not.toContain("roll_over");

    wrapper.unmount();
  });

  it("offers Forget only on a taught row, and forgetting sends the raw cue", async () => {
    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    const rows = wrapper.findAll(".known li");
    const instinct = rows.find((row) => row.text().includes("Roll over"))!;
    const taught = rows.find((row) => row.text().includes("bang"))!;
    expect(instinct.findAll("button").some((button) => button.text() === "Forget")).toBe(false);

    const forget = taught.findAll("button").find((button) => button.text() === "Forget");
    expect(forget).toBeDefined();
    await forget!.trigger("click");
    await flushPromises();

    // The raw key goes to the command; the friendly name never does.
    expect(apiMock.trainingForget).toHaveBeenCalledWith("bang");

    wrapper.unmount();
  });

  it("teaches a cue to a chosen trick and says what changed", async () => {
    apiMock.trainingTeach.mockResolvedValue({
      known: [
        ...TRAINING.known,
        { cue: "bang", trick: "roll_over", strength: 0.55, source: "taught", rewards: 0, corrections: 0 },
      ],
      tricks: TRICKS,
    });

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    await wrapper.find(".teach select").setValue("roll_over");
    await wrapper.find(".teach input").setValue("Bang!");
    await wrapper.find(".teach").trigger("submit");
    await flushPromises();

    expect(apiMock.trainingTeach).toHaveBeenCalledWith("Bang!", "roll_over");
    // Teaching alone does not arm feedback: the cue is heard right after, so praise reaches it.
    expect(apiMock.trainingHear).toHaveBeenCalledWith("Bang!");
    const note = wrapper.find(".teach-note").text();
    expect(note).toContain("Bang!");
    expect(note).toContain("Roll over");

    wrapper.unmount();
  });

  it("arms the cue it just taught, so the next praise changes its strength", async () => {
    apiMock.trainingTeach.mockResolvedValue(TRAINING);
    apiMock.trainingHear.mockResolvedValue(
      outcome("obeyed", { heard: { kind: "cue", detail: "bang" }, trick: "sit", strength: 0.55 }),
    );
    apiMock.trainingFeedback.mockResolvedValue(outcome("praised", { trick: "sit", strength: 0.62 }));

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    await wrapper.find(".teach select").setValue("sit");
    await wrapper.find(".teach input").setValue("Bang!");
    await wrapper.find(".teach").trigger("submit");
    await flushPromises();

    // The hear is what sets the core's last cue; without it the feedback would act on nothing.
    expect(apiMock.trainingHear).toHaveBeenCalledWith("Bang!");

    await wrapper.findAll(".feedback button")[0]!.trigger("click");
    await flushPromises();

    expect(apiMock.trainingFeedback).toHaveBeenLastCalledWith("praise");
    const note = wrapper.find(".feedback-note").text();
    expect(note).toContain("He took the praise.");
    expect(note).toContain("Sit");
    expect(note).toContain(formatPercent("en", 0.62));

    wrapper.unmount();
  });

  it("does not claim the cue was learned when he could not be called to hear it", async () => {
    apiMock.trainingTeach.mockResolvedValue(TRAINING);
    apiMock.trainingHear.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    await wrapper.find(".teach select").setValue("sit");
    await wrapper.find(".teach input").setValue("Bang!");
    await wrapper.find(".teach").trigger("submit");
    await flushPromises();

    // No success note: the feedback loop was not armed, so the teach is not finished.
    expect(wrapper.find(".teach-note").exists()).toBe(false);
    expect(wrapper.find("[role='alert']").exists()).toBe(true);

    wrapper.unmount();
  });

  it("gives the five kinds of feedback with the right kind", async () => {
    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    const buttons = wrapper.findAll(".feedback button");
    expect(buttons.map((button) => button.text())).toEqual(["Praise", "Treat", "Correct", "Quiet", "Stop"]);

    const kinds = ["praise", "treat", "correct", "quiet", "stop"];
    for (const [index, kind] of kinds.entries()) {
      await buttons[index]!.trigger("click");
      await flushPromises();
      expect(apiMock.trainingFeedback).toHaveBeenLastCalledWith(kind);
    }

    wrapper.unmount();
  });

  it("shows what the feedback changed, in plain words", async () => {
    apiMock.trainingFeedback.mockResolvedValue(outcome("praised", { trick: "sit", strength: 0.62 }));

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    await wrapper.findAll(".feedback button")[0]!.trigger("click");
    await flushPromises();

    const note = wrapper.find(".feedback-note").text();
    expect(note).toContain("He took the praise.");
    expect(note).toContain("Sit");
    expect(note).toContain(formatPercent("en", 0.62));

    wrapper.unmount();
  });

  it("lists his memories and forgets one", async () => {
    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    expect(wrapper.find(".memories").text()).toContain("I prefer working late.");
    await wrapper.find(".memories button").trigger("click");
    await flushPromises();

    expect(apiMock.memoryForget).toHaveBeenCalledWith(7);
    // The last memory is gone, so the empty state takes the list's place.
    expect(wrapper.find(".memories").exists()).toBe(false);
    expect(wrapper.text()).not.toContain("I prefer working late.");
    expect(wrapper.text()).toContain("Nothing to remember yet.");

    wrapper.unmount();
  });

  it("says a failed memories read failed, instead of staying on loading", async () => {
    apiMock.memoriesList.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("His memories could not be read. Try again in a moment.");
    expect(wrapper.find("[role='alert']").exists()).toBe(true);
    // The failure replaces the loading branch; the rest of the page is still there.
    expect(text).not.toContain("Loading…");
    expect(wrapper.find(".teach").exists()).toBe(true);

    wrapper.unmount();
  });

  it("says a failed training read with role=alert instead of staying on loading", async () => {
    apiMock.trainingState.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    const alert = wrapper.find("[role='alert']");
    expect(alert.exists()).toBe(true);
    expect(alert.text()).toBe("His training could not be read. Try again in a moment.");
    expect(wrapper.text()).not.toContain("Loading…");

    wrapper.unmount();
  });

  // The list holds only what the shell sends; the dead "no words yet" copy was removed
  // because every trick always carries an instinct row in the real core.
  it("stays usable when he knows and remembers nothing", async () => {
    apiMock.trainingState.mockResolvedValue({ known: [], tricks: TRICKS });
    apiMock.memoriesList.mockResolvedValue([]);

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    const text = wrapper.text();
    expect(wrapper.findAll(".known li")).toHaveLength(0);
    expect(text).not.toContain("He has not learned any words yet.");
    expect(text).toContain("Nothing to remember yet.");
    // The teach session stays usable with nothing known.
    expect(wrapper.find(".teach").exists()).toBe(true);

    wrapper.unmount();
  });

  it("renames him through the existing command", async () => {
    apiMock.rename.mockResolvedValue({ ...STATUS, state: { ...STATUS.state, name: "Buddy" } });

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();
    expect(wrapper.text()).toContain("Rex");

    await wrapper.find(".name-form input").setValue("Buddy");
    await wrapper.find(".name-form").trigger("submit");
    await flushPromises();

    expect(apiMock.rename).toHaveBeenCalledWith("Buddy");
    expect(wrapper.text()).toContain("Buddy");

    wrapper.unmount();
  });

  it("shows the labels and digits in Persian, right to left", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });

    const wrapper = await mountSuspended(App, { route: "/train" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const text = wrapper.text();
    expect(text).toContain("آموزش");
    expect(text).toContain("غلت بزن");
    expect(text).toContain("غریزی");
    expect(text).toContain(formatPercent("fa", 0.35));
    expect(text).toMatch(/[۰-۹]/);
    expect(text).not.toContain("Instinct");
    wrapper.unmount();

    await setLanguage("English");
  });
});
