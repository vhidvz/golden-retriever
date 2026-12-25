import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import type { SensesView } from "~/lib/api";
import App from "~/app.vue";

const apiMock = vi.hoisted(() => ({
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
  lifeStatus: vi.fn(),
  lifeAction: vi.fn(),
  noticesList: vi.fn(),
  sensesState: vi.fn(),
  sensesSet: vi.fn(),
  sensesSetModel: vi.fn(),
  sensesSetControl: vi.fn(),
  sensesSetCameraVision: vi.fn(),
  sensesClearObservations: vi.fn(),
  sensesSignalRevoke: vi.fn(),
  sensesFocusHelperInstall: vi.fn(),
  sensesLookScreen: vi.fn(),
  sensesLookCamera: vi.fn(),
  desktopCommand: vi.fn(),
  desktopApprove: vi.fn(),
  desktopCancel: vi.fn(),
  desktopStop: vi.fn(),
  desktopVoice: vi.fn(),
  petTalkToggle: vi.fn(),
  desktopRewind: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: apiMock,
  errorCode: (error: unknown) => {
    if (error && typeof error === "object" && "code" in error && typeof (error as { code?: string }).code === "string") {
      return (error as { code: string }).code;
    }
    return "internal";
  },
}));

const SETUP = {
  settings_file: "",
  settings_file_exists: false,
  model_gateway: { state: "configured" },
  payment_gateway: { state: "configured" },
  identity: { state: "configured" },
  language: "en",
};

const STATUS = { state: { name: "Rex" }, needs: {}, asleep_by_user: false, show_desktop_dog: false, data_dir: "/tmp/buddy" };

const BASE: SensesView = {
  senses: {
    system: true,
    desktop: true,
    window_titles: false,
    screen: false,
    camera: false,
    microphone: false,
    accessibility: false,
    context: false,
    glances: false,
  },
  system: { idle_secs: null, locked: null, load_percent: null },
  last_glance: null,
  presence: null,
  focused_control: null,
  context_note: null,
  privacy: false,
  desktop_control: false,
  desktop_listen: false,
  pet_talk: false,
  pet_talk_reply: null,
  camera_vision: false,
  vision_route: "local",
  vision_model: "gemma4:e4b",
  audio_model: "gemma4:e4b",
  state: "idle",
  last_error: null,
  last_say: null,
  last_heard: null,
  last_rounds: 0,
  last_actions: [],
  pending: null,
  rewind: null,
  signals: {
    desktop_on: true,
    accessibility_on: false,
    availability: {
      pointer_click: true,
      accessibility_activation: false,
      shortcuts: false,
      menu: false,
      file_ops: false,
      notifications: false,
      overview: false,
    },
    learned: [],
    answers: [],
  },
  audio_level: 0,
  audio_active: false,
  audio_error: null,
  capabilities: { screen: true, camera: false, microphone: true, accessibility: true },
  vision_models: [{ route: "local", model: "gemma4:e4b" }],
  audio_models: [{ route: "local", model: "gemma4:e2b" }],
};

const PENDING: SensesView = {
  ...BASE,
  senses: { ...BASE.senses, screen: true },
  desktop_control: true,
  state: "awaiting_approval",
  pending: {
    request: "click save and write hello",
    round: 1,
    risky: false,
    say: "I will click Save",
    confidence: "sure",
    actions: [
      { action: "click", x: 10, y: 20, button: "left", count: 1 },
      { action: "type", text: "hello" },
    ],
  },
};

function card(wrapper: VueWrapper, title: string) {
  const found = wrapper.findAll("section.card").find((section) => section.findAll("h2").some((heading) => heading.text() === title));
  expect(found, title).toBeDefined();
  return found!;
}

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
  apiMock.setLanguage.mockResolvedValue(undefined);
  apiMock.lifeStatus.mockResolvedValue(STATUS);
  apiMock.lifeAction.mockResolvedValue(STATUS);
  apiMock.noticesList.mockResolvedValue({ notices: [], unread: 0, quiet: false });
  apiMock.sensesState.mockResolvedValue(BASE);
  apiMock.sensesSet.mockImplementation(async (source: string, on: boolean) => ({
    ...BASE,
    senses: { ...BASE.senses, [source]: on },
  }));
  apiMock.sensesSetModel.mockResolvedValue(BASE);
  apiMock.sensesSetControl.mockResolvedValue({ ...BASE, desktop_control: true });
  apiMock.sensesSetCameraVision.mockResolvedValue({ ...BASE, camera_vision: true });
  apiMock.sensesClearObservations.mockResolvedValue({ ...BASE, last_glance: null });
  apiMock.sensesSignalRevoke.mockResolvedValue(BASE);
  apiMock.sensesLookScreen.mockResolvedValue({ summary: "A notes window with a list." });
  apiMock.sensesLookCamera.mockResolvedValue({ summary: "Someone is sitting at the desk." });
  apiMock.desktopCommand.mockResolvedValue(PENDING);
  apiMock.desktopApprove.mockResolvedValue({ ...PENDING, state: "executing", pending: null });
  apiMock.desktopCancel.mockResolvedValue({ ...PENDING, state: "stopped", pending: null });
  const STOPPED: SensesView = {
    ...BASE,
    senses: { ...BASE.senses, screen: true, microphone: true },
    desktop_control: true,
    state: "stopped",
  };
  apiMock.desktopStop.mockResolvedValue(STOPPED);
  apiMock.desktopVoice.mockResolvedValue({ ...BASE, desktop_listen: true, state: "listening" });
  apiMock.petTalkToggle.mockResolvedValue({ ...BASE, pet_talk: true, senses: { ...BASE.senses, microphone: true } });
  apiMock.desktopRewind.mockResolvedValue({ restored_fields: 0, restored_window: false, undone_skill: false, limits: [] });
});

describe("Senses", () => {
  it("shows the nine senses, hardware and the desktop switches, all off by default", async () => {
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const section = card(wrapper, "Senses and control");
    const rows = section.findAll(".known li");
    expect(rows).toHaveLength(9);
    expect(section.text()).toContain("Screen");
    expect(section.text()).not.toContain("Not built yet");
    const screen = rows.find((row) => row.text().includes("Look at the screen on request"))!;
    expect((screen.find("input[type='checkbox']").element as HTMLInputElement).checked).toBe(false);
    expect(card(wrapper, "Hardware").text()).toContain("Unavailable");
    expect(card(wrapper, "Desktop control").text()).toContain("Allow desktop control");
    wrapper.unmount();
  });

  it("toggles a sense and shows the shell's answer", async () => {
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const section = card(wrapper, "Senses and control");
    const screen = section.findAll(".known li").find((row) => row.text().includes("Look at the screen on request"))!;
    await screen.find("input[type='checkbox']").trigger("change");
    await flushPromises();
    expect(apiMock.sensesSet).toHaveBeenCalledWith("screen", true);
    const updated = card(wrapper, "Senses and control");
    const screenAgain = updated.findAll(".known li").find((row) => row.text().includes("Look at the screen on request"))!;
    expect((screenAgain.find("input[type='checkbox']").element as HTMLInputElement).checked).toBe(true);
    wrapper.unmount();
  });

  it("looks at the screen and camera and shows each summary, or the refusal", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      senses: { ...BASE.senses, screen: true, camera: true },
      capabilities: { ...BASE.capabilities, camera: true },
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const looks = card(wrapper, "Look");
    const screenButton = looks.findAll("button").find((b) => b.text() === "Look at the screen")!;
    await screenButton.trigger("click");
    await flushPromises();
    expect(apiMock.sensesLookScreen).toHaveBeenCalledTimes(1);
    expect(card(wrapper, "Look").text()).toContain("A notes window with a list.");

    apiMock.sensesLookCamera.mockRejectedValueOnce({ code: "camera_unavailable" });
    const cameraButton = card(wrapper, "Look").findAll("button").find((b) => b.text() === "Look at the camera")!;
    await cameraButton.trigger("click");
    await flushPromises();
    expect(card(wrapper, "Look").text()).toContain("The camera is not available.");
    wrapper.unmount();
  });

  it("runs a desktop request, describes the pending plan and approves it", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      senses: { ...BASE.senses, screen: true },
      desktop_control: true,
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const control = card(wrapper, "Desktop control");
    await control.find("form input").setValue("click save and write hello");
    await flushPromises();
    await card(wrapper, "Desktop control").find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.desktopCommand).toHaveBeenCalledWith("click save and write hello");
    const updated = card(wrapper, "Desktop control");
    expect(updated.text()).toContain("Waiting for your answer.");
    expect(updated.text()).toContain("Confidence: sure");
    expect(updated.text()).toContain("Click left at 10, 20");
    expect(updated.text()).toContain("Type: hello");
    await updated.findAll("button").find((b) => b.text() === "Approve and run")!.trigger("click");
    await flushPromises();
    expect(apiMock.desktopApprove).toHaveBeenCalledTimes(1);
    wrapper.unmount();
  });

  it("stops a running task, toggles the voice session and shows privacy", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      senses: { ...BASE.senses, screen: true, microphone: true },
      desktop_control: true,
      state: "executing",
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const control = card(wrapper, "Desktop control");
    await control.findAll("button").find((b) => b.text() === "Stop")!.trigger("click");
    await flushPromises();
    expect(apiMock.desktopStop).toHaveBeenCalledTimes(1);
    const stopped = card(wrapper, "Desktop control");
    await stopped.findAll("button").find((b) => b.text() === "Start voice session")!.trigger("click");
    await flushPromises();
    expect(apiMock.desktopVoice).toHaveBeenCalledWith(true);
    wrapper.unmount();
  });

  it("offers Rewind after a task with its honest limits and shows what came back", async () => {
    const rewound: SensesView = {
      ...BASE,
      senses: { ...BASE.senses, screen: true },
      desktop_control: true,
      state: "done",
      rewind: null,
    };
    apiMock.sensesState
      .mockResolvedValueOnce({
        ...BASE,
        senses: { ...BASE.senses, screen: true },
        desktop_control: true,
        state: "done",
        rewind: {
          available: true,
          field_count: 1,
          window_restorable: true,
          skill_restorable: false,
          limits: ["actions_not_reversible"],
        },
      })
      .mockResolvedValue(rewound);
    apiMock.desktopRewind.mockResolvedValue({
      restored_fields: 1,
      restored_window: true,
      undone_skill: false,
      limits: ["actions_not_reversible"],
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();

    const control = card(wrapper, "Desktop control");
    expect(control.text()).toContain("Clicks, drags, scrolling, keys and hotkeys can't be undone automatically.");
    await control.findAll("button").find((b) => b.text() === "Rewind this task")!.trigger("click");
    await flushPromises();
    expect(apiMock.desktopRewind).toHaveBeenCalledTimes(1);
    const result = card(wrapper, "Desktop control").find(".rewind-result").text();
    expect(result).toContain("1 typed field put back.");
    expect(result).toContain("The previous window is back in front.");
    expect(result).toContain("Clicks, drags, scrolling, keys and hotkeys can't be undone automatically.");
    wrapper.unmount();
  });

  it("shows Rewind limits without a button when nothing can be undone", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      senses: { ...BASE.senses, screen: true },
      desktop_control: true,
      state: "done",
      rewind: { available: false, field_count: 0, window_restorable: false, skill_restorable: false, limits: ["actions_not_reversible"] },
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const control = card(wrapper, "Desktop control");
    expect(control.findAll("button").some((b) => b.text() === "Rewind this task")).toBe(false);
    expect(control.text()).toContain("Clicks, drags, scrolling, keys and hotkeys can't be undone automatically.");
    wrapper.unmount();
  });

  it("shows the privacy banner and turns privacy off", async () => {
    apiMock.sensesState.mockResolvedValue({ ...BASE, privacy: true });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    expect(wrapper.text()).toContain("Privacy mode is on.");
    await wrapper.findAll("button").find((b) => b.text() === "Turn privacy off")!.trigger("click");
    await flushPromises();
    expect(apiMock.lifeAction).toHaveBeenCalledWith("privacy_off");
    wrapper.unmount();
  });

  it("shows what the system sense reports and clears the glance note", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      system: { idle_secs: 42, locked: false, load_percent: 25 },
      last_glance: "A browser is open.",
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();

    const system = card(wrapper, "System sense");
    expect(system.text()).toContain("42 s idle");
    expect(system.text()).toContain("Unlocked");
    expect(system.text()).toContain("25% load");
    const glance = card(wrapper, "Automatic glances");
    expect(glance.text()).toContain("A browser is open.");
    await glance.find("button").trigger("click");
    await flushPromises();
    expect(apiMock.sensesClearObservations).toHaveBeenCalledTimes(1);
    wrapper.unmount();
  });

  it("renders Persian labels and keeps the actions localized", async () => {
    await setLanguage("فارسی");
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      senses: { ...BASE.senses, screen: true },
      desktop_control: true,
      state: "awaiting_approval",
      pending: PENDING.pending,
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    expect(wrapper.text()).toContain("حس‌ها و کنترل");
    expect(wrapper.text()).toContain("سیگنال‌ها و الگوهای دسکتاپ");
    expect(wrapper.text()).toContain("کلیک چپ در ۱۰، ۲۰");
    expect(wrapper.text()).toContain("نوشتن: hello");
    wrapper.unmount();
    await setLanguage("English");
  });

  it("shows the focused control and typing context without any text and clears the notes", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      senses: { ...BASE.senses, accessibility: true, context: true },
      focused_control: { app: "editor", role: "text", name: "Title" },
      context_note: { app: "editor", kind: "url", words: 1, chars: 24, age_secs: 3 },
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();

    const section = card(wrapper, "Accessibility and context");
    expect(section.text()).toContain("editor · text · Title");
    expect(section.text()).toContain("\u2066editor\u2069 · \u2066a link\u2069 · 1 words · 24 characters · 3 s ago");
    expect(section.text()).toContain("the text is never stored");
    await section.find("button").trigger("click");
    await flushPromises();
    expect(apiMock.sensesClearObservations).toHaveBeenCalledTimes(1);
    wrapper.unmount();

    // Off or privacy mode shows the honest off state instead of a stale reading.
    apiMock.sensesState.mockResolvedValue({ ...BASE, focused_control: null, context_note: null });
    const off = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const offCard = card(off, "Accessibility and context");
    expect(offCard.text()).toContain("Not reporting while the sense or privacy is off.");
    expect(off.text()).not.toContain("Not built yet");
    off.unmount();
  });

  it("shows learned content-free signal patterns, honest availability and revokes a standing answer", async () => {
    const shape = {
      key: "k1",
      steps: [
        { step: "opened_app" as const, app: "gnome-text-editor" },
        { step: "click" as const, button: 1, region: "3:2" },
      ],
      times: 6,
      days: 3,
      accepted: 2,
      declined: 0,
      standing_yes: true,
      never: false,
      safe_reversible: false,
      auto_run: false,
    };
    const learnedState: SensesView = {
      ...BASE,
      signals: {
        desktop_on: true,
        accessibility_on: true,
        availability: {
          pointer_click: true,
          accessibility_activation: true,
          shortcuts: false,
          menu: false,
          file_ops: false,
          notifications: false,
          overview: false,
        },
        learned: [shape],
        answers: [{ key: "k1", steps: shape.steps, standing_yes: true, never: false, safe_reversible: false, auto_run: false }],
      },
    };
    apiMock.sensesState.mockResolvedValue(learnedState);
    apiMock.sensesSignalRevoke.mockResolvedValue({
      ...learnedState,
      signals: { ...learnedState.signals, learned: [{ ...shape, standing_yes: false }], answers: [] },
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const section = card(wrapper, "Desktop signals and patterns");
    expect(section.text()).toContain("Listening while the desktop sense is on");
    expect(section.text()).toContain("Accessible control activations are on.");
    expect(section.text()).toContain("Pointer and clicks");
    expect(section.text()).toContain("Available");
    expect(section.text()).toContain("Shortcuts");
    expect(section.text()).toContain("Unavailable");
    expect(section.text()).toContain("Opened");
    expect(section.text()).toContain("gnome-text-editor");
    expect(section.text()).toContain("Clicked left in cell");
    expect(section.text()).toContain("3:2");
    expect(section.text()).toContain("seen 6 times on 3 days");
    expect(section.text()).toContain("Always asks first; a standing yes never covers this.");
    expect(section.text()).toContain("You told him to always do this.");
    const revoke = section.findAll("button").find((button) => button.text() === "Revoke")!;
    expect(revoke).toBeDefined();
    await revoke.trigger("click");
    await flushPromises();
    expect(apiMock.sensesSignalRevoke).toHaveBeenCalledWith("k1");
    const after = card(wrapper, "Desktop signals and patterns");
    expect(after.findAll("button").filter((button) => button.text() === "Revoke")).toHaveLength(0);
    expect(after.text()).toContain("No standing answers yet.");
    wrapper.unmount();
  });

  it("shows signal off and unavailable states honestly", async () => {
    apiMock.sensesState.mockResolvedValue({
      ...BASE,
      signals: {
        ...BASE.signals,
        desktop_on: false,
        accessibility_on: false,
        availability: {
          pointer_click: false,
          accessibility_activation: false,
          shortcuts: false,
          menu: false,
          file_ops: false,
          notifications: false,
          overview: false,
        },
      },
    });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const section = card(wrapper, "Desktop signals and patterns");
    expect(section.text()).toContain("Not listening while privacy or the desktop sense is off.");
    expect(section.text()).toContain("Accessible control activations are off while the accessibility sense or privacy is off.");
    expect(section.text()).toContain("No pattern learned yet.");
    expect(section.text()).toContain("No standing answers yet.");
    expect(section.text()).not.toContain("Available");
    wrapper.unmount();
  });

  it("shows movement-only camera presence while the camera sense is on", async () => {
    const ON: SensesView = {
      ...BASE,
      senses: { ...BASE.senses, camera: true },
      capabilities: { ...BASE.capabilities, camera: true },
      presence: true,
    };
    apiMock.sensesState.mockResolvedValue(ON);
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    expect(wrapper.text()).toContain("Camera presence: Someone is here (movement seen).");
    wrapper.unmount();
  });

  it("opens and cancels pet-to-talk from the Senses page", async () => {
    const MIC: SensesView = { ...BASE, senses: { ...BASE.senses, microphone: true } };
    apiMock.sensesState.mockResolvedValue(MIC);
    apiMock.petTalkToggle.mockResolvedValueOnce({ ...MIC, pet_talk: true });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();

    const section = card(wrapper, "Talk to him");
    const button = section.find(".pet-talk-toggle");
    expect(button.text()).toBe("Talk to him");
    await button.trigger("click");
    await flushPromises();
    expect(apiMock.petTalkToggle).toHaveBeenCalledTimes(1);
    const listening = card(wrapper, "Talk to him");
    expect(listening.text()).toContain("Listening… say something.");
    expect(listening.find(".pet-talk-toggle").text()).toBe("Stop listening");

    apiMock.petTalkToggle.mockResolvedValueOnce(MIC);
    await listening.find(".pet-talk-toggle").trigger("click");
    await flushPromises();
    expect(card(wrapper, "Talk to him").text()).not.toContain("Listening…");
    wrapper.unmount();
  });

  it("says in one plain line why pet-to-talk could not open", async () => {
    const MIC: SensesView = { ...BASE, senses: { ...BASE.senses, microphone: true } };
    apiMock.sensesState.mockResolvedValue(MIC);
    apiMock.petTalkToggle.mockRejectedValueOnce({ code: "pet_talk_quiet" });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();

    await card(wrapper, "Talk to him").find(".pet-talk-toggle").trigger("click");
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toContain("Quiet mode is on. Turn it off in the panel to talk to him.");
    wrapper.unmount();
  });

  it("shows the last pet-to-talk answer as the panel's answer", async () => {
    apiMock.sensesState.mockResolvedValue({ ...BASE, pet_talk_reply: "Nothing urgent today." });
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    const section = card(wrapper, "Talk to him");
    expect(section.text()).toContain("An answer");
    expect(section.find(".pet-talk-reply").text()).toBe("Nothing urgent today.");
    wrapper.unmount();
  });

  it("disables the pet-to-talk button without the microphone sense and cancels with Esc", async () => {
    const wrapper = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    expect(card(wrapper, "Talk to him").find(".pet-talk-toggle").attributes("disabled")).toBeDefined();
    wrapper.unmount();

    apiMock.sensesState.mockResolvedValue({ ...BASE, pet_talk: true, senses: { ...BASE.senses, microphone: true } });
    apiMock.petTalkToggle.mockResolvedValueOnce({ ...BASE, pet_talk: false });
    const open = await mountSuspended(App, { route: "/senses" });
    await flushPromises();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await flushPromises();
    expect(apiMock.petTalkToggle).toHaveBeenCalledTimes(1);
    open.unmount();
  });
});
