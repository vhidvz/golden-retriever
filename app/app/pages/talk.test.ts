import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatPercent } from "~/lib/i18n";
import App from "~/app.vue";

// The page reaches the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  aiOverview: vi.fn(),
  talk: vi.fn(),
  aiCancel: vi.fn(),
  trainingFeedback: vi.fn(),
  memoryForget: vi.fn(),
  helperRun: vi.fn(),
  skillApprovalRevoke: vi.fn(),
  spendingQuote: vi.fn(),
  spendingSetCeiling: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    aiOverview: apiMock.aiOverview,
    talk: apiMock.talk,
    aiCancel: apiMock.aiCancel,
    trainingFeedback: apiMock.trainingFeedback,
    memoryForget: apiMock.memoryForget,
    helperRun: apiMock.helperRun,
    skillApprovalRevoke: apiMock.skillApprovalRevoke,
    spendingQuote: apiMock.spendingQuote,
    spendingSetCeiling: apiMock.spendingSetCeiling,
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

const OVERVIEW = {
  local: {
    url: "http://127.0.0.1:11434",
    running: true,
    version: "0.5.0",
    models: [
      { name: "llama3:8b", size_bytes: 4_000_000_000, family: "llama", parameter_size: "8B", quantization: "Q4_K_M", remote: false },
      { name: "cloud:70b", size_bytes: null, family: null, parameter_size: null, quantization: null, remote: true },
    ],
  },
  gateway: {
    setup: { state: "configured" },
    state: "reachable",
    models: [
      { id: "cloud-large", name: "Cloud Large", access: "time_pass", context_length: 128_000, prompt_per_million: null, completion_per_million: null, supported_parameters: ["tools"] },
      { id: "metered-x", name: "Metered X", access: "metered", context_length: 32_000, prompt_per_million: 1.5, completion_per_million: 6, supported_parameters: [] },
    ],
  },
  signed_in: true,
  routes: {
    local: { state: "ready" },
    time_pass: { state: "ready" },
    metered: { state: "ready" },
  },
};

/** What the core understood, in the shape the command returns. */
function heard(message: string, over: Record<string, unknown> = {}) {
  return { heard: { kind: "unknown" }, trick: null, strength: null, memory: null, message, ...over };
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

async function send(wrapper: Awaited<ReturnType<typeof mountSuspended>>, text: string): Promise<void> {
  await wrapper.find("textarea").setValue(text);
  await wrapper.findAll(".actions button")[0]!.trigger("click");
  await flushPromises();
}

beforeEach(() => {
  vi.clearAllMocks();
  apiMock.setupInfo.mockResolvedValue(SETUP);
  apiMock.aiOverview.mockResolvedValue(OVERVIEW);
  apiMock.aiCancel.mockResolvedValue(undefined);
  apiMock.trainingFeedback.mockResolvedValue({ heard: { kind: "praise" }, trick: null, strength: null, memory: null, message: "praised" });
  apiMock.memoryForget.mockResolvedValue(true);
  apiMock.skillApprovalRevoke.mockResolvedValue(true);
  apiMock.spendingQuote.mockResolvedValue({
    allowed: true,
    metered: true,
    cost_micro: 6_000,
    spent_micro: 0,
    limit_micro: null,
    period: "weekly",
    resets_at: 1_800_000_000,
    raise_to_micro: null,
    spend_known: true,
    unknown_count: 0,
  });
  apiMock.spendingSetCeiling.mockResolvedValue({
    period: "weekly",
    limit_micro: 1_000_000,
    spent_micro: 0,
    spend_known: true,
    unknown_count: 0,
    window_start: 1_799_000_000,
    resets_at: 1_800_000_000,
  });
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("Talk", () => {
  it("shows the person's line, the panel's answer with its label, and the understanding strip", async () => {
    apiMock.talk.mockImplementation((_text, _history, _target, _id, onEvent: (e: unknown) => void) => {
      onEvent({ type: "started", route: "local", model: "llama3:8b" });
      onEvent({ type: "delta", text: "The " });
      onEvent({ type: "delta", text: "weather is fine." });
      onEvent({ type: "finished", reason: "stop" });
      return Promise.resolve({ heard: heard("unknown"), answer: "The weather is fine." });
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "what's the weather?");

    const text = wrapper.text();
    expect(text).toContain("what's the weather?");
    expect(text).toContain("An answer");
    expect(text).toContain("The weather is fine.");
    expect(text.toLowerCase()).not.toContain("he says");
    expect(text).toContain("He heard a question.");

    wrapper.unmount();
  });

  it("shows what he understood for a cue, with its strength in the reader's digits", async () => {
    apiMock.talk.mockResolvedValue({
      heard: heard("obeyed", { heard: { kind: "cue", detail: "sit" }, trick: "sit", strength: 0.4 }),
      answer: null,
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "sit");

    const strip = wrapper.find(".strip").text();
    // The built-in cue's internal id is shown by its friendly name.
    expect(strip).toContain("Sit");
    expect(strip).toContain("He did it.");
    expect(strip).toContain(formatPercent("en", 0.4));
    // A cue never shows a model answer.
    expect(wrapper.find(".message.panel").exists()).toBe(false);

    wrapper.unmount();
  });

  it("shows a built-in cue by its friendly name, never its internal token", async () => {
    apiMock.talk.mockResolvedValue({
      heard: heard("obeyed", { heard: { kind: "cue", detail: "roll_over" }, trick: "roll_over", strength: 0.45 }),
      answer: null,
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "roll over");

    const strip = wrapper.find(".strip").text();
    expect(strip).toContain("“Roll over”");
    expect(strip).not.toContain("roll_over");

    wrapper.unmount();
  });

  it("quick phrases fill the input and send nothing unheard", async () => {
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    const quick = wrapper.findAll(".quick button");
    const sit = quick.find((button) => button.text() === "sit");
    expect(sit).toBeDefined();
    await sit!.trigger("click");
    expect((wrapper.find("textarea").element as HTMLTextAreaElement).value).toBe("sit");

    const remember = quick.find((button) => button.text().startsWith("remember that"));
    expect(remember).toBeDefined();
    await remember!.trigger("click");
    expect((wrapper.find("textarea").element as HTMLTextAreaElement).value).toBe("remember that ");

    expect(apiMock.talk).not.toHaveBeenCalled();

    wrapper.unmount();
  });

  it("sends the chosen route and model, and the visible history with the words", async () => {
    apiMock.talk.mockResolvedValue({ heard: heard("unknown"), answer: "A fine answer." });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    // The first ready model is the free local one, chosen by default.
    expect((wrapper.find("select").element as HTMLSelectElement).value).toBe("local:llama3:8b");

    await send(wrapper, "hello there");

    expect(apiMock.talk).toHaveBeenCalledWith(
      "hello there",
      [],
      { route: "local", model: "llama3:8b" },
      expect.any(String),
      expect.any(Function),
    );

    // The second turn carries the first line as history.
    apiMock.talk.mockResolvedValueOnce({ heard: heard("unknown"), answer: "Again." });
    await send(wrapper, "and again?");
    const lastCall = apiMock.talk.mock.calls[1]!;
    expect(lastCall[1]).toEqual([
      { from: "person", text: "hello there" },
      { from: "panel", text: "A fine answer." },
    ]);

    wrapper.unmount();
  });

  it("never preselects a paid model when no local model is available", async () => {
    const paidOnly = {
      ...OVERVIEW,
      local: { ...OVERVIEW.local, models: [] },
      routes: {
        local: { state: "blocked", blocker: "local_runtime_not_running" },
        time_pass: { state: "ready" },
        metered: { state: "ready" },
      },
    };
    apiMock.aiOverview.mockResolvedValue(paidOnly);
    apiMock.talk.mockResolvedValue({ heard: heard("unknown"), answer: null });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    // No model is chosen for the person: a first question cannot spend by accident.
    expect((wrapper.find("select").element as HTMLSelectElement).value).toBe("");
    // The paid models are still offered to choose.
    expect(wrapper.findAll("select option").map((option) => (option.element as HTMLOptionElement).value)).toContain("remote:cloud-large");

    await send(wrapper, "hello there");
    expect(apiMock.talk).toHaveBeenCalledWith("hello there", [], null, expect.any(String), expect.any(Function));

    wrapper.unmount();
  });

  it("grows the answer as it streams and keeps the partial on stop", async () => {
    let emit!: (event: unknown) => void;
    let resolve!: (outcome: unknown) => void;
    apiMock.talk.mockImplementation((_text, _history, _target, _id, onEvent: (e: unknown) => void) => {
      emit = onEvent;
      return new Promise((done) => {
        resolve = done;
      });
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    // The polite region is in the page before the first delta, so the stream is announced.
    const live = wrapper.find("[aria-live='polite']");
    expect(live.exists()).toBe(true);
    expect(live.text()).toBe("");
    await send(wrapper, "tell me something");

    // Feedback stays available while the model answers.
    const feedback = wrapper.findAll(".feedback button");
    expect(feedback.map((button) => button.text())).toEqual(["Praise", "Treat", "Not quite", "Quiet"]);
    await feedback[0]!.trigger("click");
    await flushPromises();
    expect(apiMock.trainingFeedback).toHaveBeenCalledWith("praise");

    emit({ type: "started", route: "local", model: "llama3:8b" });
    emit({ type: "delta", text: "Hel" });
    await flushPromises();
    expect(wrapper.find(".message.panel").text()).toContain("Hel");
    // The growing answer reaches the persistent polite region, delta by delta.
    expect(wrapper.find("[aria-live='polite']").text()).toContain("Hel");

    emit({ type: "delta", text: "lo" });
    await flushPromises();
    expect(wrapper.find(".message.panel").text()).toContain("Hello");
    expect(wrapper.find("[aria-live='polite']").text()).toContain("Hello");

    // Stop asks the shell to cancel, using the request id the page fixed before sending.
    const requestId = apiMock.talk.mock.calls[0]![3];
    await wrapper.findAll(".actions button")[1]!.trigger("click");
    await flushPromises();
    expect(apiMock.aiCancel).toHaveBeenCalledWith(requestId);

    // A stopped turn keeps what had arrived.
    resolve({ heard: heard("unknown"), answer: "Hello" });
    await flushPromises();
    expect(wrapper.find(".message.panel").text()).toContain("Hello");
    // The turn ended: Stop is disabled again.
    expect((wrapper.findAll(".actions button")[1]!.element as HTMLButtonElement).disabled).toBe(true);

    wrapper.unmount();
  });

  it("shows why no answer came when the chosen model is no longer offered, and drops it", async () => {
    const stale = {
      ...OVERVIEW,
      local: { ...OVERVIEW.local, models: OVERVIEW.local.models.filter((m) => m.name !== "llama3:8b") },
    };
    apiMock.talk.mockImplementation((_text, _history, _target, _id, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "model_gone", required_micro_usd: null });
      return Promise.resolve({ heard: heard("unknown"), answer: null });
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    expect((wrapper.find("select").element as HTMLSelectElement).value).toBe("local:llama3:8b");

    apiMock.aiOverview.mockResolvedValue(stale);
    await send(wrapper, "tell me something");
    await flushPromises();
    await flushPromises();

    expect(apiMock.aiOverview).toHaveBeenCalledTimes(2);
    expect(wrapper.find("[role='alert']").text()).toContain("This model is no longer offered");
    expect((wrapper.find("select").element as HTMLSelectElement).value).toBe("");
    wrapper.unmount();
  });

  it("clears the polite region once the answer has been announced", async () => {
    apiMock.talk.mockResolvedValue({ heard: heard("unknown"), answer: "Arrived whole." });
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    vi.useFakeTimers();
    try {
      await send(wrapper, "hello there");
      expect(wrapper.find("[aria-live='polite']").text()).toContain("Arrived whole.");
      vi.advanceTimersByTime(1600);
      await flushPromises();
      expect(wrapper.find("[aria-live='polite']").text()).toBe("");
    } finally {
      vi.useRealTimers();
      wrapper.unmount();
    }
  });

  it("announces an answer that arrives whole, without streaming", async () => {
    apiMock.talk.mockResolvedValue({ heard: heard("unknown"), answer: "Arrived whole." });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    expect(wrapper.find("[aria-live='polite']").exists()).toBe(true);

    await send(wrapper, "hello there");
    // No deltas: the answer is written into the persistent region once, so it is announced.
    expect(wrapper.find("[aria-live='polite']").text()).toContain("Arrived whole.");
    expect(wrapper.find(".message.panel").text()).toContain("Arrived whole.");

    wrapper.unmount();
  });

  it("announces a failed turn with role=alert and ends the turn", async () => {
    apiMock.talk.mockRejectedValue({ code: "internal" });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "hello there");

    const alert = wrapper.find("[role='alert']");
    expect(alert.exists()).toBe(true);
    expect(alert.text()).toContain("Something went wrong on this side.");
    // The turn ended: Stop is disabled again, so the failure does not look like it is running.
    expect((wrapper.findAll(".actions button")[1]!.element as HTMLButtonElement).disabled).toBe(true);

    wrapper.unmount();
  });

  it("sends cues without a model when no route is usable, and says they still work", async () => {
    const noRoutes = {
      ...OVERVIEW,
      local: { ...OVERVIEW.local, running: false, models: [] },
      gateway: { ...OVERVIEW.gateway, models: [] },
      routes: {
        local: { state: "blocked", blocker: "local_runtime_not_running" },
        time_pass: { state: "blocked", blocker: "gateway_not_configured" },
        metered: { state: "blocked", blocker: "gateway_not_configured" },
      },
    };
    apiMock.aiOverview.mockResolvedValue(noRoutes);
    apiMock.talk.mockResolvedValue({
      heard: heard("obeyed", { heard: { kind: "cue", detail: "sit" }, trick: "sit", strength: 0.4 }),
      answer: null,
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    expect(wrapper.text()).toContain("Without a model, his cues and memory still work.");
    await send(wrapper, "sit");

    expect(apiMock.talk).toHaveBeenCalledWith("sit", [], null, expect.any(String), expect.any(Function));
    expect(wrapper.find(".strip").text()).toContain("He did it.");

    wrapper.unmount();
  });

  it("shows the labels and strength in Persian, right to left", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.talk.mockResolvedValue({
      heard: heard("obeyed", { heard: { kind: "cue", detail: "بشین" }, trick: "sit", strength: 0.4 }),
      answer: null,
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "بشین");

    expect(document.documentElement.dir).toBe("rtl");
    const text = wrapper.text();
    expect(text).toContain("گفتگو");
    expect(text).toContain("انجامش داد.");
    expect(text).toContain(formatPercent("fa", 0.4));
    expect(text).not.toContain("He did it.");
    expect(text).toMatch(/[۰-۹]/);
    wrapper.unmount();

    await setLanguage("English");
  });

  it("shows a built-in cue by its Persian name, never its internal token", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.talk.mockResolvedValue({
      heard: heard("obeyed", { heard: { kind: "cue", detail: "roll_over" }, trick: "roll_over", strength: 0.45 }),
      answer: null,
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "غلت بزن");

    const strip = wrapper.find(".strip").text();
    expect(strip).toContain("غلت بزن");
    expect(strip).not.toContain("roll_over");
    wrapper.unmount();

    await setLanguage("English");
  });

  it("says a spoken request is waiting and links to the notices", async () => {
    apiMock.talk.mockResolvedValue({
      heard: heard("task_waiting", { heard: { kind: "task", detail: { request: "make a note that buy milk", skill: "make_note", argument: "buy milk" } } }),
      answer: null,
      task: { state: "waiting", proposal: "proposal-1" },
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "make a note that buy milk");

    const text = wrapper.text();
    expect(text).toContain("He is waiting for your answer.");
    expect(text).toContain("See it in Notices.");
    const link = wrapper.findAll("a").find((anchor) => anchor.text() === "See it in Notices.");
    expect(link?.attributes("href")).toContain("notices");
    wrapper.unmount();
  });

  it("shows a helper's exact command, waits for approval, and runs it on yes", async () => {
    apiMock.talk.mockResolvedValue({
      heard: heard("task_waiting", { heard: { kind: "task", detail: { request: "run my echo helper", skill: "run_helper", argument: "echo" } } }),
      answer: null,
      task: {
        state: "helper_waiting",
        helper: "echo",
        arguments: { word: "hello" },
        preview: { helper: "echo", argv: ["/usr/bin/echo", "hello"], cwd: "/home/person/.local/share/buddy", sandbox: false, risk: "changes", verify: null },
      },
    });
    apiMock.helperRun.mockResolvedValue({
      state: "done",
      result: { skill: "run_helper", ok: true, code: "helper_ran", data: {}, detail: "hello", can_undo: false },
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "run my echo helper to say hello");

    expect(wrapper.text()).toContain("He is waiting for your answer.");
    expect(wrapper.text()).toContain("Run this helper?");
    expect(wrapper.text()).toContain("/usr/bin/echo hello");
    expect(wrapper.text()).toContain("Risk: Changes things");
    expect(apiMock.helperRun).not.toHaveBeenCalled();

    const run = wrapper.findAll("button").find((button) => button.text() === "Run helper");
    expect(run).toBeDefined();
    await run!.trigger("click");
    await flushPromises();
    expect(apiMock.helperRun).toHaveBeenCalledWith("echo", { word: "hello" }, true);
    expect(wrapper.find(".confirm").exists()).toBe(false);
    expect(wrapper.text()).toContain("hello");
    wrapper.unmount();
  });

  it("lets the person cancel a helper proposal without running it", async () => {
    apiMock.talk.mockResolvedValue({
      heard: heard("task_waiting", { heard: { kind: "task", detail: { request: "run my echo helper", skill: "run_helper", argument: "echo" } } }),
      answer: null,
      task: {
        state: "helper_waiting",
        helper: "echo",
        arguments: { word: "hello" },
        preview: { helper: "echo", argv: ["/usr/bin/echo", "hello"], cwd: "/home/person/.local/share/buddy", sandbox: false, risk: "changes", verify: null },
      },
    });
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "run my echo helper to say hello");

    const cancel = wrapper.findAll("button").find((button) => button.text() === "Cancel");
    expect(cancel).toBeDefined();
    await cancel!.trigger("click");
    await flushPromises();
    expect(apiMock.helperRun).not.toHaveBeenCalled();
    expect(apiMock.skillApprovalRevoke).toHaveBeenCalledWith("run_helper", { helper: "echo", values: { word: "hello" } });
    expect(wrapper.find(".confirm").exists()).toBe(false);
    expect(wrapper.text()).toContain("Cancelled. Nothing ran.");
    wrapper.unmount();
  });

  it("shows what a spoken request did, with its output", async () => {
    apiMock.talk.mockResolvedValue({
      heard: heard("task_done", { heard: { kind: "task", detail: { request: "make a note that buy milk", skill: "make_note", argument: "buy milk" } } }),
      answer: null,
      task: {
        state: "ran",
        result: { skill: "make_note", ok: true, code: "noted", data: {}, detail: "- 2026-12-14 10:00 buy milk", can_undo: true },
      },
    });

    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();
    await send(wrapper, "make a note that buy milk");

    expect(wrapper.text()).toContain("He did it.");
    expect(wrapper.text()).toContain("buy milk");
    // The full result and its undo live on the Skills page; the strip never holds a stale undo.
    expect(wrapper.findAll("button").some((button) => button.text() === "Undo")).toBe(false);
    wrapper.unmount();
  });
});
