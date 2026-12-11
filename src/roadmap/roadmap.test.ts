import { describe, it, expect } from "vitest";
import {
  canDecide, canEditFeature, unplacedDrafts, writeAgainLosesLinks, linksSaveResult, LINKS_BUSY,
  addReady,
  dependsOnTitles,
  droppedFeatures,
  editDraft,
  featureEdit,
  filtersHideAll,
  HORIZONS,
  KINDS,
  leftOutLine,
  lensLabel,
  noteLines,
  nothingNew,
  PRIORITIES,
  SIZES,
  unusedLine,
  unusedPointLine,
  evidenceWords,
  filterFeatures,
  generateBlock,
  kindLabel,
  featureKeyLabel,
  LENSES,
  logLines,
  navMark,
  noteText,
  rivalChip,
  linkable,
  rowText,
  screenOf,
  stageBlocks,
  stoppedText,
  tagLine,
  usageLine,
  canResearch,
  withProgress,
  canShowList,
  listBanner,
  warnLine,
  objectionPaths,
  lastDirection,
  writableCount,
  approvableCount,
  boardView,
  canWrite,
  canWriteAgain,
  canApprove,
  anyEdited,
  writingBanner,
  featureWriting,
  featureStep,
  canEditDraft,
  normTitle,
  withoutFeatureForms,
  ticketTag,
  linesOf,
  ticketEdit,
  dependsOnWords,
  approvalError,
  loadedRoadmapOf,
  BOARD_RELOAD_MS,
  withoutEditsBeingWritten,
  editingDrafts,
  boardColumns, columnCount, dropDecision, notUsedCount, draftsKeptLine, notWrittenLine, showWriteAll,
  approveAllState, APPROVE_HELD, COLUMN_HEADS, resolveSelection, draftPosition, boardLine,
  NO_MATCH, NOTHING_NEW, NO_FEATURES_YET,
} from "./roadmap";
import type { BoardTicket, Decision, Feature, Horizon, Generation, Roadmap, RoadmapView, Row, TicketDraft, Understanding, Writing } from "../types";

const gen = (over: Partial<Generation> = {}): Generation => ({
  status: { state: "none" },
  direction: "",
  lenses: [],
  rows: [],
  understood: false,
  draft: null,
  challenge: null,
  challenge_failed: null,
  research: false,
  research_result: null,
  research_failed: null,
  started_ms: 0,
  ...over,
});

const wr = (over: Partial<Writing> = {}): Writing => ({
  status: { state: "none" },
  features: [],
  notes: {},
  rows: [],
  written: [],
  started_ms: 0,
  ...over,
});
const trow = (feature: string, label: string, state: Row["state"]): Row => ({ stage: "tickets", component: feature, label, engine: "claude", state });
const running = (over: Partial<Writing> = {}): Writing => wr({ status: { state: "running" }, ...over });

const draft = (key: string, over: Partial<TicketDraft> = {}): TicketDraft => ({
  key,
  title: `Title ${key}`,
  type: "feature",
  component: "app",
  estimate: "M",
  depends_on: [],
  user_story: "As a user",
  context: "ctx",
  requirements: ["r1"],
  acceptance: ["Given a When b Then c"],
  references: [],
  ui_notes: "",
  data_contract: "",
  large: false,
  design_links: [],
  edited: false,
  ...over,
});
const placedOf = (key: string, id: string, title = `Title ${key}`) => ({ key, id, component: "app", title });
const bt = (id: string, state: string, over: Partial<BoardTicket> = {}): BoardTicket => ({
  id,
  title: `Title ${id}`,
  state,
  component: "app",
  roadmap_feature: "",
  ...over,
});
const kept = (over: Partial<Feature> = {}): Feature => feature({ decision: "kept", ...over });

const feature = (over: Partial<Feature> = {}): Feature => ({
  id: "f-1",
  title: "T",
  kind: "feature",
  what: "",
  why: "",
  evidence: [],
  builds_on: [],
  priority: "must",
  size: "M",
  impact: "high",
  horizon: "now",
  components: [],
  depends_on: [],
  related_tickets: [],
  decision: "undecided",
  yours: [],
  by_user: false,
  fresh: false,
  objections: [],
  exists_warning: false,
  tickets: [],
  tickets_left_out: [],
  tickets_note: "",
  tickets_failed: "",
  tickets_unchallenged: false,
  placed: [],
  ...over,
});

const roadmap = (over: Partial<Roadmap> = {}): Roadmap => ({
  understanding: null,
  features: [],
  left_out: [],
  unused: [],
  unused_points: [],
  notes: [],
  direction: "",
  next_n: 0,
  generated_ms: 0,
  ...over,
});

const view = (over: Partial<RoadmapView> = {}): RoadmapView => ({
  roadmap: null,
  generation: gen(),
  lines: [],
  blocked: null,
  bahes: "claude",
  naqed: "codex",
  orchestrator: "claude",
  munazir: "codex",
  store_error: null,
  writing: wr(),
  board: [],
  ...over,
});

const row = (stage: Row["stage"], state: Row["state"], component = "app"): Row => ({
  stage,
  component,
  label: "x",
  engine: "claude",
  state,
});

const understanding = {} as Understanding;

describe("screenOf", () => {
  it("a store error is broken, before everything", () => {
    expect(screenOf(view({ store_error: "cut off", generation: gen({ status: { state: "running" } }) }))).toBe("broken");
  });
  it("follows the generation's status", () => {
    expect(screenOf(view({ generation: gen({ status: { state: "running" } }) }))).toBe("running");
    expect(screenOf(view({ generation: gen({ status: { state: "waits_understanding" } }) }))).toBe("understanding");
    expect(screenOf(view({ generation: gen({ status: { state: "stopped", reason: "r", by_user: true } }) }))).toBe("stopped");
  });
  it("a roadmap with an understanding or a feature is roadmap, else empty", () => {
    expect(screenOf(view({ roadmap: roadmap({ understanding }) }))).toBe("roadmap");
    expect(screenOf(view({ roadmap: roadmap({ features: [feature()] }) }))).toBe("roadmap");
    expect(screenOf(view({ roadmap: roadmap() }))).toBe("empty");
    expect(screenOf(view())).toBe("empty");
    expect(screenOf(view({ generation: gen({ status: { state: "done" } }), roadmap: roadmap({ features: [feature()] }) }))).toBe("roadmap");
  });
});

describe("rowText", () => {
  it("says each state in words", () => {
    expect(rowText(row("study", { state: "done", secs: 270 }))).toBe("✓ 4 min");
    expect(rowText(row("study", { state: "done", secs: 59 }))).toBe("✓ under a minute");
    expect(rowText(row("study", { state: "done", secs: 60 }))).toBe("✓ 1 min");
    expect(rowText(row("study", { state: "reused" }))).toBe("✓ unchanged since the last study");
    expect(rowText(row("study", { state: "failed", reason: "timed out" }))).toBe("✗ timed out");
    expect(rowText(row("study", { state: "waiting" }))).toBe("waiting");
    expect(rowText(row("study", { state: "running" }))).toBe("…");
  });
});

describe("stageBlocks", () => {
  it("titles the three stages and counts done rows, reused included", () => {
    const g = gen({
      rows: [
        row("study", { state: "done", secs: 10 }),
        row("study", { state: "reused" }),
        row("study", { state: "running" }),
        row("understanding", { state: "waiting" }),
        row("features", { state: "done", secs: 5 }),
      ],
    });
    const b = stageBlocks(g, [[2, "reading Sources"]]);
    expect(b.map((x) => x.title)).toEqual(["Study", "Understanding", "Features"]);
    expect(b.map((x) => x.stage)).toEqual(["study", "understanding", "features"]);
    expect(b.map((x) => x.summary)).toEqual(["2 of 3 done", "waiting", "done"]);
    expect(b[0].rows.map((r) => r.line)).toEqual([null, null, "reading Sources"]);
  });
  it("a stage with no rows is waiting", () => {
    expect(stageBlocks(gen(), []).map((x) => x.summary)).toEqual(["waiting", "waiting", "waiting"]);
  });
});

describe("column order", () => {
  const f = (t: string, priority: Feature["priority"], impact: Feature["impact"], size: Feature["size"]) =>
    feature({ id: t, title: t, horizon: "now", priority, impact, size });
  const proposed = (fs: Feature[]) => boardColumns(roadmap({ features: fs }), [], "all").proposed.map((x) => x.id);
  it("orders by priority, impact, size, then title without case", () => {
    expect(proposed([
      f("b", "could", "high", "S"),
      f("c", "should", "low", "S"),
      f("a", "must", "low", "L"),
      f("z", "must", "high", "M"),
      f("Y", "must", "high", "S"),
      f("x", "must", "high", "S"),
      f("d", "should", "medium", "S"),
    ])).toEqual(["x", "Y", "z", "a", "d", "c", "b"]);
  });
  it("an unknown priority, impact or size ranks last", () => {
    const odd = <T,>(v: string) => v as unknown as T;
    const ids = (fs: Feature[]) => proposed(fs.map((x) => ({ ...x, horizon: "now" as const })));
    expect(ids([feature({ id: "x", priority: odd("urgent") }), feature({ id: "y", priority: "could" })])).toEqual(["y", "x"]);
    expect(ids([feature({ id: "x", impact: odd("huge") }), feature({ id: "y", impact: "low" })])).toEqual(["y", "x"]);
    expect(ids([feature({ id: "x", size: odd("XL") }), feature({ id: "y", size: "L" })])).toEqual(["y", "x"]);
  });
});

describe("filterFeatures", () => {
  const fs = [
    feature({ id: "a", kind: "docs", decision: "kept" }),
    feature({ id: "b", kind: "docs", decision: "undecided" }),
    feature({ id: "c", kind: "security", decision: "undecided" }),
    feature({ id: "d", kind: "docs", decision: "dropped" }),
  ];
  const ids = (x: Feature[]) => x.map((f) => f.id);
  it("filters by kind; dropped never shows", () => {
    expect(ids(filterFeatures(fs, "all"))).toEqual(["a", "b", "c"]);
    expect(ids(filterFeatures(fs, "docs"))).toEqual(["a", "b"]);
  });
});

describe("labels", () => {
  it("kindLabel", () => {
    expect(["feature", "code", "ui_ux", "docs", "security", "performance", "quality"].map(kindLabel)).toEqual([
      "Feature", "Code improvement", "UI/UX", "Docs", "Security", "Performance", "Code quality",
    ]);
  });
  it("tagLine", () => {
    expect(tagLine(feature({ priority: "must", size: "M", impact: "high" }))).toBe("Must · M · high impact");
    expect(tagLine(feature({ priority: "could", size: "S", impact: "low" }))).toBe("Could · S · low impact");
  });
  it("featureCardShowsKey: featureKeyLabel is the feature's key", () => {
    expect(featureKeyLabel(feature({ id: "TIDE-12" }))).toBe("TIDE-12");
    expect(featureKeyLabel(feature({ id: "PROJ-3" }))).toBe("PROJ-3");
    // An old id still reads until the launch renames it.
    expect(featureKeyLabel(feature({ id: "f-7" }))).toBe("f-7");
    expect(featureKeyLabel(feature({ id: "" }))).toBeNull();
    expect(featureKeyLabel(feature({ id: "  " }))).toBeNull();
  });
});

describe("evidenceWords", () => {
  it("says each kind of evidence", () => {
    expect(evidenceWords({ type: "path", component: "app", path: "Sources/A.swift" })).toBe("app/Sources/A.swift");
    expect(evidenceWords({ type: "finding", id: "sec-3", lens: "security", title: "Token in logs" })).toBe("Security finding: Token in logs");
    expect(evidenceWords({ type: "finding", id: "code-1", lens: "code", title: "Dead code" })).toBe("Code improvements finding: Dead code");
    expect(evidenceWords({ type: "ticket", id: "S-4", title: "Add login" })).toBe("S-4 Add login");
    expect(evidenceWords({ type: "understanding", id: "m-1", text: "No export" })).toBe("Understanding: No export");
    expect(evidenceWords({ type: "direction" })).toBe("Your direction");
    expect(evidenceWords({ type: "user" })).toBe("Added by you");
  });
});

describe("noteText", () => {
  it("says each note", () => {
    expect(noteText({ kind: "not_challenged", reason: "Munazir did not answer" })).toBe("Not challenged: Munazir did not answer");
    expect(noteText({ kind: "lens_failed", lens: "security", component: "app" })).toBe("The security lens did not finish for app");
    expect(noteText({ kind: "lens_failed", lens: "code", component: "api" })).toBe("The code improvements lens did not finish for api");
    expect(noteText({ kind: "findings_left_out", count: 3 })).toBe("3 findings left out: their files do not exist");
    expect(noteText({ kind: "findings_left_out", count: 1 })).toBe("1 finding left out: its file does not exist");
  });
});

describe("navMark", () => {
  it("marks running and the first stop", () => {
    expect(navMark(view({ generation: gen({ status: { state: "running" } }) }))).toBe("running");
    expect(navMark(view({ generation: gen({ status: { state: "waits_understanding" } }) }))).toBe("waits");
    expect(navMark(view({ generation: gen({ status: { state: "done" } }) }))).toBeNull();
    expect(navMark(view())).toBeNull();
    expect(navMark(undefined)).toBeNull();
  });
});

describe("LENSES", () => {
  it("lists the six lenses in the spec's order with their labels", () => {
    expect(LENSES).toEqual([
      { lens: "code", label: "Code improvements" },
      { lens: "ui_ux", label: "UI/UX" },
      { lens: "docs", label: "Documentation" },
      { lens: "security", label: "Security" },
      { lens: "performance", label: "Performance" },
      { lens: "quality", label: "Code quality" },
    ]);
  });
});

describe("generateBlock", () => {
  it("is the view's blocked reason first, then the missing lens, else null", () => {
    expect(generateBlock("A generation runs for Tidepool.", 0)).toBe("A generation runs for Tidepool.");
    expect(generateBlock("A generation runs for Tidepool.", 6)).toBe("A generation runs for Tidepool.");
    expect(generateBlock(null, 0)).toBe("Tick at least one lens.");
    expect(generateBlock(null, 1)).toBeNull();
  });
});

describe("usageLine", () => {
  it("names the four roles", () => {
    const line = usageLine("Codex", "Claude", "Codex", "Claude");
    expect(line).toBe(
      "A generation uses Bahes (Codex) and Naqed (Claude). Tickets use the Orchestrator (Codex) and Munazir (Claude). They share usage with a run.",
    );
    expect(line).not.toContain("Rival research uses");
  });
});

describe("canResearch", () => {
  it("needs Claude, Codex or Antigravity as Bahes, installed", () => {
    expect(canResearch("agy", ["agy"])).toBe(true);
    expect(canResearch("codex", ["claude", "codex"])).toBe(true);
    expect(canResearch("Codex", ["claude", "codex"])).toBe(true);
    expect(canResearch("codex", ["claude"])).toBe(false);
    expect(canResearch("zed", ["zed"])).toBe(false);
  });
});

describe("stoppedText", () => {
  it("tells a stop by the user from a failure", () => {
    expect(stoppedText({ state: "stopped", reason: "", by_user: true })).toBe("Stopped by you");
    expect(stoppedText({ state: "stopped", reason: "Mezkaa was closed", by_user: false })).toBe("Stopped: Mezkaa was closed");
    expect(stoppedText({ state: "running" })).toBeNull();
  });
});

describe("logLines", () => {
  it("lists every row as stage · component · label · engine · state, by stage", () => {
    const g = gen({
      rows: [
        { stage: "understanding", component: "", label: "Understanding", engine: "codex", state: { state: "waiting" } },
        { stage: "study", component: "app", label: "Survey", engine: "codex", state: { state: "done", secs: 240 } },
        { stage: "study", component: "app", label: "Security", engine: "codex", state: { state: "failed", reason: "time limit" } },
      ],
    });
    expect(logLines(g)).toEqual([
      "Study · app · Survey · codex · ✓ 4 min",
      "Study · app · Security · codex · ✗ time limit",
      "Understanding ·  · Understanding · codex · waiting",
    ]);
    expect(logLines(gen())).toEqual([]);
  });
});

describe("withProgress", () => {
  it("replaces the rows and the live lines and keeps the rest", () => {
    const rows: Row[] = [{ stage: "study", component: "app", label: "Survey", engine: "codex", state: { state: "running" } }];
    const before = view({ generation: gen({ status: { state: "running" }, direction: "d" }), lines: [[3, "old"]] });
    const after = withProgress(before, rows, [[0, "reading A.swift"]]);
    expect(after.generation.rows).toEqual(rows);
    expect(after.lines).toEqual([[0, "reading A.swift"]]);
    expect(after.generation.status).toEqual({ state: "running" });
    expect(after.generation.direction).toBe("d");
    expect(before.lines).toEqual([[3, "old"]]);
  });
});

describe("filtersHideAll", () => {
  const fs = [feature({ id: "a", kind: "docs" }), feature({ id: "b", kind: "code", decision: "dropped" })];
  it("only when the kind is set, features are live, and none passes", () => {
    expect(filtersHideAll(fs, "security")).toBe(true);
    expect(filtersHideAll(fs, "docs")).toBe(false);
    expect(filtersHideAll(fs, "all")).toBe(false);
    // Every feature dropped: the filter hides nothing.
    expect(filtersHideAll([feature({ decision: "dropped" })], "security")).toBe(false);
    expect(filtersHideAll([], "security")).toBe(false);
  });
});

describe("nothingNew", () => {
  it("a generation that took nothing fresh, never before the first generation", () => {
    expect(nothingNew(roadmap({ generated_ms: 5, features: [feature({ decision: "kept" })] }))).toBe(true);
    expect(nothingNew(roadmap({ generated_ms: 5 }))).toBe(true);
    expect(nothingNew(roadmap({ generated_ms: 5, features: [feature({ fresh: true })] }))).toBe(false);
    expect(nothingNew(roadmap({ generated_ms: 5, features: [feature({ fresh: true, decision: "dropped" })] }))).toBe(false);
    expect(nothingNew(roadmap({ generated_ms: 0 }))).toBe(false);
  });
});

describe("droppedFeatures, leftOutLine and unusedLine", () => {
  it("droppedFeatures keeps the stored order and only dropped ones", () => {
    const fs = [feature({ id: "a", decision: "dropped" }), feature({ id: "b" }), feature({ id: "c", decision: "dropped" })];
    expect(droppedFeatures(fs).map((f) => f.id)).toEqual(["a", "c"]);
  });
  it("leftOutLine and unusedLine", () => {
    expect(leftOutLine({ title: "PDF export", check: "no evidence resolves" })).toBe("PDF export: no evidence resolves");
    const finding = {
      id: "sec-1", lens: "security" as const, component: "app", title: "Token in logs", what: "", why: "",
      paths: [], effort: "S" as const, weight: "high" as const,
    };
    expect(unusedLine({ finding, reason: "out of scope" })).toBe("Security: Token in logs");
    expect(unusedLine({ finding: { ...finding, lens: "code" }, reason: "" })).toBe("Code improvements: Token in logs");
  });
});

describe("dependsOnTitles", () => {
  it("names the features the ids name, in the ids' order; an unknown id is left out", () => {
    const all = [feature({ id: "f-1", title: "One" }), feature({ id: "f-2", title: "Two" }), feature({ id: "f-3", title: "Three" })];
    expect(dependsOnTitles(feature({ depends_on: ["f-3", "f-9", "f-1"] }), all)).toEqual(["Three", "One"]);
    expect(dependsOnTitles(feature(), all)).toEqual([]);
  });
});

describe("featureEdit", () => {
  const f = feature({ title: "Duplicate finder", what: "Finds twins.", priority: "must", size: "M", horizon: "now" });
  it("nothing changed: no call", () => {
    expect(featureEdit(f, editDraft(f))).toBeNull();
    expect(featureEdit(f, { ...editDraft(f), title: "  Duplicate finder ", what: "Finds twins.\n" })).toBeNull();
  });
  it("sends only the fields that differ, texts trimmed", () => {
    expect(featureEdit(f, { ...editDraft(f), title: " Twin finder " })).toEqual({ title: "Twin finder" });
    expect(featureEdit(f, { ...editDraft(f), what: "New text" })).toEqual({ what: "New text" });
    expect(featureEdit(f, { ...editDraft(f), priority: "could", size: "S", horizon: "later" })).toEqual({
      priority: "could", size: "S", horizon: "later",
    });
  });
  it("an empty title is sent, so the refusal is said", () => {
    expect(featureEdit(f, { ...editDraft(f), title: "  " })).toEqual({ title: "" });
  });
  it("editDraft takes the feature's values", () => {
    expect(editDraft(f)).toEqual({ title: "Duplicate finder", what: "Finds twins.", priority: "must", size: "M", horizon: "now" });
  });
});

describe("addReady", () => {
  it("needs a title that is not blank", () => {
    expect(addReady("")).toBe(false);
    expect(addReady("   ")).toBe(false);
    expect(addReady("Export")).toBe(true);
  });
});

describe("option lists", () => {
  it("kinds, priorities, sizes and horizons with the screen's labels", () => {
    expect(KINDS.map((k) => [k.kind, k.label])).toEqual([
      ["feature", "Feature"], ["code", "Code improvement"], ["ui_ux", "UI/UX"], ["docs", "Docs"],
      ["security", "Security"], ["performance", "Performance"], ["quality", "Code quality"],
    ]);
    expect(PRIORITIES).toEqual([{ value: "must", label: "Must" }, { value: "should", label: "Should" }, { value: "could", label: "Could" }]);
    expect(SIZES).toEqual([{ value: "S", label: "S" }, { value: "M", label: "M" }, { value: "L", label: "L" }]);
    expect(HORIZONS).toEqual([{ horizon: "now", label: "Now" }, { horizon: "next", label: "Next" }, { horizon: "later", label: "Later" }]);
    expect(lensLabel("ui_ux")).toBe("UI/UX");
  });
});

describe("fallbacks for a newer store file", () => {
  it("rowText: an unknown state is …", () => {
    expect(rowText(row("study", { state: "paused" } as unknown as Row["state"]))).toBe("…");
  });
  it("noteText: an unknown kind is empty, and noteLines leaves it out", () => {
    const odd = { kind: "brand_new" } as unknown as Parameters<typeof noteText>[0];
    expect(noteText(odd)).toBe("");
    expect(noteLines([odd, { kind: "findings_left_out", count: 2 }])).toEqual(["2 findings left out: their files do not exist"]);
  });
});

describe("Task 10 review gaps", () => {
  it("rowText at 119 s and an hour", () => {
    expect(rowText(row("study", { state: "done", secs: 119 }))).toBe("✓ 1 min");
    expect(rowText(row("study", { state: "done", secs: 3600 }))).toBe("✓ 60 min");
  });
  it("stageBlocks: all failed and all reused", () => {
    const g = gen({
      rows: [
        row("study", { state: "failed", reason: "a" }),
        row("study", { state: "failed", reason: "b" }),
        row("features", { state: "reused" }),
        row("features", { state: "reused" }),
      ],
    });
    expect(stageBlocks(g, []).map((b) => b.summary)).toEqual(["0 of 2 done", "waiting", "done"]);
  });
  it("the docs lens is Documentation", () => {
    expect(noteText({ kind: "lens_failed", lens: "docs", component: "app" })).toBe("The documentation lens did not finish for app");
    expect(evidenceWords({ type: "finding", id: "d-1", lens: "docs", title: "No README" })).toBe("Documentation finding: No README");
  });
  it("tagLine for a should feature", () => {
    expect(tagLine(feature({ priority: "should", size: "S", impact: "medium" }))).toBe("Should · S · medium impact");
  });
});

describe("final review fixes", () => {
  const stopped = (by_user: boolean, reason = "r") => gen({ status: { state: "stopped", reason, by_user } });
  const waits = gen({ status: { state: "waits_understanding" } });
  const kept = roadmap({ features: [feature()] });

  it("canShowList: the stopped view and the understanding page, with at least one feature", () => {
    expect(canShowList(view({ generation: stopped(true), roadmap: kept }))).toBe(true);
    expect(canShowList(view({ generation: waits, roadmap: kept }))).toBe(true);
    // A dropped feature is still a feature of the roadmap.
    expect(canShowList(view({ generation: waits, roadmap: roadmap({ features: [feature({ decision: "dropped" })] }) }))).toBe(true);
    // No feature: nothing to show.
    expect(canShowList(view({ generation: stopped(false), roadmap: roadmap({ understanding }) }))).toBe(false);
    expect(canShowList(view({ generation: waits, roadmap: null }))).toBe(false);
    // Other screens have no such button.
    expect(canShowList(view({ generation: gen({ status: { state: "running" } }), roadmap: kept }))).toBe(false);
    expect(canShowList(view({ generation: gen({ status: { state: "done" } }), roadmap: kept }))).toBe(false);
    expect(canShowList(view({ roadmap: kept }))).toBe(false);
    expect(canShowList(view({ generation: stopped(true), roadmap: kept, store_error: "cut off" }))).toBe(false);
  });

  it("listBanner: the way back's words", () => {
    expect(listBanner({ state: "stopped", reason: "Stopped by you", by_user: true })).toBe("The new generation was stopped by you.");
    expect(listBanner({ state: "stopped", reason: "Mezkaa was closed", by_user: false })).toBe("The new generation stopped: Mezkaa was closed.");
    // A reason that already ends a sentence gets no second full stop.
    expect(listBanner({ state: "stopped", reason: "It broke. Continue runs what is missing.", by_user: false }))
      .toBe("The new generation stopped: It broke. Continue runs what is missing.");
    expect(listBanner({ state: "waits_understanding" })).toBe("A new generation waits for you on the understanding.");
    expect(listBanner({ state: "running" })).toBeNull();
    expect(listBanner({ state: "done" })).toBeNull();
  });

  it("warnLine: found in the code instead of, not beside, the plain line", () => {
    const o = { kind: "exists_at" as const, munazir: "m", paths: ["app/Sources/A.swift"], other: "", answer: "a" };
    expect(warnLine(feature({ objections: [o], exists_warning: true }))).toBe("⚠ Naqed found it in the code");
    expect(warnLine(feature({ objections: [{ ...o, kind: "drop", paths: [] }] }))).toBe("⚠ Naqed disagrees");
    expect(warnLine(feature())).toBeNull();
  });

  it("objectionPaths: the exists_at paths only", () => {
    const o = { kind: "exists_at" as const, munazir: "m", paths: ["Sources/A.swift", "main.rs"], other: "", answer: "a" };
    expect(objectionPaths(o)).toEqual(["Sources/A.swift", "main.rs"]);
    expect(objectionPaths({ ...o, kind: "duplicates", paths: [] })).toEqual([]);
    expect(objectionPaths({ ...o, kind: "drop", paths: ["x"] })).toEqual([]);
  });

  it("rowText: a reused row outside the study is kept from before", () => {
    expect(rowText(row("study", { state: "reused" }))).toBe("✓ unchanged since the last study");
    expect(rowText(row("understanding", { state: "reused" }))).toBe("✓ kept from before");
    expect(rowText(row("features", { state: "reused" }))).toBe("✓ kept from before");
  });

  it("lastDirection: the generation's, the last one typed, before the roadmap's", () => {
    expect(lastDirection(gen({ direction: "newer" }), roadmap({ direction: "older" }))).toBe("newer");
    expect(lastDirection(gen(), roadmap({ direction: "older" }))).toBe("older");
    expect(lastDirection(gen(), null)).toBe("");
    expect(lastDirection(gen({ direction: "only" }), null)).toBe("only");
  });
});

describe("writableCount and approvableCount", () => {
  it("count kept features with no drafts and not on the Board", () => {
    const r = roadmap({
      features: [
        kept({ id: "a" }),
        kept({ id: "b", tickets: [draft("x")] }),
        kept({ id: "c", placed: [placedOf("x", "S-1")] }),
        feature({ id: "d" }),
        kept({ id: "e", tickets_failed: "no" }),
      ],
    });
    expect(writableCount(r)).toBe(2);
  });
  it("approvable: kept, drafts, not every draft placed", () => {
    const r = roadmap({
      features: [
        kept({ id: "a", tickets: [draft("x"), draft("y")] }),
        kept({ id: "b", tickets: [draft("x"), draft("y")], placed: [placedOf("x", "S-1")] }),
        kept({ id: "c", tickets: [draft("x")], placed: [placedOf("x", "S-2")] }),
        feature({ id: "d", tickets: [draft("x")] }),
      ],
    });
    expect(approvableCount(r)).toBe(2);
  });
});

describe("boardView", () => {
  const f = (placed: ReturnType<typeof placedOf>[]) => kept({ id: "f-1", placed });
  it("is null when nothing is placed", () => {
    expect(boardView(kept(), [bt("S-1", "ready")])).toBeNull();
  });
  it("planned when none is started", () => {
    const v = boardView(f([placedOf("a", "S-1"), placedOf("b", "S-2")]), [bt("S-1", "ready"), bt("S-2", "backlog")]);
    expect(v?.state).toBe("planned");
    expect(v?.label).toBe("Planned");
    expect(v?.tickets.map((t) => t.stateLabel)).toEqual(["Ready", "Backlog"]);
  });
  it("done when every found ticket is done", () => {
    const v = boardView(f([placedOf("a", "S-1"), placedOf("b", "S-2")]), [bt("S-1", "done"), bt("S-2", "done")]);
    expect(v).toMatchObject({ state: "done", label: "Done" });
  });
  it("a mixed done and ready set is in progress", () => {
    const v = boardView(f([placedOf("a", "S-1"), placedOf("b", "S-2")]), [bt("S-1", "done"), bt("S-2", "ready")]);
    expect(v).toMatchObject({ state: "in_progress", label: "In progress" });
  });
  it("each started state counts as started", () => {
    for (const s of ["in_progress", "in_review", "testing", "needs_human"]) {
      expect(boardView(f([placedOf("a", "S-1")]), [bt("S-1", s)])?.state).toBe("in_progress");
    }
  });
  it("state labels are the Board's", () => {
    const states = ["backlog", "ready", "in_progress", "in_review", "testing", "done", "needs_human"];
    const labels = ["Backlog", "Ready", "In progress", "In review", "Testing", "Done", "Needs you"];
    const placed = states.map((_, i) => placedOf(`k${i}`, `S-${i}`));
    const board = states.map((s, i) => bt(`S-${i}`, s));
    expect(boardView(f(placed), board)?.tickets.map((t) => t.stateLabel)).toEqual(labels);
  });
  it("removed when every ticket is gone from the Board", () => {
    const v = boardView(f([placedOf("a", "S-1"), placedOf("b", "S-2")]), []);
    expect(v).toMatchObject({ state: "removed", label: "Removed from the Board" });
    expect(v?.tickets).toEqual([
      { id: "S-1", title: "Title a", stateLabel: "removed", removed: true },
      { id: "S-2", title: "Title b", stateLabel: "removed", removed: true },
    ]);
  });
  it("a removed ticket does not block done or planned", () => {
    expect(boardView(f([placedOf("a", "S-1"), placedOf("b", "S-2")]), [bt("S-1", "done")])?.state).toBe("done");
    expect(boardView(f([placedOf("a", "S-1"), placedOf("b", "S-2")]), [bt("S-1", "ready")])?.state).toBe("planned");
  });
  it("finds a ticket by roadmap_feature and title after its id changed", () => {
    const board = [bt("S-9", "done", { title: "Title a", roadmap_feature: "f-1" })];
    const v = boardView(f([placedOf("a", "S-1")]), board);
    expect(v?.state).toBe("done");
    expect(v?.tickets[0]).toEqual({ id: "S-9", title: "Title a", stateLabel: "Done", removed: false });
  });
  it("does not take a ticket of another feature with the same title", () => {
    const board = [bt("S-9", "done", { title: "Title a", roadmap_feature: "f-2" })];
    expect(boardView(f([placedOf("a", "S-1")]), board)?.state).toBe("removed");
  });
});

describe("canWrite, canWriteAgain, canApprove, anyEdited", () => {
  const none = wr();
  it("canWrite: kept, no drafts, not on the Board, no writing", () => {
    expect(canWrite(kept(), none)).toBe(true);
    expect(canWrite(feature(), none)).toBe(false);
    expect(canWrite(kept({ tickets: [draft("x")] }), none)).toBe(false);
    expect(canWrite(kept({ placed: [placedOf("x", "S-1")] }), none)).toBe(false);
    expect(canWrite(kept(), running())).toBe(false);
  });
  it("canWrite is false for a failed feature, which shows Write again", () => {
    const f = kept({ tickets_failed: "Munazir failed" });
    expect(canWrite(f, none)).toBe(false);
    expect(canWriteAgain(f, none)).toBe(true);
  });
  it("canWriteAgain: kept, drafts or failed, not on the Board, no writing", () => {
    expect(canWriteAgain(kept({ tickets: [draft("x")] }), none)).toBe(true);
    expect(canWriteAgain(kept(), none)).toBe(false);
    expect(canWriteAgain(kept({ tickets: [draft("x")], placed: [placedOf("x", "S-1")] }), none)).toBe(false);
    expect(canWriteAgain(kept({ tickets: [draft("x")] }), running())).toBe(false);
    expect(canWriteAgain(feature({ tickets: [draft("x")] }), none)).toBe(false);
  });
  it("canApprove: kept, drafts, not every draft placed, no writing", () => {
    expect(canApprove(kept({ tickets: [draft("x")] }), none)).toBe(true);
    expect(canApprove(kept({ tickets: [draft("x"), draft("y")], placed: [placedOf("x", "S-1")] }), none)).toBe(true);
    expect(canApprove(kept({ tickets: [draft("x")], placed: [placedOf("x", "S-1")] }), none)).toBe(false);
    expect(canApprove(kept(), none)).toBe(false);
    expect(canApprove(feature({ tickets: [draft("x")] }), none)).toBe(false);
    expect(canApprove(kept({ tickets: [draft("x")] }), running())).toBe(false);
  });
  it("anyEdited: some draft was edited", () => {
    expect(anyEdited(kept({ tickets: [draft("x"), draft("y", { edited: true })] }))).toBe(true);
    expect(anyEdited(kept({ tickets: [draft("x")] }))).toBe(false);
    expect(anyEdited(kept())).toBe(false);
  });
});

describe("writingBanner and featureWriting", () => {
  it("running: K of N features done", () => {
    expect(writingBanner(running({ features: ["a", "b", "c"], written: ["a"] }))).toBe("Writing tickets · 1 of 3 features done");
  });
  it("a failed Draft ends its feature although the challenge row still waits", () => {
    const rows: Row[] = [
      trow("a", "Draft", { state: "failed", reason: "x" }),
      trow("a", "Munazir's challenge", { state: "waiting" }),
      trow("b", "Draft", { state: "running" }),
      trow("b", "Munazir's challenge", { state: "waiting" }),
    ];
    expect(writingBanner(running({ features: ["a", "b"], rows }))).toBe("Writing tickets · 1 of 2 features done");
  });
  it("a failed Ruling ends its feature", () => {
    const rows: Row[] = [
      trow("a", "Draft", { state: "done", secs: 5 }),
      trow("a", "Munazir's challenge", { state: "done", secs: 5 }),
      trow("a", "Ruling", { state: "failed", reason: "x" }),
    ];
    expect(writingBanner(running({ features: ["a"], rows }))).toBe("Writing tickets · 1 of 1 features done");
  });
  it("a feature whose rows are all finished is done", () => {
    const rows: Row[] = [trow("a", "Draft", { state: "done", secs: 5 }), trow("a", "Munazir's challenge", { state: "failed", reason: "x" })];
    expect(writingBanner(running({ features: ["a"], rows }))).toBe("Writing tickets · 1 of 1 features done");
  });
  it("a failed challenge alone does not end it: the ruling may still run", () => {
    const rows: Row[] = [
      trow("a", "Draft", { state: "done", secs: 5 }),
      trow("a", "Munazir's challenge", { state: "failed", reason: "x" }),
      trow("a", "Ruling", { state: "running" }),
    ];
    expect(writingBanner(running({ features: ["a"], rows }))).toBe("Writing tickets · 0 of 1 features done");
    expect(featureWriting(kept({ id: "a" }), running({ features: ["a"], rows }))).toBe("Writing tickets…");
  });
  it("stopped shows the reason", () => {
    expect(writingBanner(wr({ status: { state: "stopped", reason: "Mezkaa was closed", by_user: false } }))).toBe(
      "Ticket writing stopped: Mezkaa was closed",
    );
  });
  it("otherwise null", () => {
    expect(writingBanner(wr())).toBeNull();
    expect(writingBanner(wr({ status: { state: "done" } }))).toBeNull();
  });
  it("featureWriting: a feature of a running job that has not finished", () => {
    const w = running({ features: ["a", "b"], written: ["a"] });
    expect(featureWriting(kept({ id: "a" }), w)).toBeNull();
    expect(featureWriting(kept({ id: "b" }), w)).toBe("Writing tickets…");
    expect(featureWriting(kept({ id: "z" }), w)).toBeNull();
    expect(featureWriting(kept({ id: "b" }), wr({ features: ["b"] }))).toBeNull();
  });
  it("featureWriting: a feature with a failed Draft is not writing, the other still is", () => {
    const rows: Row[] = [
      trow("b", "Draft", { state: "failed", reason: "x" }),
      trow("b", "Munazir's challenge", { state: "waiting" }),
      trow("c", "Draft", { state: "running" }),
    ];
    const w = running({ features: ["b", "c"], rows });
    expect(featureWriting(kept({ id: "b" }), w)).toBeNull();
    expect(featureWriting(kept({ id: "c" }), w)).toBe("Writing tickets…");
  });
});

describe("approvalError", () => {
  it("a set failed is an error, null is not", () => {
    expect(approvalError({ failed: "The folder is gone" })).toBe("The folder is gone");
    expect(approvalError({ failed: null })).toBeNull();
    expect(approvalError({ failed: "  " })).toBeNull();
  });
});

describe("ticketTag", () => {
  it("type and estimate", () => {
    expect(ticketTag(draft("a", { type: "ui", estimate: "S" }))).toBe("UI · S");
    expect(ticketTag(draft("a", { type: "api", estimate: "M" }))).toBe("API · M");
    expect(ticketTag(draft("a", { type: "feature" }))).toBe("Feature · M");
    expect(ticketTag(draft("a", { type: "bug" }))).toBe("Bug · M");
    expect(ticketTag(draft("a", { type: "refactor" }))).toBe("Refactor · M");
    expect(ticketTag(draft("a", { type: "chore" }))).toBe("Chore · M");
  });
  it("adds Large for a large one", () => {
    expect(ticketTag(draft("a", { type: "refactor", estimate: "L", large: true }))).toBe("Refactor · L · Large");
  });
});

describe("linesOf", () => {
  it("one entry per non-empty trimmed line", () => {
    expect(linesOf(" a \n\n  b\r\n   \nc")).toEqual(["a", "b", "c"]);
    expect(linesOf("")).toEqual([]);
  });
});

describe("ticketEdit", () => {
  const t = draft("a", { requirements: ["r1", "r2"], acceptance: ["x"] });
  const same = {
    title: t.title,
    user_story: t.user_story,
    context: t.context,
    requirements: [...t.requirements],
    acceptance: [...t.acceptance],
    ui_notes: t.ui_notes,
    data_contract: t.data_contract,
  };
  it("null when nothing changed", () => {
    expect(ticketEdit(t, same)).toBeNull();
  });
  it("only the changed fields, texts trimmed", () => {
    expect(ticketEdit(t, { ...same, title: "  New  ", requirements: ["r1", "r3"] })).toEqual({
      title: "New",
      requirements: ["r1", "r3"],
    });
    expect(ticketEdit(t, { ...same, ui_notes: "n", data_contract: "d", context: "c2", user_story: "u2", acceptance: [] })).toEqual({
      ui_notes: "n",
      data_contract: "d",
      context: "c2",
      user_story: "u2",
      acceptance: [],
    });
  });
  it("a whitespace-only change is no change", () => {
    expect(ticketEdit(t, { ...same, title: ` ${t.title} `, requirements: ["r1 ", "", "r2"] })).toBeNull();
  });
});

describe("dependsOnWords", () => {
  const a = draft("a");
  const b = draft("b", { depends_on: ["a", "S-4", "S-9"] });
  const f = kept({ tickets: [a, b] });
  it("a key as its draft's title, a Board id as id and title, a gone one as not on the Board", () => {
    expect(dependsOnWords(b, f, [bt("S-4", "ready")])).toEqual(["Title a", "S-4 Title S-4", "S-9 (not on the Board)"]);
  });
  it("a key naming no draft is shown as it is", () => {
    expect(dependsOnWords(draft("c", { depends_on: ["zz"] }), f, [])).toEqual(["zz (not on the Board)"]);
  });
  it("none", () => {
    expect(dependsOnWords(a, f, [])).toEqual([]);
  });
});

describe("withProgress for a writing", () => {
  const rows: Row[] = [{ stage: "tickets", component: "f-1", label: "Draft", engine: "claude", state: { state: "running" } }];
  it("job tickets goes to writing.rows and leaves generation.rows", () => {
    const before = view({ generation: gen({ rows: [row("study", { state: "waiting" })] }) });
    const after = withProgress(before, rows, [[0, "x"]], "tickets");
    expect(after.writing.rows).toEqual(rows);
    expect(after.generation.rows).toEqual(before.generation.rows);
    expect(after.lines).toEqual([[0, "x"]]);
  });
  it("no job goes to generation.rows and leaves writing.rows", () => {
    const before = view({ writing: wr({ rows }) });
    const after = withProgress(before, [], []);
    expect(after.writing.rows).toEqual(rows);
    expect(after.generation.rows).toEqual([]);
  });
});

describe("canDecide and canEditFeature", () => {
  const placed = { key: "a", id: "T-1", component: "app", title: "A" };
  it("allow a feature that is not on the Board", () => {
    expect(canDecide(feature())).toBe(true);
    expect(canEditFeature(feature())).toBe(true);
  });
  it("refuse a feature with a placed ticket, even when other drafts are unplaced", () => {
    const f = feature({ placed: [placed] });
    expect(canDecide(f)).toBe(false);
    expect(canEditFeature(f)).toBe(false);
  });
});

describe("unplacedDrafts", () => {
  const drafts = [draft("a"), draft("b"), draft("c")];
  const pl = (key: string) => ({ key, id: `T-${key}`, component: "app", title: key });
  it("gives every draft in order when nothing is placed", () => {
    expect(unplacedDrafts(feature({ tickets: drafts })).map((t) => t.key)).toEqual(["a", "b", "c"]);
  });
  it("gives the third when two of three are placed", () => {
    expect(unplacedDrafts(feature({ tickets: drafts, placed: [pl("a"), pl("b")] })).map((t) => t.key)).toEqual(["c"]);
  });
  it("gives nothing when all are placed", () => {
    expect(unplacedDrafts(feature({ tickets: drafts, placed: [pl("a"), pl("b"), pl("c")] }))).toEqual([]);
  });
  it("ignores a placed entry whose key is not among the drafts", () => {
    expect(unplacedDrafts(feature({ tickets: drafts, placed: [pl("zzz")] })).map((t) => t.key)).toEqual(["a", "b", "c"]);
  });
});

describe("loadedRoadmapOf (the roadmap that follows the Board)", () => {
  it("the active project's roadmap, once loaded", () => {
    expect(loadedRoadmapOf(3, { 3: view() })).toBe(3);
  });
  it("nothing for no project or a roadmap never loaded", () => {
    expect(loadedRoadmapOf(null, { 3: view() })).toBeNull();
    expect(loadedRoadmapOf(4, { 3: view() })).toBeNull();
  });
  it("waits half a second for the Board to settle", () => {
    expect(BOARD_RELOAD_MS).toBe(500);
  });
});

describe("withoutEditsBeingWritten", () => {
  const forms = { "f-1:a": 1, "f-1:b": 2, "f-2:a": 3 };
  it("drops the forms of a feature whose writing is under way", () => {
    expect(withoutEditsBeingWritten(forms, running({ features: ["f-1"] }))).toEqual({ "f-2:a": 3 });
    expect(withoutEditsBeingWritten(forms, running({ features: ["f-1", "f-2"] }))).toEqual({});
  });
  it("keeps them once that feature is written, or when nothing runs", () => {
    expect(withoutEditsBeingWritten(forms, running({ features: ["f-1"], written: ["f-1"] }))).toBe(forms);
    expect(withoutEditsBeingWritten(forms, wr({ status: { state: "done" }, features: ["f-1"] }))).toBe(forms);
    expect(withoutEditsBeingWritten(forms, running({ features: ["f-3"] }))).toBe(forms);
  });
  it("a feature id that only starts like another is not dropped", () => {
    expect(withoutEditsBeingWritten({ "f-10:a": 1 }, running({ features: ["f-1"] }))).toEqual({ "f-10:a": 1 });
  });
});

describe("editingDrafts", () => {
  it("true while one of the feature's drafts has its edit form open", () => {
    expect(editingDrafts("f-1", { "f-1:a": {} })).toBe(true);
    expect(editingDrafts("f-1", { "f-2:a": {}, "f-10:a": {} })).toBe(false);
    expect(editingDrafts("f-1", {})).toBe(false);
  });
});

describe("featureStep", () => {
  const rows: Row[] = [
    trow("a", "Draft", { state: "done", secs: 1 }),
    trow("a", "Munazir's challenge", { state: "running" }),
  ];
  it("names the running row", () => {
    expect(featureStep(kept({ id: "a" }), running({ features: ["a"], rows }))).toBe("Writing tickets · Munazir's challenge…");
  });
  it("is plain when nothing runs yet", () => {
    const w = running({ features: ["a"], rows: [trow("a", "Draft", { state: "waiting" })] });
    expect(featureStep(kept({ id: "a" }), w)).toBe("Writing tickets…");
  });
  it("is null for a feature not being written", () => {
    expect(featureStep(kept({ id: "b" }), running({ features: ["a"], rows }))).toBeNull();
    expect(featureStep(kept({ id: "a" }), wr())).toBeNull();
  });
});

describe("canEditDraft", () => {
  it("is false during the feature's writing, true after", () => {
    const f = kept({ id: "a", tickets: [draft("t")] });
    expect(canEditDraft(f, running({ features: ["a"] }))).toBe(false);
    expect(canEditDraft(f, wr())).toBe(true);
    expect(canEditDraft(f, running({ features: ["b"] }))).toBe(true);
  });
  it("is false on the Board", () => {
    expect(canEditDraft(kept({ id: "a", placed: [placedOf("t", "S-1")] }), wr())).toBe(false);
  });
});

describe("normTitle (mirrors Rust norm)", () => {
  it("lower-cases, drops punctuation, collapses spaces", () => {
    expect(normTitle("  Été—ok\n 2x ")).toBe("été ok 2x");
    expect(normTitle("No Dupes, here!")).toBe("no dupes here");
    expect(normTitle("!!!")).toBe("");
  });
  it("boardView finds a placed ticket whose title differs only as norm allows", () => {
    const f = kept({ id: "f-1", placed: [placedOf("k", "S-9", "Add login")] });
    const b = { ...bt("S-1", "ready"), roadmap_feature: "f-1", title: "Add Login!" };
    expect(boardView(f, [b])?.tickets[0].removed).toBe(false);
  });
});

describe("withoutFeatureForms", () => {
  it("drops one feature's forms", () => {
    expect(withoutFeatureForms({ "a:1": 1, "b:1": 2 }, "a")).toEqual({ "b:1": 2 });
  });
});

describe("boardColumns", () => {
  const fid = (id: string, over: Partial<Feature> = {}) => feature({ id, ...over });
  it("places by decision", () => {
    const u = fid("u");
    const k = fid("k", { decision: "kept" });
    const d = fid("d", { decision: "dropped" });
    const w = fid("w", { decision: "kept", tickets: [draft("a"), draft("b")] });
    const b = fid("b", { decision: "kept", tickets: [draft("a")], placed: [placedOf("a", "S-1")] });
    const c = boardColumns(roadmap({ features: [u, k, d, w, b] }), [bt("S-1", "ready")], "all");
    expect(c.proposed.map((f) => f.id)).toEqual(["u"]);
    expect(c.kept.map((f) => f.id)).toEqual(["k"]);
    expect(c.dropped.map((f) => f.id)).toEqual(["d"]);
    expect(c.written.map((g) => g.feature.id)).toEqual(["w"]);
    expect(c.written[0].drafts).toEqual(w.tickets);
    expect(c.board.map((g) => g.feature.id)).toEqual(["b"]);
    expect(c.board[0].tickets).toEqual(boardView(b, [bt("S-1", "ready")])!.tickets);
  });
  it("partly placed", () => {
    const f = fid("p", { decision: "kept", tickets: [draft("a"), draft("b")], placed: [placedOf("a", "S-1")] });
    const c = boardColumns(roadmap({ features: [f] }), [bt("S-1", "ready")], "all");
    expect(c.written[0].drafts.map((t) => t.key)).toEqual(["b"]);
    expect(c.board[0].tickets).toHaveLength(1);
    expect(c.board[0].tickets[0].id).toBe("S-1");
  });
  it("drafts kept back", () => {
    const u = fid("u", { tickets: [draft("a"), draft("b")] });
    const d = fid("d", { decision: "dropped", tickets: [draft("a")] });
    const c = boardColumns(roadmap({ features: [u, d] }), [], "all");
    expect(c.written).toEqual([]);
    expect(c.proposed).toHaveLength(1);
    expect(c.dropped).toHaveLength(1);
    expect(draftsKeptLine(u)).toBe("2 draft tickets kept");
    expect(draftsKeptLine(d)).toBe("1 draft ticket kept");
    expect(draftsKeptLine(fid("x"))).toBeNull();
    expect(draftsKeptLine(kept({ tickets: [draft("a")] }))).toBeNull();
  });
  it("unknown decision", () => {
    const c = boardColumns(roadmap({ features: [fid("x", { decision: "later" as Decision })] }), [], "all");
    expect(c.proposed).toHaveLength(1);
  });
  it("order", () => {
    const fs = [
      fid("later", { horizon: "later" }),
      fid("now-could", { horizon: "now", priority: "could" }),
      fid("next", { horizon: "next" }),
      fid("now-must", { horizon: "now", priority: "must" }),
    ];
    const c = boardColumns(roadmap({ features: fs }), [], "all");
    expect(c.proposed.map((f) => f.id)).toEqual(["now-must", "now-could", "next", "later"]);
  });
  it("placed tickets always go to the Board", () => {
    const u = fid("u", { placed: [placedOf("a", "S-1")] });
    const c = boardColumns(roadmap({ features: [u] }), [bt("S-1", "ready")], "all");
    expect(c.board.map((g) => g.feature.id)).toEqual(["u"]);
    expect(c.board[0].tickets).toHaveLength(1);
    expect(c.proposed.map((f) => f.id)).toEqual(["u"]);
  });
  it("unknown horizon comes last", () => {
    const fs = [fid("odd", { horizon: "someday" as Horizon }), fid("later", { horizon: "later" }), fid("now")];
    const c = boardColumns(roadmap({ features: fs }), [], "all");
    expect(c.proposed.map((f) => f.id)).toEqual(["now", "later", "odd"]);
  });
  it("kind filter", () => {
    const fs = [
      fid("s1", { kind: "security" }),
      fid("f1"),
      fid("s2", { kind: "security", decision: "kept", tickets: [draft("a")] }),
      fid("s3", { kind: "security", decision: "dropped" }),
    ];
    const c = boardColumns(roadmap({ features: fs }), [], "security");
    expect(c.proposed.map((f) => f.id)).toEqual(["s1"]);
    expect(c.written.map((g) => g.feature.id)).toEqual(["s2"]);
    expect(columnCount(c, "proposed")).toBe(1);
    expect(columnCount(c, "dropped")).toBe(1);
  });
});

describe("columnCount", () => {
  it("counts features, drafts and tickets", () => {
    const fs = [
      feature({ id: "u1" }),
      feature({ id: "u2" }),
      kept({ id: "k" }),
      feature({ id: "d", decision: "dropped" }),
      kept({ id: "w1", tickets: [draft("a"), draft("b")] }),
      kept({ id: "w2", tickets: [draft("a")] }),
      kept({ id: "b", tickets: [draft("a"), draft("b")], placed: [placedOf("a", "S-1"), placedOf("b", "S-2")] }),
    ];
    const c = boardColumns(roadmap({ features: fs }), [], "all");
    expect(columnCount(c, "proposed")).toBe(2);
    expect(columnCount(c, "kept")).toBe(1);
    expect(columnCount(c, "dropped")).toBe(1);
    expect(columnCount(c, "written")).toBe(3);
    expect(columnCount(c, "board")).toBe(2);
  });
});

describe("dropDecision", () => {
  it("maps drops to decisions", () => {
    expect(dropDecision(feature(), "kept")).toBe("kept");
    expect(dropDecision(kept(), "proposed")).toBe("undecided");
    expect(dropDecision(feature(), "dropped")).toBe("dropped");
    expect(dropDecision(feature(), "written")).toBeNull();
    expect(dropDecision(feature(), "board")).toBeNull();
    expect(dropDecision(feature(), "proposed")).toBeNull();
    expect(dropDecision(kept(), "kept")).toBeNull();
    expect(dropDecision(feature({ decision: "dropped" }), "dropped")).toBeNull();
    expect(dropDecision(kept({ placed: [placedOf("a", "S-1")] }), "dropped")).toBeNull();
  });
});

describe("board small rules", () => {
  it("notUsedCount", () => {
    expect(notUsedCount(roadmap({ left_out: [{} as never], unused: [{} as never, {} as never] }))).toBe(3);
  });
  it("notUsedCount counts unused points", () => {
    const pt = { id: "P4", rival: "DaisyDisk", type: "has", text: "Shows a map", source: "https://x.test", reason: "" } as const;
    expect(notUsedCount(roadmap({ left_out: [{} as never], unused: [{} as never, {} as never], unused_points: [pt, pt] }))).toBe(5);
  });
  it("unusedPointLine", () => {
    expect(unusedPointLine({ id: "P4", rival: "DaisyDisk", type: "has", text: "Shows a map", source: "https://x.test", reason: "" })).toBe("DaisyDisk: Shows a map");
  });
  it("notWrittenLine", () => {
    expect(notWrittenLine(kept({ tickets_failed: "engine stopped" }))).toBe("Not written: engine stopped");
    expect(notWrittenLine(kept({ tickets_failed: "x", tickets: [draft("a")] }))).toBeNull();
    expect(notWrittenLine(feature({ tickets_failed: "x" }))).toBeNull();
  });
  it("showWriteAll", () => {
    const r = roadmap({ features: [kept({ id: "k" })] });
    expect(showWriteAll(r, wr())).toBe(true);
    expect(showWriteAll(r, running())).toBe(false);
    expect(showWriteAll(roadmap({ features: [feature()] }), wr())).toBe(false);
  });
  it("approveAllState", () => {
    const none = roadmap({ features: [kept({ id: "k" })] });
    const one = roadmap({ features: [kept({ id: "a1", tickets: [draft("k1")] })] });
    expect(approveAllState(none, wr(), {})).toBeNull();
    expect(approveAllState(one, wr(), {})).toEqual({ held: false });
    expect(approveAllState(one, wr(), { "a1:k1": {} })).toEqual({ held: true });
    expect(approveAllState(one, running(), {})).toBeNull();
    expect(APPROVE_HELD).toBe("Save or cancel the open ticket edits first.");
  });
  it("COLUMN_HEADS", () => {
    expect(COLUMN_HEADS.map((h) => h.label)).toEqual(["Proposed", "Kept", "Tickets written", "On the Board", "Dropped"]);
    expect(COLUMN_HEADS.map((h) => h.col)).toEqual(["proposed", "kept", "written", "board", "dropped"]);
    expect(COLUMN_HEADS.map((h) => h.hint)).toEqual([
      "Keep or drop each feature.",
      "Mezkaa drafts tickets for these.",
      "Drafts, not on the Board yet. Read, then approve.",
      "Real tickets. Click one to open it on the Board.",
      null,
    ]);
    expect(COLUMN_HEADS.every((h) => h.empty !== "")).toBe(true);
  });
});

describe("resolveSelection", () => {
  const f = feature({ id: "f", tickets: [draft("a"), draft("b")], placed: [placedOf("b", "S-1")] });
  const r = roadmap({ features: [f] });
  it("keeps what exists and drops what is gone", () => {
    expect(resolveSelection(r, { kind: "feature", id: "f" })).toEqual({ kind: "feature", id: "f" });
    expect(resolveSelection(r, { kind: "feature", id: "z" })).toBeNull();
    expect(resolveSelection(r, { kind: "draft", feature: "f", key: "a" })).toEqual({ kind: "draft", feature: "f", key: "a" });
    expect(resolveSelection(r, { kind: "draft", feature: "f", key: "gone" })).toEqual({ kind: "feature", id: "f" });
    expect(resolveSelection(r, { kind: "draft", feature: "f", key: "b" })).toEqual({ kind: "feature", id: "f" });
    expect(resolveSelection(r, { kind: "draft", feature: "z", key: "a" })).toBeNull();
    expect(resolveSelection(r, null)).toBeNull();
  });
  it("closes Not used when nothing is left in it, keeps it while something is", () => {
    const finding = {
      id: "sec-1", lens: "security" as const, component: "app", title: "Token in logs", what: "", why: "",
      paths: [], effort: "S" as const, weight: "high" as const,
    };
    expect(resolveSelection(r, { kind: "notUsed" })).toBeNull();
    expect(resolveSelection(roadmap({ left_out: [{ title: "x", check: "y" }] }), { kind: "notUsed" })).toEqual({ kind: "notUsed" });
    expect(resolveSelection(roadmap({ unused: [{ finding, reason: "" }] }), { kind: "notUsed" })).toEqual({ kind: "notUsed" });
  });
});

describe("draftPosition", () => {
  it("gives the place among the drafts", () => {
    const f = feature({ tickets: [draft("a"), draft("b"), draft("c")] });
    expect(draftPosition(f, "b")).toEqual({ n: 2, m: 3 });
    expect(draftPosition(f, "zz")).toBeNull();
  });
});

describe("boardLine", () => {
  it("explains an empty or quiet board", () => {
    expect(boardLine(roadmap({ features: [] }), "all")).toBe(NO_FEATURES_YET);
    expect(boardLine(roadmap({ features: [], generated_ms: 5 }), "all")).toBe(NOTHING_NEW);
    expect(boardLine(roadmap({ features: [feature({ decision: "dropped" })], generated_ms: 5 }), "all")).toBe(
      "Every feature is dropped. Restore one from Dropped, or generate again.",
    );
    expect(boardLine(roadmap({ features: [feature({ fresh: true })], generated_ms: 5 }), "all")).toBeNull();
    expect(boardLine(roadmap({ features: [feature({ fresh: false })], generated_ms: 5 }), "all")).toBe(NOTHING_NEW);
  });
  it("says no match when the kind hides every feature", () => {
    expect(boardLine(roadmap({ features: [feature({ kind: "feature", fresh: true })], generated_ms: 5 }), "security")).toBe(NO_MATCH);
  });
});

describe("rival research", () => {
  const rival = (name: string): Feature["evidence"][number] => ({
    type: "rival", id: "P1", rival: name, url: "https://a.example", kind: "complaint", text: "Rescans are slow", source: "https://b.example",
  });
  it("rival chip names the first rival and counts the rest", () => {
    expect(rivalChip(feature({ evidence: [rival("DaisyDisk"), rival("GrandPerspective"), rival("DaisyDisk")] }))).toEqual({
      text: "DaisyDisk +1", title: "DaisyDisk, GrandPerspective",
    });
    expect(rivalChip(feature())).toBeNull();
    expect(rivalChip(feature({ evidence: [rival("DaisyDisk")] }))).toEqual({ text: "DaisyDisk", title: "DaisyDisk" });
  });
  it("rival chip counts names case-insensitively", () => {
    expect(rivalChip(feature({ evidence: [rival("DaisyDisk"), rival("daisydisk")] }))?.text).toBe("DaisyDisk");
  });
  it("evidenceWords renders a rival point", () => {
    expect(evidenceWords(rival("DaisyDisk"))).toBe("DaisyDisk: Rescans are slow");
  });
  it("noteText renders the research notes", () => {
    expect(noteText({ kind: "research_failed", reason: "timed out" })).toBe("Rival research did not finish: timed out");
    expect(noteText({ kind: "no_rivals" })).toBe("Rival research found no rivals");
    expect(noteText({ kind: "points_left_out", count: 1 })).toBe("1 rival point left out: its link did not check");
    expect(noteText({ kind: "points_left_out", count: 3 })).toBe("3 rival points left out: their links did not check");
  });
  it("linkable accepts only http(s)", () => {
    expect(linkable("https://a.example")).toBe(true);
    expect(linkable("http://a.example")).toBe(true);
    expect(linkable("javascript:x")).toBe(false);
    expect(linkable("file:///x")).toBe(false);
    expect(linkable("")).toBe(false);
  });
  it("stageBlocks orders research between understanding and features", () => {
    const g = gen({ rows: [row("research", { state: "done", secs: 70 }, "Rivals")] });
    expect(stageBlocks(g, []).map((b) => b.title)).toEqual(["Study", "Understanding", "Rival research", "Features"]);
    expect(stageBlocks(gen(), []).map((b) => b.title)).toEqual(["Study", "Understanding", "Features"]);
  });
});

describe("writeAgainLosesLinks", () => {
  it("is true when any draft has links", () => {
    const l = { url: "https://figma.com/x", label: "" };
    expect(writeAgainLosesLinks([draft("a"), draft("b", { design_links: [l] })])).toBe(true);
  });
  it("is false with no links or no drafts", () => {
    expect(writeAgainLosesLinks([draft("a")])).toBe(false);
    expect(writeAgainLosesLinks([])).toBe(false);
  });
});

// Fix wave item 10: a links save that `act` skipped (a command on the same draft in flight)
// is a refusal, so the typed link stays in the field instead of being cleared and lost.
describe("linksSaveResult", () => {
  it("reads act's answer for the links editor", () => {
    expect(linksSaveResult(null)).toBeNull();
    expect(linksSaveResult("A ticket can have at most 20 links.")).toBe("A ticket can have at most 20 links.");
    expect(linksSaveResult(undefined)).toBe(LINKS_BUSY);
    expect(LINKS_BUSY).toBe("Busy, try again in a moment.");
  });
});
