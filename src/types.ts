export interface ToolStatus {
  name: string;
  command: string;
  category: string;
  found: boolean;
  version: string;
}

export interface Frame {
  name: string;
  node?: string | null;
  state?: string | null;
}

export interface DesignLink {
  url: string;
  label: string;
}

export interface Design {
  figma_file?: string | null;
  frames: Frame[];
  links: DesignLink[];
  theme_ref?: string | null;
}

export interface Qc {
  route?: string | null;
  nav_flow?: string | null;
  test_env?: string | null;
  states_to_capture: string[];
}

export interface References {
  api: string[];
  db: string[];
  assets: string[];
  conventions: string[];
}

export type BoardStateKey = "backlog" | "ready" | "in_progress" | "in_review" | "testing" | "done";
export interface ViewColumn { key: string; label: string; state: BoardStateKey | null; kind: "board" | "state" | "needs_you"; }
export interface BoardView { columns: ViewColumn[]; placement: Record<string, string>; }  // story file → column key

export interface Story {
  id: string;
  title: string;
  type?: string | null;
  component?: string[] | null;
  platform?: string | null;
  priority?: string | null;
  status?: string | null;
  column?: string | null;
  estimate?: string | null;
  depends_on: string[];
  labels: string[];
  design?: Design | null;
  qc?: Qc | null;
  references?: References | null;
  deliverables: string[];
  source?: StorySource | null;
  blocked_reasons?: string[] | null;
  parked_reason?: string | null;
  body: string;
  file: string;
  error?: string | null;
}

/// The Rust backend omits empty arrays from a story's JSON (frontmatter fields
/// use serde `skip_serializing_if = "Vec::is_empty"` so re-rendered stories stay
/// clean). That makes fields like `labels`/`depends_on`/`deliverables` arrive as
/// `undefined` rather than `[]`, which the UI — and these very types — assume are
/// always arrays. Coerce every array field back to `[]` at the load boundary so
/// consumers can rely on the declared shape without per-access guards.
export function normalizeStory(s: Story): Story {
  return {
    ...s,
    column: s.column ?? null,
    component: s.component ?? [],
    depends_on: s.depends_on ?? [],
    labels: s.labels ?? [],
    deliverables: s.deliverables ?? [],
    blocked_reasons: s.blocked_reasons ?? [],
    design: s.design ? { ...s.design, frames: s.design.frames ?? [], links: s.design.links ?? [] } : s.design,
    qc: s.qc ? { ...s.qc, states_to_capture: s.qc.states_to_capture ?? [] } : s.qc,
    references: s.references
      ? {
          api: s.references.api ?? [],
          db: s.references.db ?? [],
          assets: s.references.assets ?? [],
          conventions: s.references.conventions ?? [],
        }
      : s.references,
  };
}

export interface StorySource {
  platform: string;
  card_id: string;
  url?: string | null;
}

export interface TrelloStatus {
  connected: boolean;
  member?: string;
}

export interface TrelloNamed {
  id: string;
  name: string;
}

export interface TrelloBoard {
  id: string;
  name: string;
  workspace: string;
}

export interface ImportStarted {
  import_id: string;
}

export interface TrelloImportEvent {
  import_id: string;
  kind: "progress" | "done" | "cancelled" | "error";
  total: number;
  processed: number;
  current_card?: string | null;
  imported: number;
  skipped: number;
  enhanced: number;
  flagged: number;
  fell_back: number;
  errors: string[];
  error?: string | null;
}

export interface Runner {
  type: string;
  build_cmd?: string | null;
}

export interface UiDriver {
  type: string;
}

export interface BoardColumn { id: string; name: string; state: string; }
export interface BoardConfig { source: string; source_board_id: string; source_board: string; columns: BoardColumn[]; }

export interface StorySourceConfig {
  type: string;
}

/** A Trello list with Mezkaa's guess at its state (`trello_lists`). */
export interface TrelloListState { id: string; name: string; state: string; }

export interface FigmaConfig {
  file_key: string;
}

export interface Engines {
  enabled: string[];
}

export interface Budgets {
  max_usd: number;
  max_iterations: number;
  max_wall_clock_mins: number;
  max_story_mins: number;
  max_story_usd: number;
}

export interface Delivery {
  style: string;
}

export interface Orchestration {
  max_parallel: number;
}

export interface JudgeEvent {
  kind: "started" | "dispatch" | "review" | "verdict" | "fix" | "finalize" | "limit_reached" | "halt" | "stopped" | "needs_decision" | "decision" | "consult" | "parked" | "qc" | "qc_verdict" | "checks" | "checks_passed" | "pr_opened" | "pr_skipped" | "pr_failed" | "preflight" | "outcome" | "recovery" | "waiting" | "engine_paused" | "engine_resumed" | "red_base" | "flaky" | "machine_paused" | "scope" | "plan" | "plan_rejected" | "ready_for_test" | "run_summary" | "incident" | "engine_paced";
  story?: string;
  engine?: string;
  role?: string;
  verdict?: string;
  iter?: number;
  running?: number;
  queued?: number;
  reason?: string;
  feature?: string;
  url?: string;
  component?: string; // on red_base, machine_paused
  path?: string; // on run_summary, incident
  until?: number; // on engine_paced: unix seconds
  question?: string; // on needs_decision, decision
  answer?: string; // on decision
  tickets?: PrTicket[]; // on pr_opened
  incomplete?: boolean; // on pr_opened
}

/** One ticket a PR carried (mirrors `delivery::PrTicket`). */
export interface PrTicket {
  id: string;
  title: string;
  parked?: string | null;
}

/** One PR row of a card (mirrors `pulls::PullRow`). `url` is set only for a trusted link. */
export interface PullRow {
  component: string;
  repo: string | null;
  number: number | null;
  url: string | null;
  base: string | null;
  incomplete: boolean | null;
  merge_after: string | null;
  unrecognised: boolean;
}

/** Why a feature's PR did not open (mirrors `pulls::PullFailure`). */
export interface PullFailure {
  reason: string;
  report: string | null;
}

/** One feature's card on the Pull requests screen (mirrors `pulls::PullCard`). */
export interface PullCard {
  feature: string;
  slug: string;
  opened_ms: number | null;
  touched_ms: number;
  rows: PullRow[];
  tickets: PrTicket[];
  failed: PullFailure | null;
}

/** A PR's state on GitHub (mirrors `pulls::PullState`). */
export interface PullState {
  url: string;
  state: string;
  error: string | null;
}

/** One story on the Review & Approve screen (mirrors `features::StoryChip`). */
export interface StoryChip {
  id: string;
  title: string;
  file: string;
  labels: string[];
  feature?: string | null; // the story's confirmed `feature:`
  suggested?: string | null; // the label `suggest_feature` picks
  status: string;
  blocked_reasons: string[]; // why it is `blocked` (empty otherwise)
}

export interface FeatureGroup {
  name: string;
  slug: string;
  color?: string | null; // Trello colour name, e.g. "green" or "sky_dark"
  stories: StoryChip[];
}

export interface GroupingProposal {
  groups: FeatureGroup[];
  unlabelled: StoryChip[];
  excluded: StoryChip[];
}

/** The user's confirmed choice for one story, sent to `approve_run`. */
export interface Assignment {
  story_id: string;
  feature: string | null;
  included: boolean;
}

/** What `play_run` started: the stories it runs, dependencies included, the
 *  ids it pulled in as dependencies of the selection ("+N required"), and for
 *  ▶ one line per ready story skipped because what it waits on can't run
 *  (also in the Agents tab). */
export interface PlayStarted {
  stories: number;
  added: string[];
  skipped: string[];
}

/** The step Start is on (unix seconds in `since`). */
export interface StartStep {
  label: string;
  detail?: string | null;
  since: number;
}

/** An engine held back by its usage limit (`until` in unix seconds). */
export interface EnginePacing {
  engine: string;
  state: "stopped" | "slowed";
  percent: number;
  until: number;
}

export interface EngineUsage {
  engine: string;
  fraction: number;
  until: number;
  observed_at: number;
}

export interface OrchestrationState {
  mode: string; // "preparing" | "running" | "halting" | "stopped"
  usd_spent: number;
  running: number;
  queued: number;
  step?: StartStep | null;
  /** What the run is doing, for the strip's icon: "planning" | "coding" | "reviewing" | "working"; null when stopped. */
  activity?: string | null;
  pacing?: EnginePacing[];
  group_id?: number | null;
  usage?: EngineUsage[];
}

export interface ProjectConfig {
  schema_version: number;
  name: string;
  platform?: string | null;
  story_source: StorySourceConfig;
  figma: FigmaConfig;
  engines: Engines;
  budgets: Budgets;
  delivery: Delivery;
  runner?: Runner | null;
  ui_driver?: UiDriver | null;
  orchestration: Orchestration;
  checks?: Checks;
  git?: GitSettings;
  orchestrator?: OrchestratorSettings;
}

/** `[orchestrator]` (mirrors `config::OrchestratorSettings`). An empty role
 *  inherits the global `EngineRoles`, then the default pick. */
export interface OrchestratorSettings {
  engine: string;
  munazir: string;
  mohawer: string;
  bahes: string;
  naqed: string;
  implementers: string[];
  reviewers: string[];
  debate_rounds: number;
  repair_rounds: number;
  max_repairs: number;
  replan: boolean;
}

export interface Checks {
  copy: string[];
  init: string[];
  commands: string[];
  timeout_mins: number;
}

/** One suggested check command from `suggest_checks`. */
export interface CheckSuggestion {
  command: string;
  found: string;
}

export interface GitSettings {
  base_branch?: string | null;
}

export interface ProjectGroupSummary {
  id: number;
  name: string;
  type: string;
  last_opened_at?: string | null;
  component_count: number;
}

export interface GroupComponentView {
  path: string;
  label?: string | null;
  has_config: boolean;
  has_brief: boolean;
  brief_generated_at?: string | null;
}

export interface ProjectGroupDetail {
  summary: ProjectGroupSummary;
  components: GroupComponentView[];
}

export interface DraftComponent {
  path: string;
  adopt: boolean;
  config?: ProjectConfig;
}

/** The global Engine roles (mirrors `engine_roles::EngineRoles`). Empty = default. */
export interface EngineRoles {
  orchestrator: string;
  munazir: string;
  mohawer: string;
  bahes: string;
  naqed: string;
  implementers: string[];
  reviewers: string[];
}

/** `get_engine_roles`: the roles, and the note to show when a stored `gemini` was dropped. */
export interface EngineRolesView extends EngineRoles {
  gemini_dropped: boolean;
  gemini_note: string | null;
}

/** Mirrors `agy_selftest::FenceState`: Antigravity's safety check for the installed version. */
export interface FenceState {
  version: string | null;
  ok: boolean;
  failed: string | null;
  could_not_run: string | null;
  checking: boolean;
}

/** The global Limits (mirrors `limits::Limits`), one set for every project
 *  and run: `get_limits` / `set_limits`. A zero `run_mins` or `story_mins` is
 *  no limit; `fix_rounds` and `at_once` are at least 1. USD is never a limit. */
export interface Limits {
  run_mins: number;
  story_mins: number;
  fix_rounds: number;
  at_once: number;
}

export interface RoleBinding {
  engine: string;
  model: string;
}

export interface RolePipeline {
  primary: RoleBinding;
  secondary: RoleBinding;
  judge: RoleBinding;
}

export interface BriefEvent {
  path: string;
  stage: string; // "primary" | "secondary" | "judge"
  status: string; // "started" | "finished"
  engine: string;
  model: string;
  message: string;
}

/** Liveness verdict for one engine — can it actually run, not just is it installed. */
export interface EngineProbe {
  engine: string;
  status: string; // "ok" | "unauthenticated" | "missing" | "error"
  detail: string;
}

export interface EngineHealthCache {
  checked_at: string;
  probes: EngineProbe[];
}

export interface QcFinding {
  severity: string;
  area: string;
  expected: string;
  actual: string;
}

export interface QcVerdict {
  pass: boolean;
  score: number;
  findings: QcFinding[];
  notes: string;
}

export interface QcEvent {
  phase: string; // "design" | "launch" | "capture" | "review" | "done" | "result" | "error"
  message: string;
  story_path: string; // the story this run is verifying
}

/** One reason autopilot can't start for a component/platform — surfaced as a
 * ⚠ badge + popover on the project row until the underlying device issue clears. */
export interface BlockingIssue {
  component: string;
  platform: string;
  reason: string;
  remedy: string;
}

/** One persisted session event (mirrors `timeline::TimelineEvent`). `detail` is the
 *  original JudgeEvent / AgentEvent payload, or `{ reason }` on `session_end`. */
export interface TimelineEvent {
  ts_ms: number;
  kind: string;
  story: string | null;
  engine: string | null;
  detail: Record<string, unknown>;
}

export interface AgentEvent {
  run_id: string;
  story_id: string;
  engine: string;
  kind: "log" | "status" | "done" | "error";
  message?: string;
  story_status?: string;
  branch?: string;
  files_changed?: number;
  error?: string;
}

/** One run of a project, as `list_runs` returns it (newest first). */
export interface RunInfo {
  id: string;
  started_ms: number | null;
  last_ms: number | null;
  end: string | null;
  events: number;
}

/** An answer to a parked ticket (mirrors `answers::Kind`). */
export type AnswerKind = { kind: "retry" } | { kind: "allow" } | { kind: "engine"; engine: string };

/** The answer a notice was given (mirrors `answers::Answered`). */
export interface Answered {
  kind: AnswerKind;
  note: string | null;
  from: "app" | "telegram";
  ts_ms: number;
}

/** One notification (mirrors `notices::Notice`). */
export interface Notice {
  id: string;
  kind:
    | "parked"
    | "run_stopped"
    | "pr_failed"
    | "pr_ready"
    | "pr_comments"
    | "run_finished"
    | "engines_login"
    | "machine_paused"
    | "red_base"
    | "roadmap_understanding"
    | "roadmap_ready"
    | "roadmap_tickets"
    | "roadmap_stopped"
    | "news";
  ts_ms: number | null;
  title: string;
  reason: string;
  tried: string[];
  what_to_do: string[];
  report: string | null;
  story: string | null;
  story_file: string | null;
  component_path: string | null;
  feature: string | null;
  url: string | null;
  session: string | null;
  unread: boolean;
  settled: boolean;
  /** The stored notices this row stands for (what "mark read" touches). */
  stored_ids: string[];
  /** The answers the stored notice offers; empty when it waits, is answered or has none. */
  offer_kinds: AnswerKind[];
  allow_path: string | null;
  waits_for: string[];
  answered: Answered | null;
  can_start_again: boolean;
  /** Set on a Needs-you row the user can dismiss (a stopped run, a failed PR); null otherwise. */
  dismiss_key: string | null;
}

/** A screenshot on a point (mirrors `feedback_run::ShotView`). */
export interface ShotView { id: string; name: string; }

/** One point of feedback (mirrors `feedback_run::PointView`). `source` is
 *  "app" | "comment" | "review" | "thread". */
export interface PointView {
  id: string;
  source: string;
  component: string;
  author: string;
  bot: boolean;
  text: string;
  context: string | null;
  path: string | null;
  line: number | null;
  url: string | null;
  created_ms: number;
  ticked: boolean;
  shots: ShotView[];
}

/** A feedback round (mirrors `feedback_run::RoundView`). `state` is
 *  "waiting" | "working" | "parked" | "in_pr" | "dropped" | "not_started" | "not_delivered". */
export interface RoundView {
  n: number;
  ticket: string;
  state: string;
  reason: string | null;
  points: PointView[];
}

/** The Feedback block of a PR's card (mirrors `feedback_run::FeedbackCard`). */
export interface FeedbackCard {
  slug: string;
  checked_ms: number | null;
  check_error: string | null;
  asked: boolean;
  closed: "merged" | "closed" | null;
  new_points: PointView[];
  ignored: PointView[];
  rounds: RoundView[];
  left_out: number;
  send_refused: string | null;
}

/** What Send answers (mirrors `feedback_run::SendResult`). */
export interface SendResult { round: number; ticket: string; started: boolean; line: string; }

/** A project's two groups (mirrors `notices::Notices`). */
export interface Notices {
  needs: Notice[];
  earlier: Notice[];
}

// ---- Roadmap (mirrors the Rust JSON of roadmap.rs, roadmap_features.rs, roadmap_store.rs). An `Option` is `T | null`; read an absent key as null. ----

/** Mirrors `roadmap::Lens` (snake_case). */
export type Lens = "code" | "ui_ux" | "docs" | "security" | "performance" | "quality";
/** Mirrors `roadmap::Size` (serialised as written: "S", "M", "L"). */
export type Size = "S" | "M" | "L";
/** Mirrors `roadmap::Level`. */
export type Level = "high" | "medium" | "low";

/** Mirrors `roadmap::Text`. */
export interface RoadmapText { text: string; yours: boolean }
/** Mirrors `roadmap::Line`. */
export interface RoadmapLine { id: string; text: string; why: string; basis: string; yours: boolean; fresh: boolean }
/** Mirrors `roadmap::Question`. */
export interface RoadmapQuestion { id: string; text: string; assumed: string; answer: string }
/** Mirrors `roadmap::Understanding`. */
export interface Understanding {
  product: RoadmapText;
  users: RoadmapText;
  today: RoadmapLine[];
  missing: RoadmapLine[];
  limits: RoadmapLine[];
  questions: RoadmapQuestion[];
  removed: string[];
  next_id: number;
}
/** Mirrors `roadmap::ListKind` (input only). */
export type ListKind = "today" | "missing" | "limits";
/** Mirrors `roadmap::UnderstandingEdit` (tag `op`; input only). */
export type UnderstandingEdit =
  | { op: "product"; text: string }
  | { op: "users"; text: string }
  | { op: "set_line"; list: ListKind; id: string; text: string; why: string }
  | { op: "add_line"; list: ListKind; text: string; why: string }
  | { op: "remove_line"; list: ListKind; id: string }
  | { op: "answer"; id: string; text: string };
/** Mirrors `roadmap::Finding`. */
export interface RoadmapFinding {
  id: string; lens: Lens; component: string; title: string; what: string; why: string;
  paths: string[]; effort: Size; weight: Level;
}

/** Mirrors `roadmap_features::Kind`. */
export type FeatureKind = "feature" | "code" | "ui_ux" | "docs" | "security" | "performance" | "quality";
/** Mirrors `roadmap_features::Priority`. */
export type Priority = "must" | "should" | "could";
/** Mirrors `roadmap_features::Horizon`. */
export type Horizon = "now" | "next" | "later";
/** Mirrors `roadmap_features::Decision`. */
export type Decision = "undecided" | "kept" | "dropped";
/** Mirrors `research::PointType` (snake_case). */
export type PointType = "has" | "praised" | "complaint" | "asked";
/** Mirrors `roadmap_features::Evidence` (tag `type`). */
export type Evidence =
  | { type: "path"; component: string; path: string }
  | { type: "finding"; id: string; lens: Lens; title: string }
  | { type: "ticket"; id: string; title: string }
  | { type: "understanding"; id: string; text: string }
  | { type: "rival"; id: string; rival: string; url: string; kind: PointType; text: string; source: string }
  | { type: "direction" }
  | { type: "user" };
/** Mirrors `roadmap_features::ObjectionKind`. */
export type ObjectionKind = "drop" | "exists_at" | "duplicates";
/** Mirrors `roadmap_features::Objection`. */
export interface Objection { kind: ObjectionKind; munazir: string; paths: string[]; other: string; answer: string }
/** Mirrors `roadmap_features::Feature`. */
export interface Feature {
  id: string; title: string; kind: FeatureKind; what: string; why: string;
  evidence: Evidence[]; builds_on: string[]; priority: Priority; size: Size; impact: Level;
  horizon: Horizon; components: string[]; depends_on: string[]; related_tickets: string[];
  decision: Decision; yours: string[]; by_user: boolean; fresh: boolean;
  objections: Objection[]; exists_warning: boolean;
  /** The ticket drafts written for this feature (plan B). */
  tickets: TicketDraft[]; tickets_left_out: LeftOut[]; tickets_note: string;
  /** Why the last writing left the feature without drafts; "" otherwise. */
  tickets_failed: string; tickets_unchallenged: boolean;
  /** The tickets approval wrote onto the Board, in order. */
  placed: Placed[];
}
/** Mirrors `roadmap_tickets::TicketType`. */
export type TicketType = "ui" | "feature" | "bug" | "refactor" | "chore" | "api";
/** Mirrors `roadmap_tickets::TicketDraft` (`type` is the JSON key of `ticket_type`). */
export interface TicketDraft {
  key: string; title: string; type: TicketType; component: string; estimate: Size;
  depends_on: string[]; user_story: string; context: string; requirements: string[];
  acceptance: string[]; references: string[]; ui_notes: string; data_contract: string;
  large: boolean; edited: boolean;
  /** The user's design links (never from the engine). */
  design_links: DesignLink[];
}
/** Mirrors `roadmap_features::Placed`. */
export interface Placed { key: string; id: string; component: string; title: string }
/** Mirrors `roadmap_features::TicketEdit` (input only; a field left out stays). */
export interface TicketEdit {
  title?: string | null; user_story?: string | null; context?: string | null;
  requirements?: string[] | null; acceptance?: string[] | null;
  ui_notes?: string | null; data_contract?: string | null;
  design_links?: DesignLink[] | null;
}
/** The ticket edit form's values. */
export interface TicketEditDraft {
  title: string; user_story: string; context: string; requirements: string[];
  acceptance: string[]; ui_notes: string; data_contract: string;
}
/** Mirrors `roadmap_approve::Approved` (ids of tickets). `failed` set means an error to show. */
export interface Approved { feature: string; written: string[]; found: string[]; failed: string | null }
/** One entry of `roadmap_approve_all`'s answer (Rust `Result`, serialised `{ Ok } | { Err }`). */
export type ApproveResult = { Ok: Approved } | { Err: string };
/** A Board state key. */
export type BoardState = "backlog" | "ready" | "in_progress" | "in_review" | "testing" | "done" | "needs_human";
/** Mirrors lib.rs `BoardTicket`; `roadmap_feature` is "" when the ticket has none. */
export interface BoardTicket { id: string; title: string; state: BoardState | string; component: string; roadmap_feature: string }
/** Mirrors `roadmap_features::LeftOut`. */
export interface LeftOut { title: string; check: string }
/** Mirrors `roadmap_features::Unused`. */
export interface Unused { finding: RoadmapFinding; reason: string }
/** Mirrors `roadmap_features::Note` (tag `kind`). */
export type Note =
  | { kind: "not_challenged"; reason: string }
  | { kind: "lens_failed"; lens: Lens; component: string }
  | { kind: "findings_left_out"; count: number }
  | { kind: "research_failed"; reason: string }
  | { kind: "no_rivals" }
  | { kind: "points_left_out"; count: number };
/** Mirrors `roadmap_features::UnusedPoint`: a rival point the draft did not use, with its reason. */
export interface UnusedPoint {
  id: string;
  /** The rival's name. */
  rival: string;
  type: PointType;
  text: string;
  /** The URL the point came from. */
  source: string;
  reason: string;
}

/** Mirrors `roadmap_features::Roadmap`. */
export interface Roadmap {
  understanding: Understanding | null;
  features: Feature[];
  left_out: LeftOut[];
  unused: Unused[];
  unused_points: UnusedPoint[];
  notes: Note[];
  direction: string;
  next_n: number;
  generated_ms: number;
}
/** Mirrors `roadmap_features::FeatureEdit` (input only; a field left out stays). */
export interface FeatureEdit {
  title?: string | null; what?: string | null; priority?: Priority | null;
  size?: Size | null; horizon?: Horizon | null;
}

/** Mirrors `roadmap_store::Stage`. */
export type Stage = "study" | "understanding" | "research" | "features" | "tickets";
/** Mirrors `roadmap_store::Status` (tag `state`). */
export type GenerationStatus =
  | { state: "none" }
  | { state: "running" }
  | { state: "waits_understanding" }
  | { state: "stopped"; reason: string; by_user: boolean }
  | { state: "done" };
/** Mirrors `roadmap_store::RowState` (tag `state`). */
export type RowState =
  | { state: "waiting" }
  | { state: "running" }
  | { state: "done"; secs: number }
  | { state: "reused" }
  | { state: "failed"; reason: string };
/** Mirrors `roadmap_store::Row`. */
export interface Row { stage: Stage; component: string; label: string; engine: string; state: RowState }
/** Mirrors `roadmap_store::Generation` (`draft` and `challenge` are opaque to the UI). */
export interface Generation {
  status: GenerationStatus;
  direction: string;
  lenses: Lens[];
  rows: Row[];
  understood: boolean;
  draft: unknown | null;
  challenge: unknown | null;
  challenge_failed: string | null;
  research: boolean;
  research_result: unknown | null;
  research_failed: string | null;
  started_ms: number;
}
/** Mirrors `roadmap_store::Writing` (`partial` is not mirrored). */
export interface Writing {
  status: GenerationStatus;
  features: string[];
  notes: Record<string, string>;
  rows: Row[];
  written: string[];
  started_ms: number;
}
/** The roadmap command's answer (Task 9's `RoadmapView`); `lines` are (row index, last line). */
export interface RoadmapView {
  roadmap: Roadmap | null;
  generation: Generation;
  lines: [number, string][];
  blocked: string | null;
  /** A generation's engines (Bahes researches, Naqed challenges the draft). */
  bahes: string;
  naqed: string;
  /** Ticket writing's engines. */
  orchestrator: string;
  munazir: string;
  store_error: string | null;
  writing: Writing;
  board: BoardTicket[];
}

/** One running short job in the app-wide working line (Rust `BusyJob`). */
export interface BusyJob {
  id: number;
  kind: string;
  text: string;
  /** [done, total] of a job that counts its work (ticket writing), else null. */
  progress: [number, number] | null;
}

/** The busy list with its sequence number (Rust `BusySnapshot`); older snapshots are dropped. */
export interface BusySnapshot {
  seq: number;
  jobs: BusyJob[];
}
