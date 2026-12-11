// Which project the run information and the Agents content belong to. Pure;
// App.tsx owns the state these read.

/** True when `owner` (the running project, or the Agents content's owner) is
 *  the active project. Nothing is "here" when either is unknown. */
export function ownsHere(owner: number | null, active: number | null): boolean {
  return owner != null && owner === active;
}

/** Whether claiming the Agents content for `next` must first clear it: only
 *  when another project owned it. With no owner yet nothing was started from
 *  this window, so what arrived belongs to the run being claimed. */
export function claimClears(prev: number | null, next: number): boolean {
  return prev != null && prev !== next;
}

/** The Agents content's owner while it holds a live run (a brief being generated, or any running
 *  cell), else null. */
export function liveOwnerOf(owner: number | null, initing: boolean, cells: { status: string }[]): number | null {
  return initing || cells.some((c) => c.status === "running") ? owner : null;
}

/** A run's terminal state, keyed by run id in App (merged over its cell). */
export type RunState = {
  status: "idle" | "running" | "done" | "error";
  branch?: string;
  filesChanged?: number;
  checking?: boolean;
  storyId?: string;
};

/** The per-run state once the session has stopped: no cell may stay
 *  running. Every cell with a run id that is still running (its own state
 *  over the cell's) and is not in Mezkaa's post-run checks (`settleChecks`
 *  settles those) becomes "idle": the session is over, but no done or error
 *  ever reached it, so no outcome is claimed for it. A `manual` run (a card's
 *  Run, which the session does not own and which may still be going) is
 *  left alone: it ends with its own done or error. Returns `m` itself when
 *  nothing changes. */
export function settleLeftRunning(
  m: Record<string, RunState>,
  cells: { runId?: string; status: string }[],
  manual: ReadonlySet<string> = new Set(),
): Record<string, RunState> {
  const left: string[] = [];
  for (const c of cells) {
    if (!c.runId || manual.has(c.runId)) continue;
    const s = m[c.runId];
    if ((s?.status ?? c.status) === "running" && !s?.checking) left.push(c.runId);
  }
  if (left.length === 0) return m;
  const next = { ...m };
  for (const rid of left) next[rid] = { ...m[rid], status: "idle" };
  return next;
}

/** Who owns the Agents content after the launch replay for `gid`: the
 *  crashed run's project whenever a crash is being resumed (decided by the
 *  crash alone, so a second, strict-mode call that does not resume it claims
 *  the same), else `gid` when replay put lines in the log, else nobody. */
export function replayOwner(crashedGroup: number | null, gid: number, hasLines: boolean): number | null {
  if (crashedGroup != null) return crashedGroup;
  return hasLines ? gid : null;
}

/** The session mode to describe on this project: the session's own mode
 *  ("preparing" while it starts) when the run is this project's, else null. */
export function hereMode(runHere: boolean, startingNow: boolean, mode: string | null | undefined): string | null {
  if (!runHere) return null;
  return startingNow ? "preparing" : (mode ?? null);
}
