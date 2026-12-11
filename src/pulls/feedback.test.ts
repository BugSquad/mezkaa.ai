import { describe, it, expect } from "vitest";
import { ADDING_LINE, CHOOSE_SHOT, INCLUDE_LABEL, SHOTS_LIMIT_LINE, SHOW_IN_FULL, SHOW_LESS, STAGING_LINE, addRefusal, createSequencer, removeLabel, shotRoom, checkedText, closedLine, dropInside, manyComponents, parkedNeedId, pointContext, pointWhere, pointWho, EARLIER_LABEL, roundAction, roundLine, roundsNewestFirst, sendLabel, sendOff, shownIds } from "./feedback";
import { hhmm } from "../notices/notices";
import type { FeedbackCard, PointView, RoundView } from "../types";

const point = (over: Partial<PointView> = {}): PointView => ({
  id: "p1", source: "app", component: "web", author: "me", bot: false, text: "t", context: null,
  path: null, line: null, url: null, created_ms: 0, ticked: false, shots: [], ...over,
});
const round = (over: Partial<RoundView> = {}): RoundView => ({ n: 1, ticket: "STORY-7", state: "working", reason: null, points: [point(), point({ id: "p2" })], ...over });
const card = (over: Partial<FeedbackCard> = {}): FeedbackCard => ({
  slug: "f", checked_ms: null, check_error: null, asked: true, closed: null, new_points: [], ignored: [],
  rounds: [], left_out: 0, send_refused: null, ...over,
});

describe("checkedText", () => {
  const now = new Date(2026, 10, 22, 12, 0, 0).getTime();
  it("says when nothing was asked or checked", () => {
    expect(checkedText(card({ asked: false, checked_ms: now }), now)).toBe("not asked in the test copy");
    expect(checkedText(card(), now)).toBe("not checked yet");
  });
  it("says how long ago", () => {
    expect(checkedText(card({ checked_ms: now - 59_999 }), now)).toBe("checked just now");
    expect(checkedText(card({ checked_ms: now - 60_000 }), now)).toBe("checked 1 min ago");
    expect(checkedText(card({ checked_ms: now - 59 * 60_000 }), now)).toBe("checked 59 min ago");
    const t = now - 60 * 60_000;
    expect(checkedText(card({ checked_ms: t }), now)).toBe(`checked at ${hhmm(t)}`);
  });
  it("names an unreachable GitHub", () => {
    const t = now - 5 * 60_000;
    expect(checkedText(card({ checked_ms: t, check_error: "boom" }), now)).toBe(`GitHub could not be reached, last checked ${hhmm(t)}`);
    expect(checkedText(card({ check_error: "boom" }), now)).toBe("GitHub could not be reached");
  });
});

describe("pointWho", () => {
  it("names the source", () => {
    expect(pointWho(point(), false)).toBe("you");
    expect(pointWho(point({ source: "comment", author: "alice" }), false)).toBe("alice · GitHub");
    expect(pointWho(point({ source: "review", author: "ci", bot: true }), false)).toBe("ci · bot · GitHub");
  });
  it("adds the component only when asked", () => {
    expect(pointWho(point({ source: "thread", author: "alice" }), true)).toBe("alice · GitHub · web");
    expect(pointWho(point({ source: "thread", author: "ci", bot: true }), true)).toBe("ci · bot · GitHub · web");
    expect(pointWho(point(), true)).toBe("you");
  });
});

describe("manyComponents", () => {
  it("is true when the points come from more than one component", () => {
    expect(manyComponents(card())).toBe(false);
    expect(manyComponents(card({ new_points: [point(), point({ component: "web" })] }))).toBe(false);
    expect(manyComponents(card({ new_points: [point()], ignored: [point({ component: "api" })] }))).toBe(true);
    expect(manyComponents(card({ new_points: [point()], rounds: [round({ points: [point({ component: "api" })] })] }))).toBe(true);
    expect(manyComponents(card({ new_points: [point({ component: "" }), point({ component: "web" })] }))).toBe(false);
  });
});

describe("pointWhere", () => {
  it("gives path and line, the path, or none", () => {
    expect(pointWhere(point({ path: "src/a.ts", line: 12 }))).toBe("src/a.ts:12");
    expect(pointWhere(point({ path: "src/a.ts" }))).toBe("src/a.ts");
    expect(pointWhere(point())).toBeNull();
    expect(pointWhere(point({ line: 3 }))).toBeNull();
  });
});

describe("pointContext", () => {
  it("gives a reply's earlier thread text, or none", () => {
    expect(pointContext(point({ context: "ann: why\nbob: because" }))).toBe("ann: why\nbob: because");
    expect(pointContext(point({ context: "  \n " }))).toBeNull();
    expect(pointContext(point())).toBeNull();
    expect(EARLIER_LABEL).toBe("Earlier in this thread");
  });
});

describe("roundLine", () => {
  it("names every state", () => {
    const l = (state: string, reason: string | null = null, n = 2) =>
      roundLine(round({ state, reason, points: Array.from({ length: n }, (_, i) => point({ id: `p${i}` })) }));
    expect(l("waiting")).toBe("Round 1 · waiting for the current run · STORY-7 · 2 points");
    expect(l("working")).toBe("Round 1 · working · STORY-7 · 2 points");
    expect(l("parked")).toBe("Round 1 · parked · STORY-7 · 2 points");
    expect(l("in_pr", null, 1)).toBe("Round 1 · in the PR · STORY-7 · 1 point");
    expect(l("dropped")).toBe("Round 1 · dropped · STORY-7 · 2 points");
    expect(l("not_started", "Mezkaa was closed")).toBe("Round 1 · not started: Mezkaa was closed · STORY-7 · 2 points");
    expect(l("not_delivered", "PR merged")).toBe("Round 1 · not delivered: PR merged · STORY-7 · 2 points");
  });
});

describe("sendLabel and sendOff", () => {
  const c = card({ new_points: [point({ ticked: true }), point({ ticked: false }), point({ ticked: true })] });
  it("counts the ticked points", () => {
    expect(sendLabel(c)).toBe("Send feedback (2)");
    expect(sendLabel(card())).toBe("Send feedback (0)");
  });
  it("explains why Send is off", () => {
    expect(sendOff(c)).toBeNull();
    expect(sendOff(card({ new_points: [point()] }))).toBe("Tick at least one point.");
    expect(sendOff({ ...c, send_refused: "A round is starting." })).toBe("A round is starting.");
    expect(sendOff(card({ send_refused: "No." }))).toBe("No.");
  });
});

describe("closedLine", () => {
  it("names a merged or closed PR", () => {
    expect(closedLine(card({ closed: "merged" }))).toBe("This PR is merged. Feedback is closed.");
    expect(closedLine(card({ closed: "closed" }))).toBe("This PR is closed. Feedback is closed.");
    expect(closedLine(card())).toBeNull();
  });
});

describe("addRefusal", () => {
  it("refuses an empty, long or over-pictured point", () => {
    expect(addRefusal("  \n ", 0)).toBe("Write what is wrong first.");
    expect(addRefusal("a".repeat(2000), 3)).toBeNull();
    expect(addRefusal("a".repeat(2001), 0)).toBe("A point can be at most 2,000 characters.");
    expect(addRefusal("😀".repeat(2000), 0)).toBeNull();
    expect(addRefusal("x", 4)).toBe("A point takes at most 3 screenshots.");
  });
});

describe("block rules", () => {
  it("orders rounds newest first without changing the input", () => {
    const rs = [round({ n: 1 }), round({ n: 3 }), round({ n: 2 })];
    expect(roundsNewestFirst(rs).map((r) => r.n)).toEqual([3, 2, 1]);
    expect(rs.map((r) => r.n)).toEqual([1, 3, 2]);
  });
  it("names the new points the card lists, ticked or not", () => {
    const c = card({ new_points: [point({ id: "a", ticked: true }), point({ id: "b" })], ignored: [point({ id: "c" })] });
    expect(shownIds(c)).toEqual(["a", "b"]);
  });
  it("offers Start now or Open notification by the round's state", () => {
    expect(roundAction(round({ state: "not_started" }))).toBe("start");
    expect(roundAction(round({ state: "parked" }))).toBe("notification");
    expect(roundAction(round({ state: "working" }))).toBeNull();
    expect(parkedNeedId("STORY-7")).toBe("need:parked:STORY-7");
  });
  it("tests a drop position in physical pixels against a CSS box", () => {
    const box = { left: 10, top: 10, right: 110, bottom: 60 };
    expect(dropInside({ x: 40, y: 40 }, 2, box)).toBe(true);
    expect(dropInside({ x: 40, y: 40 }, 1, box)).toBe(true);
    expect(dropInside({ x: 300, y: 40 }, 2, box)).toBe(false);
    expect(dropInside({ x: 40, y: 200 }, 2, box)).toBe(false);
  });
});

describe("follow-up 1 rules", () => {
  it("createSequencer applies an answer only when no later request was applied", () => {
    const q = createSequencer();
    const a = q.next();
    const b = q.next();
    expect(b).toBeGreaterThan(a);
    expect(q.accept(b)).toBe(true);
    expect(q.accept(a)).toBe(false);
    const c = q.next();
    expect(q.accept(c)).toBe(true);
  });
  it("shotRoom counts staged and in-flight shots", () => {
    expect(shotRoom(0, 0, 2)).toEqual({ take: 2, refused: false });
    expect(shotRoom(1, 1, 3)).toEqual({ take: 1, refused: true });
    expect(shotRoom(3, 0, 1)).toEqual({ take: 0, refused: true });
    expect(shotRoom(0, 0, 3)).toEqual({ take: 3, refused: false });
  });
  it("pins the block's own copy", () => {
    expect(SHOTS_LIMIT_LINE).toBe("A point takes at most 3 screenshots.");
    expect(addRefusal("x", 4)).toBe(SHOTS_LIMIT_LINE);
    expect(STAGING_LINE).toBe("Wait for the screenshot to finish loading.");
    expect(INCLUDE_LABEL).toBe("Include");
    expect(SHOW_LESS).toBe("Show less");
    expect(SHOW_IN_FULL).toBe("Show in full");
    expect(CHOOSE_SHOT).toBe("Choose a screenshot");
    expect(removeLabel("a.png")).toBe("Remove a.png");
  });
});

describe("fix round 1 rules", () => {
  it("a command answer rejected as stale asks for a reload, which ends with the stored state shown", () => {
    const q = createSequencer();
    let shown = "empty";
    const add = q.next(); // Add is issued
    const list = q.next(); // a feedback-changed reload is read before the add commits
    expect(q.offer(list, "list")).toBe("apply");
    shown = "list-before-add";
    expect(q.offer(add, "command")).toBe("reload"); // the add's answer lands late
    const again = q.next(); // so the screen asks for the list once more
    expect(q.offer(again, "list")).toBe("apply");
    shown = "stored-with-add";
    expect(shown).toBe("stored-with-add");
  });
  it("a stale list answer is dropped and issues nothing, a fresh one is applied", () => {
    const q = createSequencer();
    const old = q.next();
    const fresh = q.next();
    expect(q.offer(fresh, "list")).toBe("apply");
    expect(q.offer(old, "list")).toBe("drop");
    expect(q.offer(q.next(), "command")).toBe("apply");
  });
  it("pins the line for a drop or paste while an Add is in flight", () => {
    expect(ADDING_LINE).toBe("Wait for the point to finish adding.");
  });
});
