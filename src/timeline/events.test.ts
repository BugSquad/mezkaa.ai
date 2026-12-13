import { describe, it, expect } from "vitest";
import {
  ALL_RUNS_LIMIT, dayOf, filterRows, liveRunId, rowsOf, runEndText, runLabel, runsForAll,
  reloadsOnProgress, showsOf, ticketPrefix, ticketsIn, trustedLinks, type Row,
} from "./events";
import type { RunInfo, TimelineEvent } from "../types";

function ev(kind: string, detail: Record<string, unknown> = {}, story: string | null = null, ts_ms = 1000): TimelineEvent {
  return { ts_ms, kind, story, engine: "claude", detail };
}
function run(id: string, over: Partial<RunInfo> = {}): RunInfo {
  return { id, started_ms: 1000, last_ms: 2000, end: "drained", events: 3, ...over };
}
function row(over: Partial<Row>): Row {
  return { key: "r:0", ts_ms: 1, text: "t", kind: "dispatch", story: null, report: null, url: null, show: [], ...over };
}

// A timeline line whose `detail` is `null` (or not an object) still deserializes in the core.
const bare = (kind: string, story: string | null = "S-1", detail: unknown = null): TimelineEvent =>
  ({ ts_ms: 1000, kind, story, engine: "claude", detail } as unknown as TimelineEvent);

describe("rowsOf plugins line", () => {
  it("turns the plugin list into a count with the names as title", () => {
    const [r] = rowsOf([ev("preflight", { reason: "ℹ plugins: superpowers, codex, figma" })], "r1");
    expect(r.text).toBe("ℹ 3 Claude plugins");
    expect(r.title).toBe("superpowers, codex, figma");
    const [one] = rowsOf([ev("preflight", { reason: "ℹ plugins: figma" })], "r1");
    expect(one.text).toBe("ℹ 1 Claude plugin");
  });
  it("leaves other pre-flight lines alone", () => {
    const [r] = rowsOf([ev("preflight", { reason: "ℹ Roles: a, b" })], "r1");
    expect(r.text).toBe("ℹ Roles: a, b");
    expect(r.title).toBeUndefined();
  });
});

describe("rowsOf", () => {
  it("reads a null or non-object detail as empty instead of throwing", () => {
    const kinds = ["session_end", "recovery", "dispatch", "start_step", "pr_opened", "incident", "agent_error", "halt", "engine_paced"];
    const rows = rowsOf([...kinds.map((k) => bare(k)), bare("dispatch", "S-2", "text"), bare("dispatch", "S-3", 7)], "r1");
    expect(rows.find((r) => r.kind === "session_end")?.text).toBe("■ session ended (stopped)");
    expect(rows.find((r) => r.kind === "start_step")?.text).toBe("Start ·  · 0s");
    expect(rows.find((r) => r.kind === "pr_opened")?.url).toBeNull();
    expect(rows.every((r) => r.report === null)).toBe(true);
    const dispatches = rows.filter((r) => r.kind === "dispatch");
    expect(dispatches.map((r) => r.story)).toEqual(["S-1", "S-2", "S-3"]);
    expect(dispatches.every((r) => r.text.startsWith(`dispatch ${r.story} → `))).toBe(true);
  });
  it("keeps file order and drops kinds without a line", () => {
    const rows = rowsOf([ev("dispatch", { engine: "claude" }, "S-1"), ev("agent_status"), ev("dispatch", { engine: "codex" }, "S-2")], "r1");
    expect(rows.map((r) => r.text)).toEqual(["dispatch S-1 → claude", "dispatch S-2 → codex"]);
    expect(rows.map((r) => r.key)).toEqual(["r1:0", "r1:2"]);
  });
  it("shows a Start step with its seconds and no clock time", () => {
    const [r] = rowsOf([ev("start_step", { label: "Pre-flight", secs: 12 }, null, 12000)], "r1");
    expect(r.text).toBe("Start · Pre-flight · 12s");
    expect(r.ts_ms).toBeNull();
  });
  it("carries the report path and the PR link", () => {
    const rows = rowsOf([
      ev("incident", { reason: "x", path: "/p/report.md" }, "S-1"),
      ev("pr_opened", { feature: "f", reason: "repo", url: "https://github.com/a/b/pull/1" }),
    ], "r1");
    expect(rows[0].report).toBe("/p/report.md");
    expect(rows[0].url).toBeNull();
    expect(rows[1].url).toBe("https://github.com/a/b/pull/1");
    expect(rows[1].report).toBeNull();
  });
});

describe("showsOf", () => {
  it("reads a null detail as empty instead of throwing", () => {
    expect(showsOf(bare("recovery"))).toEqual(["problems"]);
    expect(showsOf(bare("halt"))).toEqual(["problems"]);
    expect(showsOf(bare("engine_paced"))).toEqual([]);
    expect(showsOf(bare("pr_failed", null, "x"))).toEqual(["problems", "prs"]);
  });
  it("sorts kinds into Decisions, Problems and PRs", () => {
    expect(showsOf(ev("decision", { verdict: "x" }, "S-1"))).toEqual(["decisions"]);
    const f = showsOf(ev("pr_failed"));
    expect(f).toContain("problems");
    expect(f).toContain("prs");
    expect(showsOf(ev("halt", { reason: "drained" }))).toEqual([]);
    expect(showsOf(ev("halt", { reason: "stopped" }))).toEqual([]);
    expect(showsOf(ev("halt", { reason: "wall_clock" }))).toEqual(["problems"]);
    expect(showsOf(ev("engine_paced", { verdict: "normal" }))).toEqual([]);
    expect(showsOf(ev("engine_paced", { verdict: "slowed" }))).toEqual(["problems"]);
    expect(showsOf(ev("dispatch"))).toEqual([]);
  });
});

describe("filterRows", () => {
  it("applies both filters together", () => {
    const rows = [
      row({ key: "a", story: "S-1", show: ["problems"] }),
      row({ key: "b", story: "S-2", show: ["problems"] }),
      row({ key: "c", story: "S-1", show: [] }),
    ];
    expect(filterRows(rows, "all", null).length).toBe(3);
    expect(filterRows(rows, "problems", null).map((r) => r.key)).toEqual(["a", "b"]);
    expect(filterRows(rows, "all", "S-1").map((r) => r.key)).toEqual(["a", "c"]);
    expect(filterRows(rows, "problems", "S-1").map((r) => r.key)).toEqual(["a"]);
  });
});

describe("ticketsIn", () => {
  it("sorts STORY-9 before STORY-10", () => {
    const rows = [row({ story: "STORY-10" }), row({ story: "STORY-9" }), row({ story: "STORY-10" }), row({ story: null })];
    expect(ticketsIn(rows)).toEqual(["STORY-9", "STORY-10"]);
  });
});

describe("ticketPrefix", () => {
  it("is the ticket only when the line starts with it", () => {
    expect(ticketPrefix(row({ story: "S-1", text: "S-1 → parked" }))).toBe("S-1");
    expect(ticketPrefix(row({ story: "S-1", text: "S-10 → parked" }))).toBeNull();
    expect(ticketPrefix(row({ story: "S-1", text: "dispatch S-1 → x" }))).toBeNull();
    expect(ticketPrefix(row({ story: null, text: "S-1 x" }))).toBeNull();
  });
});

describe("liveRunId", () => {
  it("is the newest run only while this project runs and it has no end", () => {
    const runs = [run("b", { end: null }), run("a")];
    expect(liveRunId(runs, true)).toBe("b");
    expect(liveRunId(runs, false)).toBeNull();
    expect(liveRunId([run("b"), run("a")], true)).toBeNull();
    expect(liveRunId([], true)).toBeNull();
  });
});

describe("runEndText", () => {
  it("covers running, finished, stopped by you, a limit and an unexpected end", () => {
    expect(runEndText(run("a", { end: null }), true)).toBe("running");
    expect(runEndText(run("a", { end: "drained" }), false)).toBe("finished");
    expect(runEndText(run("a", { end: "stopped" }), false)).toBe("stopped by you");
    expect(runEndText(run("a", { end: "wall_clock" }), false)).toBe("stopped: time limit");
    expect(runEndText(run("a", { end: null }), false)).toBe("ended unexpectedly");
  });
});

describe("runLabel", () => {
  it("shows the start time and end text", () => {
    const t = new Date(2026, 10, 19, 2, 59).getTime();
    expect(runLabel(run("a", { started_ms: t }), false)).toBe("19 Nov 02:59 · finished");
    expect(dayOf(t)).toBe("19 Nov");
  });
  it("shows no date for a run with no start time", () => {
    expect(runLabel(run("a", { started_ms: null }), false)).toBe("finished");
  });
});

describe("runsForAll", () => {
  it("takes the newest thirty, oldest first", () => {
    const runs = Array.from({ length: 35 }, (_, i) => run(`r${i}`)); // newest first
    const out = runsForAll(runs);
    expect(out.length).toBe(ALL_RUNS_LIMIT);
    expect(out[0].id).toBe("r29");
    expect(out[out.length - 1].id).toBe("r0");
  });
});

describe("trustedLinks", () => {
  it("ignores rows without a link and compares without case", () => {
    const s = trustedLinks([{ rows: [{ url: "https://GitHub.com/A/b/pull/1" }, { url: null }] }, { rows: [] }]);
    expect(s.size).toBe(1);
    expect(s.has("https://github.com/a/b/pull/1")).toBe(true);
  });
});

describe("reloadsOnProgress", () => {
  it("reloads while this project owns the run, even before the run list shows it", () => {
    expect(reloadsOnProgress(true)).toBe(true);
    expect(reloadsOnProgress(false)).toBe(false);
  });

  it("names the four feedback kinds and files them under prs", () => {
    const cases: [TimelineEvent, string][] = [
      [ev("comments_found", { feature: "Sort", count: 3 }), "New PR comments · Sort"],
      [ev("feedback_sent", { feature: "Sort", round: 2, points: { app: 1 } }, "STORY-9"), "Feedback sent · Sort · round 2"],
      [ev("feedback_posted", { feature: "Sort", round: 2 }, "STORY-9"), "Feedback summary posted · Sort · round 2"],
      [ev("feedback_dropped", { feature: "Sort", round: 2 }, "STORY-9"), "Feedback round dropped · Sort · round 2"],
    ];
    for (const [e, text] of cases) {
      const [r] = rowsOf([e], "r1");
      expect(r.text).toBe(text);
      expect(r.show).toEqual(["prs"]);
    }
    expect(rowsOf([ev("feedback_sent", {}, "S-1")], "r1")[0].text).toBe("Feedback sent");
  });
});

describe("terminal plugins line", () => {
  it("prints a count with no names", async () => {
    const { renderJudgeLine } = await import("../shell/judgeLines");
    expect(renderJudgeLine({ kind: "preflight", reason: "ℹ plugins: superpowers, codex" } as never)).toBe("ℹ 2 Claude plugins");
    expect(renderJudgeLine({ kind: "preflight", reason: "ℹ Roles: a, b" } as never)).toBe("ℹ Roles: a, b");
  });
});
