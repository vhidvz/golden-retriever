import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";

// The panel talks to the Tauri commands only through `~/lib/api`; the sidebar test never
// needs the real bridge, so the commands are stubbed with the smallest shape the pages touch.
const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  lifeAction: vi.fn(),
  rename: vi.fn(),
  aiOverview: vi.fn(),
  noticesList: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    lifeAction: apiMock.lifeAction,
    rename: apiMock.rename,
    aiOverview: apiMock.aiOverview,
    noticesList: apiMock.noticesList,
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
    load: 0,
  },
  needs: { fatigue: 0.1, hunger: 0.2, thirst: 0.3, boredom: 0.4, social: 0.5, itch: 0.6, stiffness: 0.7 },
  asleep_by_user: false,
  show_desktop_dog: false,
  data_dir: "/tmp/buddy",
};

/** The sidebar links, in the order the person reads them. */
function sidebarLinks(wrapper: VueWrapper) {
  return wrapper.findAll("nav.sidebar a");
}

/** A link's destination, without the hash the panel's routing mode puts in front of it. */
function href(link: { attributes(name: string): string | undefined }): string {
  return (link.attributes("href") ?? "").replace(/\/?#(?=\/)/, "");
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
  apiMock.noticesList.mockResolvedValue({ notices: [], unread: 0, quiet: false });
  apiMock.setLanguage.mockResolvedValue(undefined);
  // The Talk page reads the routes and models when it mounts; the sidebar test needs no more.
  apiMock.aiOverview.mockResolvedValue({
    local: { url: "", running: false, version: null, models: [] },
    gateway: { setup: { state: "configured" }, state: "configured", models: [] },
    signed_in: false,
    routes: {
      local: { state: "blocked", blocker: "local_runtime_not_running" },
      time_pass: { state: "blocked", blocker: "not_signed_in" },
      metered: { state: "blocked", blocker: "not_signed_in" },
    },
  });
});

describe("The sidebar", () => {
  it("lists the thirteen pages in order, each pointing at its route", async () => {
    const wrapper = await mountSuspended(App, { route: "/" });
    await flushPromises();

    const links = sidebarLinks(wrapper);
    expect(links.map((link) => link.text())).toEqual([
      "Home",
      "Notices",
      "Talk",
      "Train",
      "Journal",
      "About you",
      "Senses",
      "Skills",
      "Workflows",
      "Connected apps",
      "Models",
      "Account",
      "Settings",
    ]);
    expect(links.map(href)).toEqual(["/", "/notices", "/talk", "/train", "/journal", "/about", "/senses", "/skills", "/workflows", "/apps", "/models", "/account", "/settings"]);
    // The thirteen links are read in three groups without changing their order.
    expect(wrapper.findAll("nav.sidebar .nav-group").map((group) => group.text())).toEqual([
      "With him",
      "On your desktop",
      "Models and account",
    ]);

    wrapper.unmount();
  });

  it("marks the page the person is on as current", async () => {
    const home = await mountSuspended(App, { route: "/" });
    await flushPromises();
    expect(sidebarLinks(home).filter((link) => link.attributes("aria-current") === "page").map((link) => link.text())).toEqual([
      "Home",
    ]);
    home.unmount();

    const talk = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    expect(sidebarLinks(talk).filter((link) => link.attributes("aria-current") === "page").map((link) => link.text())).toEqual([
      "Talk",
    ]);
    talk.unmount();
  });

  it("shows the Persian labels after the language is switched", async () => {
    await setLanguage("فارسی");

    const wrapper = await mountSuspended(App, { route: "/" });
    await flushPromises();
    expect(sidebarLinks(wrapper).map((link) => link.text())).toEqual([
      "خانه",
      "اعلان‌ها",
      "گفتگو",
      "آموزش",
      "دفترچه",
      "دربارهٔ تو",
      "حس‌ها",
      "مهارت‌ها",
      "روال‌ها",
      "برنامه‌های متصل",
      "مدل‌ها",
      "حساب",
      "تنظیمات",
    ]);
    expect(wrapper.findAll("nav.sidebar .nav-group").map((group) => group.text())).toEqual([
      "با او",
      "روی رایانه",
      "مدل‌ها و حساب",
    ]);
    wrapper.unmount();

    await setLanguage("English");
  });
});
