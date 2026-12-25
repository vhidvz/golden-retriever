// Typed wrappers around the app's commands. The shapes mirror the Rust serde output in
// src-tauri/src; a change on one side is a change on both.

import { Channel, invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";

export type Activity = string;

export interface StateMsg {
  name: string;
  activity: Activity;
  variant: number;
  intensity: number;
  /** Unix time the activity began, and how long he means to keep at it (0 = until done). */
  started: number;
  planned_secs: number;
  /** Differs for every instance of an activity, so no two look identical. */
  seed: number;
  x_frac: number;
  speed_px: number;
  facing: number;
  hidden: boolean;
  privacy: boolean;
  quiet: boolean;
  growth: number;
  scale: number;
  stage: string;
  age_days: number;
  size_px: number;
  valence: number;
  arousal: number;
  sleepiness: number;
  /** 0..1: he did not understand what was said and is trying to. */
  confusion: number;
  being_dragged: boolean;
  ducked: boolean;
  user_here: boolean;
  food_out: boolean;
  water_out: boolean;
  /** True while he is off on one of his own short trips to the park (D-067). */
  at_park: boolean;
  /** How hard the machine is working, 0..1; the renderer eases off when it is high. */
  load: number;
}

/** A one-off `buddy-event` payload from the core (`ServerMsg::Event`): a name and its args. */
export interface BuddyEvent {
  name: string;
  args: Record<string, unknown>;
}

export interface Needs {
  fatigue: number;
  hunger: number;
  thirst: number;
  boredom: number;
  social: number;
  itch: number;
  stiffness: number;
}

export interface LifeStatus {
  state: StateMsg;
  needs: Needs;
  asleep_by_user: boolean;
  /** Whether the desktop dog is drawn (D-039). Off hides the hide/show action. */
  show_desktop_dog: boolean;
  data_dir: string;
}

export type LifeAction =
  | "pet" | "praise" | "feed" | "water" | "play" | "sleep" | "wake" | "show" | "hide"
  | "quiet_on" | "quiet_off" | "privacy_on" | "privacy_off";

/** Where a cue's meaning came from (FR-TRAIN-1). */
export type TrainingSource = "instinct" | "taught" | "learned";

/** One cue and the trick it means to him. */
export interface KnownWord {
  cue: string;
  trick: string;
  strength: number;
  source: TrainingSource;
  rewards: number;
  corrections: number;
}

/** One of the sixteen tricks he can do, with its built-in cue. */
export interface Trick {
  id: string;
  name: string;
  cue: string;
}

export interface TrainingState {
  known: KnownWord[];
  tricks: Trick[];
}

/** What the core understood, in the Rust enum's serde shape (adjacently tagged). */
export type Heard =
  | { kind: "cue"; detail: string }
  | { kind: "praise" }
  | { kind: "treat" }
  | { kind: "approval" }
  | { kind: "correction" }
  | { kind: "stop" }
  | { kind: "quiet" }
  | { kind: "remember"; detail: string }
  | { kind: "teach"; detail: { cue: string; trick: string } }
  | { kind: "yes" }
  | { kind: "always" }
  | { kind: "not_now" }
  | { kind: "no_help" }
  | { kind: "task"; detail: { request: string; skill: string | null; argument: string | null } }
  | { kind: "called" }
  | { kind: "chat" }
  | { kind: "unknown" };

/** A memory he was told to keep, as the Train page lists it. */
export interface MemoryView {
  id: number;
  ts: number;
  text: string;
  language: string;
  source: string;
}

/** The kinds of feedback the Train page can give after hearing a cue. */
export type FeedbackKind = "praise" | "treat" | "correct" | "quiet" | "stop";

/**
 * What an utterance meant and what came of it. `message` is a stable code the page words in
 * the person's language: obeyed, puzzled, praised, corrected, remembered, and so on.
 */
export interface HearOutcome {
  heard: Heard;
  trick: string | null;
  strength: number | null;
  memory: MemoryView | null;
  message: string;
}

/**
 * One row of the journal. The store's public read has no row id, so `id` is this list's own
 * key: 0 is the newest row.
 */
export interface JournalRow {
  id: number;
  ts: number;
  kind: string;
}

/** A routine he noticed from the order of applications, with how the person answered offers. */
export interface LearnedHabit {
  key: string;
  apps: string[];
  times: number;
  days: number;
  accepted: number;
  declined: number;
  standing_yes: boolean;
  never: boolean;
  last_seen: number;
}

/** A saved routine, as the About page lists it. */
export interface KnownRoutine {
  id: number;
  name: string;
  apps: string[];
  steps: number;
  created_at: number;
  last_run: number | null;
  runs: number;
  successes: number;
  failures: number;
  standing_yes: boolean;
  never: boolean;
}

/** The shared counts the About page shows: his age in days, visits, pets and name calls. */
export interface Together {
  days: number;
  sessions: number;
  pets: number;
  name_calls: number;
}

/** What he has learned about the person: only what they told him and what he noticed. */
export interface AboutYou {
  memories: MemoryView[];
  taught: KnownWord[];
  habits: LearnedHabit[];
  routines: KnownRoutine[];
  together: Together;
}

/** One note from a reflection: what he noticed, its evidence and a confidence word. */
export interface ReflectionNote {
  id: number;
  text: string;
  evidence: string;
  confidence: string;
  created_at: number;
  updated_at: number;
  seen: number;
}

/** The reflection state: the nightly switch, local model, notes and readiness. */
export interface ReflectionView {
  enabled: boolean;
  model: string | null;
  models: string[];
  notes: ReflectionNote[];
  last_run_at: number | null;
  last_run_added: number | null;
  running: boolean;
  blocker: string | null;
}

/** One word he was taught on a day, for the daily line. */
export interface DailyTaught {
  cue: string;
  trick: string;
}

/** One day as he would tell it, counted from the journal's kinds (D-067). */
export interface DailyNote {
  /** Local midnight of that day, Unix seconds. */
  day: number;
  watched: boolean;
  petted: number;
  praised: number;
  treated: number;
  fed: number;
  watered: number;
  played: number;
  self_fed: number;
  self_drank: number;
  napped: number;
  park: number;
  taught: DailyTaught[];
}

export interface ExportResult {
  path: string;
}

/** One line of the Talk's visible conversation; it lives only in the page. */
export interface ChatLine {
  from: "person" | "panel";
  text: string;
}

/** What came of a spoken request for the computer. */
export type TaskOutcome =
  | { state: "ran"; result: SkillResult }
  | { state: "waiting"; proposal: string }
  | { state: "helper_waiting"; helper: string; arguments: Record<string, string>; preview: HelperPreview }
  | { state: "denied" };

/** What the core understood, the model's answer when one was asked for, and what a request did. */
export interface TalkOutcome {
  heard: HearOutcome;
  answer: string | null;
  task: TaskOutcome | null;
}

/** One of the nine senses, as the Senses page switches it (FR-SENSE-1, D-042). */
export type SenseSource =
  | "system" | "desktop" | "window_titles" | "screen" | "camera" | "microphone" | "accessibility" | "context" | "glances";

export type SensesSettings = Record<SenseSource, boolean>;
export type SensesAgentState = "idle" | "listening" | "thinking" | "awaiting_approval" | "executing" | "done" | "stopped" | "error";

/** One action a desktop plan asks for; coordinates are screen pixels after validation. */
export interface DesktopAction {
  action: string;
  [key: string]: unknown;
}

export type PlanConfidence = "sure" | "not_sure";

/** What the last desktop task can still rewind (D-069): counts and limit codes only. */
export interface RewindView {
  available: boolean;
  field_count: number;
  window_restorable: boolean;
  skill_restorable: boolean;
  limits: string[];
}

/** The outcome of one rewind: what came back and what could not. */
export interface RewindResultView {
  restored_fields: number;
  restored_window: boolean;
  undone_skill: boolean;
  limits: string[];
}

export interface PendingPlanView {
  request: string;
  round: number;
  risky: boolean;
  say: string | null;
  confidence: PlanConfidence;
  actions: DesktopAction[];
}

export interface SenseModelChoice {
  route: "local" | "remote";
  model: string;
}

export interface SensesCapabilities {
  screen: boolean;
  camera: boolean;
  microphone: boolean;
  accessibility: boolean;
}

/** The focused accessible control: app, role and name only, never its text. */
export interface FocusedControlView {
  app: string;
  role: string;
  name: string;
}

/** One coarse, content-free desktop step (OQ-32): never text, paths, clipboard or raw history. */
export type CoarseStep =
  | { step: "opened_app"; app: string }
  | { step: "click"; button: number; region: string }
  | { step: "shortcut"; class: string }
  | { step: "menu_item"; app: string; item: string }
  | { step: "file_op"; app: string; kind: string }
  | { step: "notification"; app: string }
  | { step: "overview"; open: boolean }
  | { step: "accessibility_activation"; app: string; role: string; name_hash: string };

/** Which content-free signal sources this session can actually read. Unavailable stays false. */
export interface SignalAvailability {
  pointer_click: boolean;
  accessibility_activation: boolean;
  shortcuts: boolean;
  menu: boolean;
  file_ops: boolean;
  notifications: boolean;
  overview: boolean;
}

/** One learned signal shape: coarse steps, counts and the person's answer only. */
export interface SignalShapeView {
  key: string;
  steps: CoarseStep[];
  times: number;
  days: number;
  accepted: number;
  declined: number;
  standing_yes: boolean;
  never: boolean;
  safe_reversible: boolean;
  auto_run: boolean;
}

/** One standing answer on a learned signal shape, with its revocation key. */
export interface SignalAnswerView {
  key: string;
  steps: CoarseStep[];
  standing_yes: boolean;
  never: boolean;
  safe_reversible: boolean;
  auto_run: boolean;
}

/** Content-free desktop signals as the Senses page shows them (OQ-32). */
export interface SignalsView {
  desktop_on: boolean;
  accessibility_on: boolean;
  availability: SignalAvailability;
  learned: SignalShapeView[];
  answers: SignalAnswerView[];
}

/** The memory-only typing context note: app, kind and counts only, never the text. */
export interface ContextNoteView {
  app: string;
  kind: string;
  words: number;
  chars: number;
  age_secs: number;
}

/** The Senses page's whole view of the shell's senses and desktop agent (D-042). */
export interface SystemReadingView {
  idle_secs: number | null;
  locked: boolean | null;
  load_percent: number | null;
}

export interface SensesView {
  senses: SensesSettings;
  /** The last system reading while the system sense is on; all unknown otherwise. */
  system: SystemReadingView;
  /** The fresh automatic screen-glance summary, kept for five minutes at most. */
  last_glance: string | null;
  /** Movement-only camera presence while the camera sense is on; null when unknown or off. */
  presence: boolean | null;
  /** The focused accessible control while the accessibility sense is on. */
  focused_control: FocusedControlView | null;
  /** The memory-only typing context note while fresh; never the field's text. */
  context_note: ContextNoteView | null;
  privacy: boolean;
  desktop_control: boolean;
  desktop_listen: boolean;
  /** Whether a pet-to-talk one-utterance listening window is open now (D-064). */
  pet_talk: boolean;
  /** The local interpreter's last conversational answer for pet-to-talk, memory only. */
  pet_talk_reply: string | null;
  camera_vision: boolean;
  vision_route: string;
  vision_model: string;
  audio_model: string;
  state: SensesAgentState;
  last_error: string | null;
  last_say: string | null;
  last_heard: string | null;
  last_rounds: number;
  last_actions: string[];
  pending: PendingPlanView | null;
  /** What the last desktop task can still rewind, memory only (D-069). */
  rewind: RewindView | null;
  /** Content-free signal listeners, availability and learned shapes (OQ-32). */
  signals: SignalsView;
  audio_level: number;
  audio_active: boolean;
  audio_error: string | null;
  capabilities: SensesCapabilities;
  vision_models: SenseModelChoice[];
  audio_models: SenseModelChoice[];
}

/** The answer to one screen or camera look; the frame itself is never kept. */
export interface LookResult {
  summary: string;
}

export type SkillRisk = "looks" | "changes" | "sensitive";
export type SkillPolicy = "ask" | "allow" | "deny";

/** One of the nine built-in skills, as the page lists it. */
export interface SkillView {
  name: string;
  risk: SkillRisk;
  arguments: string[];
  policy: SkillPolicy;
  available: boolean;
}

/** A habit the person gave a standing "always" or "never" answer about. */
export interface HabitAnswerView {
  key: string;
  apps: string[];
  answer: "always" | "never";
}

/** An owner-written helper manifest, valid or with the reason it is not. */
export interface HelperView {
  name: string;
  description: string;
  arguments: string[];
  risk: string;
  sandbox: boolean;
  sandbox_available: boolean;
  file: string;
  error: string | null;
}

/** What a skill did, structured for the page's sentence. */
export interface SkillResult {
  skill: string;
  ok: boolean;
  code: string;
  data: Record<string, unknown> | null;
  detail: string;
  can_undo: boolean;
}

export type SkillOutcome =
  | { state: "done"; result: SkillResult }
  | {
      state: "needs_approval";
      skill: string;
      arguments: Record<string, unknown>;
      code: string;
      command: string | null;
      details: Record<string, unknown> | null;
      can_remember: boolean;
    };

/** A skill the person wrote for their own use; private, local, never sent to the marketplace. */
export interface PrivateSkill {
  id: number;
  title: string;
  description: string;
  body: string;
  created_at: number;
  updated_at: number;
}

export interface SkillsState {
  skills: SkillView[];
  folders: string[];
  commands: string[];
  standing: HabitAnswerView[];
  helpers: HelperView[];
  private_skills: PrivateSkill[];
  last: SkillResult | null;
  /** Whether a change can still be taken back, even when the last result was a look. */
  can_undo: boolean;
}

/** The marketplace's shared connection setup: not set up, invalid or configured. */
export type MarketplaceSetupState = "not_set_up" | "invalid" | "configured";
/** What the marketplace shelf reads now; reachability is an observation, never "connected". */
export type MarketplaceLifecycleState = "not_set_up" | "invalid" | "configured" | "unreachable" | "signed_out";

export interface MarketplaceStateView {
  setup: MarketplaceSetupState;
  /** A stable invalid reason code, never a raw server message. */
  reason: string | null;
  signed_in: boolean;
  state: MarketplaceLifecycleState;
  /** Null until a catalog read is attempted, then whether the last read worked. */
  catalog_available: boolean | null;
}

export interface MarketplacePublisher {
  id: string;
  display_name: string;
  kind: "official" | "unofficial" | "other";
}

/** One catalog card: public metadata only. There is no plaintext skill body field. */
export interface MarketplaceRow {
  id: string;
  skill_id: string;
  title: string;
  description: string;
  publisher: MarketplacePublisher;
  pricing: "free" | "paid" | "other";
  price_micro: number;
  currency: string;
  version: number;
  permissions: string[];
  min_buddy_version: string;
  changelog: string;
  official: boolean;
  /** Known from a listing detail's version; null when the catalog row did not carry it. */
  review_status: string | null;
}

export interface MarketplaceVersion {
  /** The version UUID used to pin metadata[version_id] on a paid checkout. */
  id: string;
  version: number;
  permissions: string[];
  review_status: string | null;
  changelog: string;
  min_buddy_version: string;
  published_at: string | null;
  artifact_size: number;
}

export interface MarketplaceListing {
  listing: MarketplaceRow;
  versions: MarketplaceVersion[];
}

export interface MarketplaceEntitlement {
  id: string;
  listing_id: string;
  skill_id: string | null;
  title: string | null;
  version: number | null;
  kind: "free" | "paid" | "other";
  state: "granted" | "revoked" | "expired" | "other";
  granted_at: string | null;
  expires_at: string | null;
}

export interface MarketplaceFilter {
  buddy?: string;
  pricing?: string;
  publisher_kind?: string;
  q?: string;
}

/** The Publish form's fields, matching the server's apply request. */
export interface MarketplacePublishApply {
  display_name: string;
  title: string;
  description: string;
  skill_id: string;
  pricing: "free" | "paid";
  price_min_micro: number;
  price_max_micro: number;
  currency: string;
  terms: string;
  manifest: Record<string, unknown>;
}

export interface MarketplaceApplication {
  id: string;
  skill_id: string;
  title: string;
  display_name: string;
  /** `pending`, `approved`, `rejected` or `other`. */
  status: "pending" | "approved" | "rejected" | "other";
  /** `none`, `pending`, `approved`, `rejected` or `other`. */
  kyc_status: "none" | "pending" | "approved" | "rejected" | "other";
  /** `free`, `paid` or `other`. */
  pricing: "free" | "paid" | "other";
  currency: string;
  proposed_price_min_micro: number;
  proposed_price_max_micro: number;
  approved_price_min_micro: number | null;
  approved_price_max_micro: number | null;
  /** The owned listing once the application has one; null before publication. */
  listing_id: string | null;
  created_at: string;
  reviewed_at: string | null;
  /** The server's review note; null when blank, never invented locally. */
  decision_reason: string | null;
}

export interface MarketplacePublishVersion {
  listing_id: string;
  skill_id: string;
  artifact: string;
  changelog: string;
  min_buddy_version: string;
}

export interface MarketplacePublisherVersion {
  id: string;
  listing_id: string;
  skill_id: string;
  version: number;
  review_status: string;
  artifact_size: number;
  changelog: string;
  min_buddy_version: string;
  /** The server's review note; null when blank, never invented locally. */
  decision_reason: string | null;
  created_at: string;
  reviewed_at: string | null;
  published_at: string | null;
  yanked_at: string | null;
}

export interface MarketplaceEarningsPublisher {
  id: string;
  display_name: string;
  kind: "official" | "unofficial" | "other";
  /** `none`, `pending`, `approved`, `rejected` or `other`. */
  kyc_status: "none" | "pending" | "approved" | "rejected" | "other";
}

export interface MarketplacePayout {
  id: string;
  sale_ref: string;
  listing_id: string | null;
  skill_id: string | null;
  gross_micro: number;
  vat_micro: number;
  net_micro: number;
  cost_micro: number;
  profit_micro: number;
  /** The server's configured creator share in basis points; never recalculated here. */
  share_bp: number;
  share_micro: number;
  /** The server's configured platform share in basis points; never recalculated here. */
  platform_bp: number;
  platform_micro: number;
  withheld_micro: number;
  paid_micro: number;
  offset_micro: number;
  unpaid_micro: number;
  withholding_tax_record_id: string | null;
  currency: string;
  /** `accrued`, `approved`, `paid`, `held`, `reversed` or `other`. */
  status: "accrued" | "approved" | "paid" | "held" | "reversed" | "other";
  /** Null when the server supplies no timestamp; the interface says the age is unknown. */
  created_at: string | null;
  paid_at: string | null;
}

export interface MarketplaceEarnings {
  publisher: MarketplaceEarningsPublisher | null;
  accrued_micro: number;
  withheld_micro: number;
  paid_micro: number;
  payouts: MarketplacePayout[];
}

export interface MarketplaceLocalizedText {
  en: string;
  fa: string;
}

export interface MarketplaceTypeTextField {
  /** Zero-based step index; the Run form sends its value under this key. */
  step: number;
  app: string;
  frame: string;
  role: string;
  name: string;
}

export interface MarketplaceRunInput {
  id: string;
  label: MarketplaceLocalizedText;
  /** `text` or `choice`. */
  kind: "text" | "choice";
  required: boolean;
  max_chars?: number;
  values?: string[];
}

export interface MarketplaceRunAction {
  id: string;
  label: MarketplaceLocalizedText;
  permissions: string[];
  /** Only locators of type_text steps; never a value. */
  type_text: MarketplaceTypeTextField[];
  /** Typed Run-form inputs of an executable action; never a value. */
  inputs?: MarketplaceRunInput[];
}

export interface MarketplaceExecutableLimits {
  timeout_ms: number;
  memory_mib: number;
  output_bytes: number;
}

export interface MarketplaceRunPlan {
  listing_id: string;
  version: number;
  skill_id: string;
  entry: string;
  permissions: string[];
  actions: MarketplaceRunAction[];
  /** True for a validated version-2 executable artifact. */
  executable?: boolean;
  limits?: MarketplaceExecutableLimits;
}

export interface MarketplaceRunStep {
  index: number;
  kind: string;
  ok: boolean;
  code: string | null;
}

export interface MarketplaceRunResult {
  listing_id: string;
  version: number;
  action_id: string;
  ok: boolean;
  code: string;
  steps: MarketplaceRunStep[];
  notices: MarketplaceLocalizedText[];
  done: MarketplaceLocalizedText | null;
  /** Plain text returned by an executable skill, already stripped of control sequences. */
  data?: string | null;
}

export interface MarketplaceRunApproval {
  listing_id: string;
  version: number;
  action_id: string;
  label: MarketplaceLocalizedText;
  permissions: string[];
  reasons: string[];
}

export type MarketplaceRunOutcome =
  | { state: "done"; result: MarketplaceRunResult }
  | {
      state: "needs_approval";
      skill: string;
      arguments: Record<string, unknown>;
      code: string;
      details: MarketplaceRunApproval;
      can_remember: boolean;
    };

/** Verified encrypted metadata from an explicit Prepare action; there is no plaintext or key field. */
export interface MarketplacePrepared {
  listing_id: string;
  skill_id: string;
  version: number;
  /** Always `encrypted_cached`: the copy on disk is verified and encrypted. */
  state: "encrypted_cached";
  verified: boolean;
  encrypted_only: boolean;
  artifact_size: number;
  artifact_hash: string;
  key_id: string;
}

/** One typed step of a routine; the Rust enum is adjacently tagged by `kind`. */
export type WorkflowStep =
  | { kind: "open_app"; app: string }
  | { kind: "activate"; app: string; frame: string; role: string; name: string }
  | { kind: "type_text"; app: string; frame: string; role: string; name: string; text: string }
  | { kind: "manual"; app: string; note: string };

export interface WorkflowContext {
  start_app: string | null;
  apps: string[];
}

export interface WorkflowOutcome {
  app: string;
  check_foreground: boolean;
}

export interface WorkflowRun {
  ts: number;
  ok: boolean;
  error: string | null;
}

/** A saved routine and how its replays have gone. */
export interface Workflow {
  id: number;
  name: string;
  apps: string[];
  steps: WorkflowStep[];
  created_at: number;
  last_run: number | null;
  runs: number;
  successes: number;
  failures: number;
  standing_yes: boolean;
  never: boolean;
  context: WorkflowContext;
  outcome: WorkflowOutcome | null;
  history: WorkflowRun[];
}

export interface RecordingView {
  name: string;
  apps: number;
}

export type ReplayStatus = "idle" | "running" | "waiting_manual" | "done" | "failed" | "stopped";

export interface ReplayView {
  active: boolean;
  status: ReplayStatus;
  workflow_id: number | null;
  workflow_name: string | null;
  step_index: number;
  total_steps: number;
  current: WorkflowStep | null;
  error: string | null;
  /** True while each target is only checked and nothing is activated or typed (D-066). */
  dry_run: boolean;
}

/** A draft routine prepared from a watched shape; typed fields wait for the person's text. */
export interface WorkflowDraft {
  id: number;
  steps: WorkflowStep[];
  created_at: number;
}

export interface WorkflowsView {
  workflows: Workflow[];
  drafts: WorkflowDraft[];
  recording: RecordingView | null;
  replay: ReplayView;
}

/** Exactly what a dry run would execute. */
export interface HelperPreview {
  helper: string;
  argv: string[];
  cwd: string;
  sandbox: boolean;
  risk: string;
  verify: string[] | null;
}

export type NoticeKind = "need" | "welcome_back" | "proposal" | "result" | "offer" | "workflow_offer" | "error";

/** One card on the notice board, with structured data the page words. */
export interface Notice {
  key: string;
  kind: NoticeKind;
  created: number;
  read: boolean;
  quiet: boolean;
  data: Record<string, unknown>;
}

/** What the person allowed for one of a server's tools (the Rust enum's spelling). */
export type McpPermission = "allow" | "ask" | "deny";

export interface McpToolView {
  name: string;
  description: string | null;
  permission: McpPermission;
  /** True when the server's annotations mark the tool destructive (or leave them off). */
  destructive: boolean;
}

/** One configured MCP server, with its runtime state and its tools. */
export interface McpServerView {
  name: string;
  enabled: boolean;
  transport: "local" | "remote";
  state: "not set up" | "unreachable" | "connected";
  error: string | null;
  tools: McpToolView[];
}

/** One line of the call log; never the arguments or the output. */
export interface McpCallRecord {
  server: string;
  tool: string;
  at: number;
  outcome: "done" | "failed" | "timed out" | "blocked" | "stopped" | "unreachable" | "denied" | "unauthorized";
}

/** One call waiting for the person's approval; arguments are shown once, never logged. */
export interface PendingMcpCall {
  id: string;
  server: string;
  tool: string;
  description: string | null;
  arguments: Record<string, unknown>;
  destructive: boolean;
}

export interface McpView {
  configured: boolean;
  file: string;
  servers: McpServerView[];
  calls: McpCallRecord[];
  /** The saved file's own error code when it could not be read. */
  error: string | null;
}

/** The form's transport, the same shape `mcp.json` uses. */
export type NewMcpTransport =
  | { kind: "stdio"; command: string; args?: string[]; env?: Record<string, string> }
  | { kind: "http"; url: string };

/** A server filled in on the page; it is saved disabled. */
export interface NewMcpServer {
  name: string;
  transport: NewMcpTransport;
}

export interface NoticesView {
  notices: Notice[];
  unread: number;
  quiet: boolean;
}

export type Setup = { state: "not_configured" } | { state: "invalid"; reason: string } | { state: "configured" };
export type GatewayState = "not_configured" | "invalid" | "configured" | "reachable" | "unreachable";
export type Blocker =
  | "local_runtime_not_running" | "gateway_not_configured" | "gateway_invalid" | "gateway_unreachable"
  | "not_signed_in" | "sign_in_unreachable" | "time_pass_required" | "allowance_exhausted" | "credits_required";
export type Availability = { state: "ready" } | { state: "blocked"; blocker: Blocker };
export type Route = "local" | "time_pass" | "metered";

export interface LocalModel {
  name: string;
  size_bytes: number | null;
  family: string | null;
  parameter_size: string | null;
  quantization: string | null;
  remote: boolean;
}

export interface RemoteModel {
  id: string;
  name: string;
  access: "time_pass" | "metered" | "unknown";
  context_length: number | null;
  prompt_per_million: number | null;
  completion_per_million: number | null;
  /** What the model's list entry says it accepts; `tools` decides the registry (D-018). */
  supported_parameters: string[];
}

export interface AiOverview {
  local: { url: string; running: boolean | null; version: string | null; models: LocalModel[] };
  gateway: { setup: Setup; state: GatewayState; models: RemoteModel[] };
  signed_in: boolean;
  routes: Record<Route, Availability>;
}

/** The person's local pocket-money ceiling (D-068): weekly or monthly, in micro-dollars. */
export type SpendingPeriod = "weekly" | "monthly";

export interface SpendingStateView {
  period: SpendingPeriod;
  limit_micro: number | null;
  spent_micro: number;
  /** False when the usage store is unavailable: spending is unknown, never shown as $0. */
  spend_known: boolean;
  unknown_count: number;
  window_start: number;
  resets_at: number;
}

/** One request's estimate and whether the local ceiling allows it (D-068). */
export interface SpendingQuoteView {
  allowed: boolean;
  metered: boolean;
  cost_micro: number | null;
  spent_micro: number;
  limit_micro: number | null;
  period: SpendingPeriod;
  resets_at: number;
  raise_to_micro: number | null;
  unknown_count: number;
  spend_known: boolean;
}

export type FailureCode =
  | "local_runtime_not_running" | "local_model_missing" | "gateway_not_configured" | "gateway_unreachable"
  | "not_signed_in" | "unauthorized" | "sign_in_unreachable" | "identity_not_configured" | "identity_invalid"
  | "time_pass_required" | "allowance_exhausted" | "credits_required" | "spending_ceiling" | "refused" | "rate_limited" | "unavailable"
  | "model_gone" | "timeout" | "interrupted" | "cancelled" | "internal";

export type ModelEvent =
  | { type: "started"; route: Route; model: string }
  | { type: "delta"; text: string }
  | { type: "usage"; prompt_tokens: number; completion_tokens: number; cost_micro_usd: number | null; round: number }
  | { type: "tool_used"; name: string }
  | { type: "finished"; reason: string }
  /** `required_micro_usd` is set on a credit refusal (SC-22): what the model needed. */
  | { type: "failed"; code: FailureCode; required_micro_usd: number | null };

/** The request states of a usage record, in the Rust enum's spelling (D-017). */
export const requestStates = ["open", "completed", "stopped", "interrupted", "failed", "abandoned"] as const;
export type RequestState = (typeof requestStates)[number];

/** What is known about a record's cost, apart from what happened to the answer (D-017). */
export const settlements = ["not_applicable", "pending", "reported", "reconciled", "unavailable"] as const;
export type Settlement = (typeof settlements)[number];

export type UsageRoute = "local" | "time_pass" | "metered";

/** One row of the local usage store, with no prompt or answer text (NFR-PRIV-1). */
export interface UsageRecordView {
  id: string;
  request_id: string;
  round: number;
  route: UsageRoute;
  requested_model: string;
  served_model: string | null;
  prompt_tokens: number | null;
  completion_tokens: number | null;
  reported_cost_micro: number | null;
  server_cost_micro: number | null;
  request_state: RequestState;
  settlement: Settlement;
  started_at: number;
  ended_at: number | null;
  finish_reason: string | null;
}

export type TimePassView =
  | { state: "unknown" }
  | { state: "inactive"; expired_at: number | null }
  | { state: "active"; expires_at: number };
export type CreditView = { state: "unknown" } | { state: "balance"; remaining: number };

/** The pass allowance as the interface may show it: the share used and the reset, no dollars. */
export interface AllowanceView {
  /** Whole percent of the allowance used, rounded down (0..100). */
  share_used_percent: number;
  /** Unix seconds on the server clock when it resets. */
  resets_at: number;
}

/** The kinds of server activity row; a kind this version does not know reads `other`. */
export type ActivityKind =
  | "top_up"
  | "pass_purchase"
  | "usage_day"
  | "refund"
  | "dispute_withdrawn"
  | "dispute_reinstated"
  | "adjustment"
  | "other";

/** The route a usage row belongs to; the server's own string never reaches the interface. */
export type ActivityRoute = "time_pass" | "metered" | "other";

/** One row of the server's activity ledger (FR-PAY-8), with no prompt or answer text. */
export interface ActivityEntry {
  id: string;
  /** Unix seconds on the server clock. */
  at: number;
  kind: ActivityKind;
  /** Signed integer micro-dollars: charges negative, reversals positive. */
  amount_micro_usd: number;
  route: ActivityRoute | null;
  /** A short, vendor-free reference support can trace. */
  cause: string | null;
}

/**
 * One page of the activity list, newest first. `unknown` means the read failed: the interface
 * says it does not know, with `age_secs` the last successful read, never that there is
 * nothing. `next_cursor` is null at the end of the list.
 */
export interface ActivityView {
  state: "known" | "unknown";
  entries: ActivityEntry[];
  next_cursor: string | null;
  age_secs: number | null;
}

export interface EntitlementsView {
  time_pass: TimePassView;
  pass_seconds_left: number | null;
  credits: CreditView;
  /** The allowance, when the server reported one; null means unknown, never exhausted. */
  allowance: AllowanceView | null;
  /** Seconds since the server reported these values; null if never. */
  age_secs: number | null;
}

/** Why the gateway does not sell a plan or a top-up (T2.1). */
export type NotOffered = "no_price" | "inactive" | "amount_differs" | "currency_differs" | "unreachable";

/**
 * A plan and what the gateway says about it. `offered` carries the amount the gateway will
 * charge; `not_offered` carries the reason, and the interface shows no amount for it.
 */
export type Plan =
  | { key: string; months: number; state: "offered"; price_id: string; amount_cents: number }
  | { key: string; months: number; state: "not_offered"; reason: NotOffered };

export type Purchase =
  | { kind: "time_pass"; plan: string }
  | { kind: "top_up"; amount_cents: number }
  | { kind: "skill"; listing_id: string; version_id: string | null };
/** Every attempt state a purchase row can show; the dictionary words each one (T2.6). */
export const attemptStates = ["creating", "awaiting_payment", "confirmed", "expired", "failed", "refused"] as const;
export type AttemptState =
  | { state: "creating" }
  | { state: "awaiting_payment"; session_id: string; checkout_url: string; expires_at: number | null }
  | { state: "confirmed"; session_id: string }
  | { state: "expired"; session_id: string }
  | { state: "failed"; session_id: string }
  | { state: "refused"; reason: string };
export type Attempt = { id: string; purchase: Purchase; created_at: number } & AttemptState;

export interface AccountOverview {
  signed_in: boolean;
  account_id: string | null;
  /** The sign-in connection's setup state: whether the Sign-in button can work at all. */
  identity: Setup;
  /** The session comes from the developer environment; sign-in is disabled (`BUDDY_ACCOUNT_*`). */
  developer_session: boolean;
  /** The last refresh could not reach the identity service; the session is kept (SC-62). */
  sign_in_unreachable: boolean;
  payments: Setup;
  plans: Plan[];
  top_up: { min_cents: number; max_cents: number; offered: boolean };
  entitlements: EntitlementsView;
  attempts: Attempt[];
}

export interface UpdateView {
  current_version: string;
  setup: "not_set_up" | "invalid" | "set_up" | string;
  state: "idle" | "checking" | "up_to_date" | "available" | "downloading" | "downloaded" | "error" | string;
  latest_version: string | null;
  notes: string | null;
  file: string | null;
  size: number | null;
  error: string | null;
  installer_path: string | null;
}

export interface ModelOfferView {
  name: string;
  min_ram_gb: number;
  size_gb: number;
  license: string;
  fits: boolean;
  accepted: boolean;
  installed: boolean;
}

export interface RuntimeView {
  platform: string;
  supported: boolean;
  pinned_version: string | null;
  download_size: number | null;
  license_name: string | null;
  license_accepted: boolean;
  installed_version: string | null;
  installed: boolean;
  port: number | null;
  state: "unsupported" | "working" | "failed" | "license_required" | "not_set_up" | "running" | "stopped" | string;
  error: string | null;
  ram_gb: number;
  offers: ModelOfferView[];
}

export interface MonitorOption {
  id: string;
  name: string | null;
  width: number;
  height: number;
  primary: boolean;
}

export interface SetupInfo {
  settings_file: string;
  settings_file_exists: boolean;
  model_gateway: Setup;
  payment_gateway: Setup;
  identity: Setup;
  /** The other applications' server file (D-028); configured is not connected. */
  mcp?: Setup;
  mcp_file?: string;
  mcp_file_exists?: boolean;
  language: Language;
  show_desktop_dog: boolean;
  /** The monitor id he lives on; empty is the main screen. */
  dog_monitor?: string;
  monitors?: MonitorOption[];
}

export type Language = "en" | "fa";

/** Errors from commands arrive as `{ code }`; the interface words them. */
export interface CommandError {
  code: string;
}

export function errorCode(e: unknown): string {
  if (e && typeof e === "object" && "code" in e && typeof (e as CommandError).code === "string") {
    return (e as CommandError).code;
  }
  return "internal";
}

export const api = {
  lifeStatus: () => invoke<LifeStatus>("life_status"),
  lifeAction: (action: LifeAction) => invoke<LifeStatus>("life_action", { action }),
  rename: (name: string) => invoke<LifeStatus>("life_rename", { name }),

  aiOverview: () => invoke<AiOverview>("ai_overview"),
  aiRefresh: () => invoke<AiOverview>("ai_refresh"),
  aiChat: (target: { route: "local" | "remote"; model: string }, prompt: string, onEvent: (e: ModelEvent) => void) => {
    const channel = new Channel<ModelEvent>();
    channel.onmessage = onEvent;
    return invoke<string>("ai_chat", { route: target.route, model: target.model, prompt, onEvent: channel });
  },
  aiCancel: (requestId: string) => invoke<void>("ai_cancel", { requestId }),
  usageRecent: (limit: number, before: number | null = null, beforeId: string | null = null) =>
    invoke<UsageRecordView[]>("usage_recent", { limit, before, beforeId }),

  spendingState: () => invoke<SpendingStateView>("spending_state"),
  spendingSetCeiling: (amount: string | null, period: SpendingPeriod) =>
    invoke<SpendingStateView>("spending_set_ceiling", { amount, period }),
  spendingQuote: (route: "local" | "remote", model: string, prompt: string) =>
    invoke<SpendingQuoteView>("spending_quote", { route, model, prompt }),

  trainingState: () => invoke<TrainingState>("training_state"),
  trainingTeach: (cue: string, trick: string) => invoke<TrainingState>("training_teach", { cue, trick }),
  trainingForget: (cue: string) => invoke<TrainingState>("training_forget", { cue }),
  trainingHear: (text: string) => invoke<HearOutcome>("training_hear", { text }),
  trainingFeedback: (kind: FeedbackKind) => invoke<HearOutcome>("training_feedback", { kind }),
  memoriesList: () => invoke<MemoryView[]>("memories_list"),
  memoryForget: (id: number) => invoke<boolean>("memory_forget", { id }),
  aboutYou: () => invoke<AboutYou>("about_you"),
  reflectionState: () => invoke<ReflectionView>("reflection_state"),
  reflectionSetEnabled: (on: boolean) => invoke<ReflectionView>("reflection_set_enabled", { on }),
  reflectionSetModel: (model: string) => invoke<ReflectionView>("reflection_set_model", { model }),
  reflectionRun: () => invoke<ReflectionView>("reflection_run"),
  reflectionForgetNote: (id: number) => invoke<ReflectionView>("reflection_forget_note", { id }),
  reflectionEditNote: (id: number, text: string) => invoke<ReflectionView>("reflection_edit_note", { id, text }),
  journalList: (limit: number) => invoke<JournalRow[]>("journal_list", { limit }),
  journalDaily: (days: number) => invoke<DailyNote[]>("journal_daily", { days }),
  exportData: () => invoke<ExportResult>("export_data"),
  /**
   * Says something to him and, when a model is chosen and the words ask for one, returns the
   * model's answer. The events stream on `onEvent`; Stop calls `aiCancel` with `requestId`.
   */
  talk: (
    text: string,
    history: ChatLine[],
    target: { route: "local" | "remote"; model: string } | null,
    requestId: string,
    onEvent: (e: ModelEvent) => void,
  ) => {
    const channel = new Channel<ModelEvent>();
    channel.onmessage = onEvent;
    return invoke<TalkOutcome>("talk", { text, history, route: target?.route ?? null, model: target?.model ?? null, requestId, onEvent: channel });
  },

  skillsState: () => invoke<SkillsState>("skills_state"),
  privateSkillSave: (skill: { id: number | null; title: string; description: string; body: string }) =>
    invoke<SkillsState>("private_skill_save", skill),
  privateSkillDelete: (id: number) => invoke<SkillsState>("private_skill_delete", { id }),
  skillPolicy: (name: string, policy: SkillPolicy) => invoke<SkillsState>("skill_policy", { name, policy }),
  /** The official dialog plugin, kept here so a page still imports only `~/lib/api`. */
  async pickFolder(): Promise<string | null> {
    const chosen = await openDialog({ directory: true, multiple: false });
    return typeof chosen === "string" ? chosen : null;
  },
  skillFolderAdd: (path: string) => invoke<SkillsState>("skill_folder_add", { path }),
  skillFolderRemove: (path: string) => invoke<SkillsState>("skill_folder_remove", { path }),
  skillCommandRevoke: (command: string) => invoke<SkillsState>("skill_command_revoke", { command }),
  habitRevoke: (key: string) => invoke<SkillsState>("habit_revoke", { key }),
  skillRun: (name: string, args: Record<string, string>) => invoke<SkillOutcome>("skill_run", { name, arguments: args }),
  skillConfirm: (name: string, args: Record<string, unknown>, remember: boolean) =>
    invoke<SkillOutcome>("skill_confirm", { name, arguments: args, remember }),
  /** Withdraws the matching waiting approval the person cancelled, so it cannot run later. */
  skillApprovalRevoke: (skill: string, args: Record<string, unknown>) =>
    invoke<boolean>("skill_approval_revoke", { skill, arguments: args }),
  skillUndo: () => invoke<SkillResult>("skill_undo"),
  helperDryRun: (name: string, args: Record<string, string>) => invoke<HelperPreview>("helper_dry_run", { name, arguments: args }),
  helperRun: (name: string, args: Record<string, string>, confirmed: boolean) =>
    invoke<SkillOutcome>("helper_run", { name, arguments: args, confirmed }),

  marketplaceState: () => invoke<MarketplaceStateView>("marketplace_state"),
  marketplaceCatalog: (filter: MarketplaceFilter = {}) =>
    invoke<MarketplaceRow[]>("marketplace_catalog", {
      buddy: filter.buddy ?? null,
      pricing: filter.pricing ?? null,
      publisherKind: filter.publisher_kind ?? null,
      q: filter.q ?? null,
    }),
  marketplaceListing: (listingId: string) => invoke<MarketplaceListing>("marketplace_listing", { listingId }),
  marketplaceEntitlements: () => invoke<MarketplaceEntitlement[]>("marketplace_entitlements"),
  marketplaceGrantFree: (listingId: string) => invoke<MarketplaceEntitlement>("marketplace_grant_free", { listingId }),
  /** Starts or resumes the one idempotent checkout attempt for a paid skill listing. */
  marketplaceBuy: (listingId: string, versionId: string | null = null) =>
    invoke<Attempt>("marketplace_buy", { listingId, versionId }),
  /** The signed-in account's persisted paid-skill attempts, newest first. */
  marketplacePurchaseAttempts: () => invoke<Attempt[]>("marketplace_purchase_attempts"),
  marketplacePublishApply: (request: MarketplacePublishApply) =>
    invoke<MarketplaceApplication>("marketplace_publish_apply", { request }),
  marketplacePublishVersion: (request: MarketplacePublishVersion) =>
    invoke<MarketplacePublisherVersion>("marketplace_publish_version", { request }),
  marketplacePublisherVersions: (listingId: string) =>
    invoke<MarketplacePublisherVersion[]>("marketplace_publisher_versions", { listingId }),
  marketplacePublisherApplications: () => invoke<MarketplaceApplication[]>("marketplace_publisher_applications"),
  marketplacePublisherEarnings: () => invoke<MarketplaceEarnings>("marketplace_publisher_earnings"),
  marketplacePrepare: (listingId: string, version: number) =>
    invoke<MarketplacePrepared>("marketplace_prepare", { listingId, version }),
  /** Reads the validated artifact's actions and permission summary; no body or values. */
  marketplaceRunPlan: (listingId: string, version: number) =>
    invoke<MarketplaceRunPlan>("marketplace_run_plan", { listingId, version }),
  /** One explicit Run action; values only carry type_text or executable inputs from the Run form. */
  marketplaceRun: (listingId: string, version: number, actionId: string, values: Record<string, string>, confirmed: boolean) =>
    invoke<MarketplaceRunOutcome>("marketplace_run", { listingId, version, actionId, values, confirmed }),
  /** Stops the running executable skill, if one is active. */
  marketplaceRunStop: () => invoke<boolean>("marketplace_run_stop"),
  workflowsState: () => invoke<WorkflowsView>("workflows_state"),
  workflowRecordStart: (name: string) => invoke<WorkflowsView>("workflow_record_start", { name }),
  workflowRecordStop: () => invoke<WorkflowsView>("workflow_record_stop"),
  workflowRecordCancel: () => invoke<WorkflowsView>("workflow_record_cancel"),
  workflowSave: (name: string, steps: WorkflowStep[]) => invoke<WorkflowsView>("workflow_save", { name, steps }),
  workflowUpdate: (id: number, name: string, steps: WorkflowStep[]) =>
    invoke<WorkflowsView>("workflow_update", { id, name, steps }),
  workflowDelete: (id: number) => invoke<WorkflowsView>("workflow_delete", { id }),
  workflowReplay: (id: number) => invoke<WorkflowsView>("workflow_replay", { id }),
  workflowReplayContinue: () => invoke<WorkflowsView>("workflow_replay_continue"),
  workflowReplayAbort: () => invoke<WorkflowsView>("workflow_replay_abort"),
  workflowDryRun: (id: number) => invoke<WorkflowsView>("workflow_dry_run", { id }),
  workflowDraftDismiss: (id: number) => invoke<WorkflowsView>("workflow_draft_dismiss", { id }),

  mcpState: () => invoke<McpView>("mcp_state"),
  mcpRefresh: () => invoke<McpView>("mcp_refresh"),
  mcpSetEnabled: (name: string, enabled: boolean) => invoke<McpView>("mcp_set_enabled", { name, enabled }),
  mcpSetTool: (server: string, tool: string, permission: McpPermission) => invoke<McpView>("mcp_set_tool", { server, tool, permission }),
  mcpAddServer: (server: NewMcpServer) => invoke<McpView>("mcp_add_server", { server }),
  mcpRemoveServer: (name: string) => invoke<McpView>("mcp_remove_server", { name }),
  mcpDisconnect: (name: string) => invoke<McpView>("mcp_disconnect", { name }),
  mcpPendingCalls: () => invoke<PendingMcpCall[]>("mcp_pending_calls"),
  mcpAnswerCall: (id: string, allow: boolean) => invoke<PendingMcpCall[]>("mcp_answer_call", { id, allow }),

  sensesState: () => invoke<SensesView>("senses_state"),
  sensesRefresh: () => invoke<SensesView>("senses_refresh"),
  sensesSet: (source: SenseSource, on: boolean) => invoke<SensesView>("senses_set", { source, on }),
  sensesSetModel: (kind: "vision" | "audio", target: SenseModelChoice) =>
    invoke<SensesView>("senses_set_model", { kind, route: target.route, model: target.model }),
  sensesSetControl: (on: boolean) => invoke<SensesView>("senses_set_control", { on }),
  sensesSetListen: (on: boolean) => invoke<SensesView>("senses_set_listen", { on }),
  sensesSetCameraVision: (on: boolean) => invoke<SensesView>("senses_set_camera_vision", { on }),
  sensesClearObservations: () => invoke<SensesView>("senses_clear_observations"),
  sensesSignalRevoke: (key: string) => invoke<SensesView>("senses_signal_revoke", { key }),
  sensesFocusHelperInstall: (kind: "gnome" | "kde") => invoke<string>("senses_focus_helper_install", { kind }),
  sensesLookScreen: () => invoke<LookResult>("senses_look_screen"),
  sensesLookCamera: () => invoke<LookResult>("senses_look_camera"),
  desktopCommand: (text: string) => invoke<SensesView>("desktop_command", { text }),
  desktopApprove: () => invoke<SensesView>("desktop_approve"),
  desktopCancel: () => invoke<SensesView>("desktop_cancel"),
  desktopStop: () => invoke<SensesView>("desktop_stop"),
  desktopVoice: (on: boolean) => invoke<SensesView>("desktop_voice", { on }),
  desktopRewind: () => invoke<RewindResultView>("desktop_rewind"),
  petTalkToggle: () => invoke<SensesView>("pet_talk_toggle"),

  noticesList: () => invoke<NoticesView>("notices_list"),
  noticesAction: (key: string, action: string) => invoke<NoticesView>("notices_action", { key, action }),
  noticesSeen: () => invoke<NoticesView>("notices_seen"),

  accountOverview: () => invoke<AccountOverview>("account_overview"),
  accountRefresh: () => invoke<AccountOverview>("account_refresh"),
  /** Opens the system browser for sign-in; answers when the callback has been handled. */
  signIn: () => invoke<AccountOverview>("sign_in"),
  /** Ends a waiting sign-in attempt; its listener closes and `sign_in` answers interrupted. */
  cancelSignIn: () => invoke<void>("sign_in_cancel"),
  signOut: () => invoke<AccountOverview>("sign_out"),
  accountActivity: (cursor: string | null = null) => invoke<ActivityView>("account_activity", { cursor }),
  buyPlan: (plan: string) => invoke<Attempt>("purchase_plan", { plan }),
  topUp: (amount: string) => invoke<Attempt>("purchase_top_up", { amount }),
  pollPurchase: (attemptId: string) => invoke<Attempt>("purchase_poll", { attemptId }),
  resumePurchase: (attemptId: string) => invoke<Attempt>("purchase_resume", { attemptId }),

  setupInfo: () => invoke<SetupInfo>("setup_info"),
  setLanguage: (language: Language) => invoke<void>("set_language", { language }),
  setShowDesktopDog: (on: boolean) => invoke<boolean>("set_show_desktop_dog", { on }),
  setDogMonitor: (monitor: string) => invoke<string>("set_dog_monitor", { monitor }),
  updateState: () => invoke<UpdateView>("update_state"),
  updateCheck: () => invoke<UpdateView>("update_check"),
  updateDownload: () => invoke<UpdateView>("update_download"),
  updateOpenInstaller: () => invoke<UpdateView>("update_open_installer"),
  runtimeState: () => invoke<RuntimeView>("runtime_state"),
  runtimeAcceptLicense: (accepted: boolean) => invoke<RuntimeView>("runtime_accept_license", { accepted }),
  runtimeAcceptModel: (name: string, accepted: boolean) => invoke<RuntimeView>("runtime_accept_model", { name, accepted }),
  runtimeSetup: () => invoke<RuntimeView>("runtime_setup"),
  runtimeStart: () => invoke<RuntimeView>("runtime_start"),
  runtimeStop: () => invoke<RuntimeView>("runtime_stop"),
  runtimeRemove: () => invoke<RuntimeView>("runtime_remove"),
  runtimePullModel: (name: string) => invoke<RuntimeView>("runtime_pull_model", { name }),
  runtimePruneModel: (name: string, confirm: boolean) => invoke<RuntimeView>("runtime_prune_model", { name, confirm }),
};
