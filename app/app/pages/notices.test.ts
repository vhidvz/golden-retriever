import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";

const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  noticesList: vi.fn(),
  noticesSeen: vi.fn(),
  noticesAction: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    noticesList: apiMock.noticesList,
    noticesSeen: apiMock.noticesSeen,
    noticesAction: apiMock.noticesAction,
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
  state: { name: "Rex", activity: "stand", quiet: false, privacy: false, hidden: false, age_days: 1, stage: "puppy", food_out: false, water_out: false },
  needs: { fatigue: 0.1, hunger: 0.2, thirst: 0.3, boredom: 0.4, social: 0.5, itch: 0.6, stiffness: 0.7 },
  asleep_by_user: false,
  show_desktop_dog: false,
  data_dir: "/tmp/buddy",
};

const NOW = Math.floor(Date.now() / 1000);

const NEED = {
  key: "need-hunger",
  kind: "need",
  created: NOW - 180,
  read: false,
  quiet: false,
  data: { need: "hunger", value: 0.8, threshold: 0.66 },
};

const PROPOSAL = {
  key: "proposal-1",
  kind: "proposal",
  created: NOW - 60,
  read: false,
  quiet: false,
  data: { skill: "make_note", arguments: { text: "buy milk" } },
};

const RESULT = {
  key: "result-2",
  kind: "result",
  created: NOW - 30,
  read: false,
  quiet: false,
  data: { skill: "make_note", arguments: { text: "buy milk" }, ok: true, code: "noted" },
};

const WELCOME = {
  key: "welcome-back",
  kind: "welcome_back",
  created: NOW - 5,
  read: false,
  quiet: false,
  data: { digest: { need: 2, offer: 1, proposal: 1, result: 0, error: 1, total: 5, waiting: 4 } },
};

const WORKFLOW_OFFER = {
  key: "workflow-offer-42",
  kind: "workflow_offer",
  created: NOW - 8,
  read: false,
  quiet: false,
  data: {
    id: "42",
    shape: "shape-1",
    steps: [
      { kind: "open_app", app: "browser" },
      { kind: "type_text", app: "browser", frame: "Invoices", role: "text", name: "Reference", text: "" },
    ],
  },
};

const OFFER = {
  key: "offer-9",
  kind: "offer",
  created: NOW - 10,
  read: false,
  quiet: false,
  data: { id: "9", habit: "terminal > editor > browser", app: "browser", his_idea: true },
};

function view(notices: unknown[]) {
  return { notices, unread: 0, quiet: false };
}

/** The notice whose heading is `title`. */
function notice(wrapper: VueWrapper, title: string) {
  const found = wrapper.findAll("article.notice").find((card) => card.find("h3").text() === title);
  expect(found, title).toBeDefined();
  return found!;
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
  apiMock.noticesList.mockResolvedValue(view([]));
  apiMock.noticesSeen.mockResolvedValue(view([]));
  apiMock.noticesAction.mockResolvedValue(view([]));
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("Notices", () => {
  it("shows a need card with its action and Later", async () => {
    apiMock.noticesList.mockResolvedValue(view([NEED]));
    apiMock.noticesSeen.mockResolvedValue(view([NEED]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "My bowl is looking empty");
    expect(card.text()).toContain("Could we get some dinner?");
    expect(card.findAll("button").map((button) => button.text())).toEqual(["Feed", "Later", "Why?"]);
    wrapper.unmount();
  });

  it("runs a need action", async () => {
    apiMock.noticesList.mockResolvedValue(view([NEED]));
    apiMock.noticesSeen.mockResolvedValue(view([NEED]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    await notice(wrapper, "My bowl is looking empty").findAll("button").find((button) => button.text() === "Feed")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("need-hunger", "feed");
    expect(wrapper.findAll("article.notice")).toHaveLength(0);
    expect(wrapper.text()).toContain("He has not needed anything yet.");
    wrapper.unmount();
  });

  it("shows a proposal with Run and Not now, and runs it", async () => {
    apiMock.noticesList.mockResolvedValue(view([PROPOSAL]));
    apiMock.noticesSeen.mockResolvedValue(view([PROPOSAL]));
    apiMock.noticesAction.mockResolvedValue(view([RESULT]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "He is waiting for your answer");
    expect(card.text()).toContain("note down “buy milk”");
    await card.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("proposal-1", "run");
    expect(notice(wrapper, "He did it.").text()).toContain("Make a note");
    wrapper.unmount();
  });

  it("shows an offer with all four answers and posts always", async () => {
    apiMock.noticesList.mockResolvedValue(view([OFFER]));
    apiMock.noticesSeen.mockResolvedValue(view([OFFER]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "I have an idea");
    expect(card.text()).toContain("terminal > editor > browser");
    expect(card.text()).toContain("browser");
    expect(card.findAll("button").map((button) => button.text())).toEqual(["Yes, go ahead", "Always", "Not now", "Don't ask again", "Why?"]);
    await card.findAll("button").find((button) => button.text() === "Always")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("offer-9", "always");
    wrapper.unmount();
  });

  it("clears all the cards", async () => {
    apiMock.noticesList.mockResolvedValue(view([NEED, PROPOSAL]));
    apiMock.noticesSeen.mockResolvedValue(view([NEED, PROPOSAL]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    await wrapper.findAll("button").find((button) => button.text() === "Clear all")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("", "clear");
    expect(wrapper.findAll("article.notice")).toHaveLength(0);
    wrapper.unmount();
  });

  it("marks the cards seen when the page opens", async () => {
    apiMock.noticesList.mockResolvedValue(view([NEED]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();
    expect(apiMock.noticesSeen).toHaveBeenCalled();
    wrapper.unmount();
  });

  it("announces a new card politely", async () => {
    vi.useFakeTimers();
    apiMock.noticesList.mockResolvedValueOnce(view([]));
    apiMock.noticesSeen.mockResolvedValue(view([]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    apiMock.noticesList.mockResolvedValue(view([NEED]));
    await vi.advanceTimersByTimeAsync(2000);
    await flushPromises();

    expect(wrapper.find(".sr-only").text()).toContain("My bowl is looking empty");
    wrapper.unmount();
    vi.useRealTimers();
  });

  it("shows the unread count as text in the sidebar", async () => {
    apiMock.noticesList.mockResolvedValue({ notices: [], unread: 2, quiet: false });
    const wrapper = await mountSuspended(App, { route: "/settings" });
    await flushPromises();

    const noticelink = wrapper.findAll("nav.sidebar a").find((link) => link.text().includes("Notices"))!;
    expect(noticelink.text()).toContain("2");
    wrapper.unmount();
  });

  it("renders in Persian, right to left, with Persian digits", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.noticesList.mockResolvedValue(view([NEED]));
    apiMock.noticesSeen.mockResolvedValue(view([NEED]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    expect(wrapper.text()).toContain("اعلان‌ها");
    expect(wrapper.text()).toContain("کاسه‌ام خالی به نظر می‌رسد");
    expect(wrapper.text()).toMatch(/[۰-۹]/);
    expect(wrapper.text()).not.toContain("My bowl is looking empty");
    wrapper.unmount();

    await setLanguage("English");
  });
  it("summarizes what waited while you were away in one welcome-back digest card", async () => {
    apiMock.noticesList.mockResolvedValue(view([WELCOME]));
    apiMock.noticesSeen.mockResolvedValue(view([WELCOME]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "You're back");
    expect(card.text()).toContain("I kept your spot warm.");
    expect(card.text()).toContain("While you were out: 2 care notes, 1 idea, 1 request, 1 problem.");
    expect(card.text()).toContain("Waiting for you: 4.");
    expect(card.findAll("button").map((button) => button.text())).toEqual(["Dismiss", "Why?"]);
    await card.find("button").trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("welcome-back", "dismiss");
    wrapper.unmount();
  });

  it("keeps the warm line when an older welcome-back card has no digest", async () => {
    const old = { ...WELCOME, data: {} };
    apiMock.noticesList.mockResolvedValue(view([old]));
    apiMock.noticesSeen.mockResolvedValue(view([old]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();
    const card = notice(wrapper, "You're back");
    expect(card.text()).toContain("I kept your spot warm.");
    expect(card.text()).not.toContain("While you were out");
    expect(card.text()).not.toContain("Waiting for you");
    wrapper.unmount();
  });

  it("shows the welcome-back digest in Persian with Persian digits", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    const faWelcome = {
      ...WELCOME,
      data: { digest: { need: 2, offer: 1, proposal: 0, result: 0, error: 0, total: 3, waiting: 3 } },
    };
    apiMock.noticesList.mockResolvedValue(view([faWelcome]));
    apiMock.noticesSeen.mockResolvedValue(view([faWelcome]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const card = notice(wrapper, "برگشتید");
    expect(card.text()).toContain("جایتان را گرم نگه داشتم.");
    expect(card.text()).toContain("در مدتی که نبودید: ۲ یادآوری مراقبت، ۱ ایده.");
    expect(card.text()).toContain("در انتظار شما: ۳.");
    expect(card.text()).not.toContain("While you were out");
    wrapper.unmount();
    await setLanguage("English");
  });

  it("shows a workflow-draft offer as a plain storyboard and sends each answer", async () => {
    apiMock.noticesList.mockResolvedValue(view([WORKFLOW_OFFER]));
    apiMock.noticesSeen.mockResolvedValue(view([WORKFLOW_OFFER]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "I noticed a routine");
    expect(card.text()).toContain("You often do this: Bring browser forward, Type in Reference in browser.");
    expect(card.findAll("button").map((button) => button.text())).toEqual([
      "Prepare a draft",
      "Always prepare it",
      "Not now",
      "Don't ask again",
      "Why?",
    ]);
    await card.findAll("button").find((button) => button.text() === "Prepare a draft")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("workflow-offer-42", "yes");
    wrapper.unmount();
  });

  it("shows the workflow-draft offer in Persian", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.noticesList.mockResolvedValue(view([WORKFLOW_OFFER]));
    apiMock.noticesSeen.mockResolvedValue(view([WORKFLOW_OFFER]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();
    expect(document.documentElement.dir).toBe("rtl");
    const card = notice(wrapper, "یک روال دیدم");
    expect(card.text()).toContain("این کار را زیاد انجام می‌دهید:");
    expect(card.findAll("button").map((button) => button.text())).toEqual([
      "یک پیش‌نویس آماده کن",
      "همیشه آماده کن",
      "الان نه",
      "دیگر نپرس",
      "چرا؟",
    ]);
    wrapper.unmount();
    await setLanguage("English");
  });

  it("shows the observations behind an offer and sends Don't offer this here", async () => {
    const withWhy = {
      ...OFFER,
      data: { ...OFFER.data, why: { times: 6, days: 3, accepted: 2, declined: 1 } },
    };
    apiMock.noticesList.mockResolvedValue(view([withWhy]));
    apiMock.noticesSeen.mockResolvedValue(view([withWhy]));
    apiMock.noticesAction.mockResolvedValue(view([]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "I have an idea");
    expect(card.find(".why").exists()).toBe(false);
    const toggle = card.findAll("button").find((button) => button.text() === "Why?")!;
    expect(toggle.attributes("aria-expanded")).toBe("false");
    await toggle.trigger("click");
    const why = card.find(".why");
    expect(why.exists()).toBe(true);
    expect(why.text()).toContain("You did this sequence 6 times on 3 days.");
    expect(why.text()).toContain("You said yes 2 times.");
    expect(why.text()).toContain("You said not now once.");
    expect(card.find("button.why-toggle").text()).toBe("Hide why");
    expect(card.find("button.why-toggle").attributes("aria-expanded")).toBe("true");

    await why.findAll("button").find((button) => button.text() === "Don't offer this here")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("offer-9", "dont_offer_here");
    wrapper.unmount();
  });

  it("gives a proposal and a need their own observations, and only offers Don't offer where it applies", async () => {
    apiMock.noticesList.mockResolvedValue(view([PROPOSAL, NEED]));
    apiMock.noticesSeen.mockResolvedValue(view([PROPOSAL, NEED]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const proposal = notice(wrapper, "He is waiting for your answer");
    await proposal.findAll("button").find((button) => button.text() === "Why?")!.trigger("click");
    expect(proposal.find(".why").text()).toContain("This is what you asked for: note down “buy milk”.");
    expect(proposal.find(".why").text()).toContain("It needs your yes before it runs.");
    expect(proposal.find(".why").findAll("button").map((button) => button.text())).toEqual(["Don't offer this here"]);

    const need = notice(wrapper, "My bowl is looking empty");
    await need.findAll("button").find((button) => button.text() === "Why?")!.trigger("click");
    expect(need.find(".why").text()).toContain("His Hunger is at 80%; the mark where he speaks up is 66%.");
    expect(need.find(".why").findAll("button")).toHaveLength(0);
    wrapper.unmount();
  });

  it("shows the cautious line for an older card with no evidence and prunes a closed Why when the card goes", async () => {
    const older = { ...OFFER, data: { id: "9", habit: "terminal > editor > browser", app: "browser", his_idea: true } };
    apiMock.noticesList.mockResolvedValueOnce(view([older])).mockResolvedValue(view([NEED]));
    apiMock.noticesSeen.mockResolvedValueOnce(view([older])).mockResolvedValue(view([NEED]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();
    const card = notice(wrapper, "I have an idea");
    await card.findAll("button").find((button) => button.text() === "Why?")!.trigger("click");
    expect(card.find(".why").text()).toContain("He noticed this from what you have been doing lately.");
    expect(card.find(".why").text()).not.toContain("0 times");
    // The card disappears on a poll; a later card with the same fixed key must open closed.
    await vi.waitFor(() => {
      expect(wrapper.findAll("article.notice").some((item) => item.find("h3").text() === "My bowl is looking empty")).toBe(true);
    }, { timeout: 3500 });
    const need = notice(wrapper, "My bowl is looking empty");
    expect(need.find(".why").exists()).toBe(false);
    await need.findAll("button").find((button) => button.text() === "Why?")!.trigger("click");
    expect(need.find(".why").text()).toContain("His Hunger is at 80%");
    wrapper.unmount();
  });

  it("offers Don't offer this here on a watched routine and sends it", async () => {
    const offer = {
      ...WORKFLOW_OFFER,
      data: { ...WORKFLOW_OFFER.data, why: { times: 5, days: 2, accepted: 0, declined: 0 } },
    };
    apiMock.noticesList.mockResolvedValue(view([offer]));
    apiMock.noticesSeen.mockResolvedValue(view([offer]));
    apiMock.noticesAction.mockResolvedValue(view([]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();
    const card = notice(wrapper, "I noticed a routine");
    await card.findAll("button").find((button) => button.text() === "Why?")!.trigger("click");
    expect(card.find(".why").text()).toContain("This routine happened 5 times on 2 days.");
    expect(card.find(".why").text()).toContain("You haven't answered this one yet.");
    await card.find(".why").findAll("button").find((button) => button.text() === "Don't offer this here")!.trigger("click");
    await flushPromises();
    expect(apiMock.noticesAction).toHaveBeenCalledWith("workflow-offer-42", "dont_offer_here");
    wrapper.unmount();
  });

  it("shows the why counts in Persian digits", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    const whyOffer = { ...OFFER, data: { ...OFFER.data, why: { times: 6, days: 3, accepted: 2, declined: 0 } } };
    apiMock.noticesList.mockResolvedValue(view([whyOffer]));
    apiMock.noticesSeen.mockResolvedValue(view([whyOffer]));
    const wrapper = await mountSuspended(App, { route: "/notices" });
    await flushPromises();

    const card = notice(wrapper, "یک فکر دارم");
    await card.findAll("button").find((button) => button.text() === "چرا؟")!.trigger("click");
    expect(card.find(".why").text()).toContain("این ترتیب را ۶ بار در ۳ روز انجام دادید.");
    expect(card.find(".why").text()).toContain("۲ بار بله گفتید.");
    wrapper.unmount();
    await setLanguage("English");
  });

});
