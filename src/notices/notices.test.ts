import { describe, it, expect } from "vitest";
import type { Notice, Notices } from "../types";
import {
  EARLIER_LIMIT,
  badgeFor,
  buttonsFor,
  chosenRow,
  detailRow,
  firstChoice,
  mergeNotices,
  needsCounts,
  answerButtons,
  answerKey,
  answerNote,
  linesFor,
  needKeyFor,
  answeredLine,
  rowKey,
  rowsFor,
  shownEarlier,
  timeText,
  unreadIds,
  canDismiss,
  dismissable,
  showMarkAll,
  type AnswerKind,
  type NoticeRow,
} from "./notices";

function notice(over: Partial<Notice> = {}): Notice {
  return {
    id: "n1",
    kind: "news",
    ts_ms: 1000,
    title: "T",
    reason: "",
    tried: [],
    what_to_do: [],
    report: null,
    story: null,
    story_file: null,
    component_path: null,
    feature: null,
    url: null,
    session: null,
    unread: false,
    settled: false,
    stored_ids: [],
    offer_kinds: [],
    allow_path: null,
    waits_for: [],
    answered: null,
    can_start_again: false,
    dismiss_key: null,
    ...over,
  };
}
const ns = (needs: Notice[] = [], earlier: Notice[] = []): Notices => ({ needs, earlier });
const names = { 1: "Alpha", 2: "Beta" };

describe("notices", () => {
  it("rowsFor a project returns its own lists and no project name", () => {
    const by = { 1: ns([notice({ id: "a" })], [notice({ id: "b" })]), 2: ns([notice({ id: "c" })]) };
    const r = rowsFor(1, by, names);
    expect(r.needs.map(rowKey)).toEqual(["1:a"]);
    expect(r.earlier.map(rowKey)).toEqual(["1:b"]);
    expect(r.needs[0].projectName).toBeNull();
  });

  it("rowsFor All merges earlier newest first and names each project", () => {
    const by = {
      2: ns([notice({ id: "n2" })], [notice({ id: "e2", ts_ms: 5 }), notice({ id: "e2n", ts_ms: null })]),
      1: ns([notice({ id: "n1a" }), notice({ id: "n1b" })], [notice({ id: "e1", ts_ms: 9 })]),
    };
    const r = rowsFor("all", by, names);
    expect(r.needs.map(rowKey)).toEqual(["1:n1a", "1:n1b", "2:n2"]);
    expect(r.earlier.map(rowKey)).toEqual(["1:e1", "2:e2", "2:e2n"]);
    expect(r.earlier[0].projectName).toBe("Alpha");
  });

  it("badgeFor is red for needs, grey for unread news, null for neither", () => {
    expect(badgeFor(1, { 1: ns([notice()], [notice({ unread: true })]) })).toEqual({ count: 1, tone: "red" });
    expect(badgeFor(1, { 1: ns([], [notice({ unread: true }), notice({ unread: true }), notice()]) })).toEqual({ count: 2, tone: "grey" });
    expect(badgeFor(1, { 1: ns([], [notice()]) })).toBeNull();
    expect(badgeFor(1, {})).toBeNull();
  });

  it("badgeFor All sums the projects", () => {
    const by = { 1: ns([notice()]), 2: ns([notice(), notice()]) };
    expect(badgeFor("all", by)).toEqual({ count: 3, tone: "red" });
    const g = { 1: ns([], [notice({ unread: true })]), 2: ns([], [notice({ unread: true })]) };
    expect(badgeFor("all", g)).toEqual({ count: 2, tone: "grey" });
  });

  it("needsCounts counts each project's needs", () => {
    expect(needsCounts({ 1: ns([notice(), notice()]), 2: ns() })).toEqual({ 1: 2, 2: 0 });
  });

  it("firstChoice is the first need, or null", () => {
    const r = rowsFor(1, { 1: ns([notice({ id: "a" }), notice({ id: "b" })]) }, names);
    expect(firstChoice(r)).toBe("1:a");
    expect(firstChoice({ needs: [], earlier: r.needs })).toBeNull();
  });

  it("buttonsFor a parked ticket no longer offers Set back to Ready", () => {
    const n = notice({ kind: "parked", story_file: "/p/.mezkaa/stories/a.md", component_path: "/p", report: "/r.md" });
    expect(buttonsFor(n).map((b) => b.id)).toEqual(["ticket", "report"]);
    expect(buttonsFor({ ...n, story_file: null }).map((b) => b.id)).toEqual(["report"]);
    expect(buttonsFor({ ...n, settled: true }).map((b) => b.id)).toEqual(["ticket", "report"]);
  });

  it("buttonsFor a pr_comments notice", () => {
    const n = notice({ kind: "pr_comments", url: "https://github.com/a/b/pull/1" });
    expect(buttonsFor(n)).toEqual([
      { id: "pr", label: "Open PR", disabled: null },
      { id: "pulls", label: "Open pull requests", disabled: null },
    ]);
    expect(buttonsFor({ ...n, url: null }).map((b) => b.id)).toEqual(["pulls"]);
  });

  it("buttonsFor a stopped run offers Start again only when it can", () => {
    const n = notice({ kind: "run_stopped", session: "s1" });
    expect(buttonsFor(n).map((b) => b.id)).toEqual(["timeline"]);
    const again = buttonsFor({ ...n, can_start_again: true });
    expect(again.map((b) => b.id)).toEqual(["timeline", "again"]);
    expect(again[1].label).toBe("Start again");
  });

  it("buttonsFor the roadmap notices is one Open roadmap button", () => {
    for (const kind of ["roadmap_understanding", "roadmap_ready", "roadmap_tickets", "roadmap_stopped"] as const) {
      expect(buttonsFor(notice({ kind }))).toEqual([{ id: "roadmap", label: "Open roadmap", disabled: null }]);
    }
  });

  it("answerButtons come in the order of the offer, with their labels", () => {
    const n = notice({
      kind: "parked",
      offer_kinds: [{ kind: "retry" }, { kind: "allow" }, { kind: "engine", engine: "codex" }, { kind: "engine", engine: "agy" }],
    });
    expect(answerButtons(n).map((b) => b.label)).toEqual(["Try again", "Allow once", "Use Codex instead", "Use Antigravity instead"]);
    expect(answerButtons(n)[2].kind).toEqual({ kind: "engine", engine: "codex" });
  });

  it("answerButtons are none for a notice that waits, one answered, or one that offers nothing", () => {
    const offer = [{ kind: "retry" } as const];
    expect(answerButtons(notice({ kind: "parked", offer_kinds: offer, waits_for: ["S-1"] }))).toEqual([]);
    const answered = { kind: { kind: "retry" } as const, note: null, from: "app" as const, ts_ms: 1 };
    expect(answerButtons(notice({ kind: "parked", offer_kinds: offer, answered }))).toEqual([]);
    expect(answerButtons(notice({ kind: "parked" }))).toEqual([]);
  });

  it("answeredLine says what was answered, from where and when", () => {
    const hhmm = (ms: number) => (ms === 1 ? "08:12" : "??");
    const mk = (kind: AnswerKind, note: string | null, from: "app" | "telegram") =>
      notice({ answered: { kind, note, from, ts_ms: 1 } });
    expect(answeredLine(mk({ kind: "retry" }, "mind the cache", "telegram"), hhmm)).toBe("Answered: Try again with a note \u00b7 Telegram \u00b7 08:12");
    expect(answeredLine(mk({ kind: "retry" }, null, "app"), hhmm)).toBe("Answered: Try again \u00b7 App \u00b7 08:12");
    expect(answeredLine(mk({ kind: "allow" }, null, "app"), hhmm)).toBe("Answered: Allow once \u00b7 App \u00b7 08:12");
    expect(answeredLine(mk({ kind: "engine", engine: "codex" }, null, "telegram"), hhmm)).toBe("Answered: Use Codex instead \u00b7 Telegram \u00b7 08:12");
    expect(answeredLine(notice(), hhmm)).toBeNull();
  });

  it("answeredLine of a stopped run says it was started again, from where and when", () => {
    const hhmm = (ms: number) => (ms === 1 ? "08:12" : "??");
    const stopped = (from: "app" | "telegram") =>
      notice({ kind: "run_stopped", answered: { kind: { kind: "retry" }, note: null, from, ts_ms: 1 } });
    expect(answeredLine(stopped("app"), hhmm)).toBe("Started again · App · 08:12");
    expect(answeredLine(stopped("telegram"), hhmm)).toBe("Started again · Telegram · 08:12");
    // A parked ticket's keeps its answer.
    const parked = notice({ kind: "parked", answered: { kind: { kind: "retry" }, note: null, from: "app", ts_ms: 1 } });
    expect(answeredLine(parked, hhmm)).toBe("Answered: Try again · App · 08:12");
  });

  it("answerNote trims, treats blank as none, and caps at 2,000 characters", () => {
    expect(answerNote("   \n ")).toEqual({ note: null, error: null });
    expect(answerNote("  mind the cache ")).toEqual({ note: "mind the cache", error: null });
    expect(answerNote("a".repeat(2000)).error).toBeNull();
    expect(answerNote("a".repeat(2001))).toEqual({ note: null, error: "The note is too long (2,000 characters at most)." });
  });

  it("answerNote counts characters as the app's core does, not UTF-16 units", () => {
    expect(answerNote("\u{1F600}".repeat(2000))).toEqual({ note: "\u{1F600}".repeat(2000), error: null });
    expect(answerNote("\u{1F600}".repeat(2001)).error).toBe("The note is too long (2,000 characters at most).");
  });

  it("buttonsFor a stopped run offers Settings only for logins", () => {
    const base = notice({ kind: "run_stopped", report: "/r.md", session: "s" });
    const ids = (over: Partial<Notice>) => buttonsFor({ ...base, ...over }).map((b) => b.id);
    // The need's title (the incident's "What happened") and the stored notice's texts.
    expect(ids({ title: "Stopped: Every enabled engine is paused for login." })).toEqual(["report", "timeline", "settings"]);
    expect(ids({ title: "Mezkaa stopped: every engine needs a login", reason: "Every enabled engine is paused for login." }))
      .toEqual(["report", "timeline", "settings"]);
    expect(ids({ title: "Mezkaa stopped", reason: "Every enabled engine is paused for LOGIN." })).toEqual(["report", "timeline", "settings"]);
    expect(ids({ title: "Stopped: The time limit was reached; nothing more was started." })).toEqual(["report", "timeline"]);
    expect(ids({ title: "Run stopped" })).toEqual(["report", "timeline"]);
  });

  it("buttonsFor a ready PR offers Open PR only with a link", () => {
    expect(buttonsFor(notice({ kind: "pr_ready", url: "https://x" })).map((b) => b.id)).toEqual(["pr", "pulls"]);
    expect(buttonsFor(notice({ kind: "pr_ready" })).map((b) => b.id)).toEqual(["pulls"]);
  });

  it("buttonsFor a finished run offers the summary and the timeline", () => {
    const n = notice({ kind: "run_finished", report: "/s.md", session: "s" });
    expect(buttonsFor(n).map((b) => b.id)).toEqual(["summary", "timeline"]);
    expect(buttonsFor(notice({ kind: "run_finished" }))).toEqual([]);
  });

  it("buttonsFor news without a jump has no buttons", () => {
    for (const kind of ["machine_paused", "red_base", "news"] as const) {
      expect(buttonsFor(notice({ kind, report: "/r", session: "s", url: "u" }))).toEqual([]);
    }
  });

  it("shownEarlier cuts at a hundred until asked for all", () => {
    const rows: NoticeRow[] = Array.from({ length: 150 }, (_, i) => ({ projectId: 1, projectName: null, notice: notice({ id: `i${i}` }) }));
    expect(EARLIER_LIMIT).toBe(100);
    expect(shownEarlier(rows, false)).toHaveLength(100);
    expect(shownEarlier(rows, true)).toHaveLength(150);
  });

  it("unreadIds groups the stored ids of unread entries by project", () => {
    const row = (p: number, n: Partial<Notice>): NoticeRow => ({ projectId: p, projectName: null, notice: notice(n) });
    const r = unreadIds([
      row(1, { unread: true, stored_ids: ["a", "b"] }),
      row(1, { unread: false, stored_ids: ["c"] }),
      row(2, { unread: true, stored_ids: ["d"] }),
    ]);
    expect(r).toEqual({ 1: ["a", "b"], 2: ["d"] });
  });

  it("a stopped run or failed PR can be dismissed, a parked ticket cannot", () => {
    expect(canDismiss(notice({ kind: "run_stopped", dismiss_key: "need:stopped:r1" }))).toBe(true);
    expect(canDismiss(notice({ kind: "parked", dismiss_key: null }))).toBe(false);
  });

  it("dismissable groups the keys and stored ids of dismissable needs by project", () => {
    const row = (p: number, n: Partial<Notice>): NoticeRow => ({ projectId: p, projectName: null, notice: notice(n) });
    const r = dismissable([
      row(1, { dismiss_key: "k1", stored_ids: ["a"] }),
      row(1, { dismiss_key: null, stored_ids: ["parked"] }),
      row(1, { dismiss_key: "k2", stored_ids: [] }),
      row(2, { dismiss_key: "k3", stored_ids: ["d"] }),
    ]);
    expect(r).toEqual({ 1: { keys: ["k1", "k2"], stored: ["a"] }, 2: { keys: ["k3"], stored: ["d"] } });
  });

  it("showMarkAll is true for an unread Earlier row or a dismissable need, not for a parked one alone", () => {
    const row = (n: Partial<Notice>): NoticeRow => ({ projectId: 1, projectName: null, notice: notice(n) });
    const g = (needs: NoticeRow[], earlier: NoticeRow[]) => ({ needs, earlier });
    expect(showMarkAll(g([], []))).toBe(false);
    expect(showMarkAll(g([row({ kind: "parked" })], [row({ unread: false })]))).toBe(false);
    expect(showMarkAll(g([row({ kind: "parked" })], [row({ unread: true })]))).toBe(true);
    expect(showMarkAll(g([row({ dismiss_key: "k" })], []))).toBe(true);
  });

  it("timeText says Today, Yesterday, then the date", () => {
    const now = new Date(2026, 10, 20, 12, 0).getTime();
    expect(timeText(new Date(2026, 10, 20, 2, 51).getTime(), now)).toBe("Today 02:51");
    expect(timeText(new Date(2026, 10, 19, 2, 51).getTime(), now)).toBe("Yesterday 02:51");
    expect(timeText(new Date(2026, 10, 18, 2, 51).getTime(), now)).toBe("18 Nov 02:51");
    expect(timeText(null, now)).toBe("");
  });

  it("mergeNotices keeps a failed project's previous entry and empties no other", () => {
    const prev = { 1: ns([notice({ id: "old1" })]), 2: ns([notice({ id: "old2" })]), 9: ns([notice({ id: "gone" })]) };
    const fresh = ns([], [notice({ id: "new1" })]);
    const out = mergeNotices(prev, [1, 2, 3], [
      { status: "fulfilled", value: fresh },
      { status: "rejected", reason: "folder is gone" },
      { status: "rejected", reason: "never loaded" },
    ]);
    expect(out[1]).toBe(fresh);
    expect(out[2]).toBe(prev[2]);
    expect(3 in out).toBe(false); // failed with nothing before: no entry
    expect(9 in out).toBe(false); // a project no longer listed drops out
  });

  it("chosenRow finds the chosen key in either group", () => {
    const r = rowsFor(1, { 1: ns([notice({ id: "a" })], [notice({ id: "b" })]) }, names);
    expect(chosenRow(r, "1:a")?.notice.id).toBe("a");
    expect(chosenRow(r, "1:b")?.notice.id).toBe("b");
    expect(chosenRow(r, "1:zz")).toBeNull();
    expect(chosenRow(r, null)).toBeNull();
  });

  it("detailRow shows the chosen entry, else the first need, else nothing", () => {
    const r = rowsFor(1, { 1: ns([notice({ id: "a" }), notice({ id: "b" })], [notice({ id: "e" })]) }, names);
    expect(detailRow(r, "1:b")?.notice.id).toBe("b");
    // The chosen need just cleared, or was asked for before it loaded: the first need.
    expect(detailRow(r, "1:need:pr:gone")?.notice.id).toBe("a");
    expect(detailRow(r, null)?.notice.id).toBe("a");
    // An earlier entry chosen and still present stays chosen.
    expect(detailRow(r, "1:e")?.notice.id).toBe("e");
    // No needs: an earlier entry chosen still shows; a missing key shows nothing.
    const quiet = rowsFor(1, { 1: ns([], [notice({ id: "e" })]) }, names);
    expect(detailRow(quiet, "1:e")?.notice.id).toBe("e");
    expect(detailRow(quiet, "1:gone")).toBeNull();
    expect(detailRow(quiet, null)).toBeNull();
  });

  it("linesFor gathers the lines of a row's stored notices under answerKey", () => {
    expect(answerKey(2, "n7")).toBe("2:n7");
    const r = rowsFor(2, { 2: ns([notice({ id: "need:parked:S-1", stored_ids: ["n7"] })]) }, names).needs[0];
    expect(linesFor({ "2:n7": ["a", "b"], "1:n7": ["x"] }, r)).toEqual(["a", "b"]);
    expect(linesFor({}, r)).toEqual([]);
    expect(linesFor({ "2:n7": ["a"] }, { ...r, notice: { ...r.notice, stored_ids: [] } })).toEqual([]);
  });

  it("needKeyFor finds a ticket's need in its project, else null", () => {
    const r = rowsFor("all", { 1: ns([notice({ id: "need:parked:S-1" })]), 2: ns([notice({ id: "need:parked:S-2" })]) }, names);
    expect(needKeyFor(r, 1, "S-1")).toBe("1:need:parked:S-1");
    expect(needKeyFor(r, 1, "S-2")).toBeNull();
    expect(needKeyFor(r, 1, "S-9")).toBeNull();
  });
});
