import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatNumber } from "~/lib/i18n";
import App from "~/app.vue";

// The pages reach the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  aiOverview: vi.fn(),
  aiRefresh: vi.fn(),
  aiChat: vi.fn(),
  aiCancel: vi.fn(),
  usageRecent: vi.fn(),
  spendingQuote: vi.fn(),
  spendingSetCeiling: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    aiOverview: apiMock.aiOverview,
    aiRefresh: apiMock.aiRefresh,
    aiChat: apiMock.aiChat,
    aiCancel: apiMock.aiCancel,
    usageRecent: apiMock.usageRecent,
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
      {
        name: "llama3:8b",
        size_bytes: 4_000_000_000,
        family: "llama",
        parameter_size: "8B",
        quantization: "Q4_K_M",
        remote: false,
      },
      { name: "cloud:70b", size_bytes: null, family: null, parameter_size: null, quantization: null, remote: true },
    ],
  },
  gateway: {
    setup: { state: "configured" },
    state: "reachable",
    models: [
      {
        id: "cloud-large",
        name: "Cloud Large",
        access: "time_pass",
        context_length: 128_000,
        prompt_per_million: null,
        completion_per_million: null,
        supported_parameters: ["tools", "temperature"],
      },
      {
        id: "metered-x",
        name: "Metered X",
        access: "metered",
        context_length: 32_000,
        prompt_per_million: 1.5,
        completion_per_million: 6,
        supported_parameters: ["temperature"],
      },
    ],
  },
  signed_in: true,
  routes: {
    local: { state: "ready" },
    time_pass: { state: "ready" },
    metered: { state: "ready" },
  },
};

/** The usage line the try-it card rendered, ignoring the remote price line's text. */
function usageLine(wrapper: VueWrapper): string | undefined {
  return wrapper
    .findAll("p")
    .map((p) => p.text())
    .find((text) => text.includes("tokens") && !text.includes("per million"));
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
  apiMock.aiOverview.mockResolvedValue(OVERVIEW);
  apiMock.aiRefresh.mockResolvedValue(OVERVIEW);
  apiMock.aiCancel.mockResolvedValue(undefined);
  apiMock.usageRecent.mockResolvedValue([]);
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

describe("Models", () => {
  it("renders the local, cloud and providers sections with the local runtime list", async () => {
    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("On this computer");
    expect(text).toContain("Free and private. Runs on your own computer.");
    expect(text).toContain("Local runtime at http://127.0.0.1:11434");
    expect(text).toContain("Running, version 0.5.0");
    // The local runtime's models are listed, not the ones it merely lists from the cloud.
    expect(text).toContain("llama3:8b");
    expect(text).toContain("8B · Q4_K_M");
    expect(text).toContain("cloud:70b");
    expect(text).toContain("Listed by the local runtime but runs in the cloud on your own account");
    expect(text).toContain("Cloud models");
    expect(text).toContain("Cloud Large");
    expect(text).toContain("Other providers");
    expect(text).toContain("Metered X");
    expect(text).toContain("$1.50 / $6.00 per million tokens");

    wrapper.unmount();
  });

  it("says the remote routes are blocked and does not offer them to try", async () => {
    const blocked = {
      ...OVERVIEW,
      routes: {
        local: { state: "ready" },
        time_pass: { state: "blocked", blocker: "gateway_not_configured" },
        metered: { state: "blocked", blocker: "gateway_not_configured" },
      },
    };
    apiMock.aiOverview.mockResolvedValue(blocked);
    apiMock.aiRefresh.mockResolvedValue(blocked);

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    const notices = wrapper.findAll("p.muted").filter((p) => p.text() === "The connection service is not set up yet.");
    expect(notices).toHaveLength(2);

    const options = wrapper.findAll("select option").map((o) => o.text());
    expect(options).toEqual(["Choose a model", "On this computer · llama3:8b"]);

    // As in React, a blocked route hides its choices but the section still lists the
    // gateway's models; only trying them is withheld.
    expect(wrapper.text()).toContain("Cloud Large");
    expect(wrapper.text()).toContain("Metered X");

    wrapper.unmount();
  });

  it("has the try-it controls and maps a failed answer to its message", async () => {
    apiMock.aiChat.mockImplementation((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "gateway_unreachable", required_micro_usd: null });
      return Promise.resolve("request-1");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    const select = wrapper.find("select");
    expect(select.exists()).toBe(true);
    expect(select.attributes("aria-label")).toBe("Choose a model");
    await select.setValue("local:llama3:8b");

    const prompt = wrapper.find("textarea");
    expect(prompt.exists()).toBe(true);
    expect(prompt.attributes("placeholder")).toBe("Write something to test the model…");
    await prompt.setValue("hello");

    const buttons = wrapper.findAll(".actions button");
    expect(buttons.map((b) => b.text())).toEqual(["Send", "Stop"]);
    expect((buttons[0]!.element as HTMLButtonElement).disabled).toBe(false);
    expect((buttons[1]!.element as HTMLButtonElement).disabled).toBe(true);

    await buttons[0]!.trigger("click");
    await flushPromises();

    expect(apiMock.aiChat).toHaveBeenCalledWith({ route: "local", model: "llama3:8b" }, "hello", expect.any(Function));
    expect(wrapper.find("[role='alert']").text()).toBe("The connection service cannot be reached.");

    wrapper.unmount();
  });

  it("shows the amount a credit refusal needs, and the allowance refusal in words", async () => {
    apiMock.aiChat.mockImplementationOnce((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "credits_required", required_micro_usd: 12_340_001 });
      return Promise.resolve("request-1");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("hi");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    // SC-22: the required micro-dollars rounded up to the next cent.
    expect(wrapper.find("[role='alert']").text()).toBe("This model needs at least $12.35 available");

    // Without an amount the generic words are used, never a made-up figure.
    apiMock.aiChat.mockImplementationOnce((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "credits_required", required_micro_usd: null });
      return Promise.resolve("request-2");
    });
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toBe("Not enough credit for this model.");

    // A pass allowance refusal has its own words.
    apiMock.aiChat.mockImplementationOnce((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "allowance_exhausted", required_micro_usd: null });
      return Promise.resolve("request-3");
    });
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toBe("The cloud pass's usage allowance is used up until it resets.");

    wrapper.unmount();
  });

  it("accumulates the answer, shows a remote usage cost, and finishes", async () => {
    apiMock.aiChat.mockImplementation((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "started", route: "remote", model: "metered-x" });
      onEvent({ type: "delta", text: "Hel" });
      onEvent({ type: "delta", text: "lo" });
      onEvent({ type: "usage", prompt_tokens: 1000, completion_tokens: 2500, cost_micro_usd: 2_500_000 });
      onEvent({ type: "finished", reason: "stop" });
      return Promise.resolve("request-1");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("hi");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    expect(apiMock.aiChat).toHaveBeenCalledWith({ route: "remote", model: "metered-x" }, "hi", expect.any(Function));
    expect(wrapper.find("pre.answer").text()).toBe("Hello");
    expect(usageLine(wrapper)).toBe("1,000 + 2,500 tokens · cost $2.50");

    // `finished` puts the controls back: Send enabled, Stop disabled.
    const buttons = wrapper.findAll(".actions button");
    expect((buttons[0]!.element as HTMLButtonElement).disabled).toBe(false);
    expect((buttons[1]!.element as HTMLButtonElement).disabled).toBe(true);

    wrapper.unmount();
  });

  it("reports no cost for local usage and an unknown remote cost", async () => {
    apiMock.aiChat.mockImplementation((target: { route: string }, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({
        type: "usage",
        prompt_tokens: 10,
        completion_tokens: 20,
        cost_micro_usd: target.route === "local" ? 5_000_000 : null,
      });
      onEvent({ type: "finished", reason: "stop" });
      return Promise.resolve("request-1");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    // Local models are free: even a cost in the event stays out of the line.
    await wrapper.find("select").setValue("local:llama3:8b");
    await wrapper.find("textarea").setValue("first");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();
    expect(usageLine(wrapper)).toBe("10 + 20 tokens");

    // A remote answer whose cost was not reported says so instead of showing a number.
    await wrapper.find("select").setValue("remote:cloud-large");
    await wrapper.find("textarea").setValue("second");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();
    expect(usageLine(wrapper)).toBe("10 + 20 tokens · cost not reported yet");

    wrapper.unmount();
  });

  it("stops a running answer with its request id", async () => {
    apiMock.aiChat.mockImplementation((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "started", route: "local", model: "llama3:8b" });
      onEvent({ type: "delta", text: "partial" });
      return Promise.resolve("request-7");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("local:llama3:8b");
    await wrapper.find("textarea").setValue("hi");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    expect(wrapper.find("pre.answer").text()).toBe("partial");
    const stop = wrapper.findAll(".actions button")[1]!;
    expect((stop.element as HTMLButtonElement).disabled).toBe(false);
    await stop.trigger("click");
    await flushPromises();
    expect(apiMock.aiCancel).toHaveBeenCalledWith("request-7");

    wrapper.unmount();
  });

  it("a tool_used event shows the line once", async () => {
    apiMock.aiChat.mockImplementation((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "started", route: "remote", model: "cloud-large" });
      onEvent({ type: "delta", text: "Let me check." });
      onEvent({ type: "tool_used", name: "buddy_state" });
      onEvent({ type: "delta", text: " He is fine." });
      onEvent({ type: "usage", prompt_tokens: 5, completion_tokens: 3, cost_micro_usd: 120, round: 0 });
      onEvent({ type: "finished", reason: "stop" });
      return Promise.resolve("request-1");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:cloud-large");
    await wrapper.find("textarea").setValue("hi");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    const lines = wrapper.findAll(".tool-used").map((line) => line.text());
    expect(lines).toEqual(["He checked how he is doing"]);

    wrapper.unmount();
  });

  it("lists recent use with the request state and the settlement in words", async () => {
    apiMock.usageRecent.mockResolvedValue([
      {
        id: "u1",
        request_id: "r1",
        round: 1,
        route: "metered",
        requested_model: "asked-model",
        served_model: "served-model",
        prompt_tokens: 11,
        completion_tokens: 7,
        reported_cost_micro: 350,
        server_cost_micro: null,
        request_state: "completed",
        settlement: "reported",
        started_at: 200,
        ended_at: 201,
        finish_reason: "stop",
      },
      {
        id: "u2",
        request_id: "r1",
        round: 0,
        route: "metered",
        requested_model: "asked-model",
        served_model: null,
        prompt_tokens: null,
        completion_tokens: null,
        reported_cost_micro: null,
        server_cost_micro: null,
        request_state: "interrupted",
        settlement: "unavailable",
        started_at: 100,
        ended_at: 101,
        finish_reason: null,
      },
      {
        id: "u3",
        request_id: "r2",
        round: 0,
        route: "local",
        requested_model: "llama3:8b",
        served_model: "llama3:8b",
        prompt_tokens: 10,
        completion_tokens: 20,
        reported_cost_micro: null,
        server_cost_micro: null,
        request_state: "stopped",
        settlement: "not_applicable",
        started_at: 90,
        ended_at: 91,
        finish_reason: null,
      },
    ]);

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Recent use");
    expect(text).toContain("completed");
    expect(text).toContain("cost confirmed");
    expect(text).toContain("cut off");
    expect(text).toContain("cost unknown");
    expect(text).toContain("stopped");
    expect(text).toContain("free (local)");
    expect(text).toContain("no token counts reported");
    expect(text).toContain("11 + 7 tokens");
    expect(text).toContain("served-model");

    wrapper.unmount();
  });

  it("Persian digits in token counts in fa", async () => {
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.usageRecent.mockResolvedValue([
      {
        id: "u-fa",
        request_id: "r-fa",
        round: 0,
        route: "local",
        requested_model: "llama3:8b",
        served_model: "llama3:8b",
        prompt_tokens: 1234,
        completion_tokens: 567,
        reported_cost_micro: null,
        server_cost_micro: null,
        request_state: "completed",
        settlement: "not_applicable",
        started_at: 100,
        ended_at: 101,
        finish_reason: "stop",
      },
    ]);

    // Language is shared panel state; switching it on the Settings page makes this test
    // independent of the mount order, and setupInfo covers a fresh Nuxt app.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const persian = settings.findAll("button[role='radio']").find((radio) => radio.text() === "فارسی");
    expect(persian).toBeDefined();
    await persian!.trigger("click");
    settings.unmount();

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("استفادهٔ اخیر");
    expect(text).toContain(formatNumber("fa", 1234));
    expect(text).toContain(formatNumber("fa", 567));
    expect(text).toMatch(/[۰-۹]/);
    expect(text).not.toContain("1234");
    expect(text).not.toContain("567");

    wrapper.unmount();
  });

  // SC-66: a chat that answers 404 is a gone model. The shell refreshed the list before the
  // failure arrived, so the page re-reads the cached overview: the model leaves the sections
  // and the choices, and the person reads why.
  it("shows a gone model as no longer offered and removes it from the list", async () => {
    await setLanguage("English");
    const withoutMetered = {
      ...OVERVIEW,
      gateway: { ...OVERVIEW.gateway, models: OVERVIEW.gateway.models.filter((m) => m.id !== "metered-x") },
    };
    apiMock.aiOverview.mockResolvedValueOnce(OVERVIEW).mockResolvedValue(withoutMetered);
    apiMock.aiRefresh.mockResolvedValue(OVERVIEW);
    apiMock.aiChat.mockImplementation((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "model_gone", required_micro_usd: null });
      return Promise.resolve("request-gone");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("hi");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    expect(apiMock.aiOverview).toHaveBeenCalledTimes(2);
    expect(wrapper.find("[role='alert']").text()).toBe(
      "This model is no longer offered. If you changed the connection address, check Settings.",
    );
    expect(wrapper.text()).not.toContain("Metered X");
    expect(wrapper.findAll("select option").map((o) => o.text())).toEqual([
      "Choose a model",
      "On this computer · llama3:8b",
      "Cloud models · Cloud Large",
    ]);
    expect((wrapper.find("select").element as HTMLSelectElement).value, "a gone model is not left chosen").toBe("");

    wrapper.unmount();
  });

  // SC-66 in Persian: the person reads the Persian words, and the page keeps its
  // right-to-left direction.
  it("says a model is no longer offered in Persian", async () => {
    await setLanguage("فارسی");
    const withoutMetered = {
      ...OVERVIEW,
      gateway: { ...OVERVIEW.gateway, models: OVERVIEW.gateway.models.filter((m) => m.id !== "metered-x") },
    };
    apiMock.aiOverview.mockResolvedValueOnce(OVERVIEW).mockResolvedValue(withoutMetered);
    apiMock.aiRefresh.mockResolvedValue(OVERVIEW);
    apiMock.aiChat.mockImplementation((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "model_gone", required_micro_usd: null });
      return Promise.resolve("request-gone");
    });

    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("سلام");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    expect(wrapper.find("[role='alert']").text()).toBe(
      "این مدل دیگر ارائه نمی‌شود. اگر نشانی اتصال را تغییر داده‌اید، آن را در تنظیمات بررسی کنید.",
    );
    expect(wrapper.text()).not.toContain("This model is no longer offered");
    expect(wrapper.text()).not.toContain("Metered X");
    wrapper.unmount();

    // Leave the language as the rest of this file expects it.
    await setLanguage("English");
  });

  it("says that the first read failed, and reads again when asked", async () => {
    apiMock.aiOverview.mockRejectedValue(new Error("no answer"));
    apiMock.aiRefresh.mockRejectedValue(new Error("no answer"));
    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toContain("not answering");
    expect(wrapper.text()).not.toContain("Loading…");

    apiMock.aiRefresh.mockResolvedValue(OVERVIEW);
    await wrapper.findAll("button").find((button) => button.text() === "Try again")!.trigger("click");
    await flushPromises();
    expect(wrapper.find("h1").exists()).toBe(true);
    expect(wrapper.find("[role='alert']").exists()).toBe(false);
    wrapper.unmount();
  });
});
