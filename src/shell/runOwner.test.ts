import { describe, it, expect } from "vitest";
import { ownsHere, claimClears, liveOwnerOf, replayOwner, hereMode, settleLeftRunning, type RunState } from "./runOwner";
import { componentRootOfStoryFile } from "./KanbanView";

describe("ownsHere", () => {
  it("is true only when the owner is the active project", () => {
    expect(ownsHere(1, 1)).toBe(true);
    expect(ownsHere(1, 2)).toBe(false);
    expect(ownsHere(null, 2)).toBe(false);
    expect(ownsHere(null, null)).toBe(false);
  });
});

describe("claimClears", () => {
  it("clears the old content only when another project owned it", () => {
    expect(claimClears(1, 2)).toBe(true);
    expect(claimClears(1, 1)).toBe(false);
    // Nothing was started from this window yet: what arrived belongs to the claimed run.
    expect(claimClears(null, 2)).toBe(false);
  });
});

describe("liveOwnerOf", () => {
  const done = { status: "done" };
  const running = { status: "running" };
  it("names the owner while a brief is generated or any cell is running", () => {
    expect(liveOwnerOf(3, true, [])).toBe(3);
    expect(liveOwnerOf(3, false, [done, running])).toBe(3);
  });
  it("is null when nothing runs or nobody owns the screen", () => {
    expect(liveOwnerOf(3, false, [done])).toBeNull();
    expect(liveOwnerOf(null, true, [running])).toBeNull();
  });
});

describe("settleLeftRunning", () => {
  // The cells as App holds them (before the per-run state is merged in).
  const cells = [
    { runId: "r1", status: "running" as const },                      // no event ever ended it
    { runId: "r2", status: "running" as const },                      // its checks are still settling
    { runId: "r3", status: "running" as const },                      // done
    { runId: "r4", status: "running" as const },                      // error
    { runId: "r5", status: "running" as const },                      // running per its state
    { status: "running" as const },                                   // no run id yet
  ];
  const m: Record<string, RunState> = {
    r2: { status: "running", checking: true, storyId: "S2" },
    r3: { status: "done", branch: "agent/S3", filesChanged: 2 },
    r4: { status: "error" },
    r5: { status: "running", storyId: "S5" },
  };

  it("settles every cell still running that is not checking, and nothing else", () => {
    const next = settleLeftRunning(m, cells);
    expect(next).toEqual({
      r1: { status: "idle" },
      r2: { status: "running", checking: true, storyId: "S2" },
      r3: { status: "done", branch: "agent/S3", filesChanged: 2 },
      r4: { status: "error" },
      r5: { status: "idle", storyId: "S5" },
    });
    expect(m.r5.status).toBe("running");
  });

  it("leaves a manual story run alone: it ends with its own done or error", () => {
    const next = settleLeftRunning(m, cells, new Set(["r1"]));
    expect(next.r1).toBeUndefined();
    expect(next.r5).toEqual({ status: "idle", storyId: "S5" });
  });

  it("returns the same map when nothing is left running", () => {
    const quiet: Record<string, RunState> = { r1: { status: "done" } };
    expect(settleLeftRunning(quiet, [{ runId: "r1", status: "running" }])).toBe(quiet);
    expect(settleLeftRunning(quiet, [])).toBe(quiet);
  });

  it("leaves no live owner once the stopped session's checks are settled too", () => {
    // settleChecks has turned r2 to done by the time this runs on `stopped`.
    const afterChecks: Record<string, RunState> = { ...m, r2: { status: "done", checking: false, storyId: "S2" } };
    const next = settleLeftRunning(afterChecks, cells);
    const merged = cells.map((c) => (c.runId && next[c.runId] ? { ...c, ...next[c.runId] } : c)).filter((c) => c.runId);
    expect(liveOwnerOf(3, false, merged)).toBeNull();
  });
});

describe("replayOwner", () => {
  it("is the resumed run's project whenever a crash is resumed, whoever resumes it", () => {
    expect(replayOwner(5, 2, true)).toBe(5);
    expect(replayOwner(5, 2, false)).toBe(5);
    expect(replayOwner(2, 2, false)).toBe(2);
  });
  it("is the replayed project only when something is replayed", () => {
    expect(replayOwner(null, 2, true)).toBe(2);
    expect(replayOwner(null, 2, false)).toBeNull();
  });
});

describe("hereMode", () => {
  it("is the session mode only where the run is this project's", () => {
    expect(hereMode(true, false, "running")).toBe("running");
    expect(hereMode(true, true, "stopped")).toBe("preparing");
    expect(hereMode(true, false, undefined)).toBeNull();
    expect(hereMode(false, false, "running")).toBeNull();
    expect(hereMode(false, true, "preparing")).toBeNull();
  });
});

describe("componentRootOfStoryFile", () => {
  it("reads the component root from a story file path", () => {
    expect(componentRootOfStoryFile("/r/app/.mezkaa/stories/S-1.md")).toBe("/r/app");
    expect(componentRootOfStoryFile("/r/app/.mezkaa/stories/feat/S-1.md")).toBe("/r/app");
    expect(componentRootOfStoryFile("C:\\r\\app\\.mezkaa\\stories\\S-1.md")).toBe("C:/r/app");
    expect(componentRootOfStoryFile("/r/app/S-1.md")).toBeUndefined();
  });
});
