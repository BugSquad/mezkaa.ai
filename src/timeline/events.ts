// Pure rules of the Timeline's Events tab: rows, filters, run labels. No React.
import { detailOf, renderTimelineLine, limitName, pluginsLine } from "../shell/judgeLines";
import { isDecisionEvent } from "../shell/runScreen";
import type { RunInfo, TimelineEvent } from "../types";

export type ShowFilter = "all" | "decisions" | "problems" | "prs";
export const ALL_RUNS = "all";
export const ALL_RUNS_LIMIT = 30;

/** What the Events tab shows for one project: `run: null` is the newest run. */
export interface TimelineView { run: string | null; show: ShowFilter; ticket: string | null }

export interface Row {
  key: string;
  ts_ms: number | null;
  text: string;
  kind: string;
  story: string | null;
  report: string | null;
  url: string | null;
  show: ShowFilter[];
  /** Hover text for the row's text, when the row shortens something. */
  title?: string;
}

const PROBLEM_KINDS = [
  "parked", "checks", "outcome", "recovery", "waiting", "engine_paused", "red_base", "machine_paused",
  "plan_rejected", "limit_reached", "pr_failed", "incident", "agent_error",
];
const PR_KINDS = ["pr_opened", "pr_skipped", "pr_failed", "ready_for_test",
  "comments_found", "feedback_sent", "feedback_posted", "feedback_dropped"];

export function showsOf(event: TimelineEvent): ShowFilter[] {
  // A null or non-object detail reads as `{}` (for `isDecisionEvent` too).
  const d = detailOf(event);
  const e = { ...event, detail: d };
  const out: ShowFilter[] = [];
  if (isDecisionEvent(e)) out.push("decisions");
  const problem = PROBLEM_KINDS.includes(e.kind)
    || (e.kind === "engine_paced" && (d.verdict === "stopped" || d.verdict === "slowed"))
    || (e.kind === "halt" && d.reason !== "drained" && d.reason !== "stopped");
  if (problem) out.push("problems");
  if (PR_KINDS.includes(e.kind)) out.push("prs");
  return out;
}

export function rowsOf(events: TimelineEvent[], runId: string): Row[] {
  const rows: Row[] = [];
  events.forEach((event, i) => {
    // A null or non-object detail reads as `{}`: one bad line never blanks the tab.
    const d = detailOf(event);
    const e = { ...event, detail: d };
    let text: string | null;
    let ts_ms: number | null = e.ts_ms;
    if (e.kind === "start_step") {
      text = `Start · ${String(d.label ?? "")} · ${String(d.secs ?? 0)}s`;
      ts_ms = null;
    } else {
      text = renderTimelineLine(e);
    }
    if (text == null) return;
    const plug = e.kind === "preflight" && typeof d.reason === "string" ? pluginsLine(d.reason) : null;
    if (plug) text = plug.text;
    rows.push({
      key: `${runId}:${i}`,
      ts_ms,
      text,
      kind: e.kind,
      story: e.story,
      report: typeof d.path === "string" ? d.path : null,
      url: e.kind === "pr_opened" && typeof d.url === "string" ? d.url : null,
      show: showsOf(e),
      ...(plug ? { title: plug.title } : {}),
    });
  });
  return rows;
}

export function filterRows(rows: Row[], show: ShowFilter, ticket: string | null): Row[] {
  return rows.filter((r) => (show === "all" || r.show.includes(show)) && (ticket === null || r.story === ticket));
}

export function ticketsIn(rows: Row[]): string[] {
  const set = new Set<string>();
  for (const r of rows) if (r.story) set.add(r.story);
  return [...set].sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
}

export function ticketPrefix(row: Row): string | null {
  return row.story && row.text.startsWith(row.story + " ") ? row.story : null;
}

export function liveRunId(runs: RunInfo[], runHere: boolean): string | null {
  return runHere && runs.length > 0 && runs[0].end === null ? runs[0].id : null;
}

export function runEndText(run: RunInfo, live: boolean): string {
  if (live) return "running";
  if (run.end === null) return "ended unexpectedly";
  if (run.end === "drained") return "finished";
  if (run.end === "stopped") return "stopped by you";
  return "stopped: " + limitName(run.end);
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const two = (n: number) => String(n).padStart(2, "0");

export function dayOf(ts_ms: number): string {
  const d = new Date(ts_ms);
  return `${d.getDate()} ${MONTHS[d.getMonth()]}`;
}

export function runLabel(run: RunInfo, live: boolean): string {
  const end = runEndText(run, live);
  if (run.started_ms === null) return end;
  const d = new Date(run.started_ms);
  return `${dayOf(run.started_ms)} ${two(d.getHours())}:${two(d.getMinutes())} · ${end}`;
}

/** The newest `ALL_RUNS_LIMIT` runs, oldest first (`runs` is newest first). */
export function runsForAll(runs: RunInfo[]): RunInfo[] {
  return runs.slice(0, ALL_RUNS_LIMIT).reverse();
}

export function trustedLinks(cards: { rows: { url: string | null }[] }[]): Set<string> {
  const out = new Set<string>();
  for (const c of cards) for (const r of c.rows) if (r.url) out.add(r.url.toLowerCase());
  return out;
}

/** Whether a `judge-progress` event reloads the Events tab: while this
 *  project owns the active run, whatever the (possibly stale) run list says,
 *  so a run started with the screen open appears; never otherwise. */
export function reloadsOnProgress(runHere: boolean): boolean {
  return runHere;
}
