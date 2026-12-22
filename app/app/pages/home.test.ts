import { describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";

// The panel talks to the Tauri commands only through `~/lib/api`; the pages under test get
// this mock instead of the real IPC bridge.
const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  lifeAction: vi.fn(),
  setupInfo: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    lifeAction: apiMock.lifeAction,
    rename: vi.fn(),
    setupInfo: apiMock.setupInfo,
    setLanguage: vi.fn(),
  },
  errorCode: () => "internal",
}));

const STATUS = {
  state: {
    name: "Rex",
    activity: "stand",
    variant: 0,
    intensity: 0,
    started: 0,
    planned_secs: 0,
    seed: 1,
    x_frac: 0,
    speed_px: 0,
    facing: 0,
    hidden: false,
    privacy: false,
    quiet: false,
    growth: 0,
    scale: 1,
    stage: "puppy",
    age_days: 10,
    size_px: 10,
    valence: 0,
    arousal: 0,
    sleepiness: 0,
    confusion: 0,
    being_dragged: false,
    ducked: false,
    user_here: true,
    food_out: false,
    water_out: false,
    at_park: false,
    load: 0,
  },
  needs: { fatigue: 0.1, hunger: 0.2, thirst: 0.3, boredom: 0.4, social: 0.5, itch: 0.6, stiffness: 0.7 },
  asleep_by_user: false,
  show_desktop_dog: false,
  data_dir: "/tmp/buddy",
};

describe("Home", () => {
  it("puts a failed quiet switch back and shows the error", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "",
      settings_file_exists: false,
      model_gateway: { state: "not_configured" },
      payment_gateway: { state: "not_configured" },
      identity: { state: "not_configured" },
      language: "en",
    });
    apiMock.lifeStatus.mockResolvedValue(STATUS);
    apiMock.lifeAction.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/" });
    await flushPromises();

    const toggles = wrapper.findAll(".toggles input[type='checkbox']");
    expect(toggles).toHaveLength(2);
    const quiet = toggles[0]!;
    expect((quiet.element as HTMLInputElement).checked).toBe(false);

    // A click flips the box natively; the rejected command must put it back.
    await quiet.setValue(true);
    await flushPromises();

    expect(apiMock.lifeAction).toHaveBeenCalledWith("quiet_on");
    expect((quiet.element as HTMLInputElement).checked).toBe(false);
    expect(wrapper.find("[role='alert']").text()).toContain("Something went wrong");

    wrapper.unmount();
  });

  // The redesign: his name is the page's statement, and each need reads in his own words
  // (rested, a little itchy, stiff) rather than as a dashboard percentage.
  it("puts his name first and words each need as a plain signal", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "",
      settings_file_exists: false,
      model_gateway: { state: "not_configured" },
      payment_gateway: { state: "not_configured" },
      identity: { state: "not_configured" },
      language: "en",
    });
    apiMock.lifeStatus.mockResolvedValue(STATUS);

    const wrapper = await mountSuspended(App, { route: "/" });
    await flushPromises();

    expect(wrapper.find("h1").text()).toBe("Rex");
    expect(wrapper.find(".home-now").text()).toBe("He's standing");
    const needs = wrapper.findAll(".needs-ledger li").map((row) => row.text());
    expect(needs).toEqual([
      "Hungerfull",
      "Thirstwatered",
      "Tirednessrested",
      "Boredomrestless",
      "Wants companywould like company",
      "Itcha little itchy",
      "Stiffnessstiff",
    ]);
    expect(wrapper.find("meter").attributes("aria-label")).toBe("Hunger: full");
    expect(wrapper.find(".needs-ledger").text()).not.toMatch(/[0-9]+%/);
    wrapper.unmount();
  });

  it("says he is at the park while he is out on his own", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "",
      settings_file_exists: false,
      model_gateway: { state: "not_configured" },
      payment_gateway: { state: "not_configured" },
      identity: { state: "not_configured" },
      language: "en",
    });
    apiMock.lifeStatus.mockResolvedValue({ ...STATUS, state: { ...STATUS.state, at_park: true } });

    const wrapper = await mountSuspended(App, { route: "/" });
    await flushPromises();
    expect(wrapper.find(".home-now").text()).toBe("He's at the park");
    // The care buttons still call him home.
    await wrapper.findAll(".care-actions button").find((button) => button.text() === "Pet")!.trigger("click");
    await flushPromises();
    expect(apiMock.lifeAction).toHaveBeenCalledWith("pet");
    wrapper.unmount();
  });

  // D-039: with the desktop dog off, the hide/show action would change nothing on screen,
  // so the panel does not offer it; turning the setting on brings the action back.
  it("offers the hide/show action only while the desktop dog is on", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "",
      settings_file_exists: false,
      model_gateway: { state: "not_configured" },
      payment_gateway: { state: "not_configured" },
      identity: { state: "not_configured" },
      language: "en",
    });
    apiMock.lifeStatus.mockResolvedValue(STATUS);

    const off = await mountSuspended(App, { route: "/" });
    await flushPromises();
    expect(off.findAll("button").some((button) => button.text() === "Hide")).toBe(false);
    off.unmount();

    apiMock.lifeStatus.mockResolvedValue({ ...STATUS, show_desktop_dog: true });
    const on = await mountSuspended(App, { route: "/" });
    await flushPromises();
    expect(on.findAll("button").some((button) => button.text() === "Hide")).toBe(true);
    on.unmount();
  });
});
