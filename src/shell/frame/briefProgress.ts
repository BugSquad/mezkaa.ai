// State and wording of one "Generate brief" run (three engine stages). Pure.
import type { BriefEvent } from "../../types";
import { engineName } from "../runScreen";

export type BriefStage = "primary" | "secondary" | "judge";

export type BriefRun = {
  path: string;
  startedMs: number;
  stage: BriefStage | null;
  engine: string;
  stageStartedMs: number | null;
};

export function startBriefRun(path: string, nowMs: number): BriefRun {
  return { path, startedMs: nowMs, stage: null, engine: "", stageStartedMs: null };
}

const isStage = (s: string): s is BriefStage => s === "primary" || s === "secondary" || s === "judge";

export function applyBriefEvent(run: BriefRun, ev: BriefEvent, nowMs: number): BriefRun {
  if (ev.path !== run.path || ev.status !== "started" || !isStage(ev.stage)) return run;
  return { ...run, stage: ev.stage, engine: ev.engine, stageStartedMs: nowMs };
}

export function stageNumber(stage: BriefStage): number {
  return stage === "primary" ? 1 : stage === "secondary" ? 2 : 3;
}

export function stageVerb(stage: BriefStage): string {
  return stage === "primary" ? "drafting" : stage === "secondary" ? "revising" : "merging";
}

/** "0:07", "4:12", "12:05". Never negative. */
export function elapsed(ms: number): string {
  const secs = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, "0")}`;
}

const capital = (s: string) => (s ? engineName(s) : s);

export function stripText(run: BriefRun, nowMs: number): string {
  const time = elapsed(nowMs - run.startedMs);
  if (!run.stage) return `Generating brief · starting · ${time}`;
  return `Generating brief · stage ${stageNumber(run.stage)} of 3 (${stageVerb(run.stage)}, ${capital(run.engine)}) · ${time}`;
}

export function buttonText(run: BriefRun): string {
  return run.stage ? `Generating… ${stageNumber(run.stage)} of 3` : "Generating…";
}

/** The Main Terminal line for a stage event; null for log lines. `clock` is HH:MM:SS. */
export function terminalLine(ev: BriefEvent, run: BriefRun, nowMs: number, clock: string): string | null {
  if (!isStage(ev.stage)) return null;
  const n = stageNumber(ev.stage);
  if (ev.status === "started") return `▶ Stage ${n} of 3: ${stageVerb(ev.stage)} (${capital(ev.engine)}) · started ${clock}`;
  if (ev.status === "finished") return `✓ Stage ${n} of 3 finished in ${elapsed(nowMs - (run.stageStartedMs ?? nowMs))}`;
  return null;
}
