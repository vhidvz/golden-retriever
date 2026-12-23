import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";

const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  noticesList: vi.fn(),
  mcpState: vi.fn(),
  mcpRefresh: vi.fn(),
  mcpSetEnabled: vi.fn(),
  mcpSetTool: vi.fn(),
  mcpAddServer: vi.fn(),
  mcpRemoveServer: vi.fn(),
  mcpDisconnect: vi.fn(),
  mcpPendingCalls: vi.fn(),
  mcpAnswerCall: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    noticesList: apiMock.noticesList,
    mcpState: apiMock.mcpState,
    mcpRefresh: apiMock.mcpRefresh,
    mcpSetEnabled: apiMock.mcpSetEnabled,
    mcpSetTool: apiMock.mcpSetTool,
    mcpAddServer: apiMock.mcpAddServer,
    mcpRemoveServer: apiMock.mcpRemoveServer,
    mcpDisconnect: apiMock.mcpDisconnect,
    mcpPendingCalls: apiMock.mcpPendingCalls,
    mcpAnswerCall: apiMock.mcpAnswerCall,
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

const VIEW = {
  configured: true,
  file: "/tmp/config/mcp.json",
  error: null,
  servers: [
    {
      name: "calendar",
      enabled: true,
      transport: "local",
      state: "connected",
      error: null,
      tools: [{ name: "list_events", description: "List the events", permission: "allow", destructive: false }],
    },
    {
      name: "remote-one",
      enabled: false,
      transport: "remote",
      state: "not set up",
      error: null,
      tools: [],
    },
  ],
  calls: [{ server: "calendar", tool: "list_events", at: 1_700_000_000, outcome: "done" }],
};

function serverCard(wrapper: VueWrapper, name: string) {
  const found = wrapper.findAll("section.card").find((card) => card.find("h2").text() === name);
  expect(found, name).toBeDefined();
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
  apiMock.noticesList.mockResolvedValue({ notices: [], unread: 0, quiet: false });
  apiMock.mcpState.mockResolvedValue(VIEW);
  apiMock.mcpRefresh.mockResolvedValue(VIEW);
  apiMock.mcpSetEnabled.mockResolvedValue(VIEW);
  apiMock.mcpSetTool.mockResolvedValue(VIEW);
  apiMock.mcpAddServer.mockResolvedValue(VIEW);
  apiMock.mcpRemoveServer.mockResolvedValue(VIEW);
  apiMock.mcpDisconnect.mockResolvedValue(VIEW);
  apiMock.mcpPendingCalls.mockResolvedValue([]);
  apiMock.mcpAnswerCall.mockResolvedValue([]);
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("Connected apps", () => {
  it("lists each server with its state, tools and the call log", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const calendar = serverCard(wrapper, "calendar");
    expect(calendar.text()).toContain("On this computer · Connected");
    expect(calendar.text()).toContain("List the events");
    expect((calendar.find("select").element as HTMLSelectElement).value).toBe("allow");

    const remote = serverCard(wrapper, "remote-one");
    expect(remote.text()).toContain("Remote · Not set up");
    expect(remote.text()).toContain("Connecting opens your browser to sign in.");
    expect(remote.findAll("button").map((button) => button.text())).toEqual(["Connect", "Remove"]);

    expect(wrapper.text()).toContain("calendar · list_events");
    expect(wrapper.text()).toContain("done");
    wrapper.unmount();
  });

  it("connects and disconnects a server", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    await serverCard(wrapper, "calendar").find("button").trigger("click");
    await flushPromises();
    expect(apiMock.mcpSetEnabled).toHaveBeenCalledWith("calendar", false);

    const remote = serverCard(wrapper, "remote-one");
    await remote.findAll("button").find((button) => button.text() === "Connect")!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpSetEnabled).toHaveBeenCalledWith("remote-one", true);
    wrapper.unmount();
  });

  it("shows a remote server that needs sign-in with Retry and Turn off", async () => {
    const refused = {
      ...VIEW,
      servers: [{ name: "remote-one", enabled: true, transport: "remote", state: "unreachable", error: "unauthorized", tools: [] }],
    };
    apiMock.mcpState.mockResolvedValue(refused);
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const card = serverCard(wrapper, "remote-one");
    expect(card.text()).toContain("Remote · Unreachable");
    expect(card.text()).toContain("Signing in to that server did not finish. Try connecting again.");
    expect(card.text()).toContain("Connecting opens your browser to sign in.");
    expect(card.findAll("button").map((button) => button.text())).toEqual(["Turn off", "Try again", "Remove"]);

    await card.findAll("button").find((button) => button.text() === "Try again")!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpSetEnabled).toHaveBeenCalledWith("remote-one", true);
    wrapper.unmount();
  });

  it("offers Retry and Turn off for a saved server that is not connected", async () => {
    const saved = {
      ...VIEW,
      servers: [{ name: "saved-one", enabled: true, transport: "local", state: "unreachable", error: "timeout", tools: [] }],
    };
    apiMock.mcpState.mockResolvedValue(saved);
    apiMock.mcpSetEnabled.mockResolvedValue(saved);
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const card = serverCard(wrapper, "saved-one");
    expect(card.text()).toContain("That server did not answer in time.");
    const buttons = card.findAll("button");
    expect(buttons.map((button) => button.text())).toEqual(["Turn off", "Try again", "Remove"]);

    await buttons[1]!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpSetEnabled).toHaveBeenCalledWith("saved-one", true);

    await serverCard(wrapper, "saved-one").findAll("button")[0]!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpSetEnabled).toHaveBeenCalledWith("saved-one", false);
    wrapper.unmount();
  });

  it("names the file when it cannot be used", async () => {
    apiMock.mcpState.mockResolvedValue({ configured: true, file: "/tmp/config/mcp.json", servers: [], calls: [], error: "invalid" });
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    expect(wrapper.text()).toContain("The server file /tmp/config/mcp.json could not be used.");
    expect(wrapper.text()).toContain("The server file is invalid. The line is in the log.");
    wrapper.unmount();
  });

  it("adds a server from the form with its arguments and environment", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    await wrapper.find("input[name='name']").setValue("calendar");
    await wrapper.find("input[name='command']").setValue("node");
    await wrapper.find("textarea[name='args']").setValue("server.mjs\n--port\n 3333 ");
    await wrapper.find("textarea[name='env']").setValue("CALENDAR_TOKEN=abc\nEMPTY=");
    await wrapper.find("form").trigger("submit");
    await flushPromises();

    expect(apiMock.mcpAddServer).toHaveBeenCalledWith({
      name: "calendar",
      transport: { kind: "stdio", command: "node", args: ["server.mjs", "--port", "3333"], env: { CALENDAR_TOKEN: "abc", EMPTY: "" } },
    });
    wrapper.unmount();
  });

  it("refuses the form without a name and says why", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    await wrapper.find("input[name='command']").setValue("node");
    await wrapper.find("form").trigger("submit");
    await flushPromises();

    expect(apiMock.mcpAddServer).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain("Give the server a name.");
    wrapper.unmount();
  });

  it("removes a server after a second press", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const card = serverCard(wrapper, "calendar");
    await card.findAll("button").find((button) => button.text() === "Remove")!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpRemoveServer).not.toHaveBeenCalled();

    await serverCard(wrapper, "calendar").findAll("button").find((button) => button.text() === "Remove it?")!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpRemoveServer).toHaveBeenCalledWith("calendar");
    wrapper.unmount();
  });

  it("explains per-call consent and the every-time confirmation", async () => {
    const withHints = {
      ...VIEW,
      servers: [
        {
          name: "notes",
          enabled: true,
          transport: "local",
          state: "connected",
          error: null,
          tools: [
            { name: "search", description: "Search notes", permission: "ask", destructive: false },
            { name: "delete_note", description: "Delete a note", permission: "allow", destructive: true },
          ],
        },
      ],
    };
    apiMock.mcpState.mockResolvedValue(withHints);
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const card = serverCard(wrapper, "notes");
    expect(card.text()).toContain("He asks before each call and shows you what it will send.");
    expect(card.text()).toContain("Every call is confirmed before it runs.");
    wrapper.unmount();
  });

  it("changes a tool's permission", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    await serverCard(wrapper, "calendar").find("select").setValue("deny");
    await flushPromises();
    expect(apiMock.mcpSetTool).toHaveBeenCalledWith("calendar", "list_events", "deny");
    wrapper.unmount();
  });

  it("refreshes and shows the not-set-up state", async () => {
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();
    await wrapper.findAll("button").find((button) => button.text() === "Refresh")!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpRefresh).toHaveBeenCalled();
    wrapper.unmount();

    apiMock.mcpState.mockResolvedValue({ ...VIEW, configured: false, servers: [], calls: [] });
    const empty = await mountSuspended(App, { route: "/apps" });
    await flushPromises();
    expect(empty.text()).toContain("No connected apps are set up yet.");
    expect(empty.text()).toContain("/tmp/config/mcp.json");
    empty.unmount();
  });

  it("shows a waiting call on any page with its arguments and answers it once", async () => {
    const pending = {
      id: "call-1",
      server: "calendar",
      tool: "delete_event",
      description: "Delete an event",
      arguments: { event: "standup" },
      destructive: true,
    };
    apiMock.mcpPendingCalls.mockResolvedValue([pending]);
    apiMock.mcpAnswerCall.mockResolvedValue([]);

    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const dialog = wrapper.find("[role='alertdialog']");
    expect(dialog.exists()).toBe(true);
    expect(dialog.text()).toContain("He wants to use “delete event” in the connected app “calendar”.");
    expect(dialog.text()).toContain("He asks every time.");
    expect(dialog.find("dl.spoken").text()).toBe("eventstandup");

    await dialog.findAll("button").find((button) => button.text() === "Allow once")!.trigger("click");
    await flushPromises();
    expect(apiMock.mcpAnswerCall).toHaveBeenCalledWith("call-1", true);
    expect(wrapper.find("[role='alertdialog']").exists()).toBe(false);
    wrapper.unmount();
  });

  it("shows the remote sign-in failure in Persian, right to left", async () => {
    await setLanguage("فارسی");
    const refused = {
      ...VIEW,
      servers: [{ name: "remote-one", enabled: true, transport: "remote", state: "unreachable", error: "unauthorized", tools: [] }],
    };
    apiMock.mcpState.mockResolvedValue(refused);
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const card = serverCard(wrapper, "remote-one");
    expect(card.text()).toContain("ورود به آن سرور کامل نشد. دوباره اتصال را امتحان کنید.");
    expect(card.text()).toContain("اتصال، مرورگر را برای ورود باز می‌کند.");
    wrapper.unmount();
  });

  it("shows the approval card in Persian, right to left", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.mcpPendingCalls.mockResolvedValue([
      { id: "call-1", server: "calendar", tool: "search", description: null, arguments: {}, destructive: false },
    ]);
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    const dialog = wrapper.find("[role='alertdialog']");
    expect(dialog.text()).toContain("این کار را اجازه می‌دهید؟");
    expect(dialog.findAll("button").map((button) => button.text())).toEqual(["فقط همین بار اجازه بده", "اجازه نده"]);
    wrapper.unmount();

    await setLanguage("English");
  });

  it("renders in Persian, right to left, with Persian digits", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    const wrapper = await mountSuspended(App, { route: "/apps" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    expect(wrapper.text()).toContain("برنامه‌های متصل");
    expect(wrapper.text()).toContain("روی این رایانه · متصل");
    expect(wrapper.text()).toMatch(/[۰-۹]/);
    wrapper.unmount();

    await setLanguage("English");
  });
});
