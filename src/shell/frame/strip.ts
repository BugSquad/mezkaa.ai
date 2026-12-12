// Status-strip text, chips, dots and the detail popover. Pure.
import type { EnginePacing } from "../../types";
import { clockTime, elapsedText, engineName, type SessionEnd } from "../runScreen";
import { sessionActive } from "./run";

export type Dot = "red" | "green" | "grey";

export interface StripInput {
  runHere: boolean;
  mode: string | null;
  running: number;
  queued: number;
  step: { label: string; detail?: string | null; since: number } | null;
  nowMs: number;
  ended: SessionEnd | null;
  needs: number;
  counts: { done: number; total: number };
  waiting: string;
  notice: string;
  /** The notice is a task still running: the strip draws a spinner before it. */
  noticeBusy?: boolean;
}
export interface StripPart {
  kind: "run" | "needs" | "progress" | "wait" | "notice";
  text: string;
  /** The part's tooltip; only the stopping run part has one. */
  title?: string;
  /** A task is running (a notice, or the stopping run part), so a spinner shows. */
  busy?: boolean;
}

const FORCE_STOP_HINT = "Press Force stop to end the engines now";

/** The run button: label, tooltip, whether it stops, whether it is off. A Start in flight can always be cancelled, whatever `blocked` says. */
export function runButton(run: "idle" | "starting" | "running" | "stopping", blocked: string | null): { label: string; title: string; stop: boolean; disabled: boolean } {
  if (run === "stopping") return { label: "■ Force stop", title: "Stop now: ends the engines that are still working", stop: true, disabled: false };
  if (run === "running") return { label: "■ Stop", title: "Stop autopilot — let running agents finish, start nothing new", stop: true, disabled: false };
  if (run === "starting") return { label: "■ Stop", title: "Cancel this Start", stop: true, disabled: false };
  return { label: "▶ Run", title: blocked ?? "Play: start all ready tickets", stop: false, disabled: blocked !== null };
}

/** A Start in flight: its current step and how long that step has run, or "Starting…" before the first step. */
export function startingText(step: StripInput["step"], nowMs: number): string {
  if (!step) return "Starting…";
  const detail = step.detail ? ` (${step.detail})` : "";
  return `Starting · ${step.label}${detail} · ${elapsedText(step.since, nowMs)}`;
}

function activeText(i: Pick<StripInput, "mode" | "running" | "queued" | "step" | "nowMs">): string {
  if (i.mode === "preparing") return startingText(i.step, i.nowMs);
  if (i.mode === "halting") return i.running > 0 ? `Stopping · ${i.running} still working` : "Stopping · finishing up";
  const bits = [i.running > 0 ? `${i.running} working` : "", i.queued > 0 ? `${i.queued} queued` : ""].filter(Boolean);
  return bits.length ? bits.join(" · ") : "Running";
}

function endedText(e: SessionEnd | null): string {
  if (e?.reason === "drained") return "Last run finished";
  if (e?.reason === "stopped") return "Stopped by you";
  return "Idle";
}

const needsText = (n: number) => `${n} needs you`;

export function stripParts(i: StripInput): StripPart[] {
  const active = i.runHere && sessionActive(i.mode);
  const runPart: StripPart = { kind: "run", text: active ? activeText(i) : endedText(i.ended) };
  if (active && i.mode === "halting") {
    runPart.title = FORCE_STOP_HINT;
    runPart.busy = true;
  }
  const parts: StripPart[] = [runPart];
  if (i.needs > 0) parts.push({ kind: "needs", text: needsText(i.needs) });
  // The project's counted stories, running or not (design §5.4 item 3).
  if (i.counts.total > 0) parts.push({ kind: "progress", text: `${i.counts.done} of ${i.counts.total} done` });
  if (i.runHere && i.waiting) parts.push({ kind: "wait", text: i.waiting });
  if (i.notice) parts.push(i.noticeBusy ? { kind: "notice", text: i.notice, busy: true } : { kind: "notice", text: i.notice });
  return parts;
}

export interface RunView {
  group: number | null;
  mode: string | null;
  running: number;
  queued: number;
}
export interface Chip {
  id: number;
  name: string;
  tone: "red" | "green";
  text: string;
}

const hasRun = (id: number, run: RunView) => run.group === id && sessionActive(run.mode);

function chipFor(p: { id: number; name: string }, run: RunView, needs: Record<number, number>): Chip | null {
  const n = needs[p.id] ?? 0;
  const bits: string[] = [];
  if (hasRun(p.id, run)) bits.push(activeText({ mode: run.mode, running: run.running, queued: run.queued, step: null, nowMs: 0 }));
  if (n > 0) bits.push(needsText(n));
  if (!bits.length) return null;
  return { id: p.id, name: p.name, tone: n > 0 ? "red" : "green", text: bits.join(" · ") };
}

export function allChips(projects: { id: number; name: string }[], run: RunView, needs: Record<number, number>): Chip[] {
  return projects.map((p) => chipFor(p, run, needs)).filter((c): c is Chip => c !== null);
}

export function tabDot(id: number, run: RunView, needs: Record<number, number>): Dot {
  if ((needs[id] ?? 0) > 0) return "red";
  return hasRun(id, run) ? "green" : "grey";
}

export function dotTitle(dot: Dot, needs: number): string {
  if (dot === "red") return needs === 1 ? "1 thing needs you" : `${needs} things need you`;
  return dot === "green" ? "Running" : "Idle";
}

const two = (n: number) => String(n).padStart(2, "0");

/** When the crash auto-resume's line says the cut-off run was last seen: `cutOff`
 *  when the time is the cut-off session's last timeline event, else the run's
 *  start (`started_ms` of the crash marker). */
export interface ResumeAt {
  ms: number;
  cutOff: boolean;
}

/** The time for the resume line: the latest `ts_ms` of `events`, the cut-off
 *  session's events when the replay holds them, else `startedMs` (no events at
 *  hand: another project's run, or a session that recorded nothing). */
export function resumeAt(startedMs: number, events: readonly { ts_ms: number }[]): ResumeAt {
  if (events.length === 0) return { ms: startedMs, cutOff: false };
  // A fold, not Math.max(...), so a long session cannot overflow the call stack.
  return { ms: events.reduce((last, e) => Math.max(last, e.ts_ms), events[0].ts_ms), cutOff: true };
}

/** The crash auto-resume's line, its time as local HH:MM: "cut off at" the last
 *  event, or "started at" the run's start when no event was at hand. */
export function resumeText(at: ResumeAt): string {
  const d = new Date(at.ms);
  const hhmm = `${two(d.getHours())}:${two(d.getMinutes())}`;
  return at.cutOff ? `Resuming the run that was cut off at ${hhmm}` : `Resuming the run that started at ${hhmm}`;
}

/** The line under the strip while a resumed Start starts on this project: only
 *  while `resuming` is set (the crash auto-resume is in flight) and the mode
 *  here is `preparing`; null otherwise, so it never lingers or shows for a
 *  Start the user began. */
export function resumeLine(resuming: ResumeAt | null, mode: string | null): string | null {
  return resuming !== null && mode === "preparing" ? resumeText(resuming) : null;
}

/** A `start-progress` step arrived: re-read the run snapshot when the UI's copy
 *  is stale (not `preparing` or `running`, e.g. a Start the UI did not begin),
 *  once per Start (`asked`). */
export function stepRereads(mode: string | null | undefined, asked: boolean): boolean {
  return !asked && mode !== "preparing" && mode !== "running";
}

/** The start-refused line: the first reason, and how many more hide behind "(n more)". */
export function startRefusedText(errors: string[]): { first: string; more: number } | null {
  if (errors.length === 0) return null;
  return { first: `Run didn't start: ${errors[0]}`, more: errors.length - 1 };
}

/** The tab dots' counts: the needs, plus one on the active tab while its start is refused. */
export function dotCounts(needs: Record<number, number>, activeId: number | null, refused: boolean): Record<number, number> {
  if (activeId === null || !refused) return needs;
  return { ...needs, [activeId]: (needs[activeId] ?? 0) + 1 };
}

export function detailLines(i: { usd: number; roles: string | null; pacing: EnginePacing[]; runStartedMs: number | null; nowMs: number }): string[] {
  const lines = [`~$${i.usd.toFixed(2)} spent`];
  if (i.roles !== null) lines.push(i.roles);
  for (const p of i.pacing) {
    lines.push(`${engineName(p.engine)} ${p.state === "stopped" ? "stopped" : "slowed"} at ${p.percent}%, resets ${clockTime(p.until, i.nowMs)}`);
  }
  if (i.runStartedMs !== null) lines.push(`Started ${clockTime(i.runStartedMs / 1000, i.nowMs)}`);
  return lines;
}
