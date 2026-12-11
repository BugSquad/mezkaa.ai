// Usage meter rows for the status strip. Pure.
import type { EnginePacing, EngineRoles, EngineUsage } from "../../types";
import { clockTime, engineName, ENGINE_LABEL } from "../runScreen";

export { ENGINE_LABEL };

export interface MeterRow {
  engine: string;
  label: string;
  percent: number | null;
  tone: "neutral" | "amber" | "red";
  title: string;
}

const ORDER = ["claude", "codex", "agy"];
const rank = (e: string) => {
  const i = ORDER.indexOf(e);
  return i < 0 ? ORDER.length : i;
};

// The engines the roles name; Mohawer counts as its engine, an empty one being
// Claude. When no other role names an engine, Claude and Codex.
function meterEngines(roles: EngineRoles | null): string[] {
  const named = roles ? [roles.orchestrator, roles.munazir, ...roles.implementers, ...roles.reviewers] : [];
  const set = new Set(named.map((e) => e.trim()).filter((e) => e !== ""));
  if (roles && set.size) set.add(roles.mohawer.trim() || "claude");
  const engines = set.size ? [...set] : ["claude", "codex"];
  return engines.sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
}

export function meterRows(roles: EngineRoles | null, usage: EngineUsage[], pacing: EnginePacing[], nowMs: number): MeterRow[] {
  return meterEngines(roles).map((engine) => {
    const label = engineName(engine);
    const u = usage.find((x) => x.engine === engine && x.until * 1000 > nowMs);
    const p = pacing.find((x) => x.engine === engine);
    const tone: MeterRow["tone"] = p?.state === "stopped" ? "red" : p?.state === "slowed" ? "amber" : "neutral";
    if (u) {
      return {
        engine,
        label,
        percent: Math.round(u.fraction * 100),
        tone,
        title: `as of ${clockTime(u.observed_at, nowMs)} · resets ${clockTime(u.until, nowMs)}`,
      };
    }
    return {
      engine,
      label,
      percent: null,
      tone,
      title:
        engine === "claude"
          ? "No reading yet. It shows after Claude's next run."
          : engine === "agy"
            ? `${label} reports tokens, not a usage percent.`
            : `${label} does not report its usage.`,
    };
  });
}
