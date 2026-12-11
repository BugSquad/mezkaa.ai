// The Notifications side of Chat: plain rules (no React) for the list, the
// badge, the detail buttons and the time text. Spec §6.
import type { AnswerKind, Notice, Notices } from "../types";
import { engineName } from "../shell/runScreen";

export type { AnswerKind };

export interface NoticeRow {
  projectId: number;
  projectName: string | null; // set only on the All tab
  notice: Notice;
}

export type Tab = "all" | number;
export type Groups = { needs: NoticeRow[]; earlier: NoticeRow[] };
export type ButtonId = "ticket" | "again" | "report" | "summary" | "timeline" | "settings" | "pr" | "pulls" | "roadmap";

export const EARLIER_LIMIT = 100;

const ids = (by: Record<number, Notices>): number[] =>
  Object.keys(by).map(Number).sort((a, b) => a - b);

export function rowsFor(tab: Tab, byProject: Record<number, Notices>, names: Record<number, string>): Groups {
  const one = (id: number, withName: boolean): Groups => {
    const n = byProject[id] ?? { needs: [], earlier: [] };
    const mk = (notice: Notice): NoticeRow => ({ projectId: id, projectName: withName ? (names[id] ?? null) : null, notice });
    return { needs: n.needs.map(mk), earlier: n.earlier.map(mk) };
  };
  if (tab !== "all") return one(tab, false);
  const needs: NoticeRow[] = [];
  let earlier: NoticeRow[] = [];
  for (const id of ids(byProject)) {
    const g = one(id, true);
    needs.push(...g.needs);
    earlier = earlier.concat(g.earlier);
  }
  const t = (r: NoticeRow) => r.notice.ts_ms ?? Number.NEGATIVE_INFINITY;
  earlier = earlier
    .map((r, i) => ({ r, i }))
    .sort((a, b) => t(b.r) - t(a.r) || a.i - b.i)
    .map((x) => x.r);
  return { needs, earlier };
}

export const rowKey = (r: NoticeRow): string => `${r.projectId}:${r.notice.id}`;

export function badgeFor(tab: Tab, byProject: Record<number, Notices>): { count: number; tone: "red" | "grey" } | null {
  const list = tab === "all" ? ids(byProject) : [tab];
  let needs = 0;
  let unread = 0;
  for (const id of list) {
    const n = byProject[id];
    if (!n) continue;
    needs += n.needs.length;
    unread += n.earlier.filter((e) => e.unread).length;
  }
  if (needs > 0) return { count: needs, tone: "red" };
  if (unread > 0) return { count: unread, tone: "grey" };
  return null;
}

export function needsCounts(byProject: Record<number, Notices>): Record<number, number> {
  const out: Record<number, number> = {};
  for (const id of ids(byProject)) out[id] = byProject[id].needs.length;
  return out;
}

/** The previous lists with this round's answers: a project whose call failed keeps its
 *  previous entry; a project no longer in `ids` drops out. */
export function mergeNotices(
  prev: Record<number, Notices>,
  ids: number[],
  results: PromiseSettledResult<Notices>[],
): Record<number, Notices> {
  const out: Record<number, Notices> = {};
  ids.forEach((id, i) => {
    const r = results[i];
    if (r?.status === "fulfilled") out[id] = r.value;
    else if (id in prev) out[id] = prev[id];
  });
  return out;
}

export function chosenRow(rows: Groups, key: string | null): NoticeRow | null {
  if (key === null) return null;
  return rows.needs.find((r) => rowKey(r) === key) ?? rows.earlier.find((r) => rowKey(r) === key) ?? null;
}

export const firstChoice = (rows: Groups): string | null => (rows.needs.length > 0 ? rowKey(rows.needs[0]) : null);

/** The entry the detail shows: the chosen key's row; when that key does not
 *  resolve (the need just cleared, or it was asked for before it loaded), the
 *  first need; null ("Nothing needs you.") only when there is no need to show. */
export function detailRow(rows: Groups, key: string | null): NoticeRow | null {
  return chosenRow(rows, key) ?? rows.needs[0] ?? null;
}

export function buttonsFor(n: Notice): { id: ButtonId; label: string; disabled: string | null }[] {
  const out: { id: ButtonId; label: string; disabled: string | null }[] = [];
  const add = (id: ButtonId, label: string, disabled: string | null = null) => out.push({ id, label, disabled });
  switch (n.kind) {
    case "parked":
      if (n.story_file) add("ticket", "Open ticket");
      if (n.report) add("report", "Open report");
      break;
    case "run_stopped":
      if (n.report) add("report", "Open report");
      if (n.session) add("timeline", "Open timeline");
      if (n.can_start_again) add("again", "Start again");
      // A login stop says "login" in its title (a need) or its reason (a stored notice).
      if (/login/i.test(n.title) || /login/i.test(n.reason)) add("settings", "Open Settings");
      break;
    case "pr_failed":
      if (n.report) add("report", "Open report");
      add("pulls", "Open pull requests");
      break;
    case "pr_ready":
      if (n.url) add("pr", "Open PR");
      add("pulls", "Open pull requests");
      break;
    case "pr_comments":
      if (n.url) add("pr", "Open PR");
      add("pulls", "Open pull requests");
      break;
    case "run_finished":
      if (n.report) add("summary", "Open summary");
      if (n.session) add("timeline", "Open timeline");
      break;
    case "engines_login":
      add("settings", "Open Settings");
      break;
    case "roadmap_understanding":
    case "roadmap_ready":
    case "roadmap_tickets":
    case "roadmap_stopped":
      add("roadmap", "Open roadmap");
      break;
    default:
      break;
  }
  return out;
}

const capital = (s: string): string => engineName(s);

/** The wording of an answer (the Rust `answers::label`). */
export function answerLabel(k: AnswerKind, note = false): string {
  switch (k.kind) {
    case "retry":
      return note ? "Try again with a note" : "Try again";
    case "allow":
      return "Allow once";
    case "engine":
      return `Use ${capital(k.engine)} instead`;
  }
}

/** The answers a notice offers, as buttons, in the order it offers them. None
 *  for a ticket that waits for another, an answered one, or one that offers nothing. */
export function answerButtons(n: Notice): { kind: AnswerKind; label: string }[] {
  if (n.waits_for.length > 0 || n.answered !== null) return [];
  return n.offer_kinds.map((kind) => ({ kind, label: answerLabel(kind) }));
}

/** "Answered: Try again with a note · Telegram · 08:12" (a stopped run's
 *  "Start again": "Started again · App · 08:12"), or null when not answered. */
export function answeredLine(n: Notice, hhmm: (ms: number) => string): string | null {
  const a = n.answered;
  if (!a) return null;
  const from = a.from === "telegram" ? "Telegram" : "App";
  const what = n.kind === "run_stopped" ? "Started again" : `Answered: ${answerLabel(a.kind, a.note !== null && a.note !== "")}`;
  return `${what} \u00b7 ${from} \u00b7 ${hhmm(a.ts_ms)}`;
}

export const NOTE_LIMIT = 2000;

/** The note box's text as a note: trimmed, none when blank, an error when over
 *  2,000 characters (code points, as the core counts them, not UTF-16 units). */
export function answerNote(text: string): { note: string | null; error: string | null } {
  const t = text.trim();
  if (t === "") return { note: null, error: null };
  if ([...t].length > NOTE_LIMIT) return { note: null, error: "The note is too long (2,000 characters at most)." };
  return { note: t, error: null };
}

/** A result line of an answer, keyed by the notice it names (project and stored id). */
export const answerKey = (projectId: number, storedId: string): string => `${projectId}:${storedId}`;

/** The result lines under a row's buttons, oldest first (newest last). */
export function linesFor(lines: Record<string, string[]>, r: NoticeRow): string[] {
  return r.notice.stored_ids.flatMap((id) => lines[answerKey(r.projectId, id)] ?? []);
}

/** The key of the need of ticket `storyId` in `projectId`, or null when the list has none. */
export function needKeyFor(rows: Groups, projectId: number, storyId: string): string | null {
  const key = answerKey(projectId, `need:parked:${storyId}`);
  return rows.needs.some((r) => rowKey(r) === key) ? key : null;
}

export const shownEarlier = (rows: NoticeRow[], showAll: boolean): NoticeRow[] =>
  showAll ? rows : rows.slice(0, EARLIER_LIMIT);

export function unreadIds(rows: NoticeRow[]): Record<number, string[]> {
  const out: Record<number, string[]> = {};
  for (const r of rows) {
    if (!r.notice.unread) continue;
    (out[r.projectId] ??= []).push(...r.notice.stored_ids);
  }
  return out;
}

export const canDismiss = (n: Notice): boolean => n.dismiss_key !== null;

/** The dismissable Needs-you rows' keys and stored notice ids, per project. */
export function dismissable(rows: NoticeRow[]): Record<number, { keys: string[]; stored: string[] }> {
  const out: Record<number, { keys: string[]; stored: string[] }> = {};
  for (const r of rows) {
    if (r.notice.dismiss_key === null) continue;
    const e = (out[r.projectId] ??= { keys: [], stored: [] });
    e.keys.push(r.notice.dismiss_key);
    e.stored.push(...r.notice.stored_ids);
  }
  return out;
}

/** Whether "Mark all read" has anything to do: an unread Earlier row or a dismissable need. */
export const showMarkAll = (rows: Groups): boolean =>
  rows.earlier.some((r) => r.notice.unread) || rows.needs.some((r) => canDismiss(r.notice));

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const two = (n: number) => String(n).padStart(2, "0");

/** HH:MM of a time, as the clock shows it. */
export const hhmm = (ms: number): string => {
  const d = new Date(ms);
  return `${two(d.getHours())}:${two(d.getMinutes())}`;
};

export function timeText(ts_ms: number | null, nowMs: number): string {
  if (ts_ms === null) return "";
  const d = new Date(ts_ms);
  const clock = `${two(d.getHours())}:${two(d.getMinutes())}`;
  const day = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((day(new Date(nowMs)) - day(d)) / 86_400_000);
  if (diff === 0) return `Today ${clock}`;
  if (diff === 1) return `Yesterday ${clock}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${clock}`;
}

export const rowTitle = (r: NoticeRow): string =>
  r.projectName ? `${r.projectName} · ${r.notice.title}` : r.notice.title;
