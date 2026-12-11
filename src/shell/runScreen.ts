// Pure rules of the run screen (spec §6): the refresh kinds and poll of the
// needs counts, the Events tab's Decisions filter and the Working cards' phrase. No React,
// no invoke, so the rules stay independent of the views that render them.
import type { EnginePacing, JudgeEvent, Story, TimelineEvent } from "../types";

/** judge-progress kinds after which every project's notices are fetched again. */
export const NEEDS_YOU_REFRESH_KINDS = ["started", "stopped", "session_end", "parked", "pr_failed"];

/** judge-progress kinds that write a notice and are not in NEEDS_YOU_REFRESH_KINDS:
 *  only the notices are fetched again after them. */
export const NOTICE_REFRESH_KINDS = ["engine_paused", "red_base", "machine_paused", "pr_opened"];

/** How often the notices are polled while the window is open. */
export const NEEDS_YOU_POLL_MS = 30_000;

/** Statuses that count as done in "Running, X of Y done". */
const DONE_STATUSES = ["in_review", "ready_for_test", "done"];

/** Mirrors `roles::engine_label`: how an engine id is shown. */
export const ENGINE_LABEL: Record<string, string> = { claude: "Claude", codex: "Codex", agy: "Antigravity" };

/** "claude" → "Claude", "agy" → "Antigravity". */
export function engineName(engine?: string | null): string {
  const e = (engine ?? "").trim();
  return ENGINE_LABEL[e] ?? (e ? e[0].toUpperCase() + e.slice(1) : "Engine");
}

/** A Working card's phrase for one judge-progress event about its story, or
 *  null when the event does not change it. */
export function cardPhrase(p: JudgeEvent): string | null {
  switch (p.kind) {
    case "dispatch":
    case "fix":
      return `${engineName(p.engine)} coding`;
    case "review":
      return `${engineName(p.engine)} reviewing`;
    // `waiting` carries "<why>; waiting until HH:MM".
    case "waiting":
      return `waiting: ${(p.reason ?? "").replace("; waiting until ", " until ")}`;
    case "consult":
      return "Orchestrator unblocking";
    default:
      return null;
  }
}

/** Events after which a story's phrase no longer describes it: it parked,
 *  landed, or its review came back (a fix or a finalize follows). */
const PHRASE_CLEAR_KINDS = ["parked", "finalize", "ready_for_test", "verdict"];

/** The phrase map without `story`'s phrase (the same map when it has none). */
export function dropPhrase(m: Record<string, string>, story: string): Record<string, string> {
  if (!(story in m)) return m;
  const next = { ...m };
  delete next[story];
  return next;
}

/** The per-story phrase map after one judge-progress event: `started`
 *  clears every phrase, a phrased event sets its story's, and a park, a
 *  landing or a verdict drops its story's. */
export function nextPhrases(m: Record<string, string>, p: JudgeEvent): Record<string, string> {
  if (p.kind === "started") return {};
  if (!p.story) return m;
  if (PHRASE_CLEAR_KINDS.includes(p.kind)) return dropPhrase(m, p.story);
  const phrase = cardPhrase(p);
  if (!phrase || m[p.story] === phrase) return m;
  return { ...m, [p.story]: phrase };
}

/** The phrase map after a status event: a story leaving the Working column
 *  (a `story_status` other than `in_progress`) drops its phrase. A status
 *  event without a `story_status` (e.g. a multi-repo run's finish) says
 *  nothing about the column and keeps it. */
export function phrasesAfterStatus(m: Record<string, string>, story: string, status: string | null | undefined): Record<string, string> {
  const st = (status ?? "").trim();
  return st === "" || st === "in_progress" ? m : dropPhrase(m, story);
}

/** What the Orchestrator decided, by its real timeline kinds: the plan (with
 *  its order, grouping and splits), a rejected plan, forks and their rulings,
 *  consults, scope rulings, and the grants and repairs it applied (recorded
 *  as `recovery` lines starting "orchestrator:"). Per-agent noise and the
 *  keep-alive's own restarts and waits are left to the Agents tab. */
export function isDecisionEvent(e: TimelineEvent): boolean {
  switch (e.kind) {
    case "plan":
    case "plan_rejected":
    case "needs_decision":
    case "decision":
    case "consult":
    case "scope":
      return true;
    case "recovery": {
      const reason = (e.detail as { reason?: unknown }).reason;
      return typeof reason === "string" && reason.startsWith("orchestrator:");
    }
    default:
      return false;
  }
}

/** X and Y of "X of Y done". A split parent is replaced by its phases and is
 *  never done, and a backlog or excluded story is left out of the run, so
 *  neither is counted. */
export function doneCounts(stories: Story[]): { done: number; total: number } {
  const counted = stories.filter((s) => !["split", "backlog", "excluded"].includes((s.status ?? "").trim()));
  const done = counted.filter((s) => DONE_STATUSES.includes((s.status ?? "").trim())).length;
  return { done, total: counted.length };
}

/** How the newest session ended. */
export interface SessionEnd {
  reason: string;
  ts_ms: number;
}

/** The newest session's `session_end`, or null while it has none (still
 *  running, crashed, or no session yet). */
export function sessionEnd(events: TimelineEvent[]): SessionEnd | null {
  for (let i = events.length - 1; i >= 0; i--) {
    if (events[i].kind === "session_end") {
      const r = (events[i].detail as { reason?: unknown }).reason;
      return { reason: typeof r === "string" && r ? r : "stopped", ts_ms: events[i].ts_ms };
    }
  }
  return null;
}

const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const two = (n: number) => String(n).padStart(2, "0");

/** "15:00", or "Sat 15:00" when that is not today (local time). */
export function clockTime(unixSecs: number, nowMs: number): string {
  const d = new Date(unixSecs * 1000);
  const now = new Date(nowMs);
  const hm = `${two(d.getHours())}:${two(d.getMinutes())}`;
  const today = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  return today ? hm : `${DAYS[d.getDay()]} ${hm}`;
}

/** "0:42", "12:05". Never negative. */
export function elapsedText(sinceUnixSecs: number, nowMs: number): string {
  const secs = Math.max(0, Math.floor(nowMs / 1000 - sinceUnixSecs));
  return `${Math.floor(secs / 60)}:${two(secs % 60)}`;
}

/** The engines still waiting: stopped, with a reset time still ahead of `nowMs`. */
export function waitingEngines(pacing: EnginePacing[] | undefined, nowMs: number): EnginePacing[] {
  return (pacing ?? []).filter((p) => p.state === "stopped" && p.until * 1000 > nowMs);
}

/** "claude waits for its usage limit until 15:00", engines joined with " · "; "" when none is waiting. */
export function pacingText(pacing: EnginePacing[] | undefined, nowMs: number): string {
  return waitingEngines(pacing, nowMs)
    .map((p) => `${p.engine} waits for its usage limit until ${clockTime(p.until, nowMs)}`)
    .join(" · ");
}

/** A park reason without its ". Why: " and ". Attempts: " parts. */
export function parkHead(reason: string): string {
  const cuts = [". Attempts: ", ". Why: "].map((m) => reason.indexOf(m)).filter((i) => i >= 0);
  return cuts.length ? reason.slice(0, Math.min(...cuts)) : reason;
}
