// Who owns the one running session, and why Start may be blocked. Pure.

/** preparing | running | halting. */
export function sessionActive(mode: string | null | undefined): boolean {
  return mode === "preparing" || mode === "running" || mode === "halting";
}

/** The group that owns the run: the snapshot's group while a session is
 *  active, else the group whose ▶ was just pressed. A stopped snapshot never
 *  names a run. */
export function runGroup(orch: { mode: string; group_id?: number | null } | null, playingGroup: number | null): number | null {
  if (orch && sessionActive(orch.mode)) return orch.group_id ?? null;
  return playingGroup;
}

/** Why Start is blocked here, or null when it is allowed. */
export function startBlock(i: { here: number | null; runGroup: number | null; liveOwner: number | null; names: Record<number, string> }): string | null {
  if (i.runGroup != null && i.runGroup !== i.here) {
    const name = i.names[i.runGroup];
    return `${name ?? "Another project"} is running. One project runs at a time.`;
  }
  if (i.liveOwner != null && i.liveOwner !== i.here) {
    const name = i.names[i.liveOwner];
    return `${name ?? "Another project"} has a run in progress.`;
  }
  return null;
}
