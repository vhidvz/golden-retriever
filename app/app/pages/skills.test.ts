import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, type VueWrapper } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatAmount, formatDate, formatNumber } from "~/lib/i18n";
import App from "~/app.vue";

// The page reaches the shell only through `~/lib/api`; this mock stands in for the IPC bridge,
// so the tests prove the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  lifeStatus: vi.fn(),
  skillsState: vi.fn(),
  privateSkillSave: vi.fn(),
  privateSkillDelete: vi.fn(),
  skillPolicy: vi.fn(),
  pickFolder: vi.fn(),
  skillFolderAdd: vi.fn(),
  skillFolderRemove: vi.fn(),
  skillCommandRevoke: vi.fn(),
  habitRevoke: vi.fn(),
  skillRun: vi.fn(),
  skillConfirm: vi.fn(),
  skillApprovalRevoke: vi.fn(),
  skillUndo: vi.fn(),
  helperDryRun: vi.fn(),
  helperRun: vi.fn(),
  marketplaceState: vi.fn(),
  marketplaceCatalog: vi.fn(),
  marketplaceListing: vi.fn(),
  marketplaceEntitlements: vi.fn(),
  marketplaceGrantFree: vi.fn(),
  marketplaceBuy: vi.fn(),
  marketplacePurchaseAttempts: vi.fn(),
  pollPurchase: vi.fn(),
  resumePurchase: vi.fn(),
  marketplacePublishApply: vi.fn(),
  marketplacePublishVersion: vi.fn(),
  marketplacePublisherVersions: vi.fn(),
  marketplacePublisherApplications: vi.fn(),
  marketplacePublisherEarnings: vi.fn(),
  marketplacePrepare: vi.fn(),
  marketplaceRunPlan: vi.fn(),
  marketplaceRun: vi.fn(),
  marketplaceRunStop: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    lifeStatus: apiMock.lifeStatus,
    skillsState: apiMock.skillsState,
    privateSkillSave: apiMock.privateSkillSave,
    privateSkillDelete: apiMock.privateSkillDelete,
    skillPolicy: apiMock.skillPolicy,
    pickFolder: apiMock.pickFolder,
    skillFolderAdd: apiMock.skillFolderAdd,
    skillFolderRemove: apiMock.skillFolderRemove,
    skillCommandRevoke: apiMock.skillCommandRevoke,
    habitRevoke: apiMock.habitRevoke,
    skillRun: apiMock.skillRun,
    skillConfirm: apiMock.skillConfirm,
    skillApprovalRevoke: apiMock.skillApprovalRevoke,
    skillUndo: apiMock.skillUndo,
    helperDryRun: apiMock.helperDryRun,
    helperRun: apiMock.helperRun,
    marketplaceState: apiMock.marketplaceState,
    marketplaceCatalog: apiMock.marketplaceCatalog,
    marketplaceListing: apiMock.marketplaceListing,
    marketplaceEntitlements: apiMock.marketplaceEntitlements,
    marketplaceGrantFree: apiMock.marketplaceGrantFree,
    marketplaceBuy: apiMock.marketplaceBuy,
    marketplacePurchaseAttempts: apiMock.marketplacePurchaseAttempts,
    pollPurchase: apiMock.pollPurchase,
    resumePurchase: apiMock.resumePurchase,
    marketplacePublishApply: apiMock.marketplacePublishApply,
    marketplacePublishVersion: apiMock.marketplacePublishVersion,
    marketplacePublisherVersions: apiMock.marketplacePublisherVersions,
    marketplacePublisherApplications: apiMock.marketplacePublisherApplications,
    marketplacePublisherEarnings: apiMock.marketplacePublisherEarnings,
    marketplacePrepare: apiMock.marketplacePrepare,
    marketplaceRunPlan: apiMock.marketplaceRunPlan,
    marketplaceRun: apiMock.marketplaceRun,
    marketplaceRunStop: apiMock.marketplaceRunStop,
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
  },
  errorCode: (e: unknown) => (e && typeof e === "object" && "code" in e ? (e as { code: string }).code : "internal"),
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

const SKILLS = [
  { name: "find_files", risk: "looks", arguments: ["query"], policy: "allow", available: true },
  { name: "read_file", risk: "looks", arguments: ["path"], policy: "allow", available: true },
  { name: "open_app", risk: "changes", arguments: ["name"], policy: "ask", available: true },
  { name: "open_file", risk: "changes", arguments: ["path"], policy: "ask", available: true },
  { name: "make_note", risk: "changes", arguments: ["text"], policy: "ask", available: true },
  { name: "move_file", risk: "changes", arguments: ["from", "to"], policy: "ask", available: true },
  { name: "run_command", risk: "sensitive", arguments: ["command"], policy: "ask", available: true },
  { name: "replay_workflow", risk: "changes", arguments: ["workflow", "id"], policy: "ask", available: true },
  { name: "run_helper", risk: "sensitive", arguments: ["helper", "args"], policy: "ask", available: true },
];

const HELPER = {
  name: "build",
  description: "Build the project",
  arguments: ["path"],
  risk: "changes",
  sandbox: false,
  sandbox_available: false,
  file: "/data/helpers/build.json",
  error: null,
};

const BROKEN = {
  name: "broken",
  description: "",
  arguments: [],
  risk: "changes",
  sandbox: false,
  sandbox_available: false,
  file: "/data/helpers/broken.json",
  error: "unreadable",
};

const STATE = {
  skills: SKILLS,
  folders: ["/home/person/Documents"],
  commands: ["echo hello"],
  standing: [{ key: "terminal > editor > browser", apps: ["terminal", "editor", "browser"], answer: "always" }],
  helpers: [HELPER, BROKEN],
  private_skills: [],
  last: null,
  can_undo: false,
};

const FOUND = {
  skill: "find_files",
  ok: true,
  code: "found",
  data: { count: 2 },
  detail: "/home/person/Documents/a.txt\n/home/person/Documents/b.txt",
  can_undo: false,
};

const NOTED = {
  skill: "make_note",
  ok: true,
  code: "noted",
  data: {},
  detail: "- 2026-12-14 10:00 buy milk",
  can_undo: true,
};

const MARKETPLACE_STATE = {
  setup: "configured",
  reason: null,
  signed_in: true,
  state: "configured",
  catalog_available: true,
};

const FREE_ROW = {
  id: "11111111-1111-4111-8111-111111111111",
  skill_id: "catalog-skill",
  title: "Catalog helper",
  description: "A described skill",
  publisher: { id: "22222222-2222-4222-8222-222222222222", display_name: "Official Studio", kind: "official" },
  pricing: "free",
  price_micro: 0,
  currency: "EUR",
  version: 1,
  permissions: ["storage.read", "net.local"],
  min_buddy_version: "",
  changelog: "First version",
  official: true,
  review_status: null,
};

const PAID_ROW = {
  id: "33333333-3333-4333-8333-333333333333",
  skill_id: "paid-skill",
  title: "Paid helper",
  description: "A paid described skill",
  publisher: { id: "44444444-4444-4444-8444-444444444444", display_name: "Independent Author", kind: "unofficial" },
  pricing: "paid",
  price_micro: 2_000_000,
  currency: "EUR",
  version: 2,
  permissions: ["storage.read"],
  min_buddy_version: "",
  changelog: "Second version",
  official: false,
  review_status: null,
};

const GRANTED = {
  id: "44444444-4444-4444-8444-444444444444",
  listing_id: FREE_ROW.id,
  skill_id: FREE_ROW.skill_id,
  title: FREE_ROW.title,
  version: 1,
  kind: "free",
  state: "granted",
  granted_at: "2026-12-25T10:00:00+00:00",
  expires_at: null,
};

const LISTING_DETAIL = {
  listing: { ...FREE_ROW, review_status: "approved" },
  versions: [
    {
      id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
      version: 1,
      permissions: ["storage.read", "net.local"],
      review_status: "approved",
      changelog: "First version",
      min_buddy_version: "",
      published_at: "2026-12-25T10:00:00+00:00",
      artifact_size: 142,
    },
  ],
};

const PAID_DETAIL = {
  listing: { ...PAID_ROW, review_status: "approved" },
  versions: [
    {
      id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
      version: 2,
      permissions: ["storage.read"],
      review_status: "approved",
      changelog: "Second version",
      min_buddy_version: "",
      published_at: "2026-12-25T10:00:00+00:00",
      artifact_size: 142,
    },
  ],
};

const RUN_PLAN = {
  listing_id: FREE_ROW.id,
  version: 1,
  skill_id: FREE_ROW.skill_id,
  entry: "open-notes",
  permissions: ["apps.open", "notify"],
  actions: [
    {
      id: "open-notes",
      label: { en: "Open notes", fa: "بازکردن یادداشت‌ها" },
      permissions: ["apps.open", "notify"],
      type_text: [],
      // Hostile fields must never be rendered by the Run form.
      plaintext: "secret artifact body must not render",
      command: "rm -rf /",
    },
    {
      id: "type-note",
      label: { en: "Type a note", fa: "نوشتن یادداشت" },
      permissions: ["accessibility.activate", "accessibility.type"],
      type_text: [
        {
          step: 1,
          app: "editor",
          frame: "Notes",
          role: "text",
          name: "Title",
          value: "stale-from-disk",
        },
      ],
    },
  ],
};

const RUN_RESULT = {
  listing_id: FREE_ROW.id,
  version: 1,
  action_id: "open-notes",
  ok: true,
  code: "run_done",
  steps: [
    { index: 0, kind: "open_app", ok: true, code: null },
    { index: 1, kind: "notify", ok: true, code: null },
    { index: 2, kind: "done", ok: true, code: null },
  ],
  notices: [{ en: "Notes is open.", fa: "یادداشت‌ها باز شد." }],
  done: { en: "Notes opened.", fa: "یادداشت‌ها باز شد." },
  plaintext: "secret artifact body must not render",
  command: "rm -rf /",
};

const EXECUTABLE_PLAN = {
  listing_id: FREE_ROW.id,
  version: 1,
  skill_id: FREE_ROW.skill_id,
  entry: "summarize",
  permissions: ["files.read", "notify"],
  executable: true,
  limits: { timeout_ms: 10000, memory_mib: 64, output_bytes: 65536 },
  actions: [
    {
      id: "summarize",
      label: { en: "Summarize a file", fa: "خلاصه کردن یک فایل" },
      permissions: ["files.read", "notify"],
      type_text: [],
      inputs: [
        { id: "path", label: { en: "File", fa: "فایل" }, kind: "text", required: true, max_chars: 500 },
        { id: "mode", label: { en: "Mode", fa: "حالت" }, kind: "choice", required: false, values: ["short", "detailed"] },
      ],
      plaintext: "secret artifact body must not render",
    },
  ],
};

const PRIVATE_SKILL = {
  id: 1,
  title: "Morning notes",
  description: "A checklist",
  body: "Check the calendar",
  created_at: 1,
  updated_at: 1,
};

const PENDING_APPLICATION = {
  id: "66666666-6666-4666-8666-666666666666",
  skill_id: "private-skill-1",
  title: "Morning notes",
  display_name: "Independent Author",
  status: "pending",
  kyc_status: "pending",
  pricing: "paid",
  currency: "EUR",
  proposed_price_min_micro: 2_000_000,
  proposed_price_max_micro: 4_000_000,
  approved_price_min_micro: null,
  approved_price_max_micro: null,
  decision_reason: null,
  listing_id: null,
  created_at: "2026-12-25T10:00:00+00:00",
  reviewed_at: null,
};

const EMPTY_EARNINGS = {
  publisher: null,
  accrued_micro: 0,
  withheld_micro: 0,
  paid_micro: 0,
  payouts: [],
};

const SKILL_AWAITING = {
  id: "attempt-1",
  purchase: { kind: "skill", listing_id: PAID_ROW.id, version_id: null },
  created_at: 1,
  state: "awaiting_payment",
  session_id: "cs_1",
  checkout_url: "https://checkout.pay.buddy.app/c/cs_1",
  expires_at: 1_900_000_000,
};

const SKILL_CONFIRMED = {
  id: "attempt-1",
  purchase: { kind: "skill", listing_id: PAID_ROW.id, version_id: null },
  created_at: 1,
  state: "confirmed",
  session_id: "cs_1",
};

const PREPARED = {
  listing_id: FREE_ROW.id,
  skill_id: FREE_ROW.skill_id,
  version: 1,
  state: "encrypted_cached",
  verified: true,
  encrypted_only: true,
  artifact_size: 150,
  artifact_hash: "48f1ac56bee6b64f70ef719b83a6d4ffa2c5ca4a8e92d423c9514a380d83a1c2",
  key_id: "33333333-3333-4333-8333-333333333333",
};

const EARNINGS = {
  publisher: {
    id: "77777777-7777-4777-8777-777777777777",
    display_name: "Independent Author",
    kind: "unofficial",
    kyc_status: "approved",
  },
  accrued_micro: 750_000,
  withheld_micro: 150_000,
  paid_micro: 1_250_000,
  payouts: [
    {
      id: "88888888-8888-4888-8888-888888888888",
      sale_ref: "99999999-9999-4999-8999-999999999999",
      listing_id: PAID_ROW.id,
      skill_id: PAID_ROW.skill_id,
      gross_micro: 2_000_000,
      vat_micro: 250_000,
      net_micro: 1_750_000,
      cost_micro: 100_000,
      profit_micro: 1_650_000,
      share_bp: 8100,
      share_micro: 1_620_000,
      platform_bp: 1900,
      platform_micro: 380_000,
      withheld_micro: 150_000,
      paid_micro: 1_250_000,
      offset_micro: 0,
      unpaid_micro: 300_000,
      withholding_tax_record_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
      currency: "EUR",
      status: "paid",
      created_at: null,
      paid_at: null,
    },
  ],
};

/** The marketplace card by its heading. */
function marketplaceCard(wrapper: VueWrapper) {
  return card(wrapper, "Skill marketplace");
}

/** The card whose heading is `title`, by the words a person reads. */
function card(wrapper: VueWrapper, title: string) {
  const found = wrapper.findAll("section.card").find((section) => section.find("h2").text() === title);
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
  apiMock.skillsState.mockResolvedValue(STATE);
  apiMock.privateSkillSave.mockResolvedValue(STATE);
  apiMock.privateSkillDelete.mockResolvedValue(STATE);
  apiMock.skillPolicy.mockResolvedValue(STATE);
  apiMock.pickFolder.mockResolvedValue(null);
  apiMock.skillFolderAdd.mockResolvedValue(STATE);
  apiMock.skillFolderRemove.mockResolvedValue(STATE);
  apiMock.skillCommandRevoke.mockResolvedValue({ ...STATE, commands: [] });
  apiMock.habitRevoke.mockResolvedValue({ ...STATE, standing: [] });
  apiMock.skillRun.mockResolvedValue({ state: "done", result: FOUND });
  apiMock.skillConfirm.mockResolvedValue({ state: "done", result: NOTED });
  apiMock.skillApprovalRevoke.mockResolvedValue(true);
  apiMock.skillUndo.mockResolvedValue({ ...NOTED, code: "note_taken_back", can_undo: false });
  apiMock.helperDryRun.mockResolvedValue({
    helper: "build",
    argv: ["/usr/bin/cargo", "build", "/home/person/project"],
    cwd: "/home/person/project",
    sandbox: false,
    risk: "changes",
    verify: null,
  });
  apiMock.helperRun.mockResolvedValue({ state: "done", result: { ...NOTED, skill: "run_helper", code: "helper_ran", can_undo: false } });
  apiMock.marketplaceState.mockResolvedValue(MARKETPLACE_STATE);
  apiMock.marketplaceCatalog.mockResolvedValue([]);
  apiMock.marketplaceListing.mockImplementation((id: string) => Promise.resolve(id === PAID_ROW.id ? PAID_DETAIL : LISTING_DETAIL));
  apiMock.marketplaceEntitlements.mockResolvedValue([]);
  apiMock.marketplaceGrantFree.mockResolvedValue(GRANTED);
  apiMock.marketplaceBuy.mockResolvedValue(SKILL_AWAITING);
  apiMock.marketplacePurchaseAttempts.mockResolvedValue([]);
  apiMock.pollPurchase.mockResolvedValue(SKILL_CONFIRMED);
  apiMock.resumePurchase.mockResolvedValue(SKILL_AWAITING);
  apiMock.marketplacePublishApply.mockResolvedValue(PENDING_APPLICATION);
  apiMock.marketplacePublishVersion.mockResolvedValue({
    id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
    listing_id: "11111111-1111-4111-8111-111111111111",
    skill_id: "private-skill-2",
    version: 2,
    review_status: "submitted",
    artifact_size: 142,
    changelog: "Edited the checklist",
    min_buddy_version: "",
    decision_reason: null,
    created_at: "2026-12-25T13:00:00+00:00",
    reviewed_at: null,
    published_at: null,
    yanked_at: null,
  });
  apiMock.marketplacePublisherVersions.mockResolvedValue([]);
  apiMock.marketplacePublisherApplications.mockResolvedValue([]);
  apiMock.marketplacePublisherEarnings.mockResolvedValue(EMPTY_EARNINGS);
  apiMock.marketplacePrepare.mockResolvedValue(PREPARED);
  apiMock.marketplaceRunPlan.mockResolvedValue(RUN_PLAN);
  apiMock.marketplaceRun.mockResolvedValue({ state: "done", result: RUN_RESULT });
  apiMock.marketplaceRunStop.mockResolvedValue(true);
  apiMock.setLanguage.mockResolvedValue(undefined);
});

describe("Skills", () => {
  it("lists the nine skills with their risk and a policy control", async () => {
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const what = card(wrapper, "What he may do");
    const rows = what.findAll(".known li");
    expect(rows).toHaveLength(9);
    expect(what.text()).toContain("Find files");
    expect(what.text()).toContain("always asks");
    expect(what.text()).not.toContain("Not available yet");

    // A sensitive skill has no Allow choice at all.
    const runCommand = rows.find((row) => row.text().includes("Run a command"))!;
    expect(runCommand.findAll("option").map((option) => option.text())).toEqual(["Ask", "Deny"]);
    const findFiles = rows.find((row) => row.text().includes("Find files"))!;
    expect(findFiles.findAll("option").map((option) => option.text())).toEqual(["Allow", "Ask", "Deny"]);
    wrapper.unmount();
  });

  it("creates, edits and deletes a private skill locally", async () => {
    const savedSkill = {
      id: 1,
      title: "Morning notes",
      description: "A checklist",
      body: "Check the calendar",
      created_at: 1,
      updated_at: 1,
    };
    const saved = { ...STATE, private_skills: [savedSkill] };
    apiMock.privateSkillSave.mockResolvedValue(saved);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    let cardNow = card(wrapper, "Private skills");
    expect(cardNow.text()).toContain("No private skills yet.");
    await cardNow.find("input[name='title']").setValue("Morning notes");
    await cardNow.find("textarea[name='description']").setValue("A checklist");
    await cardNow.find("textarea[name='body']").setValue("Check the calendar");
    await cardNow.find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.privateSkillSave).toHaveBeenCalledWith({
      id: null,
      title: "Morning notes",
      description: "A checklist",
      body: "Check the calendar",
    });

    cardNow = card(wrapper, "Private skills");
    expect(cardNow.text()).toContain("Morning notes");
    expect(cardNow.text()).toContain("Private");
    expect(cardNow.text()).not.toContain("Free");
    await cardNow.findAll("button").find((button) => button.text() === "Edit")!.trigger("click");
    await flushPromises();
    expect((card(wrapper, "Private skills").find("input[name='title']").element as HTMLInputElement).value).toBe("Morning notes");
    await card(wrapper, "Private skills").find("input[name='title']").setValue("Evening notes");
    apiMock.privateSkillSave.mockResolvedValue({
      ...saved,
      private_skills: [{ ...savedSkill, title: "Evening notes" }],
    });
    await card(wrapper, "Private skills").find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.privateSkillSave).toHaveBeenLastCalledWith({
      id: 1,
      title: "Evening notes",
      description: "A checklist",
      body: "Check the calendar",
    });

    apiMock.privateSkillDelete.mockResolvedValue({ ...STATE, private_skills: [] });
    await card(wrapper, "Private skills").findAll("button").find((button) => button.text() === "Delete")!.trigger("click");
    await flushPromises();
    expect(apiMock.privateSkillDelete).not.toHaveBeenCalled();
    await card(wrapper, "Private skills").findAll("button").find((button) => button.text() === "Delete it?")!.trigger("click");
    await flushPromises();
    expect(apiMock.privateSkillDelete).toHaveBeenCalledWith(1);
    expect(card(wrapper, "Private skills").text()).toContain("No private skills yet.");
    wrapper.unmount();
  });

  it("changes a policy and shows the shell's answer", async () => {
    const denied = { ...STATE, skills: SKILLS.map((skill) => (skill.name === "find_files" ? { ...skill, policy: "deny" } : skill)) };
    apiMock.skillPolicy.mockResolvedValue(denied);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const what = card(wrapper, "What he may do");
    const findFiles = what.findAll(".known li").find((row) => row.text().includes("Find files"))!;
    await findFiles.find("select").setValue("deny");
    await flushPromises();

    expect(apiMock.skillPolicy).toHaveBeenCalledWith("find_files", "deny");
    expect((findFiles.find("select").element as HTMLSelectElement).value).toBe("deny");
    wrapper.unmount();
  });

  it("adds and removes a folder", async () => {
    apiMock.pickFolder.mockResolvedValue("/home/person/Pictures");
    apiMock.skillFolderAdd.mockResolvedValue({ ...STATE, folders: [...STATE.folders, "/home/person/Pictures"] });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const folders = card(wrapper, "His folders");
    expect(folders.text()).toContain("/home/person/Documents");
    const add = folders.findAll("button").find((button) => button.text() === "Add a folder…")!;
    await add.trigger("click");
    await flushPromises();
    expect(apiMock.pickFolder).toHaveBeenCalled();
    expect(apiMock.skillFolderAdd).toHaveBeenCalledWith("/home/person/Pictures");
    expect(folders.text()).toContain("/home/person/Pictures");

    const remove = folders.findAll("button").find((button) => button.text() === "Remove")!;
    await remove.trigger("click");
    await flushPromises();
    expect(apiMock.skillFolderRemove).toHaveBeenCalledWith("/home/person/Documents");
    wrapper.unmount();
  });

  it("revokes an exact command and a standing answer", async () => {
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const commands = card(wrapper, "Approved commands");
    expect(commands.text()).toContain("echo hello");
    await commands.findAll("button").find((button) => button.text() === "Revoke")!.trigger("click");
    await flushPromises();
    expect(apiMock.skillCommandRevoke).toHaveBeenCalledWith("echo hello");

    const standing = card(wrapper, "Standing answers");
    expect(standing.text()).toContain("terminal then editor then browser");
    await standing.find("button").trigger("click");
    await flushPromises();
    expect(apiMock.habitRevoke).toHaveBeenCalledWith("terminal > editor > browser");
    wrapper.unmount();
  });

  it("runs a look and shows its result and detail", async () => {
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const runner = card(wrapper, "Try a skill");
    const chooser = runner.findAll("select")[0];
    expect(chooser).toBeDefined();
    await chooser!.setValue("find_files");
    await runner.find("input").setValue("tax");
    await runner.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();

    expect(apiMock.skillRun).toHaveBeenCalledWith("find_files", { query: "tax" });
    const last = card(wrapper, "The last result");
    expect(last.text()).toContain("He found 2 files.");
    expect(last.text()).toContain("/home/person/Documents/a.txt");
    wrapper.unmount();
  });

  it("asks before a change and confirms once", async () => {
    apiMock.skillRun.mockResolvedValue({
      state: "needs_approval",
      skill: "make_note",
      arguments: { text: "buy milk" },
      code: "would_make_note",
      command: null,
      details: null,
      can_remember: false,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const runner = card(wrapper, "Try a skill");
    const chooser = runner.findAll("select")[0];
    expect(chooser).toBeDefined();
    await chooser!.setValue("make_note");
    await runner.find("input").setValue("buy milk");
    await runner.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();

    expect(runner.text()).toContain("Shall he go ahead?");
    expect(runner.text()).toContain("note down “buy milk”");
    await runner.findAll("button").find((button) => button.text() === "Yes, run it")!.trigger("click");
    await flushPromises();
    expect(apiMock.skillConfirm).toHaveBeenCalledWith("make_note", { text: "buy milk" }, false);
    expect(card(wrapper, "The last result").text()).toContain("He noted it.");
    wrapper.unmount();
  });

  it("remembers an exact command and shows it in the approved list", async () => {
    apiMock.skillRun.mockResolvedValue({
      state: "needs_approval",
      skill: "run_command",
      arguments: { command: "echo hello" },
      code: "would_run_command",
      command: "echo hello",
      details: null,
      can_remember: true,
    });
    apiMock.skillConfirm.mockResolvedValue({
      state: "done",
      result: { skill: "run_command", ok: true, code: "command_ran", data: {}, detail: "hello\n", can_undo: false },
    });
    apiMock.skillsState.mockResolvedValue({
      ...STATE,
      commands: ["echo hello"],
      last: { skill: "run_command", ok: true, code: "command_ran", data: {}, detail: "hello\n", can_undo: false },
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const runner = card(wrapper, "Try a skill");
    const chooser = runner.findAll("select")[0];
    expect(chooser).toBeDefined();
    await chooser!.setValue("run_command");
    await runner.find("input").setValue("echo hello");
    await runner.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();
    expect(runner.text()).toContain("Always allow this exact command");
    await runner.findAll("input[type='checkbox']")[0]!.setValue(true);
    await runner.findAll("button").find((button) => button.text() === "Yes, run it")!.trigger("click");
    await flushPromises();

    expect(apiMock.skillConfirm).toHaveBeenCalledWith("run_command", { command: "echo hello" }, true);
    expect(card(wrapper, "Approved commands").text()).toContain("echo hello");
    wrapper.unmount();
  });

  it("withdraws a waiting approval when the person cancels it", async () => {
    apiMock.skillRun.mockResolvedValue({
      state: "needs_approval",
      skill: "make_note",
      arguments: { text: "not yet" },
      code: "would_make_note",
      command: null,
      details: null,
      can_remember: false,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const runner = card(wrapper, "Try a skill");
    await runner.find("select").setValue("make_note");
    await runner.find("input").setValue("not yet");
    await runner.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();
    expect(runner.text()).toContain("Shall he go ahead?");

    const cancel = runner.findAll("button").find((button) => button.text() === "Cancel");
    expect(cancel).toBeDefined();
    await cancel!.trigger("click");
    await flushPromises();
    expect(apiMock.skillApprovalRevoke).toHaveBeenCalledWith("make_note", { text: "not yet" });
    expect(runner.text()).not.toContain("Shall he go ahead?");
    wrapper.unmount();
  });

  it("withdraws a waiting helper approval when the person cancels it", async () => {
    const approvalArguments = {
      helper: "build",
      values: { path: "/home/person/project" },
      argv: ["/usr/bin/cargo", "build", "/home/person/project"],
      cwd: "/home/person/project",
      sandbox: false,
      verify: null,
      timeout_secs: 300,
    };
    apiMock.helperRun.mockResolvedValueOnce({
      state: "needs_approval",
      skill: "run_helper",
      arguments: approvalArguments,
      code: "would_run_helper",
      command: null,
      details: { helper: "build", argv: approvalArguments.argv, cwd: approvalArguments.cwd, sandbox: false, risk: "changes" },
      can_remember: false,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const section = card(wrapper, "Helpers");
    const build = section.findAll(".known li").find((row) => row.text().includes("Build the project"))!;
    await build.find("input").setValue("/home/person/project");
    await section.findAll("button").filter((button) => button.text() === "Run").pop()!.trigger("click");
    await flushPromises();
    expect(section.text()).toContain("Run this helper?");

    const cancel = section.findAll("button").find((button) => button.text() === "Cancel");
    expect(cancel).toBeDefined();
    await cancel!.trigger("click");
    await flushPromises();
    expect(apiMock.skillApprovalRevoke).toHaveBeenCalledWith("run_helper", approvalArguments);
    expect(section.text()).not.toContain("Run this helper?");
    wrapper.unmount();
  });

  it("offers the kept undo after a restart even with no last result", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, last: null, can_undo: true });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const last = card(wrapper, "The last result");
    const undo = last.find("button");
    expect(undo.text()).toBe("Undo the last change");
    await undo.trigger("click");
    await flushPromises();
    expect(apiMock.skillUndo).toHaveBeenCalled();
    wrapper.unmount();
  });

  it("undoes the last change", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, last: NOTED, can_undo: true });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const last = card(wrapper, "The last result");
    expect(last.text()).toContain("He noted it.");
    await last.find("button").trigger("click");
    await flushPromises();
    expect(apiMock.skillUndo).toHaveBeenCalled();
    expect(card(wrapper, "The last result").text()).toContain("He took the note back out.");
    wrapper.unmount();
  });

  it("disables the helpers when run_helper is denied", async () => {
    const denied = { ...STATE, skills: SKILLS.map((skill) => (skill.name === "run_helper" ? { ...skill, policy: "deny" } : skill)) };
    apiMock.skillsState.mockResolvedValue(denied);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const section = card(wrapper, "Helpers");
    expect(section.text()).toContain("You have told him not to do this.");
    const build = section.findAll(".known li").find((row) => row.text().includes("Build the project"))!;
    const dry = build.findAll("button").find((button) => button.text() === "Dry run")!;
    const run = build.findAll("button").find((button) => button.text() === "Run")!;
    expect((dry.element as HTMLButtonElement).disabled).toBe(true);
    expect((run.element as HTMLButtonElement).disabled).toBe(true);
    wrapper.unmount();
  });

  it("lists helpers, dry-runs one and asks before running it", async () => {
    apiMock.helperRun.mockResolvedValueOnce({
      state: "needs_approval",
      skill: "run_helper",
      arguments: { helper: "build", values: { path: "/home/person/project" } },
      code: "would_run_helper",
      command: null,
      details: { helper: "build", argv: ["/usr/bin/cargo", "build", "/home/person/project"], cwd: "/home/person/project", sandbox: false, risk: "changes" },
      can_remember: false,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const section = card(wrapper, "Helpers");
    expect(section.text()).toContain("Build the project");
    expect(section.text()).toContain("This file could not be read as JSON.");
    const build = section.findAll(".known li").find((row) => row.text().includes("Build the project"))!;
    await build.find("input").setValue("/home/person/project");
    await build.findAll("button").find((button) => button.text() === "Dry run")!.trigger("click");
    await flushPromises();
    expect(apiMock.helperDryRun).toHaveBeenCalledWith("build", { path: "/home/person/project" });
    expect(section.text()).toContain("/usr/bin/cargo build /home/person/project");

    await build.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();
    expect(section.text()).toContain("Run this helper?");
    await section.findAll("button").filter((button) => button.text() === "Run").pop()!.trigger("click");
    await flushPromises();
    expect(apiMock.helperRun).toHaveBeenLastCalledWith("build", { path: "/home/person/project" }, true);
    wrapper.unmount();
  });

  it("renders in Persian, right to left, with Persian digits", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.skillsState.mockResolvedValue({ ...STATE, last: FOUND });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    expect(wrapper.text()).toContain("مهارت‌ها");
    expect(wrapper.text()).toContain("چه کاری می‌تواند بکند");
    expect(card(wrapper, "آخرین نتیجه").text()).toContain(`او ${formatNumber("fa", 2)} فایل پیدا کرد.`);
    wrapper.unmount();

    await setLanguage("English");
  });

  it("shows the marketplace loading and empty states and keeps local skills working", async () => {
    let resolveCatalog: (rows: unknown[]) => void = () => {};
    apiMock.marketplaceCatalog.mockReturnValue(
      new Promise((resolve) => {
        resolveCatalog = resolve;
      }),
    );
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    expect(marketplaceCard(wrapper).text()).toContain("Loading…");
    expect(card(wrapper, "What he may do").findAll(".known li")).toHaveLength(9);
    resolveCatalog([]);
    await flushPromises();
    expect(marketplaceCard(wrapper).text()).toContain("No skills in the marketplace yet.");
    wrapper.unmount();
  });

  it("shows not set up, invalid and signed out marketplace states", async () => {
    apiMock.marketplaceState.mockResolvedValue({
      setup: "not_set_up",
      reason: null,
      signed_in: false,
      state: "not_set_up",
      catalog_available: null,
    });
    let wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    expect(marketplaceCard(wrapper).text()).toContain("The skill marketplace is not set up yet.");
    expect(apiMock.marketplaceCatalog).not.toHaveBeenCalled();
    expect(card(wrapper, "What he may do").text()).toContain("Find files");
    wrapper.unmount();

    apiMock.marketplaceState.mockResolvedValue({
      setup: "invalid",
      reason: "placeholder_host",
      signed_in: false,
      state: "invalid",
      catalog_available: null,
    });
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    expect(marketplaceCard(wrapper).text()).toContain("The skill marketplace settings are not valid.");
    expect(marketplaceCard(wrapper).text()).toContain("placeholder, not a real server");
    expect(apiMock.marketplaceCatalog).not.toHaveBeenCalled();
    wrapper.unmount();

    apiMock.marketplaceState.mockResolvedValue({
      setup: "configured",
      reason: null,
      signed_in: false,
      state: "signed_out",
      catalog_available: true,
    });
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const cardNow = marketplaceCard(wrapper);
    expect(cardNow.text()).toContain("Sign in to see your skills.");
    expect(cardNow.text()).toContain("Catalog helper");
    expect(apiMock.marketplaceEntitlements).not.toHaveBeenCalled();
    const signIn = cardNow.findAll("a").find((anchor) => anchor.text() === "Sign in");
    expect(signIn).toBeDefined();
    expect(signIn!.attributes("href")).toContain("account");
    wrapper.unmount();
  });

  it("shows unreachable with a retry that reloads the catalog", async () => {
    apiMock.marketplaceCatalog.mockRejectedValueOnce({ code: "unreachable" }).mockResolvedValueOnce([FREE_ROW]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    expect(marketplaceCard(wrapper).text()).toContain("The skill marketplace can't be reached right now.");
    const retry = marketplaceCard(wrapper).findAll("button").find((button) => button.text() === "Try again")!;
    await retry.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceState).toHaveBeenCalledTimes(2);
    expect(marketplaceCard(wrapper).text()).toContain("Catalog helper");
    wrapper.unmount();
  });

  it("shows both badge pairs, the price and the detail metadata before actions", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([{ ...FREE_ROW, body: "plaintext body must not show" }, PAID_ROW]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const cardNow = marketplaceCard(wrapper);
    const rows = cardNow.findAll(".marketplace-row");
    expect(rows).toHaveLength(2);
    const freeRow = rows.find((row) => row.text().includes("Catalog helper"))!;
    const paidRow = rows.find((row) => row.text().includes("Paid helper"))!;

    expect(freeRow.text()).toContain("A described skill");
    expect(freeRow.text()).toContain("Official Studio");
    expect(freeRow.text()).toContain("Free");
    expect(freeRow.text()).toContain("Official");
    expect(freeRow.text()).not.toContain("plaintext body must not show");
    expect(freeRow.text().indexOf("Catalog helper")).toBeLessThan(freeRow.text().indexOf("A described skill"));
    expect(freeRow.text().indexOf("A described skill")).toBeLessThan(freeRow.text().indexOf("Get"));

    expect(paidRow.text()).toContain("Paid");
    expect(paidRow.text()).toContain("Unofficial");
    expect(paidRow.text()).toContain("Price: 2.00 EUR");
    const buy = paidRow.findAll("button").find((button) => button.text() === "Buy for 2.00 EUR")!;
    expect(buy).toBeDefined();
    expect((buy.element as HTMLButtonElement).disabled).toBe(false);
    expect(paidRow.text()).not.toContain("Buying paid skills is not available yet.");
    expect(paidRow.text().indexOf("Paid helper")).toBeLessThan(paidRow.text().indexOf("A paid described skill"));
    expect(paidRow.text().indexOf("A paid described skill")).toBeLessThan(paidRow.text().indexOf("Buy for 2.00 EUR"));

    await freeRow.findAll("button").find((button) => button.text() === "Details")!.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceListing).toHaveBeenCalledWith(FREE_ROW.id);
    expect(freeRow.text()).toContain("Publisher:");
    expect(freeRow.text()).toContain("Official Studio");
    expect(freeRow.text()).toContain("Reviewed and approved");
    expect(freeRow.text()).toContain("Reads his files");
    expect(freeRow.text()).toContain("Uses local services");
    expect(freeRow.text()).toContain("Version 1");
    wrapper.unmount();
  });

  it("grants a free entitlement through the command and shows it included", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const row = marketplaceCard(wrapper).find(".marketplace-row");
    const get = row.findAll("button").find((button) => button.text() === "Get")!;
    expect(get).toBeDefined();
    await get.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceGrantFree).toHaveBeenCalledWith(FREE_ROW.id);
    expect(row.text()).toContain("Included");
    expect(row.findAll("button").some((button) => button.text() === "Get")).toBe(false);
    wrapper.unmount();
  });

  it("prepares an entitled skill, shows the verified encrypted cache state and never renders plaintext", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    apiMock.marketplacePrepare.mockResolvedValue({
      ...PREPARED,
      // Hostile extra fields must never reach the view: the page only reads verified metadata.
      plaintext: "secret skill plaintext must not render",
      body: "secret body must not render",
      wrapped_key: "secret wrapped key must not render",
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const row = marketplaceCard(wrapper).find(".marketplace-row");
    const prepare = row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!;
    expect(prepare).toBeDefined();
    await prepare.trigger("click");
    await flushPromises();

    expect(apiMock.marketplacePrepare).toHaveBeenCalledWith(FREE_ROW.id, FREE_ROW.version);
    expect(row.text()).toContain("Included");
    expect(row.text()).toContain("Encrypted copy verified and saved");
    expect(row.text()).not.toContain("secret skill plaintext");
    expect(row.text()).not.toContain("secret body");
    expect(row.text()).not.toContain("secret wrapped key");
    expect(row.text()).not.toContain("48f1ac56bee6b64f70ef719b83a6d4ffa2c5ca4a8e92d423c9514a380d83a1c2");
    expect(row.findAll("button").some((button) => button.text() === "Fetch encrypted skill")).toBe(false);
    wrapper.unmount();
  });

  it("offers the fetch action for a paid entitled version instead of the unavailable stub", async () => {
    const paidEntitlement = { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: PAID_ROW.version };
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([paidEntitlement]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const row = marketplaceCard(wrapper).find(".marketplace-row");
    const prepare = row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!;
    expect(prepare).toBeDefined();
    expect((prepare.element as HTMLButtonElement).disabled).toBe(false);
    expect(row.text()).not.toContain("Using marketplace skills is not available yet.");
    await prepare.trigger("click");
    await flushPromises();
    expect(apiMock.marketplacePrepare).toHaveBeenCalledWith(PAID_ROW.id, PAID_ROW.version);
    wrapper.unmount();
  });

  it("words prepare errors for entitlement, tampering, offline and signed-out states without a cache claim", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    const cases = [
      ["entitlement_required", "You need this skill before its copy can be fetched."],
      ["artifact_verification_failed", "This skill failed its security check and was not saved."],
      ["unreachable", "The skill marketplace can't be reached right now."],
      ["not_signed_in", "Sign in to see your skills."],
    ] as const;
    for (const [code, sentence] of cases) {
      apiMock.marketplacePrepare.mockRejectedValueOnce({ code });
      const wrapper = await mountSuspended(App, { route: "/skills" });
      await flushPromises();
      const row = marketplaceCard(wrapper).find(".marketplace-row");
      const prepare = row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!;
      expect(prepare, code).toBeDefined();
      await prepare.trigger("click");
      await flushPromises();
      expect(row.text()).toContain(sentence);
      expect(row.text()).not.toContain("Encrypted copy verified and saved");
      wrapper.unmount();
    }
  });

  it("shows an unknown entitlement honestly when the personal read fails", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockRejectedValue({ code: "unavailable" });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Entitlement unknown");
    expect(row.text()).not.toContain("Included");
    expect(apiMock.marketplaceGrantFree).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it("shows a paid skill's price with Persian digits and right-to-left layout", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const cardNow = card(wrapper, "بازارگاه مهارت‌ها");
    const row = cardNow.find(".marketplace-row");
    expect(row.text()).toContain("پولی");
    expect(row.text()).toContain("غیررسمی");
    expect(row.text()).toContain(formatAmount("fa", 2_000_000));
    expect(row.text()).not.toContain(formatAmount("en", 2_000_000));
    expect(row.text()).toMatch(/[۰-۹]/);
    const buy = row.findAll("button").find((button) => button.text().includes(formatAmount("fa", 2_000_000)))!;
    expect(buy).toBeDefined();
    expect((buy.element as HTMLButtonElement).disabled).toBe(false);
    wrapper.unmount();

    await setLanguage("English");
  });

  it("buys a paid skill through checkout and shows awaiting, resume and check states", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const row = marketplaceCard(wrapper).find(".marketplace-row");
    const buy = row.findAll("button").find((button) => button.text() === "Buy for 2.00 EUR")!;
    await buy.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceBuy).toHaveBeenCalledWith(PAID_ROW.id, "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb");
    expect(row.text()).toContain("Waiting for payment in your browser");
    const reopen = row.findAll("button").find((button) => button.text() === "Open payment page again")!;
    expect(reopen).toBeDefined();
    await reopen.trigger("click");
    await flushPromises();
    expect(apiMock.resumePurchase).toHaveBeenCalledWith("attempt-1");

    apiMock.marketplaceEntitlements.mockResolvedValue([
      { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: PAID_ROW.version, kind: "paid" },
    ]);
    const check = row.findAll("button").find((button) => button.text() === "Check payment")!;
    expect(check).toBeDefined();
    await check.trigger("click");
    await flushPromises();
    expect(apiMock.pollPurchase).toHaveBeenCalledWith("attempt-1");
    expect(apiMock.marketplaceEntitlements).toHaveBeenCalledTimes(2);
    expect(row.text()).toContain("Included");
    wrapper.unmount();
  });

  it("shows creating, confirmed, failed and expired checkout states and resumes a persisted attempt", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplacePurchaseAttempts.mockResolvedValue([{ ...SKILL_AWAITING, state: "creating" }]);
    let wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    let row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Preparing the payment page…");
    expect(row.findAll("button").find((button) => button.text() === "Try again")).toBeDefined();
    wrapper.unmount();

    for (const [attempt, sentence] of [
      [{ ...SKILL_AWAITING, state: "failed", session_id: "cs_1" }, "The payment did not go through."],
      [{ ...SKILL_AWAITING, state: "expired", session_id: "cs_1" }, "The payment page expired without payment."],
    ] as const) {
      apiMock.marketplacePurchaseAttempts.mockResolvedValue([attempt]);
      wrapper = await mountSuspended(App, { route: "/skills" });
      await flushPromises();
      row = marketplaceCard(wrapper).find(".marketplace-row");
      expect(row.text()).toContain(sentence);
      expect(row.findAll("button").find((button) => button.text() === "Buy for 2.00 EUR")).toBeDefined();
      wrapper.unmount();
    }

    apiMock.marketplacePurchaseAttempts.mockResolvedValue([SKILL_CONFIRMED]);
    apiMock.marketplaceEntitlements.mockResolvedValue([]);
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Payment received. Your access updates when the server confirms it.");
    expect(row.text()).not.toContain("Included");
    wrapper.unmount();
  });

  it("words signed-out, not-configured, refused and already-owned purchase outcomes", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceState.mockResolvedValue({ ...MARKETPLACE_STATE, signed_in: false, state: "signed_out" });
    let wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    let row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Sign in to buy this skill.");
    expect(row.findAll("a").find((anchor) => anchor.text() === "Sign in")).toBeDefined();
    wrapper.unmount();

    apiMock.marketplaceState.mockResolvedValue(MARKETPLACE_STATE);
    apiMock.marketplaceBuy.mockRejectedValueOnce({ code: "payments_not_configured" });
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    row = marketplaceCard(wrapper).find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "Buy for 2.00 EUR")!.trigger("click");
    await flushPromises();
    expect(row.text()).toContain("Payment is not set up yet.");
    wrapper.unmount();

    apiMock.marketplaceBuy.mockRejectedValueOnce({ code: "already_owned" });
    apiMock.marketplaceEntitlements.mockResolvedValueOnce([]).mockResolvedValue([
      { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: PAID_ROW.version, kind: "paid" },
    ]);
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    row = marketplaceCard(wrapper).find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "Buy for 2.00 EUR")!.trigger("click");
    await flushPromises();
    expect(row.text()).toContain("You already own this skill.");
    expect(row.text()).toContain("Included");
    wrapper.unmount();
  });

  it("shows revoked, expired, unknown and update states and only fetches an update on the explicit action", async () => {
    const paidEntitlement = { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: 1, kind: "paid" };
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([paidEntitlement]);
    let wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    let row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Included");
    expect(row.text()).toContain("Version 2 is available. Fetch it explicitly to update.");
    expect(apiMock.marketplacePrepare).not.toHaveBeenCalled();
    await row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!.trigger("click");
    await flushPromises();
    expect(apiMock.marketplacePrepare).toHaveBeenCalledWith(PAID_ROW.id, 2);
    wrapper.unmount();

    apiMock.marketplaceEntitlements.mockResolvedValue([{ ...paidEntitlement, state: "revoked" }]);
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Revoked or refunded");
    expect(row.text()).not.toContain("Fetch encrypted skill");
    wrapper.unmount();

    apiMock.marketplaceEntitlements.mockResolvedValue([{ ...paidEntitlement, state: "expired" }]);
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Expired");
    wrapper.unmount();

    apiMock.marketplaceEntitlements.mockRejectedValue({ code: "unavailable" });
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Entitlement unknown");
    expect(row.text()).not.toContain("Included");
    wrapper.unmount();
  });

  it("treats a listing missing from a later successful entitlement read as revoked, never free", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValueOnce([
      { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: PAID_ROW.version, kind: "paid" },
    ]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Included");
    apiMock.marketplacePrepare.mockRejectedValueOnce({ code: "entitlement_required" });
    apiMock.marketplaceEntitlements.mockResolvedValueOnce([]);
    await row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!.trigger("click");
    await flushPromises();
    expect(row.text()).toContain("Revoked or refunded");
    expect(row.text()).not.toContain("Included");
    wrapper.unmount();
  });

  it("shows a yanked entitled version when the listing detail no longer offers it", async () => {
    const paidEntitlement = { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: 1, kind: "paid" };
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([paidEntitlement]);
    apiMock.marketplaceListing.mockResolvedValue({
      listing: { ...PAID_ROW, review_status: "approved" },
      versions: [
        {
          version: 2,
          permissions: ["storage.read"],
          review_status: "approved",
          changelog: "Second version",
          min_buddy_version: "",
          published_at: "2026-12-25T10:00:00+00:00",
          artifact_size: 142,
        },
      ],
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const row = marketplaceCard(wrapper).find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "Details")!.trigger("click");
    await flushPromises();
    expect(row.text()).toContain("Your version 1 is no longer offered.");
    expect(row.text()).toContain("Version 2 is available. Fetch it explicitly to update.");
    wrapper.unmount();
  });

  it("publishes a private skill with the form fields and shows it pending", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: [PRIVATE_SKILL] });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    let privateCard = card(wrapper, "Private skills");
    await privateCard.findAll("button").find((button) => button.text() === "Publish")!.trigger("click");
    await flushPromises();

    const form = card(wrapper, "Private skills").find("form.publish-form");
    expect(form.exists()).toBe(true);
    expect(form.text()).toContain("Publish this skill");
    expect((form.find("input[name='publish_title']").element as HTMLInputElement).value).toBe("Morning notes");
    expect((form.find("textarea[name='publish_description']").element as HTMLTextAreaElement).value).toBe("A checklist");
    expect((form.find("select[name='publish_pricing']").element as HTMLSelectElement).value).toBe("paid");
    const submit = form.find("button[type='submit']");
    expect((submit.element as HTMLButtonElement).disabled).toBe(true);

    await form.find("input[name='publisher_name']").setValue("Independent Author");
    await form.find("input[name='price_min']").setValue("2");
    await form.find("input[name='price_max']").setValue("4");
    await form.find("input[name='publish_terms']").setValue(true);
    await flushPromises();
    expect((submit.element as HTMLButtonElement).disabled).toBe(false);
    await form.trigger("submit");
    await flushPromises();

    expect(apiMock.marketplacePublishApply).toHaveBeenCalledWith({
      display_name: "Independent Author",
      title: "Morning notes",
      description: "A checklist",
      skill_id: "private-skill-1",
      pricing: "paid",
      price_min_micro: 2_000_000,
      price_max_micro: 4_000_000,
      currency: "EUR",
      terms: "accepted",
      manifest: { permissions: [], entry: "main.js" },
    });
    privateCard = card(wrapper, "Private skills");
    expect(privateCard.text()).toContain("Request submitted. It is pending the server's review.");
    expect(privateCard.text()).toContain("Pending");
    expect(privateCard.text()).toContain("Morning notes");
    expect(privateCard.text()).toContain("Private");
    expect(apiMock.privateSkillDelete).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it("accepts Persian digits and the Persian decimal mark in the price fields", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: [PRIVATE_SKILL] });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const privateCard = card(wrapper, "Private skills");
    await privateCard.findAll("button").find((button) => button.text() === "Publish")!.trigger("click");
    await flushPromises();
    const form = card(wrapper, "Private skills").find("form.publish-form");
    await form.find("input[name='publisher_name']").setValue("Independent Author");
    await form.find("input[name='price_min']").setValue("۲٫۵");
    await form.find("input[name='price_max']").setValue("۵");
    await form.find("input[name='publish_terms']").setValue(true);
    await form.trigger("submit");
    await flushPromises();

    expect(apiMock.marketplacePublishApply).toHaveBeenCalledWith(
      expect.objectContaining({ price_min_micro: 2_500_000, price_max_micro: 5_000_000 }),
    );
    wrapper.unmount();
  });

  it("lets the person publish for free with zero prices and no price range", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: [PRIVATE_SKILL] });
    apiMock.marketplacePublishApply.mockResolvedValue({
      ...PENDING_APPLICATION,
      pricing: "free",
      proposed_price_min_micro: 0,
      proposed_price_max_micro: 0,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const privateCard = card(wrapper, "Private skills");
    await privateCard.findAll("button").find((button) => button.text() === "Publish")!.trigger("click");
    await flushPromises();
    const form = card(wrapper, "Private skills").find("form.publish-form");
    await form.find("input[name='publisher_name']").setValue("Independent Author");
    await form.find("select[name='publish_pricing']").setValue("free");
    await form.find("input[name='publish_terms']").setValue(true);
    await flushPromises();

    expect(form.text()).toContain("A free listing has no price range; the server reviews it as free.");
    expect(form.find("input[name='price_min']").exists()).toBe(false);
    const submit = form.find("button[type='submit']");
    expect((submit.element as HTMLButtonElement).disabled).toBe(false);
    await form.trigger("submit");
    await flushPromises();
    expect(apiMock.marketplacePublishApply).toHaveBeenCalledWith({
      display_name: "Independent Author",
      title: "Morning notes",
      description: "A checklist",
      skill_id: "private-skill-1",
      pricing: "free",
      price_min_micro: 0,
      price_max_micro: 0,
      currency: "EUR",
      terms: "accepted",
      manifest: { permissions: [], entry: "main.js" },
    });
    wrapper.unmount();
  });

  it("shows pending, approved and rejected applications, marks the published skill Unofficial and keeps every private copy", async () => {
    const skills = [
      PRIVATE_SKILL,
      { ...PRIVATE_SKILL, id: 2, title: "Approved skill", description: "Approved description", body: "B" },
      { ...PRIVATE_SKILL, id: 3, title: "Rejected skill", description: "Rejected description", body: "C" },
    ];
    const applications = [
      PENDING_APPLICATION,
      {
        ...PENDING_APPLICATION,
        id: "66666666-6666-4666-8666-666666666667",
        skill_id: "private-skill-2",
        title: "Approved skill",
        status: "approved",
        kyc_status: "approved",
        pricing: "paid",
        approved_price_min_micro: 1_500_000,
        approved_price_max_micro: 4_000_000,
        decision_reason: "Looks good",
        reviewed_at: "2026-12-25T11:00:00+00:00",
      },
      {
        ...PENDING_APPLICATION,
        id: "66666666-6666-4666-8666-666666666668",
        skill_id: "private-skill-3",
        title: "Rejected skill",
        status: "rejected",
        kyc_status: "none",
        pricing: "paid",
        decision_reason: null,
        reviewed_at: "2026-12-25T12:00:00+00:00",
      },
    ];
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: skills });
    apiMock.marketplacePublisherApplications.mockResolvedValue(applications);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const privateCard = card(wrapper, "Private skills");
    const rows = privateCard.findAll("ul.known")[0]!.findAll("li");
    expect(rows).toHaveLength(3);
    expect(rows[0]!.text()).toContain("Publication pending");
    expect(rows[1]!.text()).toContain("Published · Unofficial");
    expect(rows[2]!.text()).toContain("Publication rejected");
    expect(privateCard.text()).toContain("Morning notes");
    expect(privateCard.text()).toContain("Approved skill");
    expect(privateCard.text()).toContain("Rejected skill");
    expect(privateCard.text()).toContain("Status: Pending");
    expect(privateCard.text()).toContain("Status: Approved");
    expect(privateCard.text()).toContain("Status: Rejected");
    expect(privateCard.text()).toContain("Identity check: Approved");
    expect(privateCard.text()).toContain("Identity check: Not started");
    expect(privateCard.text()).toContain("Pricing: Paid");
    expect(privateCard.text()).toContain("Approved price: 1.50 EUR – 4.00 EUR");
    expect(privateCard.text()).toContain("Decision reason: Looks good");
    expect(privateCard.text()).toContain("Decision reason: No reason was given.");
    expect(apiMock.privateSkillDelete).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it("submits an edited published skill as a new version and keeps the private copy", async () => {
    const skill = { ...PRIVATE_SKILL, id: 2, title: "Approved skill", body: "Check the calendar\nOpen mail" };
    const listingId = "11111111-1111-4111-8111-111111111111";
    const approved = {
      ...PENDING_APPLICATION,
      id: "66666666-6666-4666-8666-666666666667",
      skill_id: "private-skill-2",
      title: "Approved skill",
      status: "approved",
      kyc_status: "approved",
      approved_price_min_micro: 1_500_000,
      approved_price_max_micro: 4_000_000,
      decision_reason: "Looks good",
      listing_id: listingId,
    };
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: [skill] });
    apiMock.marketplacePublisherApplications.mockResolvedValue([approved]);
    apiMock.marketplacePublisherVersions.mockResolvedValue([
      {
        id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa0",
        listing_id: listingId,
        skill_id: "private-skill-2",
        version: 1,
        review_status: "published",
        artifact_size: 100,
        changelog: "first",
        min_buddy_version: "",
        decision_reason: null,
        created_at: "2026-12-25T10:00:00+00:00",
        reviewed_at: "2026-12-25T11:00:00+00:00",
        published_at: "2026-12-25T11:00:00+00:00",
        yanked_at: null,
      },
    ]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    let privateCard = card(wrapper, "Private skills");
    expect(privateCard.text()).toContain("Version 1 · Published");
    expect(apiMock.marketplacePublisherVersions).toHaveBeenCalledWith(listingId);
    await privateCard.findAll("button").find((button) => button.text() === "New version")!.trigger("click");
    await flushPromises();
    const form = card(wrapper, "Private skills").find("form.publish-form");
    expect(form.exists()).toBe(true);
    await form.find("textarea[name='version_changelog']").setValue("Edited the checklist");
    await form.trigger("submit");
    await flushPromises();

    expect(apiMock.marketplacePublishVersion).toHaveBeenCalledWith({
      listing_id: listingId,
      skill_id: "private-skill-2",
      artifact: "Check the calendar\nOpen mail",
      changelog: "Edited the checklist",
      min_buddy_version: "",
    });
    privateCard = card(wrapper, "Private skills");
    expect(privateCard.text()).toContain("Version 2 submitted. It is pending the server's review.");
    expect(privateCard.text()).toContain("Version 2 · In review");
    expect(privateCard.text()).toContain("Approved skill");
    expect(apiMock.privateSkillDelete).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it("shows the disabled-publishers error and keeps the private copy", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: [PRIVATE_SKILL] });
    apiMock.marketplacePublishApply.mockRejectedValue({ code: "user_publishers_disabled" });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const privateCard = card(wrapper, "Private skills");
    await privateCard.findAll("button").find((button) => button.text() === "Publish")!.trigger("click");
    await flushPromises();
    const form = card(wrapper, "Private skills").find("form.publish-form");
    await form.find("input[name='publisher_name']").setValue("Independent Author");
    await form.find("input[name='price_min']").setValue("2");
    await form.find("input[name='publish_terms']").setValue(true);
    await form.trigger("submit");
    await flushPromises();

    expect(card(wrapper, "Private skills").text()).toContain("Publishing skills is turned off on this server.");
    expect(card(wrapper, "Private skills").text()).toContain("Morning notes");
    expect(card(wrapper, "Private skills").text()).toContain("Private");
    expect(apiMock.privateSkillDelete).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it("shows the server's earnings figures untouched with an unknown age", async () => {
    apiMock.marketplacePublisherEarnings.mockResolvedValue(EARNINGS);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const earningsCard = card(wrapper, "Creator earnings");
    expect(earningsCard.text()).toContain("Independent Author");
    expect(earningsCard.text()).toContain("Identity check: Approved");
    expect(earningsCard.text()).toContain(formatAmount("en", 750_000));
    expect(earningsCard.text()).toContain(formatAmount("en", 150_000));
    expect(earningsCard.text()).toContain(formatAmount("en", 1_250_000));
    for (const value of [2_000_000, 250_000, 1_750_000, 100_000, 1_650_000, 1_620_000, 380_000, 300_000]) {
      expect(earningsCard.text()).toContain(formatAmount("en", value));
    }
    expect(earningsCard.text()).toContain(`${formatNumber("en", 8100)} bp`);
    expect(earningsCard.text()).toContain(`${formatNumber("en", 1900)} bp`);
    expect(earningsCard.text()).not.toContain("75%");
    expect(earningsCard.text()).not.toContain("25%");
    expect(earningsCard.text()).toContain("Age unknown");
    expect(earningsCard.text()).toContain(`Listing: ${PAID_ROW.id}`);
    expect(earningsCard.text()).toContain(`Skill: ${PAID_ROW.skill_id}`);
    expect(earningsCard.text()).toContain("Paid");
    expect(earningsCard.text()).toContain("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
    wrapper.unmount();
  });

  it("renders publication and earnings in Persian with Persian digits and no local arithmetic", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.skillsState.mockResolvedValue({
      ...STATE,
      private_skills: [PRIVATE_SKILL, { ...PRIVATE_SKILL, id: 2, title: "Published skill", body: "B" }],
    });
    apiMock.marketplacePublisherApplications.mockResolvedValue([
      {
        ...PENDING_APPLICATION,
        id: "66666666-6666-4666-8666-666666666667",
        skill_id: "private-skill-2",
        title: "Published skill",
        status: "approved",
        kyc_status: "approved",
        pricing: "paid",
        approved_price_min_micro: 1_500_000,
        approved_price_max_micro: 1_500_000,
        decision_reason: "تأیید شد",
      },
    ]);
    apiMock.marketplacePublisherEarnings.mockResolvedValue(EARNINGS);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    const privateCard = card(wrapper, "مهارت‌های خصوصی");
    expect(privateCard.text()).toContain("منتشرشده · غیررسمی");
    expect(privateCard.text()).toContain(formatAmount("fa", 1_500_000));
    expect(privateCard.text()).toMatch(/[۰-۹]/);

    const earningsCard = card(wrapper, "درآمد سازنده");
    expect(earningsCard.text()).toContain(formatAmount("fa", 750_000));
    expect(earningsCard.text()).toContain(formatAmount("fa", 150_000));
    expect(earningsCard.text()).toContain(formatAmount("fa", 1_250_000));
    expect(earningsCard.text()).toContain(formatAmount("fa", 300_000));
    expect(earningsCard.text()).toContain(`${formatNumber("fa", 8100)} واحد پایه`);
    expect(earningsCard.text()).toContain(`${formatNumber("fa", 1900)} واحد پایه`);
    expect(earningsCard.text()).toContain("سن نامعلوم");
    expect(earningsCard.text()).not.toContain(formatAmount("en", 750_000));
    expect(earningsCard.text()).toMatch(/[۰-۹]/);
    wrapper.unmount();

    await setLanguage("English");
  });

  it("runs a verified prepared skill from the Run form and never renders plaintext or commands", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();

    const row = marketplaceCard(wrapper).find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!.trigger("click");
    await flushPromises();
    const run = row.findAll("button").find((button) => button.text() === "Run")!;
    expect(run).toBeDefined();
    await run.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceRunPlan).toHaveBeenCalledWith(FREE_ROW.id, FREE_ROW.version);
    const form = row.find("form");
    expect(form.exists()).toBe(true);
    const actionSelect = form.find("select");
    expect((actionSelect.element as HTMLSelectElement).value).toBe("open-notes");
    expect(row.text()).toContain("Permissions: Opens applications, Shows notices");
    expect(row.text()).not.toContain("secret artifact body must not render");
    expect(row.text()).not.toContain("rm -rf /");

    expect((form.find("button[type='submit']").element as HTMLButtonElement).disabled).toBe(false);
    await form.trigger("submit");
    await flushPromises();
    expect(apiMock.marketplaceRun).toHaveBeenCalledWith(FREE_ROW.id, FREE_ROW.version, "open-notes", {}, false);
    expect(row.text()).toContain("The skill finished.");
    expect(row.text()).toContain("Notes is open.");
    expect(row.text()).toContain("Notes opened.");
    expect(row.text()).not.toContain("secret artifact body must not render");
    expect(row.text()).not.toContain("rm -rf /");

    await row.find("form select").setValue("type-note");
    await flushPromises();
    const valueInput = row.find("form input");
    expect(valueInput.exists()).toBe(true);
    expect((valueInput.element as HTMLInputElement).value).toBe("");
    expect(row.text()).not.toContain("stale-from-disk");
    expect(row.text()).toContain("You type this value here for this run; it is not saved.");
    await valueInput.setValue("hello from the form");
    await row.find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.marketplaceRun).toHaveBeenLastCalledWith(FREE_ROW.id, FREE_ROW.version, "type-note", { "1": "hello from the form" }, false);
    wrapper.unmount();
  });

  it("asks for approval in the Run form, confirms with the same values and shows denied results", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    const arguments_ = { listing_id: FREE_ROW.id, version: 1, action_id: "type-note", artifact_hash: "hash", values_fingerprint: "fingerprint" };
    apiMock.marketplaceRun.mockResolvedValueOnce({
      state: "needs_approval",
      skill: "marketplace_run",
      arguments: arguments_,
      code: "would_marketplace_run",
      details: {
        listing_id: FREE_ROW.id,
        version: 1,
        action_id: "type-note",
        label: { en: "Type a note", fa: "نوشتن یادداشت" },
        permissions: ["accessibility.activate", "accessibility.type"],
        reasons: ["sensitive_target", "policy_ask"],
      },
      can_remember: false,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const row = marketplaceCard(wrapper).find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!.trigger("click");
    await flushPromises();
    await row.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();
    await row.find("form select").setValue("type-note");
    await flushPromises();
    await row.find("form input").setValue("value for approval");
    await row.find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.marketplaceRun).toHaveBeenCalledWith(FREE_ROW.id, 1, "type-note", { "1": "value for approval" }, false);
    expect(row.text()).toContain("Allow this skill to run?");
    expect(row.text()).toContain("Type a note");
    expect(row.text()).toContain("Activates controls in apps, Types in approved fields");
    expect(row.text()).toContain("This action targets a sensitive or destructive screen, so it always asks.");
    expect(row.text()).toContain("Your skill policy asks before this action.");
    expect(row.text()).not.toContain("value for approval");

    await row.findAll("button").find((button) => button.text() === "Yes, run it")!.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceRun).toHaveBeenLastCalledWith(FREE_ROW.id, 1, "type-note", { "1": "value for approval" }, true);
    expect(row.text()).toContain("The skill finished.");

    // Cancelling withdraws the matching approval in the shell.
    apiMock.marketplaceRun.mockResolvedValueOnce({
      state: "needs_approval",
      skill: "marketplace_run",
      arguments: arguments_,
      code: "would_marketplace_run",
      details: {
        listing_id: FREE_ROW.id,
        version: 1,
        action_id: "type-note",
        label: { en: "Type a note", fa: "نوشتن یادداشت" },
        permissions: ["accessibility.type"],
        reasons: ["policy_ask"],
      },
      can_remember: false,
    });
    await row.find("form select").setValue("type-note");
    await flushPromises();
    await row.find("form input").setValue("again");
    await row.find("form").trigger("submit");
    await flushPromises();
    const approvalCard = row.find(".marketplace-run .confirm");
    await approvalCard.findAll("button").find((button) => button.text() === "Cancel")!.trigger("click");
    await flushPromises();
    expect(apiMock.skillApprovalRevoke).toHaveBeenCalledWith("marketplace_run", arguments_);

    apiMock.marketplaceRun.mockRejectedValueOnce({ code: "blocked_target" });
    await row.find("form select").setValue("type-note");
    await flushPromises();
    await row.find("form input").setValue("denied value");
    await row.find("form").trigger("submit");
    await flushPromises();
    expect(row.text()).toContain("This action targets a window this computer refuses to control.");
    wrapper.unmount();
  });

  it("prefers a granted entitlement row and shows its expiry", async () => {
    const expires = "2027-01-01T00:00:00+00:00";
    apiMock.marketplaceCatalog.mockResolvedValue([PAID_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([
      { ...GRANTED, listing_id: PAID_ROW.id, skill_id: PAID_ROW.skill_id, version: 1, kind: "paid", state: "revoked", expires_at: null },
      {
        ...GRANTED,
        listing_id: PAID_ROW.id,
        skill_id: PAID_ROW.skill_id,
        version: 2,
        kind: "paid",
        state: "granted",
        expires_at: expires,
      },
    ]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const row = marketplaceCard(wrapper).find(".marketplace-row");
    expect(row.text()).toContain("Included");
    expect(row.text()).toContain("Access expires");
    expect(row.text()).toContain(formatDate("en", Math.floor(Date.parse(expires) / 1000)));
    expect(row.text()).not.toContain("Revoked or refunded");
    expect(row.findAll("button").some((button) => button.text() === "Fetch encrypted skill")).toBe(true);
    wrapper.unmount();
  });

  it("shows payout identity and age from the server timestamps and unknown only when absent", async () => {
    const created = "2026-12-25T10:00:00+00:00";
    const paid = "2026-12-26T10:00:00+00:00";
    apiMock.marketplacePublisherEarnings.mockResolvedValueOnce({
      ...EARNINGS,
      payouts: [{ ...EARNINGS.payouts[0], created_at: created, paid_at: paid }],
    });
    let wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    let text = card(wrapper, "Creator earnings").text();
    expect(text).toContain(`Listing: ${PAID_ROW.id}`);
    expect(text).toContain(`Skill: ${PAID_ROW.skill_id}`);
    expect(text).toContain(`Age: ${formatDate("en", Math.floor(Date.parse(paid) / 1000))}`);
    expect(text).toContain(`Created: ${formatDate("en", Math.floor(Date.parse(created) / 1000))}`);
    expect(text).toContain(`Paid on: ${formatDate("en", Math.floor(Date.parse(paid) / 1000))}`);
    wrapper.unmount();

    apiMock.marketplacePublisherEarnings.mockResolvedValueOnce({
      ...EARNINGS,
      payouts: [{ ...EARNINGS.payouts[0], listing_id: null, skill_id: null, created_at: null, paid_at: null }],
    });
    wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    text = card(wrapper, "Creator earnings").text();
    expect(text).toContain("Listing: Unknown");
    expect(text).toContain("Skill: Unknown");
    expect(text).toContain("Age unknown");
    wrapper.unmount();
  });

  it("shows an approved free application as Free with its decision reason", async () => {
    apiMock.skillsState.mockResolvedValue({ ...STATE, private_skills: [PRIVATE_SKILL] });
    apiMock.marketplacePublisherApplications.mockResolvedValue([
      {
        ...PENDING_APPLICATION,
        skill_id: "private-skill-1",
        status: "approved",
        kyc_status: "approved",
        pricing: "free",
        proposed_price_min_micro: 0,
        proposed_price_max_micro: 0,
        approved_price_min_micro: 0,
        approved_price_max_micro: 0,
        decision_reason: "Approved as free",
      },
    ]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const text = card(wrapper, "Private skills").text();
    expect(text).toContain("Pricing: Free");
    expect(text).toContain("Approved price: Free");
    expect(text).toContain("Decision reason: Approved as free");
    expect(text).toContain("Published · Unofficial");
    wrapper.unmount();
  });

  it("shows executable inputs, limits and a Stop control, and runs with input-id values", async () => {
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    apiMock.marketplaceRunPlan.mockResolvedValue(EXECUTABLE_PLAN);
    let finish!: (outcome: unknown) => void;
    apiMock.marketplaceRun.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const row = marketplaceCard(wrapper).find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "Fetch encrypted skill")!.trigger("click");
    await flushPromises();
    await row.findAll("button").find((button) => button.text() === "Run")!.trigger("click");
    await flushPromises();

    const form = row.find("form");
    expect(row.text()).toContain("Limits:");
    expect(row.text()).toContain("Time limit: 10,000 ms");
    expect(row.text()).toContain("Memory limit: 64 MiB");
    expect(row.text()).toContain("Output limit: 65,536 bytes");
    expect(row.text()).toContain("Reads files in approved folders, Shows notices");
    expect(form.text()).toContain("File");
    expect(form.text()).toContain("Mode");
    expect(form.text()).toContain("At most 500 characters.");
    expect((form.find("input").element as HTMLInputElement).required).toBe(true);
    expect((form.find("input").element as HTMLInputElement).maxLength).toBe(500);
    const modeSelect = form.findAll("select")[1]!;
    expect(modeSelect.findAll("option").map((option) => option.text())).toEqual(["—", "short", "detailed"]);
    expect((form.find("button[type='submit']").element as HTMLButtonElement).disabled).toBe(true);

    await form.find("input").setValue("notes.txt");
    await modeSelect.setValue("detailed");
    await row.find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.marketplaceRun).toHaveBeenCalledWith(FREE_ROW.id, FREE_ROW.version, "summarize", { path: "notes.txt", mode: "detailed" }, false);
    const stop = row.findAll("button").find((button) => button.text() === "Stop")!;
    expect(stop).toBeDefined();
    await stop.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceRunStop).toHaveBeenCalled();

    finish({
      state: "done",
      result: {
        listing_id: FREE_ROW.id,
        version: 1,
        action_id: "summarize",
        ok: true,
        code: "run_done",
        steps: [],
        notices: [{ en: "hello from skill", fa: "hello from skill" }],
        done: { en: "Done", fa: "انجام شد" },
        data: "Summary text",
      },
    });
    await flushPromises();
    expect(row.text()).toContain("The skill finished.");
    expect(row.text()).toContain("Summary text");
    expect(row.text()).toContain("hello from skill");
    expect(row.text()).toContain("Done");
    expect(row.text()).not.toContain("secret artifact body must not render");

    // artifact_invalid is shown with the design's skill_invalid sentence.
    apiMock.marketplaceRun.mockRejectedValueOnce({ code: "artifact_invalid" });
    await row.find("form input").setValue("notes.txt");
    await row.find("form").trigger("submit");
    await flushPromises();
    expect(row.text()).toContain("This skill can't run: its file is not valid for this app.");
    wrapper.unmount();
  });

  it("shows executable approval reasons and localizes stop and error codes in Persian", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    apiMock.marketplaceRunPlan.mockResolvedValue(EXECUTABLE_PLAN);
    const arguments_ = { listing_id: FREE_ROW.id, version: 1, action_id: "summarize", artifact_hash: "hash", values_fingerprint: "fp" };
    apiMock.marketplaceRun.mockResolvedValueOnce({
      state: "needs_approval",
      skill: "marketplace_run",
      arguments: arguments_,
      code: "would_marketplace_run",
      details: {
        listing_id: FREE_ROW.id,
        version: 1,
        action_id: "summarize",
        label: { en: "Summarize a file", fa: "خلاصه کردن یک فایل" },
        permissions: ["files.read", "notify"],
        reasons: ["executable_run"],
      },
      can_remember: false,
    });
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    const row = card(wrapper, "بازارگاه مهارت‌ها").find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "دریافت مهارت رمزگذاری‌شده")!.trigger("click");
    await flushPromises();
    await row.findAll("button").find((button) => button.text() === "اجرا")!.trigger("click");
    await flushPromises();
    expect(row.text()).toContain("محدودیت‌ها:");
    expect(row.text()).toContain("مهلت:");
    expect(row.text()).toMatch(/[۰-۹]/);
    await row.find("form input").setValue("یادداشت");
    await row.find("form").trigger("submit");
    await flushPromises();
    expect(row.text()).toContain("مهارت اجرایی پیش از نخستین اجرا همیشه دسترسی‌ها و محدودیت‌هایش را نشان می‌دهد.");
    expect(row.text()).not.toContain("یادداشت");
    apiMock.marketplaceRun.mockResolvedValueOnce({
      state: "done",
      result: {
        listing_id: FREE_ROW.id,
        version: 1,
        action_id: "summarize",
        ok: false,
        code: "stopped_by_person",
        steps: [],
        notices: [],
        done: null,
      },
    });
    await row.findAll("button").find((button) => button.text() === "بله، اجرا کن")!.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceRun).toHaveBeenLastCalledWith(FREE_ROW.id, 1, "summarize", { path: "یادداشت", mode: "" }, true);
    expect(row.text()).toContain("توسط شما متوقف شد.");
    wrapper.unmount();
    await setLanguage("English");
  });

  it("renders the Run form in Persian with right-to-left layout", async () => {
    await setLanguage("فارسی");
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.marketplaceCatalog.mockResolvedValue([FREE_ROW]);
    apiMock.marketplaceEntitlements.mockResolvedValue([GRANTED]);
    const wrapper = await mountSuspended(App, { route: "/skills" });
    await flushPromises();
    expect(document.documentElement.dir).toBe("rtl");
    const row = card(wrapper, "بازارگاه مهارت‌ها").find(".marketplace-row");
    await row.findAll("button").find((button) => button.text() === "دریافت مهارت رمزگذاری‌شده")!.trigger("click");
    await flushPromises();
    await row.findAll("button").find((button) => button.text() === "اجرا")!.trigger("click");
    await flushPromises();
    expect(apiMock.marketplaceRunPlan).toHaveBeenCalledWith(FREE_ROW.id, FREE_ROW.version);
    const form = row.find("form");
    expect(form.text()).toContain("کنش");
    expect(form.text()).toContain("دسترسی‌ها");
    expect(form.text()).toContain("دسترسی‌ها: برنامه‌ها را باز می‌کند, پیام نشان می‌دهد");
    const options = form.find("select").findAll("option").map((option) => option.text());
    expect(options).toContain("بازکردن یادداشت‌ها");
    await form.find("select").setValue("type-note");
    await flushPromises();
    expect(row.find("form").text()).toContain("مقدار برای");
    expect(row.find("form").text()).toContain("Title");
    expect(row.find("form").text()).toContain("این مقدار را برای همین اجرا اینجا می‌نویسید؛ ذخیره نمی‌شود.");
    wrapper.unmount();
    await setLanguage("English");
  });
});
