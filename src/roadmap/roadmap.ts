// The Roadmap screen's rules and wording. Plain: no React, no Tauri API.
import type {
  BoardTicket, Decision, Evidence, Feature, FeatureEdit, FeatureKind, Generation, GenerationStatus, Horizon, LeftOut, Lens, Level, Note, Objection,
  Priority, Roadmap, RoadmapView, Row, Size, Stage, TicketDraft, TicketEdit, TicketEditDraft, TicketType, Unused, UnusedPoint, Writing,
} from "../types";

export type Screen = "broken" | "empty" | "running" | "stopped" | "understanding" | "roadmap";

/** Which view the screen shows. A store error comes first: nothing else can be trusted. */
export function screenOf(v: RoadmapView): Screen {
  if (v.store_error !== null && v.store_error !== undefined) return "broken";
  switch (v.generation.status.state) {
    case "running":
      return "running";
    case "waits_understanding":
      return "understanding";
    case "stopped":
      return "stopped";
    default:
      break;
  }
  const r: Roadmap | null = v.roadmap ?? null;
  if (r !== null && ((r.understanding ?? null) !== null || r.features.length > 0)) return "roadmap";
  return "empty";
}

/** The stopped view and the understanding page offer "Show the roadmap" when the roadmap holds
 *  a feature: a new generation that stopped or waits does not hide the user's roadmap (the Rust
 *  side allows its edits in both states, `roadmap_may_edit`). */
export function canShowList(v: RoadmapView): boolean {
  const s = screenOf(v);
  return (s === "stopped" || s === "understanding") && (v.roadmap?.features.length ?? 0) > 0;
}

/** The banner above the roadmap list shown from the stopped view or the understanding page. */
export function listBanner(s: GenerationStatus): string | null {
  switch (s.state) {
    case "stopped": {
      if (s.by_user) return "The new generation was stopped by you.";
      const reason = s.reason.trim();
      return /[.!?]$/.test(reason) ? `The new generation stopped: ${reason}` : `The new generation stopped: ${reason}.`;
    }
    case "waits_understanding":
      return "A new generation waits for you on the understanding.";
    default:
      return null;
  }
}

export interface StageBlock {
  stage: Stage;
  title: string;
  summary: string;
  rows: (Row & { line: string | null })[];
}

const STAGES: { stage: Stage; title: string }[] = [
  { stage: "study", title: "Study" },
  { stage: "understanding", title: "Understanding" },
  { stage: "research", title: "Rival research" },
  { stage: "features", title: "Features" },
];

/** The generation's rows by stage; `lines` pairs a row's index in `g.rows` with its latest line. */
export function stageBlocks(g: Generation, lines: [number, string][]): StageBlock[] {
  const lineOf = new Map<number, string>(lines);
  return STAGES.flatMap(({ stage, title }) => {
    const rows: (Row & { line: string | null })[] = [];
    g.rows.forEach((r, i) => {
      if (r.stage === stage) rows.push({ ...r, line: lineOf.get(i) ?? null });
    });
    const done = rows.filter((r) => r.state.state === "done" || r.state.state === "reused").length;
    const started = rows.some((r) => r.state.state !== "waiting");
    const summary = rows.length === 0 || !started ? "waiting" : done === rows.length ? "done" : `${done} of ${rows.length} done`;
    // A generation without rival research shows no such block.
    if (stage === "research" && rows.length === 0) return [];
    return [{ stage, title, summary, rows }];
  });
}

export function rowText(r: Row): string {
  const s = r.state;
  switch (s.state) {
    case "done": {
      const mins = Math.floor(s.secs / 60);
      return mins < 1 ? "✓ under a minute" : `✓ ${mins} min`;
    }
    case "reused":
      // Only a study's part is reused for an unchanged commit; a later stage's result is kept.
      return r.stage === "study" ? "✓ unchanged since the last study" : "✓ kept from before";
    case "failed":
      return `✗ ${s.reason}`;
    case "waiting":
      return "waiting";
    case "running":
      return "…";
    default:
      // A state from a newer store file.
      return "…";
  }
}

const PRIORITY_RANK: Record<Priority, number> = { must: 0, should: 1, could: 2 };
// The Rust `Level` derives Ord in declaration order: High, Medium, Low.
const LEVEL_RANK: Record<Level, number> = { high: 0, medium: 1, low: 2 };
const SIZE_RANK: Record<Size, number> = { S: 0, M: 1, L: 2 };

/** A value's rank; one this UI does not know (from a newer store file) ranks last. */
const rank = <K extends string>(ranks: Record<K, number>, k: K): number => ranks[k] ?? 99;

/** Mirrors `roadmap_features::order` (priority, impact high first, size S first, title without
 *  case). The two must stay in step. */
function ordered(features: Feature[]): Feature[] {
  return [...features].sort(
    (a, b) =>
      rank(PRIORITY_RANK, a.priority) - rank(PRIORITY_RANK, b.priority) ||
      rank(LEVEL_RANK, a.impact) - rank(LEVEL_RANK, b.impact) ||
      rank(SIZE_RANK, a.size) - rank(SIZE_RANK, b.size) ||
      (a.title.toLowerCase() < b.title.toLowerCase() ? -1 : a.title.toLowerCase() > b.title.toLowerCase() ? 1 : 0),
  );
}

export const HORIZONS: { horizon: Horizon; label: string }[] = [
  { horizon: "now", label: "Now" },
  { horizon: "next", label: "Next" },
  { horizon: "later", label: "Later" },
];

/** The features the board shows: dropped ones never (they have their own list). */
export function filterFeatures(features: Feature[], kind: string | "all"): Feature[] {
  return features.filter((f) => f.decision !== "dropped" && (kind === "all" || f.kind === kind));
}

const KIND_LABELS: Record<string, string> = {
  feature: "Feature",
  code: "Code improvement",
  ui_ux: "UI/UX",
  docs: "Docs",
  security: "Security",
  performance: "Performance",
  quality: "Code quality",
};

export function kindLabel(k: string): string {
  return KIND_LABELS[k] ?? k;
}

/** The seven kinds with their labels, for the kind select. */
export const KINDS: { kind: FeatureKind; label: string }[] = (Object.keys(KIND_LABELS) as FeatureKind[]).map((kind) => ({
  kind,
  label: KIND_LABELS[kind],
}));

/** The edit form's choices, with the words `tagLine` uses. */
export const PRIORITIES: { value: Priority; label: string }[] = (["must", "should", "could"] as Priority[]).map((value) => ({
  value,
  label: value.charAt(0).toUpperCase() + value.slice(1),
}));
export const SIZES: { value: Size; label: string }[] = (["S", "M", "L"] as Size[]).map((value) => ({ value, label: value }));

const capital = (s: string): string => s.charAt(0).toUpperCase() + s.slice(1);

export function tagLine(f: Feature): string {
  return `${capital(f.priority)} · ${f.size} · ${f.impact} impact`;
}

/** The key a feature's card and panel show (`TIDE-12`, from the project's counter); an old
 *  `f-<n>` id until the launch renames it. `null` when there is none to show. */
export function featureKeyLabel(f: Pick<Feature, "id">): string | null {
  const id = f.id.trim();
  return id === "" ? null : id;
}

// Mirrors `roadmap::Lens::label`.
const LENS_LABELS: Record<Lens, string> = {
  code: "Code improvements",
  ui_ux: "UI/UX",
  docs: "Documentation",
  security: "Security",
  performance: "Performance",
  quality: "Code quality",
};

export function lensLabel(l: Lens): string {
  return LENS_LABELS[l] ?? l;
}

export function evidenceWords(e: Evidence): string {
  switch (e.type) {
    case "path":
      return `${e.component}/${e.path}`;
    case "finding":
      return `${LENS_LABELS[e.lens] ?? e.lens} finding: ${e.title}`;
    case "ticket":
      return `${e.id} ${e.title}`;
    case "understanding":
      return `Understanding: ${e.text}`;
    case "rival":
      return `${e.rival}: ${e.text}`;
    case "direction":
      return "Your direction";
    case "user":
      return "Added by you";
  }
}

export function noteText(n: Note): string {
  switch (n.kind) {
    case "not_challenged":
      return `Not challenged: ${n.reason}`;
    case "lens_failed":
      return `The ${(LENS_LABELS[n.lens] ?? n.lens).toLowerCase()} lens did not finish for ${n.component}`;
    case "findings_left_out":
      return n.count === 1
        ? "1 finding left out: its file does not exist"
        : `${n.count} findings left out: their files do not exist`;
    case "research_failed":
      return `Rival research did not finish: ${n.reason}`;
    case "no_rivals":
      return "Rival research found no rivals";
    case "points_left_out":
      return n.count === 1
        ? "1 rival point left out: its link did not check"
        : `${n.count} rival points left out: their links did not check`;
    default:
      // A note from a newer store file.
      return "";
  }
}

/** The notes the screen shows: an empty text (an unknown note) is left out. */
export function noteLines(notes: Note[]): string[] {
  return notes.map(noteText).filter((t) => t !== "");
}

/** The six lenses with their labels, in the order the Generate panel ticks them. */
export const LENSES: { lens: Lens; label: string }[] = (Object.keys(LENS_LABELS) as Lens[]).map((lens) => ({
  lens,
  label: LENS_LABELS[lens],
}));

/** Why "Generate" cannot be pressed: the view's `blocked` first, then no lens ticked; null when it can. */
export function generateBlock(blocked: string | null, lensCount: number): string | null {
  if (blocked !== null && blocked !== undefined) return blocked;
  return lensCount === 0 ? "Tick at least one lens." : null;
}

export function usageLine(bahes: string, naqed: string, orchestrator: string, munazir: string): string {
  return `A generation uses Bahes (${bahes}) and Naqed (${naqed}). Tickets use the Orchestrator (${orchestrator}) and Munazir (${munazir}). They share usage with a run.`;
}

/** Rival research runs on Bahes when Bahes is Claude, Codex or Antigravity and installed (ids or display names). */
export function canResearch(bahes: string, installed: string[]): boolean {
  const b = bahes.toLowerCase();
  return (b === "claude" || b === "codex" || b === "agy") && installed.some((e) => e.toLowerCase() === b);
}

/** The chip a feature card shows for its rival evidence: the first rival, then ` +n` for the
 *  other distinct names (case ignored); null with none. */
export function rivalChip(f: Feature): { text: string; title: string } | null {
  const names: string[] = [];
  for (const e of f.evidence) {
    if (e.type === "rival" && !names.some((n) => n.toLowerCase() === e.rival.toLowerCase())) names.push(e.rival);
  }
  if (names.length === 0) return null;
  return { text: names.length > 1 ? `${names[0]} +${names.length - 1}` : names[0], title: names.join(", ") };
}

/** Only an http(s) link is opened. */
export function linkable(url: string): boolean {
  return /^https?:\/\//i.test(url);
}

/** The stopped banner's words, or null when the generation is not stopped. */
export function stoppedText(s: GenerationStatus): string | null {
  if (s.state !== "stopped") return null;
  return s.by_user ? "Stopped by you" : `Stopped: ${s.reason}`;
}

/** The Log disclosure: every row as `<stage> · <component> · <label> · <engine> · <rowText>`, by stage. */
export function logLines(g: Generation): string[] {
  return stageBlocks(g, []).flatMap((b) =>
    b.rows.map((r) => `${b.title} · ${r.component} · ${r.label} · ${r.engine} · ${rowText(r)}`),
  );
}

/** A `roadmap-progress` event merged into the view: its rows and live lines, nothing else. An
 *  event with `job: "tickets"` is a writing's: its rows go to `writing.rows`, otherwise to
 *  `generation.rows`. */
export function withProgress(v: RoadmapView, rows: Row[], lines: [number, string][], job?: string): RoadmapView {
  if (job === "tickets") return { ...v, writing: { ...v.writing, rows }, lines };
  return { ...v, generation: { ...v.generation, rows }, lines };
}

export function navMark(v: RoadmapView | undefined): "running" | "waits" | null {
  const s = v?.generation.status.state;
  return s === "running" ? "running" : s === "waits_understanding" ? "waits" : null;
}

/** The filters hide every feature the list could show (and there is at least one). */
export function filtersHideAll(features: Feature[], kind: string | "all"): boolean {
  if (kind === "all") return false;
  return filterFeatures(features, "all").length > 0 && filterFeatures(features, kind).length === 0;
}

export const NO_FEATURES_YET = "No features yet. Generate, or add one yourself.";
export const NOTHING_NEW = "No new features this time.";
export const ALL_DROPPED = "Every feature is dropped. Restore one from Dropped, or generate again.";
export const NO_MATCH = "No feature matches these filters.";

/** The last generation brought no new feature (every proposal of a generation is `fresh` until
 *  the next one). False before any generation has finished. */
export function nothingNew(r: Roadmap): boolean {
  return r.generated_ms > 0 && !r.features.some((f) => f.fresh);
}

export function droppedFeatures(features: Feature[]): Feature[] {
  return features.filter((f) => f.decision === "dropped");
}

export function leftOutLine(l: LeftOut): string {
  return `${l.title}: ${l.check}`;
}

export function unusedLine(u: Unused): string {
  return `${lensLabel(u.finding.lens)}: ${u.finding.title}`;
}

/** "Depends on": the titles of the features `f.depends_on` names; an id that names none is left out. */
export function dependsOnTitles(f: Feature, all: Feature[]): string[] {
  const byId = new Map(all.map((x) => [x.id, x.title]));
  return f.depends_on.flatMap((id) => {
    const t = byId.get(id);
    return t === undefined ? [] : [t];
  });
}

/** A row's warning under its title: Naqed found the feature already in the code (spec §7.4,
 *  `exists_warning`), else Naqed disagrees; null with no standing objection. */
export function warnLine(f: Feature): string | null {
  if (f.exists_warning) return "⚠ Naqed found it in the code";
  return f.objections.length > 0 ? "⚠ Naqed disagrees" : null;
}

/** The paths where Naqed found a feature already done (an `exists_at` objection), else none. */
export function objectionPaths(o: Objection): string[] {
  return o.kind === "exists_at" ? o.paths : [];
}

/** The direction the Generate box opens with: the generation's (the last one typed), else the
 *  roadmap's (the last finished generation's). */
export function lastDirection(g: Generation, r: Roadmap | null | undefined): string {
  return g.direction || r?.direction || "";
}

/** The edit form's values. */
export interface EditDraft {
  title: string;
  what: string;
  priority: Priority;
  size: Size;
  horizon: Horizon;
}

export function editDraft(f: Feature): EditDraft {
  return { title: f.title, what: f.what, priority: f.priority, size: f.size, horizon: f.horizon };
}

/** What `roadmap_edit_feature` is sent: only the fields that differ from the feature (texts
 *  trimmed, as the Rust side cleans them); null when nothing changed, so no call is made. */
export function featureEdit(f: Feature, d: EditDraft): FeatureEdit | null {
  const e: FeatureEdit = {};
  const title = d.title.trim();
  const what = d.what.trim();
  if (title !== f.title) e.title = title;
  if (what !== f.what.trim()) e.what = what;
  if (d.priority !== f.priority) e.priority = d.priority;
  if (d.size !== f.size) e.size = d.size;
  if (d.horizon !== f.horizon) e.horizon = d.horizon;
  return Object.keys(e).length === 0 ? null : e;
}

/** "Add" can be pressed: the title is not blank. */
export function addReady(title: string): boolean {
  return title.trim() !== "";
}


// ---- Tickets under a feature (plan B) ----

const isRunning = (w: Writing): boolean => w.status.state === "running";
const onBoard = (f: Feature): boolean => f.placed.length > 0;
const allPlaced = (f: Feature): boolean => f.tickets.every((t) => f.placed.some((p) => p.key === t.key));

/** The drafts whose key has no `placed` entry, in answer order. */
export function unplacedDrafts(f: Feature): TicketDraft[] {
  return f.tickets.filter((t) => !f.placed.some((p) => p.key === t.key));
}

/** Mirrors `roadmap_features::writable`: kept, not on the Board, no drafts. */
export function writableCount(r: Roadmap): number {
  return r.features.filter((f) => f.decision === "kept" && !onBoard(f) && f.tickets.length === 0).length;
}

/** Mirrors `roadmap_features::approvable`: kept, with drafts, not every draft placed. */
export function approvableCount(r: Roadmap): number {
  return approvableIds(r).length;
}

/** The ids `roadmap_approve_all` approves, in its order (the roadmap's): `approvableCount`'s features. */
export function approvableIds(r: Roadmap): string[] {
  return r.features.filter((f) => f.decision === "kept" && f.tickets.length > 0 && !allPlaced(f)).map((f) => f.id);
}

export type FeatureBoardState = "planned" | "in_progress" | "done" | "removed";
export interface PlacedView { id: string; title: string; stateLabel: string; removed: boolean }

const BOARD_LABELS: Record<string, string> = {
  backlog: "Backlog",
  ready: "Ready",
  in_progress: "In progress",
  in_review: "In review",
  testing: "Testing",
  done: "Done",
  needs_human: "Needs you",
};
const STARTED = new Set(["in_progress", "in_review", "testing", "done", "needs_human"]);
const BOARD_STATE_WORDS: Record<FeatureBoardState, string> = {
  planned: "Planned",
  in_progress: "In progress",
  done: "Done",
  removed: "Removed from the Board",
};

/** A feature's state from its placed tickets on the Board; null when nothing is placed. A placed
 *  ticket is found by id, else by `roadmap_feature` and title, else it is removed. */
export function boardView(
  f: Feature,
  board: BoardTicket[],
): { state: FeatureBoardState; label: string; tickets: PlacedView[] } | null {
  if (f.placed.length === 0) return null;
  const found: (string | null)[] = [];
  const tickets: PlacedView[] = f.placed.map((p) => {
    const t =
      board.find((b) => b.id === p.id) ??
      board.find((b) => b.roadmap_feature === f.id && normTitle(b.title) === normTitle(p.title));
    if (t === undefined) {
      found.push(null);
      return { id: p.id, title: p.title, stateLabel: "removed", removed: true };
    }
    found.push(t.state);
    return { id: t.id, title: t.title, stateLabel: BOARD_LABELS[t.state] ?? t.state, removed: false };
  });
  const live = found.filter((s): s is string => s !== null);
  let state: FeatureBoardState;
  if (live.length === 0) state = "removed";
  else if (live.every((s) => s === "done")) state = "done";
  else if (!live.some((s) => STARTED.has(s))) state = "planned";
  else state = "in_progress";
  return { state, label: BOARD_STATE_WORDS[state], tickets };
}

/** Mirrors Rust's `roadmap::norm`: lower-cased, everything but letters and digits a space,
 *  whitespace collapsed. */
export function normTitle(s: string): string {
  return s.toLowerCase().replace(/[^\p{Alphabetic}\p{N}]+/gu, " ").trim();
}

/** A feature on the Board can no longer be kept, dropped or restored (spec §8.5). */
export function canDecide(f: Feature): boolean {
  return !onBoard(f);
}

/** A feature on the Board can no longer be edited (spec §8.5). */
export function canEditFeature(f: Feature): boolean {
  return !onBoard(f);
}

export function canWrite(f: Feature, w: Writing): boolean {
  return f.decision === "kept" && f.tickets.length === 0 && !onBoard(f) && !isRunning(w) && f.tickets_failed === "";
}

export function canWriteAgain(f: Feature, w: Writing): boolean {
  return f.decision === "kept" && (f.tickets.length > 0 || f.tickets_failed !== "") && !onBoard(f) && !isRunning(w);
}

export function canApprove(f: Feature, w: Writing): boolean {
  return f.decision === "kept" && f.tickets.length > 0 && !allPlaced(f) && !isRunning(w);
}

export function anyEdited(f: Feature): boolean {
  return f.tickets.some((t) => t.edited);
}

/** A feature of the writing has finished: it got drafts, or its Draft or Ruling row failed (each
 *  ends the feature in `roadmap_write`, though later rows stay waiting), or none of its rows is
 *  still to run. A failed challenge row alone does not end it: the ruling may still run. */
function featureDone(id: string, w: Writing): boolean {
  if (w.written.includes(id)) return true;
  const rows = w.rows.filter((r) => r.component === id);
  if (rows.some((r) => (r.label === "Draft" || r.label === "Ruling") && r.state.state === "failed")) return true;
  return rows.length > 0 && rows.every((r) => r.state.state !== "waiting" && r.state.state !== "running");
}

export function writingBanner(w: Writing): string | null {
  switch (w.status.state) {
    case "running":
      return `Writing tickets · ${w.features.filter((id) => featureDone(id, w)).length} of ${w.features.length} features done`;
    case "stopped":
      return `Ticket writing stopped: ${w.status.reason}`;
    default:
      return null;
  }
}

/** The step line of a feature being written: its first running row, else a plain line; null
 *  when the feature is not being written. */
export function featureStep(f: Feature, w: Writing): string | null {
  if (featureWriting(f, w) === null) return null;
  const r = w.rows.find((x) => x.component === f.id && x.state.state === "running");
  return r === undefined ? "Writing tickets…" : `Writing tickets · ${r.label}…`;
}

/** Drafts can be edited or deleted only while the feature is not being written and is not on the Board. */
export function canEditDraft(f: Feature, w: Writing): boolean {
  return featureWriting(f, w) === null && !onBoard(f);
}

/** The forms (keyed `<feature id>:<ticket key>`) without those of feature `id`. */
export function withoutFeatureForms<T>(forms: Record<string, T>, id: string): Record<string, T> {
  const gone = Object.keys(forms).filter((k) => k.startsWith(`${id}:`));
  if (gone.length === 0) return forms;
  const n = { ...forms };
  for (const k of gone) delete n[k];
  return n;
}

export function featureWriting(f: Feature, w: Writing): string | null {
  return isRunning(w) && w.features.includes(f.id) && !featureDone(f.id, w) ? "Writing tickets…" : null;
}

const TYPE_LABELS: Record<TicketType, string> = {
  ui: "UI",
  feature: "Feature",
  bug: "Bug",
  refactor: "Refactor",
  chore: "Chore",
  api: "API",
};

export function ticketTag(t: TicketDraft): string {
  return `${TYPE_LABELS[t.type] ?? t.type} · ${t.estimate}${t.large ? " · Large" : ""}`;
}

/** One entry per non-empty trimmed line. */
export function linesOf(text: string): string[] {
  return text.split(/\r?\n/).map((l) => l.trim()).filter((l) => l !== "");
}

const sameLines = (a: string[], b: string[]): boolean => a.length === b.length && a.every((x, i) => x === b[i]);

/** What `roadmap_edit_ticket` is sent: only the fields that differ (texts trimmed, list lines
 *  trimmed with empty ones dropped); null when nothing changed. */
export function ticketEdit(t: TicketDraft, d: TicketEditDraft): TicketEdit | null {
  const e: TicketEdit = {};
  const text = (k: "title" | "user_story" | "context" | "ui_notes" | "data_contract") => {
    const v = d[k].trim();
    if (v !== t[k].trim()) e[k] = v;
  };
  text("title");
  text("user_story");
  text("context");
  const reqs = d.requirements.map((l) => l.trim()).filter((l) => l !== "");
  if (!sameLines(reqs, t.requirements)) e.requirements = reqs;
  const acc = d.acceptance.map((l) => l.trim()).filter((l) => l !== "");
  if (!sameLines(acc, t.acceptance)) e.acceptance = acc;
  text("ui_notes");
  text("data_contract");
  return Object.keys(e).length === 0 ? null : e;
}

/** The links editor's refusal when `act` skipped the save: a command on the same draft is in flight. */
export const LINKS_BUSY = "Busy, try again in a moment.";

/** `act`'s answer read for the links editor: null saved, a string refused, undefined (skipped, a
 *  command on the same draft in flight) refused as busy, so the typed link stays in the field. */
export function linksSaveResult(r: string | null | undefined): string | null {
  return r === undefined ? LINKS_BUSY : r;
}

/** Write again keeps a link only on a draft with the same title: true when any old draft has links,
 *  so the dialog warns. */
export function writeAgainLosesLinks(old: TicketDraft[]): boolean {
  return old.some((t) => t.design_links.length > 0);
}

/** A draft's `depends_on` in words: a key as its draft's title, a Board id as `<id> <title>`,
 *  one that is on neither as `<id> (not on the Board)`. */
export function dependsOnWords(t: TicketDraft, f: Feature, board: BoardTicket[]): string[] {
  return t.depends_on.map((d) => {
    const draft = f.tickets.find((x) => x.key === d);
    if (draft !== undefined) return draft.title;
    const b = board.find((x) => x.id === d);
    return b !== undefined ? `${b.id} ${b.title}` : `${d} (not on the Board)`;
  });
}

/** How long a loaded roadmap waits after a Board change before it reloads (spec §8.5): a run's
 *  moves come in bursts. */
export const BOARD_RELOAD_MS = 500;

/** The project whose roadmap follows a Board change or a return to the Roadmap screen: the
 *  active one, when its roadmap was loaded (one never loaded is loaded when first shown). */
export function loadedRoadmapOf(groupId: number | null, loaded: Record<number, unknown>): number | null {
  return groupId !== null && loaded[groupId] !== undefined ? groupId : null;
}

/** Whether one of feature `id`'s draft edit forms (keyed `<feature id>:<ticket key>`) is open. */
export function editingDrafts(id: string, forms: Record<string, unknown>): boolean {
  return Object.keys(forms).some((k) => k.startsWith(`${id}:`));
}

/** The draft edit forms (or their refusals), keyed `<feature id>:<ticket key>`, without those of
 *  a feature whose tickets a running writing is writing now: its drafts are about to be replaced.
 *  The same object when nothing is dropped. */
export function withoutEditsBeingWritten<T>(forms: Record<string, T>, w: Writing): Record<string, T> {
  if (!isRunning(w)) return forms;
  const underWay = w.features.filter((id) => !featureDone(id, w));
  const gone = Object.keys(forms).filter((k) => underWay.some((id) => k.startsWith(`${id}:`)));
  if (gone.length === 0) return forms;
  const n = { ...forms };
  for (const k of gone) delete n[k];
  return n;
}

/** An approval that stopped (`failed` set) is an error to show, not a success. */
export function approvalError(a: { failed: string | null }): string | null {
  return a.failed !== null && a.failed.trim() !== "" ? a.failed : null;
}

// ---- The Roadmap board (spec §5.1, §5.2, §10) ----

export type RmColumn = "proposed" | "kept" | "written" | "board" | "dropped";
export interface DraftGroup { feature: Feature; drafts: TicketDraft[] }
export interface BoardGroup { feature: Feature; tickets: PlacedView[] }
export interface BoardColumns {
  proposed: Feature[]; kept: Feature[]; written: DraftGroup[]; board: BoardGroup[]; dropped: Feature[];
}

/** Features by horizon (Now, Next, Later; an unknown horizon last), then `ordered` within one. */
function byHorizonOrder(features: Feature[]): Feature[] {
  const known = HORIZONS.flatMap((h) => ordered(features.filter((f) => f.horizon === h.horizon)));
  return [...known, ...ordered(features.filter((f) => !HORIZONS.some((h) => h.horizon === f.horizon)))];
}

/** Spec §5.1 and §10.1, after the kind filter (§10.8). Order in every column: horizon
 *  (Now, Next, Later), then the list's order within a horizon (`ordered`). */
export function boardColumns(r: Roadmap, board: BoardTicket[], kind: string | "all"): BoardColumns {
  const c: BoardColumns = { proposed: [], kept: [], written: [], board: [], dropped: [] };
  for (const f of byHorizonOrder(r.features.filter((x) => kind === "all" || x.kind === kind))) {
    // Placed tickets always go to On the Board (§10.1), whatever the decision.
    const v = boardView(f, board);
    if (v !== null) c.board.push({ feature: f, tickets: v.tickets });
    if (f.decision === "dropped") c.dropped.push(f);
    else if (f.decision !== "kept") c.proposed.push(f);
    else {
      const drafts = unplacedDrafts(f);
      if (drafts.length > 0) c.written.push({ feature: f, drafts });
      if (drafts.length === 0 && v === null) c.kept.push(f);
    }
  }
  return c;
}

/** Features in proposed/kept/dropped; stories (drafts or tickets) in written/board. */
export function columnCount(c: BoardColumns, col: RmColumn): number {
  switch (col) {
    case "written":
      return c.written.reduce((n, g) => n + g.drafts.length, 0);
    case "board":
      return c.board.reduce((n, g) => n + g.tickets.length, 0);
    default:
      return c[col].length;
  }
}

/** The decision a feature card dropped on `to` asks for, or null when the drop is refused:
 *  `to` is written or board, the feature cannot be decided (`canDecide`), or it already has it. */
export function dropDecision(f: Feature, to: RmColumn): Decision | null {
  if (to === "written" || to === "board" || !canDecide(f)) return null;
  const d: Decision = to === "proposed" ? "undecided" : to;
  const now: Decision = f.decision === "kept" || f.decision === "dropped" ? f.decision : "undecided";
  return d === now ? null : d;
}

/** `r.left_out.length + r.unused.length + r.unused_points.length` (spec §10.6). */
export function notUsedCount(r: Roadmap): number {
  return r.left_out.length + r.unused.length + r.unused_points.length;
}

/** "<rival>: <text>" for a rival point the draft did not use. */
export function unusedPointLine(u: UnusedPoint): string {
  return `${u.rival}: ${u.text}`;
}

/** "n draft tickets kept" for an undecided or dropped feature with unplaced drafts, else null. */
export function draftsKeptLine(f: Feature): string | null {
  if (f.decision === "kept") return null;
  const n = unplacedDrafts(f).length;
  if (n === 0) return null;
  return n === 1 ? "1 draft ticket kept" : `${n} draft tickets kept`;
}

/** "Not written: <reason>" for a kept feature without drafts whose writing failed, else null. */
export function notWrittenLine(f: Feature): string | null {
  return f.decision === "kept" && f.tickets.length === 0 && f.tickets_failed !== "" ? `Not written: ${f.tickets_failed}` : null;
}

/** Kept's head button: shown when writableCount > 0 and no writing runs. */
export function showWriteAll(r: Roadmap, w: Writing): boolean {
  return !isRunning(w) && writableCount(r) > 0;
}

export const APPROVE_HELD = "Save or cancel the open ticket edits first.";

/** Tickets written's head button: null when hidden (nothing approvable, or a writing runs);
 *  held (disabled, with the tooltip) while an approvable feature has an open draft edit form. */
export function approveAllState(r: Roadmap, w: Writing, forms: Record<string, unknown>): { held: boolean } | null {
  const ids = approvableIds(r);
  if (isRunning(w) || ids.length === 0) return null;
  return { held: ids.some((id) => editingDrafts(id, forms)) };
}

export interface ColumnHead { col: RmColumn; label: string; hint: string | null; empty: string }

/** The five heads in board order, with the spec's labels and hints (Dropped has no hint). */
export const COLUMN_HEADS: ColumnHead[] = [
  { col: "proposed", label: "Proposed", hint: "Keep or drop each feature.", empty: "Nothing to decide." },
  { col: "kept", label: "Kept", hint: "Mezkaa drafts tickets for these.", empty: "No kept feature waits for tickets." },
  { col: "written", label: "Tickets written", hint: "Drafts, not on the Board yet. Read, then approve.", empty: "No drafts waiting." },
  { col: "board", label: "On the Board", hint: "Real tickets. Click one to open it on the Board.", empty: "Nothing on the Board yet." },
  { col: "dropped", label: "Dropped", hint: null, empty: "Nothing dropped." },
];

export type RmSelection =
  | { kind: "feature"; id: string }
  | { kind: "draft"; feature: string; key: string }
  | { kind: "notUsed" };

/** Spec §10.2. A draft that is gone, or now placed, falls back to its feature; a feature that
 *  is gone gives null; notUsed stays. */
export function resolveSelection(r: Roadmap, s: RmSelection | null): RmSelection | null {
  if (s === null) return null;
  if (s.kind === "notUsed") return notUsedCount(r) > 0 ? s : null;
  if (s.kind === "feature") return r.features.some((f) => f.id === s.id) ? s : null;
  const f = r.features.find((x) => x.id === s.feature);
  if (f === undefined) return null;
  const live = f.tickets.some((t) => t.key === s.key) && !f.placed.some((p) => p.key === s.key);
  return live ? s : { kind: "feature", id: f.id };
}

/** "Draft n of m": the draft's 1-based place among `f.tickets`, and `f.tickets.length`. */
export function draftPosition(f: Feature, key: string): { n: number; m: number } | null {
  const i = f.tickets.findIndex((t) => t.key === key);
  return i < 0 ? null : { n: i + 1, m: f.tickets.length };
}

/** The line above the board: what explains an empty board, or nothing new. */
export function boardLine(r: Roadmap, kind: string | "all"): string | null {
  if (r.features.length === 0) return r.generated_ms > 0 ? NOTHING_NEW : NO_FEATURES_YET;
  if (droppedFeatures(r.features).length === r.features.length) return ALL_DROPPED;
  if (filtersHideAll(r.features, kind)) return NO_MATCH;
  return nothingNew(r) ? NOTHING_NEW : null;
}
