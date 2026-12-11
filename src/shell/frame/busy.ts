import type { BusyJob, BusySnapshot } from "../../types";

export function isBusy(jobs: BusyJob[]): boolean {
  return jobs.length > 0;
}

/** A job's own line: a ticket writing with progress adds how many features are written; PR descriptions add (n of m). */
function lineOf(j: BusyJob): string {
  if (j.kind === "tickets" && j.progress) return `${j.text} · ${j.progress[0]} of ${j.progress[1]} features written`;
  if (j.kind === "pr_summary" && j.progress) return `${j.text} (${j.progress[0]} of ${j.progress[1]})`;
  return j.text;
}

/** The counter at the right end of the line: the first ticket writing that has progress. */
export function progressLabel(jobs: BusyJob[]): string | null {
  const j = jobs.find((x) => x.kind === "tickets" && x.progress !== null);
  return j && j.progress ? `Tickets ${j.progress[0]} / ${j.progress[1]}` : null;
}

/** One line per distinct text in first-seen order; equal texts merge as "text ×n". */
export function hoverText(jobs: BusyJob[]): string {
  const order: string[] = [];
  const counts = new Map<string, number>();
  for (const j of jobs) {
    const t = lineOf(j);
    if (!counts.has(t)) order.push(t);
    counts.set(t, (counts.get(t) ?? 0) + 1);
  }
  return order
    .map((t) => {
      const n = counts.get(t) ?? 1;
      return n > 1 ? `${t} ×${n}` : t;
    })
    .join("\n");
}

/** Snapshots can arrive out of order: keep `cur` unless `next` is strictly newer. */
export function applySnapshot(cur: BusySnapshot | null, next: BusySnapshot): BusySnapshot {
  return cur !== null && next.seq <= cur.seq ? cur : next;
}
