import { describe, expect, it } from "vitest";
import type { BriefEvent } from "../../types";
import { applyBriefEvent, buttonText, elapsed, stageNumber, stageVerb, startBriefRun, stripText, terminalLine } from "./briefProgress";

const ev = (o: Partial<BriefEvent>): BriefEvent => ({ path: "/a", stage: "primary", status: "started", engine: "codex", model: "", message: "", ...o });

describe("elapsed", () => {
  it("formats m:ss", () => {
    expect(elapsed(0)).toBe("0:00");
    expect(elapsed(7_000)).toBe("0:07");
    expect(elapsed(59_000)).toBe("0:59");
    expect(elapsed(60_000)).toBe("1:00");
    expect(elapsed(252_000)).toBe("4:12");
    expect(elapsed(725_000)).toBe("12:05");
    expect(elapsed(3_599_000)).toBe("59:59");
  });
  it("never goes negative", () => expect(elapsed(-5000)).toBe("0:00"));
});

describe("stages", () => {
  it("numbers and verbs", () => {
    expect(stageNumber("primary")).toBe(1);
    expect(stageNumber("secondary")).toBe(2);
    expect(stageNumber("judge")).toBe(3);
    expect(stageVerb("primary")).toBe("drafting");
    expect(stageVerb("secondary")).toBe("revising");
    expect(stageVerb("judge")).toBe("merging");
  });
});

describe("briefRun", () => {
  it("starts with no stage", () => {
    expect(startBriefRun("/a", 1000)).toEqual({ path: "/a", startedMs: 1000, stage: null, engine: "", stageStartedMs: null });
  });
  it("a started event sets stage, engine and stage time, for all three stages", () => {
    let r = startBriefRun("/a", 1000);
    r = applyBriefEvent(r, ev({ stage: "primary", engine: "codex" }), 2000);
    expect(r).toEqual({ path: "/a", startedMs: 1000, stage: "primary", engine: "codex", stageStartedMs: 2000 });
    r = applyBriefEvent(r, ev({ stage: "secondary", engine: "claude" }), 3000);
    expect(r).toMatchObject({ stage: "secondary", engine: "claude", stageStartedMs: 3000 });
    r = applyBriefEvent(r, ev({ stage: "judge", engine: "agy" }), 4000);
    expect(r).toMatchObject({ stage: "judge", engine: "agy", stageStartedMs: 4000 });
  });
  it("finished and log leave the run as it is", () => {
    const r = applyBriefEvent(startBriefRun("/a", 1000), ev({}), 2000);
    expect(applyBriefEvent(r, ev({ status: "finished" }), 5000)).toEqual(r);
    expect(applyBriefEvent(r, ev({ status: "log", message: "x" }), 5000)).toEqual(r);
  });
  it("an event for another path leaves it unchanged", () => {
    const r = startBriefRun("/a", 1000);
    expect(applyBriefEvent(r, ev({ path: "/b" }), 2000)).toEqual(r);
  });
});

describe("texts", () => {
  const r0 = startBriefRun("/a", 1000);
  const r2 = applyBriefEvent(r0, ev({ stage: "secondary", engine: "claude" }), 61_000);
  it("strip text", () => {
    expect(stripText(r0, 4000)).toBe("Generating brief · starting · 0:03");
    expect(stripText(r2, 253_000)).toBe("Generating brief · stage 2 of 3 (revising, Claude) · 4:12");
    expect(stripText(applyBriefEvent(r0, ev({ stage: "primary", engine: "codex" }), 2000), 8000)).toBe("Generating brief · stage 1 of 3 (drafting, Codex) · 0:07");
    expect(stripText(applyBriefEvent(r0, ev({ stage: "judge", engine: "agy" }), 2000), 8000)).toBe("Generating brief · stage 3 of 3 (merging, Antigravity) · 0:07");
  });
  it("button text", () => {
    expect(buttonText(r0)).toBe("Generating…");
    expect(buttonText(r2)).toBe("Generating… 2 of 3");
  });
  it("terminal lines", () => {
    expect(terminalLine(ev({ stage: "secondary", engine: "claude" }), r2, 61_000, "16:58:07")).toBe("▶ Stage 2 of 3: revising (Claude) · started 16:58:07");
    expect(terminalLine(ev({ stage: "secondary", status: "finished", engine: "claude" }), r2, 61_000 + 212_000, "17:01:39")).toBe("✓ Stage 2 of 3 finished in 3:32");
    expect(terminalLine(ev({ status: "log", message: "hi" }), r2, 70_000, "17:00:00")).toBeNull();
  });
});
