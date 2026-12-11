import { describe, it, expect } from "vitest";
import { meterRows } from "./meters";

const roles = { orchestrator: "codex", munazir: "claude", bahes: "", naqed: "", mohawer: "", implementers: ["claude"], reviewers: ["codex"] };
const reading = { engine: "claude", fraction: 0.404, until: 2000, observed_at: 900 };

describe("meterRows", () => {
  it("shows a reading as a percent and others as no reading", () => {
    const rows = meterRows(roles, [reading], [], 1_000_000);
    expect(rows.map((r) => [r.engine, r.label, r.percent, r.tone])).toEqual([["claude", "Claude", 40, "neutral"], ["codex", "Codex", null, "neutral"]]);
    expect(rows[0].title).toMatch(/^as of .+ · resets .+$/);
    expect(rows[1].title).toBe("Codex does not report its usage.");
  });
  it("colours by pacing", () => {
    expect(meterRows(roles, [reading], [{ engine: "claude", state: "slowed", percent: 82, until: 2000 }], 1_000_000)[0].tone).toBe("amber");
    expect(meterRows(roles, [reading], [{ engine: "claude", state: "stopped", percent: 99, until: 2000 }], 1_000_000)[0].tone).toBe("red");
  });
  it("ignores a reading whose reset time has passed", () => {
    const stale = meterRows(roles, [reading], [], 2_000_001);
    expect([stale[0].percent, stale[0].title]).toEqual([null, "No reading yet. It shows after Claude's next run."]);
  });
  it("picks and orders engines from roles", () => {
    const none = { orchestrator: "", munazir: "", bahes: "", naqed: "", mohawer: "", implementers: [], reviewers: [] };
    expect(meterRows(none, [], [], 1).map((r) => r.engine)).toEqual(["claude", "codex"]);
    expect(meterRows(null, [], [], 1).map((r) => r.engine)).toEqual(["claude", "codex"]);
    expect(meterRows({ ...none, reviewers: ["agy", "claude"] }, [], [], 1).map((r) => r.engine)).toEqual(["claude", "agy"]);
  });
  it("counts Mohawer's engine", () => {
    const all = { orchestrator: "claude", munazir: "claude", bahes: "", naqed: "", mohawer: "codex", implementers: ["claude"], reviewers: ["claude"] };
    expect(meterRows(all, [], [], 1).map((r) => r.engine)).toEqual(["claude", "codex"]);
  });
  it("counts Claude for an empty Mohawer, since empty means Claude", () => {
    const codexOnly = { orchestrator: "codex", munazir: "codex", bahes: "", naqed: "", mohawer: "", implementers: ["codex"], reviewers: ["codex"] };
    expect(meterRows(codexOnly, [], [], 1).map((r) => r.engine)).toEqual(["claude", "codex"]);
    expect(meterRows({ ...codexOnly, bahes: "", naqed: "", mohawer: "  " }, [], [], 1).map((r) => r.engine)).toEqual(["claude", "codex"]);
    expect(meterRows({ ...codexOnly, bahes: "", naqed: "", mohawer: "codex" }, [], [], 1).map((r) => r.engine)).toEqual(["codex"]);
  });
  it("keeps the fallback when no other role names an engine", () => {
    const none = { orchestrator: "", munazir: "", bahes: "", naqed: "", mohawer: "codex", implementers: [], reviewers: [] };
    expect(meterRows(none, [], [], 1).map((r) => r.engine)).toEqual(["claude", "codex"]);
  });
  it("orders_claude_codex_agy", () => {
    const all = { orchestrator: "agy", munazir: "codex", bahes: "", naqed: "", mohawer: "claude", implementers: ["agy"], reviewers: ["claude"] };
    expect(meterRows(all, [], [], 1).map((r) => [r.engine, r.label])).toEqual([["claude", "Claude"], ["codex", "Codex"], ["agy", "Antigravity"]]);
  });
  it("agy_shows_tokens_not_cost", () => {
    const only = { orchestrator: "agy", munazir: "agy", bahes: "", naqed: "", mohawer: "agy", implementers: ["agy"], reviewers: ["agy"] };
    const [row] = meterRows(only, [], [], 1);
    expect(row.percent).toBeNull();
    expect(row.title).toMatch(/tokens/);
    expect(row.title).not.toMatch(/cost/i);
    expect(meterRows(roles, [], [], 1)[1].title).toBe("Codex does not report its usage.");
  });
});
