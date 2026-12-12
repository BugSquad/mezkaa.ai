import type { BusyJob } from "../types";

/** A downloaded update waiting for a restart (Rust `UpdateReady`, camelCase). */
export interface UpdateReady {
  version: string;
  notes: string;
}

/**
 * What the UI knows, in one state: the ready update (kept after a failed install), the last
 * install error, and whether an install is under way (Restart disabled, "Restarting…").
 */
export interface UpdateState {
  ready: UpdateReady | null;
  error: string | null;
  installing: boolean;
}

export const NO_UPDATE: UpdateState = { ready: null, error: null, installing: false };

export const RESTART = "Restart to update";
export const RESTARTING = "Restarting…";

export const WAITS = "Waits for the current work to finish";

export function readyTitle(u: UpdateReady): string {
  return `Mezkaa ${u.version} is ready`;
}

/** Why Restart is disabled right now, or null when it may be pressed. */
export function restartBlocked(jobs: BusyJob[], runMode: string | null): string | null {
  if (jobs.length > 0) return WAITS;
  if (runMode !== null && runMode !== "stopped") return WAITS;
  return null;
}

/** The core rejects with a string; show it as it stands. */
export function installErrorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return String(e);
}

/** An `update-ready` event or the launch's `update_status`. */
export function onReady(s: UpdateState, u: UpdateReady): UpdateState {
  return { ...s, ready: u };
}

/** "Restart to update" was pressed: installing, with the old error cleared. */
export function onInstallStart(s: UpdateState): UpdateState {
  return { ...s, installing: true, error: null };
}

/**
 * A failed install ends installing, keeps the ready update and shows the error. A success
 * clears the error and stays installing: the app is restarting.
 */
export function onInstallResult(s: UpdateState, r: { ok: true } | { ok: false; error: string }): UpdateState {
  return r.ok ? { ...s, error: null } : { ...s, installing: false, error: r.error };
}

/** The work that blocked Restart has ended: a shown error is stale, so it goes. */
export function onBlockedChange(s: UpdateState, was: string | null, now: string | null): UpdateState {
  return was !== null && now === null && s.error !== null ? { ...s, error: null } : s;
}

/** The Restart button: disabled while installing ("Restarting…") or while work runs. */
export function restartButton(s: UpdateState, blocked: string | null): { disabled: boolean; label: string } {
  if (s.installing) return { disabled: true, label: RESTARTING };
  return { disabled: blocked !== null, label: RESTART };
}
