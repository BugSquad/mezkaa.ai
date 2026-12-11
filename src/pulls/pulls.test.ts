import { describe, it, expect } from "vitest";
import { allFailed, failedLine, failedStates, openedText, rowBits, stateLabel, stateOf, ticketMark } from "./pulls";
import type { PullCard, PullRow, PullState } from "../types";

const st = (url: string, state: string): PullState => ({ url, state, error: null });

function card(opened_ms: number | null): PullCard {
  return { feature: "F", slug: "f", opened_ms, touched_ms: 0, rows: [], tickets: [], failed: null };
}

function row(over: Partial<PullRow>): PullRow {
  return { component: "c", repo: null, number: null, url: null, base: null, incomplete: null, merge_after: null, unrecognised: false, ...over };
}

describe("stateLabel", () => {
  it("names every state and marks the unknown ones muted", () => {
    expect(stateLabel("open")).toEqual({ text: "Open", tone: "open" });
    expect(stateLabel("draft")).toEqual({ text: "Draft", tone: "draft" });
    expect(stateLabel("merged")).toEqual({ text: "Merged", tone: "merged" });
    expect(stateLabel("closed")).toEqual({ text: "Closed", tone: "closed" });
    expect(stateLabel("unknown")).toEqual({ text: "state unknown", tone: "muted" });
    expect(stateLabel("not_asked")).toEqual({ text: "not asked in the test copy", tone: "muted" });
    expect(stateLabel(undefined)).toEqual({ text: "…", tone: "muted" });
  });
});

describe("stateOf", () => {
  it("finds a link without regard to case", () => {
    const states = [st("https://github.com/Own/Repo/pull/1", "open")];
    expect(stateOf(states, "https://github.com/own/repo/pull/1")?.state).toBe("open");
    expect(stateOf(states, "https://github.com/own/repo/pull/2")).toBeUndefined();
    expect(stateOf(states, null)).toBeUndefined();
  });
});

describe("allFailed", () => {
  it("is true only when every asked state is unknown", () => {
    expect(allFailed([])).toBe(false);
    expect(allFailed([st("a", "unknown"), st("b", "open")])).toBe(false);
    expect(allFailed([st("a", "unknown"), st("b", "unknown")])).toBe(true);
    expect(allFailed([st("a", "not_asked"), st("b", "not_asked")])).toBe(false);
  });
});

describe("failedStates", () => {
  it("gives every askable row state unknown with the error, so the banner shows", () => {
    const c: PullCard = {
      ...card(null),
      rows: [
        row({ url: "https://github.com/o/r/pull/1", repo: "o/r", number: 1 }),
        row({ unrecognised: true }),
        row({ url: "https://github.com/o/r/pull/2", repo: null }),
      ],
    };
    const two: PullCard = { ...card(null), slug: "g", rows: [row({ url: "https://github.com/o/s/pull/3", repo: "o/s" })] };
    const out = failedStates([c, two], "gh: not logged in");
    expect(out).toEqual([
      { url: "https://github.com/o/r/pull/1", state: "unknown", error: "gh: not logged in" },
      { url: "https://github.com/o/s/pull/3", state: "unknown", error: "gh: not logged in" },
    ]);
    expect(allFailed(out)).toBe(true);
    expect(stateLabel(stateOf(out, "https://github.com/o/r/pull/1")?.state).text).toBe("state unknown");
    expect(failedStates([], "x")).toEqual([]);
  });
});

describe("ticketMark", () => {
  it("shows a tick or the short parked reason", () => {
    expect(ticketMark({ id: "S1", title: "t" })).toBe("✓ S1");
    expect(ticketMark({ id: "S1", title: "t", parked: null })).toBe("✓ S1");
    expect(ticketMark({ id: "S2", title: "t", parked: "checks failed" })).toBe("⏸ S2 parked: checks failed");
  });
});

describe("openedText", () => {
  it("is empty without a time", () => {
    expect(openedText(card(null))).toBe("");
    const t = openedText(card(Date.UTC(2026, 10, 19, 3, 14)));
    expect(t.startsWith("opened ")).toBe(true);
    expect(t).toMatch(/^opened \d{1,2} [A-Z][a-z]{2} \d{2}:\d{2}$/);
  });
});

describe("rowBits", () => {
  it("lists the base and the merge order", () => {
    expect(rowBits(row({ base: "main", merge_after: "Dogfood-check" }))).toEqual(["into main", "merge after Dogfood-check"]);
    expect(rowBits(row({ base: "main" }))).toEqual(["into main"]);
    expect(rowBits(row({}))).toEqual([]);
  });
});

describe("failedLine", () => {
  const row = (url: string | null) => ({ component: "web", repo: "o/web", number: url ? 7 : null, url, base: "main", incomplete: false, merge_after: null, unrecognised: false });
  it("says not opened without a PR, not updated with one, nothing without a failure", () => {
    const failed = { reason: "push failed", report: null };
    expect(failedLine({ ...card(null), failed })).toBe("The PR didn't open: push failed");
    expect(failedLine({ ...card(null), rows: [row(null)], failed })).toBe("The PR didn't open: push failed");
    expect(failedLine({ ...card(null), rows: [row("https://github.com/o/web/pull/7")], failed })).toBe("The PR wasn't updated: push failed");
    expect(failedLine(card(null))).toBeNull();
  });
});
