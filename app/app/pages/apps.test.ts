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
  mcpDisconnect: vi.fn(),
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
    mcpDisconnect: apiMock.mcpDisconnect,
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
  servers: [
    {
      name: "calendar",
      enabled: true,
      transport: "local",
      state: "connected",
      error: null,
      tools: [{ name: "list_events", description: "List the events", permission: "allow" }],
    },
    {
      name: "remote-one",
      enabled: true,
      transport: "remote",
      state: "unreachable",
      error: "unreachable",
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
  apiMock.mcpDisconnect.mockResolvedValue(VIEW);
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
    expect(remote.text()).toContain("Remote · Unreachable");
    expect(remote.text()).toContain("That server cannot be reached right now.");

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

    await serverCard(wrapper, "remote-one").find("button").trigger("click");
    await flushPromises();
    expect(apiMock.mcpSetEnabled).toHaveBeenCalledWith("remote-one", true);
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
