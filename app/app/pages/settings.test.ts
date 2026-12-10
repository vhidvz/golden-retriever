import { describe, expect, it, vi } from "vitest";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { api } from "~/lib/api";
import App from "~/app.vue";

// The panel talks to the Tauri commands only through `~/lib/api`; the pages under test get
// this mock instead of the real IPC bridge.
const apiMock = vi.hoisted(() => ({
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: vi.fn(),
    lifeAction: vi.fn(),
    rename: vi.fn(),
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
  },
  errorCode: () => "internal",
}));

describe("Settings", () => {
  it("switches to Persian and the document follows", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "/home/owner/.config/buddy/settings.json",
      settings_file_exists: false,
      model_gateway: { state: "configured" },
      payment_gateway: { state: "not_configured" },
      language: "en",
    });
    apiMock.setLanguage.mockResolvedValue(undefined);

    const wrapper = await mountSuspended(App, { route: "/settings" });

    const radios = wrapper.findAll("button[role='radio']");
    expect(radios.map((r) => r.text())).toEqual(["English", "فارسی"]);

    const fa = radios.find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");

    expect(api.setLanguage).toHaveBeenCalledWith("fa");
    expect(document.documentElement.dir).toBe("rtl");
    expect(document.documentElement.lang).toBe("fa");
  });
});
