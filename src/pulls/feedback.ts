// The Feedback block of a PR's card: plain rules and copy (no React, no invoke).
import { hhmm } from "../notices/notices";
import type { FeedbackCard, PointView, RoundView } from "../types";

export const POINT_TEXT_MAX = 2000;
export const SHOTS_PER_POINT = 3;

const MIN_MS = 60_000;

/** When GitHub was last reached for the card's PRs, as the block's grey line says it. */
export function checkedText(card: FeedbackCard, nowMs: number): string {
  if (!card.asked) return "not asked in the test copy";
  const at = card.checked_ms;
  if (card.check_error !== null) {
    return at === null
      ? "GitHub could not be reached"
      : `GitHub could not be reached, last checked ${hhmm(at)}`;
  }
  if (at === null) return "not checked yet";
  const age = nowMs - at;
  if (age < MIN_MS) return "checked just now";
  if (age < 60 * MIN_MS) return `checked ${Math.floor(age / MIN_MS)} min ago`;
  return `checked at ${hhmm(at)}`;
}

/** Who a point is from. The component follows only when the card has several. */
export function pointWho(p: PointView, manyComponents: boolean): string {
  if (p.source === "app") return "you";
  const who = `${p.author}${p.bot ? " · bot" : ""} · GitHub`;
  return manyComponents ? `${who} · ${p.component}` : who;
}

/** Whether the card's points (new, ignored and those in rounds) come from more than one component. */
export function manyComponents(card: FeedbackCard): boolean {
  const seen = new Set<string>();
  const all = [...card.new_points, ...card.ignored, ...card.rounds.flatMap((r) => r.points)];
  for (const p of all) if (p.component !== "") seen.add(p.component);
  return seen.size > 1;
}

export function pointWhere(p: PointView): string | null {
  if (p.path === null) return null;
  return p.line === null ? p.path : `${p.path}:${p.line}`;
}

const ROUND_STATES: Record<string, string> = {
  waiting: "waiting for the current run",
  working: "working",
  parked: "parked",
  in_pr: "in the PR",
  dropped: "dropped",
};

/** The label over a reply's earlier thread text. */
export const EARLIER_LABEL = "Earlier in this thread";

/** A reply's earlier thread text (the comments of its thread that were sent before), or none. */
export function pointContext(p: PointView): string | null {
  return p.context !== null && p.context.trim() !== "" ? p.context : null;
}

export function roundLine(r: RoundView): string {
  let state = ROUND_STATES[r.state];
  if (state === undefined) {
    const base = r.state === "not_started" ? "not started" : r.state === "not_delivered" ? "not delivered" : r.state;
    state = r.reason ? `${base}: ${r.reason}` : base;
  }
  const k = r.points.length;
  return `Round ${r.n} · ${state} · ${r.ticket} · ${k} ${k === 1 ? "point" : "points"}`;
}

const ticked = (card: FeedbackCard): number => card.new_points.filter((p) => p.ticked).length;

export const sendLabel = (card: FeedbackCard): string => `Send feedback (${ticked(card)})`;

export function sendOff(card: FeedbackCard): string | null {
  if (card.send_refused !== null) return card.send_refused;
  return ticked(card) === 0 ? "Tick at least one point." : null;
}

export function closedLine(card: FeedbackCard): string | null {
  return card.closed === null ? null : `This PR is ${card.closed}. Feedback is closed.`;
}

/** Why a typed point cannot be added yet (the core counts the trimmed text in code points). */
export function addRefusal(text: string, shots: number): string | null {
  const t = text.trim();
  if (t === "") return "Write what is wrong first.";
  if ([...t].length > POINT_TEXT_MAX) return "A point can be at most 2,000 characters.";
  if (shots > SHOTS_PER_POINT) return SHOTS_LIMIT_LINE;
  return null;
}

export const SHOT_MAX_BYTES = 5 * 1024 * 1024;
export const SHOT_TOO_BIG = "A screenshot can be at most 5 MB.";

/** Rounds newest first (the core's order is not relied on). */
export function roundsNewestFirst(rounds: RoundView[]): RoundView[] {
  return [...rounds].sort((a, b) => b.n - a.n);
}

/** The ids of the new points the card lists: what Send names as "shown". */
export function shownIds(card: FeedbackCard): string[] {
  return card.new_points.map((p) => p.id);
}

/** The one button a round offers: Start now when not started, Open notification when parked. */
export function roundAction(r: RoundView): "start" | "notification" | null {
  if (r.state === "not_started") return "start";
  if (r.state === "parked") return "notification";
  return null;
}

/** The Notifications need a parked round's ticket stands behind. */
export const parkedNeedId = (ticket: string): string => `need:parked:${ticket}`;

/** Whether a dropped position (physical pixels) lies inside a box in CSS pixels. */
export function dropInside(pos: { x: number; y: number }, dpr: number, box: { left: number; top: number; right: number; bottom: number }): boolean {
  const x = pos.x / dpr;
  const y = pos.y / dpr;
  return x >= box.left && x <= box.right && y >= box.top && y <= box.bottom;
}

export type Fate = "apply" | "reload" | "drop";

/** Answers to numbered requests: only one newer than every applied answer is applied.
 *  `offer` says what to do with an answer: a stale command answer asks for a reload
 *  (the stored state is then shown), a stale list answer is dropped. */
export function createSequencer(): { next: () => number; accept: (n: number) => boolean; offer: (n: number, kind: "command" | "list") => Fate } {
  let issued = 0;
  let applied = 0;
  const accept = (n: number): boolean => {
    if (n <= applied) return false;
    applied = n;
    return true;
  };
  return {
    next: () => ++issued,
    accept,
    offer: (n, kind) => (accept(n) ? "apply" : kind === "command" ? "reload" : "drop"),
  };
}

/** How many of `wanted` new screenshots fit beside those staged and those in flight. */
export function shotRoom(staged: number, inFlight: number, wanted: number): { take: number; refused: boolean } {
  const room = Math.max(0, SHOTS_PER_POINT - staged - inFlight);
  const take = Math.min(room, wanted);
  return { take, refused: take < wanted };
}

export const SHOTS_LIMIT_LINE = "A point takes at most 3 screenshots.";
export const STAGING_LINE = "Wait for the screenshot to finish loading.";
export const INCLUDE_LABEL = "Include";
export const SHOW_LESS = "Show less";
export const SHOW_IN_FULL = "Show in full";
export const CHOOSE_SHOT = "Choose a screenshot";
export const removeLabel = (name: string): string => `Remove ${name}`;
export const ADDING_LINE = "Wait for the point to finish adding.";
