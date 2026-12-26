import { describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";

// The panel talks to the Tauri commands only through `~/lib/api`; the pages under test get
// this mock instead of the real IPC bridge.
const apiMock = vi.hoisted(() => ({
  setupInfo: vi.fn(),
  setShowDesktopDog: vi.fn(),
  setDogMonitor: vi.fn(),
  updateState: vi.fn(),
  updateCheck: vi.fn(),
  updateDownload: vi.fn(),
  updateOpenInstaller: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: vi.fn(),
    lifeAction: vi.fn(),
    rename: vi.fn(),
    setupInfo: apiMock.setupInfo,
    setShowDesktopDog: apiMock.setShowDesktopDog,
    setDogMonitor: apiMock.setDogMonitor,
    updateState: apiMock.updateState,
    updateCheck: apiMock.updateCheck,
    updateDownload: apiMock.updateDownload,
    updateOpenInstaller: apiMock.updateOpenInstaller,
  },
  errorCode: () => "internal",
}));

describe("Settings", () => {
  // The panel speaks English only (owner directive, 2026-12-26). A language saved by an
  // earlier version must not bring Persian back.
  it("offers no language switch and keeps the document in English", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "/home/owner/.config/buddy/settings.json",
      settings_file_exists: false,
      model_gateway: { state: "configured" },
      payment_gateway: { state: "not_configured" },
      identity: { state: "configured" },
      language: "fa",
      show_desktop_dog: true,
    });

    const wrapper = await mountSuspended(App, { route: "/settings" });
    await flushPromises();

    expect(wrapper.findAll("button[role='radio']")).toHaveLength(0);
    expect(wrapper.text()).toContain("Settings");
    expect(wrapper.text()).not.toContain("فارسی");
    expect(document.documentElement.lang).toBe("en");
    expect(document.documentElement.dir).toBe("ltr");
    wrapper.unmount();
  });

  // Review Focus 4: the person reads which settings keys moved and what to do; the shell's
  // reason code stays out of the interface.
  it("names the removed price keys, never the raw reason", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "/home/owner/.config/buddy/settings.json",
      settings_file_exists: true,
      model_gateway: { state: "configured" },
      payment_gateway: { state: "invalid", reason: "prices_moved_to_gateway" },
      identity: { state: "invalid", reason: "identity" },
      language: "en",
      show_desktop_dog: false,
    });

    const wrapper = await mountSuspended(App, { route: "/settings" });
    await flushPromises();

    expect(wrapper.text()).toContain(
      "Prices now come from the payment gateway. Remove `plan_prices` and `top_up_product` from the settings file.",
    );
    expect(wrapper.text()).not.toContain("prices_moved_to_gateway");
    // T4.2: the sign-in connection has its own row, and its invalid state is named.
    expect(wrapper.text()).toContain("Sign-in service");
    expect(wrapper.text()).toContain("Invalid settings");

    wrapper.unmount();
  });

  it("turns the desktop dog off and on from Settings", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "/home/owner/.config/buddy/settings.json",
      settings_file_exists: true,
      model_gateway: { state: "configured" },
      payment_gateway: { state: "configured" },
      identity: { state: "configured" },
      language: "en",
      show_desktop_dog: true,
    });
    apiMock.setShowDesktopDog.mockResolvedValue(false);
    const wrapper = await mountSuspended(App, { route: "/settings" });
    await flushPromises();

    const checkbox = wrapper.find("input[type='checkbox']");
    expect((checkbox.element as HTMLInputElement).checked).toBe(true);
    await checkbox.setValue(false);
    await flushPromises();
    expect(apiMock.setShowDesktopDog).toHaveBeenCalledWith(false);
    expect((wrapper.find("input[type='checkbox']").element as HTMLInputElement).checked).toBe(false);
    expect(wrapper.text()).toContain("Grab3D");
    wrapper.unmount();
  });

  it("lets the desktop dog move to another screen", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "/home/owner/.config/buddy/settings.json",
      settings_file_exists: true,
      model_gateway: { state: "configured" },
      payment_gateway: { state: "configured" },
      identity: { state: "configured" },
      language: "en",
      show_desktop_dog: true,
      dog_monitor: "",
      monitors: [
        { id: "name:HDMI-1", name: "HDMI-1", width: 1920, height: 1080, primary: true },
        { id: "name:DP-2", name: "DP-2", width: 2560, height: 1440, primary: false },
      ],
    });
    apiMock.setDogMonitor.mockResolvedValue("name:DP-2");
    const wrapper = await mountSuspended(App, { route: "/settings" });
    await flushPromises();

    const select = wrapper.find("select");
    expect(select.exists()).toBe(true);
    expect(select.findAll("option").map((option) => option.text())).toEqual(["Main screen", "HDMI-1", "DP-2"]);
    await select.setValue("name:DP-2");
    await flushPromises();
    expect(apiMock.setDogMonitor).toHaveBeenCalledWith("name:DP-2");
    expect((select.element as HTMLSelectElement).value).toBe("name:DP-2");
    wrapper.unmount();
  });

  it("checks updates only on request and shows download then open", async () => {
    apiMock.setupInfo.mockResolvedValue({
      settings_file: "/home/owner/.config/buddy/settings.json",
      settings_file_exists: true,
      model_gateway: { state: "configured" },
      payment_gateway: { state: "configured" },
      identity: { state: "configured" },
      language: "en",
      show_desktop_dog: false,
    });
    const idle = {
      current_version: "0.1.0",
      setup: "set_up",
      state: "idle",
      latest_version: null,
      notes: null,
      file: null,
      size: null,
      error: null,
      installer_path: null,
    };
    apiMock.updateState.mockResolvedValue(idle);
    apiMock.updateCheck.mockResolvedValue({
      ...idle,
      state: "available",
      latest_version: "0.2.0",
      notes: "A calmer dog.",
      file: "GoldenRetriever_0.2.0_amd64.deb",
      size: 5120,
    });
    apiMock.updateDownload.mockResolvedValue({ ...idle, state: "downloaded", installer_path: "/tmp/update.deb" });
    apiMock.updateOpenInstaller.mockResolvedValue({ ...idle, state: "downloaded", installer_path: "/tmp/update.deb" });
    const wrapper = await mountSuspended(App, { route: "/settings" });
    await flushPromises();

    expect(apiMock.updateCheck).not.toHaveBeenCalled();
    const findButton = (text: string) => wrapper.findAll("button").find((b) => b.text() === text)!;
    await findButton("Check for updates").trigger("click");
    await flushPromises();
    expect(apiMock.updateCheck).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain("0.2.0");
    expect(wrapper.text()).toContain("is available.");
    expect(wrapper.text()).toContain("A calmer dog.");

    await findButton("Download installer").trigger("click");
    await flushPromises();
    expect(apiMock.updateDownload).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain("Downloaded and verified. Open it to install.");

    await findButton("Open installer").trigger("click");
    await flushPromises();
    expect(apiMock.updateOpenInstaller).toHaveBeenCalledTimes(1);
    wrapper.unmount();
  });
});
