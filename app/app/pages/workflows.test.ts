import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";

// The page reaches the shell only through `~/lib/api`; this mock stands in for the IPC bridge.
const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  noticesList: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
  workflowsState: vi.fn(),
  workflowRecordStart: vi.fn(),
  workflowRecordStop: vi.fn(),
  workflowRecordCancel: vi.fn(),
  workflowSave: vi.fn(),
  workflowUpdate: vi.fn(),
  workflowDelete: vi.fn(),
  workflowReplay: vi.fn(),
  workflowReplayContinue: vi.fn(),
  workflowReplayAbort: vi.fn(),
  workflowDryRun: vi.fn(),
  workflowDraftDismiss: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    noticesList: apiMock.noticesList,
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
    workflowsState: apiMock.workflowsState,
    workflowRecordStart: apiMock.workflowRecordStart,
    workflowRecordStop: apiMock.workflowRecordStop,
    workflowRecordCancel: apiMock.workflowRecordCancel,
    workflowSave: apiMock.workflowSave,
    workflowUpdate: apiMock.workflowUpdate,
    workflowDelete: apiMock.workflowDelete,
    workflowReplay: apiMock.workflowReplay,
    workflowReplayContinue: apiMock.workflowReplayContinue,
    workflowReplayAbort: apiMock.workflowReplayAbort,
    workflowDryRun: apiMock.workflowDryRun,
    workflowDraftDismiss: apiMock.workflowDraftDismiss,
  },
  errorCode: (error: unknown) =>
    error && typeof error === "object" && "code" in error ? String((error as { code: unknown }).code) : "internal",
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

const IDLE = {
  active: false,
  status: "idle",
  workflow_id: null,
  workflow_name: null,
  step_index: 0,
  total_steps: 0,
  current: null,
  error: null,
  dry_run: false,
};

const WORKFLOWS = [
  {
    id: 1,
    name: "Morning",
    apps: ["terminal", "editor"],
    steps: [
      { kind: "open_app", app: "terminal" },
      { kind: "manual", app: "editor", note: "Open today's notes" },
    ],
    created_at: 1_700_000_000,
    last_run: 1_700_000_100,
    runs: 2,
    successes: 1,
    failures: 1,
    standing_yes: false,
    never: false,
    context: { start_app: "terminal", apps: ["terminal", "editor"] },
    outcome: { app: "editor", check_foreground: true },
    history: [
      { ts: 1_700_000_100, ok: true, error: null },
      { ts: 1_700_000_200, ok: false, error: "stopped" },
    ],
  },
  {
    id: 2,
    name: "Writing",
    apps: ["browser", "editor"],
    steps: [
      { kind: "open_app", app: "browser" },
      { kind: "open_app", app: "editor" },
    ],
    created_at: 1_700_000_200,
    last_run: null,
    runs: 0,
    successes: 0,
    failures: 0,
    standing_yes: false,
    never: false,
    context: { start_app: "browser", apps: ["browser", "editor"] },
    outcome: { app: "editor", check_foreground: true },
    history: [],
  },
];

const VIEW = { workflows: WORKFLOWS, drafts: [], recording: null, replay: IDLE };

const DRAFT = {
  id: 3,
  steps: [
    { kind: "open_app", app: "browser" },
    { kind: "type_text", app: "browser", frame: "Invoices", role: "text", name: "Reference", text: "" },
  ],
  created_at: 1_700_000_300,
};

function card(wrapper: VueWrapper, heading: string) {
  const found = wrapper.findAll(".card").find((section) => section.find("h2").text().startsWith(heading));
  expect(found, heading).toBeDefined();
  return found!;
}

beforeEach(() => {
  vi.clearAllMocks();
  apiMock.setupInfo.mockResolvedValue(SETUP);
  apiMock.lifeStatus.mockResolvedValue(STATUS);
  apiMock.noticesList.mockResolvedValue({ notices: [], unread: 0, quiet: false });
  apiMock.setLanguage.mockResolvedValue(undefined);
  apiMock.workflowsState.mockResolvedValue(VIEW);
  apiMock.workflowRecordStart.mockResolvedValue({ ...VIEW, recording: { name: "Morning", apps: 0 } });
  apiMock.workflowRecordStop.mockResolvedValue(VIEW);
  apiMock.workflowRecordCancel.mockResolvedValue(VIEW);
  apiMock.workflowSave.mockResolvedValue(VIEW);
  apiMock.workflowUpdate.mockResolvedValue(VIEW);
  apiMock.workflowDelete.mockResolvedValue({ ...VIEW, workflows: [WORKFLOWS[1]] });
  apiMock.workflowReplay.mockResolvedValue({
    ...VIEW,
    replay: {
      active: true,
      status: "waiting_manual",
      workflow_id: 1,
      workflow_name: "Morning",
      step_index: 1,
      total_steps: 2,
      current: { kind: "manual", app: "editor", note: "Open today's notes" },
      error: null,
      dry_run: false,
    },
  });
  apiMock.workflowReplayContinue.mockResolvedValue({
    ...VIEW,
    replay: {
      active: false,
      status: "done",
      workflow_id: 1,
      workflow_name: "Morning",
      step_index: 1,
      total_steps: 2,
      current: null,
      error: null,
      dry_run: false,
    },
  });
  apiMock.workflowReplayAbort.mockResolvedValue({
    ...VIEW,
    replay: {
      active: false,
      status: "stopped",
      workflow_id: 1,
      workflow_name: "Morning",
      step_index: 1,
      total_steps: 2,
      current: null,
      error: "stopped",
      dry_run: false,
    },
  });
  apiMock.workflowDryRun.mockResolvedValue({
    ...VIEW,
    replay: {
      active: true,
      status: "running",
      workflow_id: 1,
      workflow_name: "Morning",
      step_index: 0,
      total_steps: 2,
      current: { kind: "open_app", app: "terminal" },
      error: null,
      dry_run: true,
    },
  });
  apiMock.workflowDraftDismiss.mockResolvedValue(VIEW);
});

describe("Workflows", () => {
  it("lists saved routines with their steps and run history", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const list = card(wrapper, "Saved routines");
    const rows = list.findAll(".workflows > li");
    expect(rows).toHaveLength(2);
    expect(rows[0]!.text()).toContain("Morning");
    expect(rows[0]!.text()).toContain("Bring terminal forward");
    expect(rows[0]!.text()).toContain("In editor: Open today's notes");
    expect(rows[0]!.text()).toContain("Runs: 2 · succeeded 1 · failed 1");
    expect(rows[0]!.text()).toContain("Starts in terminal");
    expect(rows[0]!.text()).toContain("Ends in editor");
    expect(rows[0]!.text()).toContain("Recent replays");
    expect(rows[0]!.text()).toContain("stopped");
    expect(rows[1]!.text()).toContain("Never run");
    expect(rows[1]!.text()).toContain("No replays yet.");
    wrapper.unmount();
  });

  it("records a routine and can discard a recording", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const record = card(wrapper, "Record a routine");
    await record.find("#workflow-record-name").setValue("Morning");
    await record.findAll("button").find((button) => button.text() === "Start recording")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowRecordStart).toHaveBeenCalledWith("Morning");

    const active = card(wrapper, "Record a routine");
    expect(active.text()).toContain("Recording “Morning”");
    expect(active.text()).toContain("0 apps noted so far");
    await active.findAll("button").find((button) => button.text() === "Discard recording")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowRecordCancel).toHaveBeenCalled();
    wrapper.unmount();
  });

  it("builds a routine with manual steps and saves the typed shape", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const builder = card(wrapper, "Build a routine");
    await builder.find("#workflow-builder-name").setValue("Morning");
    await builder.find("#workflow-step-app-0").setValue("terminal");
    await builder.find("#workflow-step-app-1").setValue("editor");
    await builder.find("#workflow-step-note-1").setValue("Open today's notes");
    await builder.findAll("button").find((button) => button.text() === "Add step")!.trigger("click");
    await flushPromises();
    const withThird = card(wrapper, "Build a routine");
    await withThird.find("#workflow-step-kind-2").setValue("open_app");
    await withThird.find("#workflow-step-app-2").setValue("browser");
    await withThird.findAll("button").find((button) => button.text() === "Save routine")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowSave).toHaveBeenCalledWith("Morning", [
      { kind: "open_app", app: "terminal" },
      { kind: "manual", app: "editor", note: "Open today's notes" },
      { kind: "open_app", app: "browser" },
    ]);
    wrapper.unmount();
  });

  it("replays a routine, waits for a manual step and continues or stops it", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const list = card(wrapper, "Saved routines");
    await list.findAll("button").find((button) => button.text() === "Replay")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowReplay).toHaveBeenCalledWith(1);

    const replay = card(wrapper, "Replaying");
    expect(replay.text()).toContain("Waiting for you");
    expect(replay.text()).toContain("Step 2 of 2");
    expect(replay.text()).toContain("In editor: Open today's notes");
    expect(replay.text()).toContain("He waits up to 15 minutes.");
    await replay.findAll("button").find((button) => button.text() === "I did it — continue")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowReplayContinue).toHaveBeenCalled();
    expect(card(wrapper, "Replaying").text()).toContain("The routine finished");
    wrapper.unmount();
  });

  it("builds accessible steps with their semantic fields", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const builder = card(wrapper, "Build a routine");
    expect(builder.text()).toContain("Accessibility sense");
    await builder.find("#workflow-builder-name").setValue("Accessible");
    await builder.find("#workflow-step-app-0").setValue("editor");
    await builder.find("#workflow-step-kind-1").setValue("activate");
    await flushPromises();
    const withActivate = card(wrapper, "Build a routine");
    await withActivate.find("#workflow-step-app-1").setValue("editor");
    await withActivate.find("#workflow-step-frame-1").setValue("Notes");
    await withActivate.find("#workflow-step-role-1").setValue("button");
    await withActivate.find("#workflow-step-name-1").setValue("Save");
    await withActivate.findAll("button").find((button) => button.text() === "Add step")!.trigger("click");
    await flushPromises();
    const withThird = card(wrapper, "Build a routine");
    await withThird.find("#workflow-step-kind-2").setValue("type_text");
    await flushPromises();
    const typed = card(wrapper, "Build a routine");
    await typed.find("#workflow-step-app-2").setValue("editor");
    await typed.find("#workflow-step-frame-2").setValue("Notes");
    await typed.find("#workflow-step-role-2").setValue("text");
    await typed.find("#workflow-step-name-2").setValue("Title");
    await typed.find("#workflow-step-text-2").setValue("Morning notes");
    await typed.findAll("button").find((button) => button.text() === "Save routine")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowSave).toHaveBeenCalledWith("Accessible", [
      { kind: "open_app", app: "editor" },
      { kind: "activate", app: "editor", frame: "Notes", role: "button", name: "Save" },
      { kind: "type_text", app: "editor", frame: "Notes", role: "text", name: "Title", text: "Morning notes" },
    ]);
    wrapper.unmount();
  });

  it("edits a routine with accessible steps into the builder fields", async () => {
    const accessible = {
      ...WORKFLOWS[0],
      id: 7,
      name: "Accessible",
      steps: [
        { kind: "activate", app: "editor", frame: "Notes", role: "button", name: "Save" },
        { kind: "type_text", app: "editor", frame: "Notes", role: "text", name: "Title", text: "Hello" },
      ],
    };
    apiMock.workflowsState.mockResolvedValue({ ...VIEW, workflows: [accessible] });
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();
    const list = card(wrapper, "Saved routines");
    expect(list.text()).toContain("Activate Save in editor");
    expect(list.text()).toContain("Type in Title in editor");
    await list.findAll("button").find((button) => button.text() === "Edit")!.trigger("click");
    await flushPromises();
    const builder = card(wrapper, "Edit routine");
    expect((builder.find("#workflow-step-kind-0").element as HTMLSelectElement).value).toBe("activate");
    expect((builder.find("#workflow-step-frame-0").element as HTMLInputElement).value).toBe("Notes");
    expect((builder.find("#workflow-step-role-0").element as HTMLInputElement).value).toBe("button");
    expect((builder.find("#workflow-step-name-0").element as HTMLInputElement).value).toBe("Save");
    expect((builder.find("#workflow-step-kind-1").element as HTMLSelectElement).value).toBe("type_text");
    expect((builder.find("#workflow-step-text-1").element as HTMLInputElement).value).toBe("Hello");
    wrapper.unmount();
  });

  it("asks before deleting a routine and shows a stable error code in words", async () => {
    apiMock.workflowSave.mockRejectedValueOnce({ code: "accessibility_off" });
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const builder = card(wrapper, "Build a routine");
    await builder.find("#workflow-builder-name").setValue("Bad");
    await builder.findAll("button").find((button) => button.text() === "Save routine")!.trigger("click");
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toContain("Turn on the Accessibility sense");

    const list = card(wrapper, "Saved routines");
    await list.findAll("button").find((button) => button.text() === "Delete")!.trigger("click");
    await flushPromises();
    const confirming = card(wrapper, "Saved routines");
    expect(confirming.text()).toContain("Delete this routine?");
    await confirming.findAll("button").find((button) => button.text() === "Delete")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowDelete).toHaveBeenCalledWith(1);
    wrapper.unmount();
  });

  it("edits a saved routine and saves the changed steps under the same id", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const list = card(wrapper, "Saved routines");
    await list.findAll("button").find((button) => button.text() === "Edit")!.trigger("click");
    await flushPromises();
    const builder = card(wrapper, "Edit routine");
    expect((builder.find("#workflow-builder-name").element as HTMLInputElement).value).toBe("Morning");
    await builder.find("#workflow-builder-name").setValue("Evening");
    await builder.find("#workflow-step-app-1").setValue("browser");
    await builder.find("#workflow-step-note-1").setValue("Read the news");
    await builder.findAll("button").find((button) => button.text() === "Save changes")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowUpdate).toHaveBeenCalledWith(1, "Evening", [
      { kind: "open_app", app: "terminal" },
      { kind: "manual", app: "browser", note: "Read the news" },
    ]);
    expect(card(wrapper, "Build a routine")).toBeDefined();
    wrapper.unmount();
  });
  it("shows a watched draft, opens it in the builder with empty text and discards it", async () => {
    apiMock.workflowsState.mockResolvedValue({ ...VIEW, drafts: [DRAFT] });
    apiMock.workflowDraftDismiss.mockResolvedValue(VIEW);
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const drafts = card(wrapper, "Drafts from what he watched");
    expect(drafts.text()).toContain("Bring browser forward");
    expect(drafts.text()).toContain("Type in Reference in browser");

    await drafts.findAll("button").find((button) => button.text() === "Open in editor")!.trigger("click");
    await flushPromises();
    const builder = card(wrapper, "Build a routine");
    expect((builder.find("#workflow-step-text-1").element as HTMLInputElement).value).toBe("");

    const again = card(wrapper, "Drafts from what he watched");
    await again.findAll("button").find((button) => button.text() === "Discard")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowDraftDismiss).toHaveBeenCalledWith(3);
    wrapper.unmount();
  });

  it("saves a draft only with its text filled and then dismisses it", async () => {
    apiMock.workflowsState.mockResolvedValue({ ...VIEW, drafts: [DRAFT] });
    apiMock.workflowSave.mockRejectedValueOnce({ code: "workflow_text_missing" });
    apiMock.workflowDraftDismiss.mockResolvedValue(VIEW);
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    await card(wrapper, "Drafts from what he watched").findAll("button").find((button) => button.text() === "Open in editor")!.trigger("click");
    await flushPromises();
    await card(wrapper, "Build a routine").find("#workflow-builder-name").setValue("Invoices");
    await card(wrapper, "Build a routine").findAll("button").find((button) => button.text() === "Save routine")!.trigger("click");
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toContain("Fill in the text to type for every typing step.");
    expect(apiMock.workflowDraftDismiss).not.toHaveBeenCalled();

    await card(wrapper, "Build a routine").find("#workflow-step-text-1").setValue("INV-42");
    await card(wrapper, "Build a routine").findAll("button").find((button) => button.text() === "Save routine")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowSave).toHaveBeenLastCalledWith("Invoices", [
      { kind: "open_app", app: "browser" },
      { kind: "type_text", app: "browser", frame: "Invoices", role: "text", name: "Reference", text: "INV-42" },
    ]);
    expect(apiMock.workflowDraftDismiss).toHaveBeenCalledWith(3);
    wrapper.unmount();
  });

  it("dry-runs a routine without acting and asks before the live run", async () => {
    const wrapper = await mountSuspended(App, { route: "/workflows" });
    await flushPromises();

    const list = card(wrapper, "Saved routines");
    await list.findAll("button").find((button) => button.text() === "Dry run")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowDryRun).toHaveBeenCalledWith(1);
    const checking = card(wrapper, "Checking");
    expect(checking.text()).toContain("Checking each target; nothing is activated or typed yet.");
    expect(checking.text()).toContain("Bring terminal forward");

    apiMock.workflowsState.mockResolvedValue({
      ...VIEW,
      replay: {
        active: false,
        status: "done",
        workflow_id: 1,
        workflow_name: "Morning",
        step_index: 1,
        total_steps: 2,
        current: null,
        error: null,
        dry_run: true,
      },
    });
    // The page polls the view while a dry run is active.
    await new Promise((resolve) => setTimeout(resolve, 800));
    await flushPromises();
    const checked = card(wrapper, "Checking");
    expect(checked.text()).toContain("Every target was checked. Start it live when you are ready.");
    await checked.findAll("button").find((button) => button.text() === "Run it live")!.trigger("click");
    await flushPromises();
    expect(apiMock.workflowReplay).toHaveBeenCalledWith(1);
    wrapper.unmount();
  });

});
