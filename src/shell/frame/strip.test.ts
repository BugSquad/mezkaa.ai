import { describe, it, expect } from "vitest";
import { type RunView, type StripInput, allChips, runButton, detailLines, dotCounts, dotTitle, resumeAt, resumeLine, resumeText, startRefusedText, startingText, stepRereads, stripParts, tabDot } from "./strip";

const base: StripInput = { runHere: false, mode: null, running: 0, queued: 0, step: null, nowMs: 100_000, ended: null, needs: 0, counts: { done: 0, total: 0 }, waiting: "", notice: "" };
const run = (o: Partial<StripInput>) => stripParts({ ...base, ...o })[0].text;

describe("stripParts run part", () => {
  it("shows idle and the last end", () => {
    expect(stripParts(base)).toEqual([{ kind: "run", text: "Idle" }]);
    expect(run({ ended: { reason: "drained", ts_ms: 1 } })).toBe("Last run finished");
    expect(run({ ended: { reason: "stopped", ts_ms: 1 } })).toBe("Stopped by you");
    expect(run({ ended: { reason: "budget", ts_ms: 1 } })).toBe("Idle");
  });
  it("shows preparing with its step", () => {
    expect(run({ runHere: true, mode: "preparing" })).toBe("Starting…");
    expect(run({ runHere: true, mode: "preparing", step: { label: "checking sign-in", detail: "claude", since: 58 } })).toBe("Starting · checking sign-in (claude) · 0:42");
    expect(run({ runHere: true, mode: "preparing", step: { label: "fetching", since: 95 } })).toBe("Starting · fetching · 0:05");
  });
  it("shows running and halting", () => {
    expect(run({ runHere: true, mode: "running", running: 2, queued: 1 })).toBe("2 working · 1 queued");
    expect(run({ runHere: true, mode: "running", running: 2 })).toBe("2 working");
    expect(run({ runHere: true, mode: "running", queued: 3 })).toBe("3 queued");
    expect(run({ runHere: true, mode: "running" })).toBe("Running");
    expect(run({ runHere: true, mode: "halting", running: 1 })).toBe("Stopping · 1 still working");
    expect(run({ runHere: true, mode: "halting", running: 2 })).toBe("Stopping · 2 still working");
    expect(run({ runHere: true, mode: "halting", running: 0 })).toBe("Stopping · finishing up");
  });
  it("shows the spinner while stopping only", () => {
    expect(stripParts({ ...base, runHere: true, mode: "halting", running: 0 })[0]).toHaveProperty("busy", true);
    expect(stripParts({ ...base, runHere: true, mode: "running", running: 1 })[0]).not.toHaveProperty("busy");
  });
  it("labels the run button by state", () => {
    expect(runButton("idle", null)).toEqual({ label: "▶ Run", title: "Play: start all ready tickets", stop: false, disabled: false });
    expect(runButton("idle", "No project")).toEqual({ label: "▶ Run", title: "No project", stop: false, disabled: true });
    expect(runButton("starting", null)).toEqual({ label: "■ Stop", title: "Cancel this Start", stop: true, disabled: false });
    expect(runButton("starting", "No project")).toEqual({ label: "■ Stop", title: "Cancel this Start", stop: true, disabled: false });
    expect(runButton("running", null)).toEqual({ label: "■ Stop", title: "Stop autopilot — let running agents finish, start nothing new", stop: true, disabled: false });
    expect(runButton("stopping", null)).toEqual({ label: "■ Force stop", title: "Stop now: ends the engines that are still working", stop: true, disabled: false });
  });
  it("tells how to force-stop on the stopping part only", () => {
    expect(stripParts({ ...base, runHere: true, mode: "halting", running: 1 })[0])
      .toEqual({ kind: "run", text: "Stopping · 1 still working", title: "Press Force stop to end the engines now", busy: true });
    expect(stripParts({ ...base, runHere: true, mode: "running", running: 1 })[0]).not.toHaveProperty("title");
    expect(stripParts(base)[0]).not.toHaveProperty("title");
  });
});

describe("stripParts other parts", () => {
  it("hides another project's run and waiting text", () => {
    expect(stripParts({ ...base, mode: "running", running: 2, ended: { reason: "drained", ts_ms: 1 }, waiting: "claude waits" }))
      .toEqual([{ kind: "run", text: "Last run finished" }]);
  });
  it("shows the project's progress whether or not it is running", () => {
    expect(stripParts({ ...base, counts: { done: 3, total: 12 } }))
      .toEqual([{ kind: "run", text: "Idle" }, { kind: "progress", text: "3 of 12 done" }]);
  });
  it("lists every part in order", () => {
    expect(stripParts({ ...base, runHere: true, mode: "running", running: 2, queued: 1, needs: 2, counts: { done: 3, total: 12 }, waiting: "claude waits for its usage limit until 15:00", notice: "brief ready" }))
      .toEqual([
        { kind: "run", text: "2 working · 1 queued" },
        { kind: "needs", text: "2 needs you" },
        { kind: "progress", text: "3 of 12 done" },
        { kind: "wait", text: "claude waits for its usage limit until 15:00" },
        { kind: "notice", text: "brief ready" },
      ]);
  });
});

describe("chips, lines and dots", () => {
  const projects = [{ id: 1, name: "Tidepool" }, { id: 2, name: "Other" }, { id: 3, name: "Quiet" }];
  const live: RunView = { group: 1, mode: "running", running: 2, queued: 0 };
  it("allChips lists projects with a run or needs", () => {
    expect(allChips(projects, live, { 1: 0, 2: 1 })).toEqual([
      { id: 1, name: "Tidepool", tone: "green", text: "2 working" },
      { id: 2, name: "Other", tone: "red", text: "1 needs you" },
    ]);
    expect(allChips(projects, live, { 1: 1 })[0]).toEqual({ id: 1, name: "Tidepool", tone: "red", text: "2 working · 1 needs you" });
    expect(allChips(projects, { group: null, mode: "stopped", running: 0, queued: 0 }, {})).toEqual([]);
  });
  it("tabDot is red, green or grey", () => {
    expect(tabDot(1, live, { 1: 0 })).toBe("green");
    expect(tabDot(1, live, { 1: 2 })).toBe("red");
    expect(tabDot(2, live, {})).toBe("grey");
    expect(tabDot(1, { ...live, mode: "stopped" }, {})).toBe("grey");
  });
  it("dotTitle words each dot", () => {
    expect(dotTitle("red", 2)).toBe("2 things need you");
    expect(dotTitle("red", 1)).toBe("1 thing needs you");
    expect(dotTitle("green", 0)).toBe("Running");
    expect(dotTitle("grey", 0)).toBe("Idle");
  });
});

describe("detailLines", () => {
  it("lists spend, roles, pacing and start", () => {
    const lines = detailLines({ usd: 1.234, roles: "Roles: O codex · M claude", pacing: [{ engine: "claude", state: "slowed", percent: 82, until: 2000 }], runStartedMs: 5000, nowMs: 100_000 });
    expect(lines[0]).toBe("~$1.23 spent");
    expect(lines[1]).toBe("Roles: O codex · M claude");
    expect(lines[2]).toMatch(/^Claude slowed at 82%, resets /);
    expect(lines[3]).toMatch(/^Started /);
    expect(detailLines({ usd: 0, roles: null, pacing: [], runStartedMs: null, nowMs: 1 })).toEqual(["~$0.00 spent"]);
  });
});

describe("stripParts busy notice", () => {
  it("flags the notice part while busy, and only then", () => {
    expect(stripParts({ ...base, notice: "Generating brief · starting · 0:01", noticeBusy: true })[1])
      .toEqual({ kind: "notice", text: "Generating brief · starting · 0:01", busy: true });
    expect(stripParts({ ...base, notice: "brief ready" })[1]).not.toHaveProperty("busy");
  });
});

describe("start refused", () => {
  it("startRefusedText gives the first reason and how many more", () => {
    expect(startRefusedText(["a", "b", "c"])).toEqual({ first: "Run didn't start: a", more: 2 });
    expect(startRefusedText(["a"])).toEqual({ first: "Run didn't start: a", more: 0 });
    expect(startRefusedText([])).toBeNull();
  });
  it("dotCounts adds the refused start to its own tab only", () => {
    expect(dotCounts({ 1: 0, 2: 3 }, 1, true)).toEqual({ 1: 1, 2: 3 });
    expect(dotCounts({ 1: 0, 2: 3 }, 1, false)).toEqual({ 1: 0, 2: 3 });
    expect(dotCounts({ 1: 0, 2: 3 }, null, true)).toEqual({ 1: 0, 2: 3 });
    expect(dotCounts({ 2: 3 }, 4, true)).toEqual({ 2: 3, 4: 1 });
  });
});

describe("a resumed Start", () => {
  const at = (h: number, m: number) => new Date(2026, 11, 10, h, m, 27).getTime();
  it("resumeText names the cut-off time, or else the start, as local HH:MM", () => {
    expect(resumeText({ ms: at(15, 38), cutOff: true })).toBe("Resuming the run that was cut off at 15:38");
    expect(resumeText({ ms: at(9, 5), cutOff: true })).toBe("Resuming the run that was cut off at 09:05");
    expect(resumeText({ ms: at(0, 0), cutOff: true })).toBe("Resuming the run that was cut off at 00:00");
    expect(resumeText({ ms: at(15, 2), cutOff: false })).toBe("Resuming the run that started at 15:02");
  });
  it("resumeAt takes the cut-off session's last event, else the run's start", () => {
    const ev = (ms: number) => ({ ts_ms: ms, kind: "dispatch", story: null, engine: null, detail: {} });
    const started = at(15, 2);
    // The replay holds the cut-off session's events: its last event is when it was cut off.
    expect(resumeAt(started, [ev(at(15, 3)), ev(at(15, 38)), ev(at(15, 20))])).toEqual({ ms: at(15, 38), cutOff: true });
    // No events at hand (another project's run, or an empty session): the run's start, said so.
    expect(resumeAt(started, [])).toEqual({ ms: started, cutOff: false });
  });
  it("shows the resume line only while resuming and the Start prepares here", () => {
    const cut = { ms: at(15, 38), cutOff: true };
    expect(resumeLine(cut, "preparing")).toBe("Resuming the run that was cut off at 15:38");
    expect(resumeLine({ ms: at(15, 2), cutOff: false }, "preparing")).toBe("Resuming the run that started at 15:02");
    // A Start the user began: no resume under way.
    expect(resumeLine(null, "preparing")).toBeNull();
    // The Start is over (running), stopping, ended, or the run is elsewhere.
    expect(resumeLine(cut, "running")).toBeNull();
    expect(resumeLine(cut, "halting")).toBeNull();
    expect(resumeLine(cut, "stopped")).toBeNull();
    expect(resumeLine(cut, null)).toBeNull();
  });
  it("stepRereads asks for the snapshot once, only while it is stale", () => {
    for (const mode of [null, undefined, "stopped", "halting"]) expect(stepRereads(mode, false)).toBe(true);
    expect(stepRereads("preparing", false)).toBe(false);
    expect(stepRereads("running", false)).toBe(false);
    // Already asked during this Start: never again.
    expect(stepRereads("stopped", true)).toBe(false);
  });
});

describe("startingText", () => {
  it("says Starting… before the first step, then the step and its time", () => {
    expect(startingText(null, 100_000)).toBe("Starting…");
    const t = startingText({ label: "Planning", detail: "Codex", since: 100_000 - 12_000 }, 100_000);
    expect(t.startsWith("Starting · Planning (Codex) · ")).toBe(true);
    expect(t).toBe(run({ runHere: true, mode: "preparing", step: { label: "Planning", detail: "Codex", since: 100_000 - 12_000 } }));
  });
});
