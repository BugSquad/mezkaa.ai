// Settings → Design servers: the plain rules of the box (design links spec §6.5). The stored
// value comes from `design_servers.rs`; these read it the way the Rust side does.

export interface EngineServers {
  /** Every name a listing ever showed, first seen first. */
  listed: string[];
  ticked: string[];
  /** The names the user unticked. */
  unticked: string[];
  /** Why the last listing failed. */
  error?: string | null;
  /** The names the last listing that worked showed. */
  now: string[];
}

export type DesignServers = Record<string, EngineServers>;

/** The engines Mezkaa lists, in the order the box shows them. */
export const ENGINES: { id: string; label: string }[] = [
  { id: "claude", label: "Claude" },
  { id: "codex", label: "Codex" },
];

const KNOWN = ["figma", "penpot", "zeplin", "sketch", "framer", "stitch"];

function isKnown(name: string): boolean {
  const lower = name.toLowerCase();
  return KNOWN.some((k) => lower.includes(k));
}

/** Ticked, or in neither list and named after a known design tool. */
export function isDesign(s: DesignServers, engine: string, name: string): boolean {
  const e = s[engine];
  if (e?.ticked.includes(name)) return true;
  if (e?.unticked.includes(name)) return false;
  return isKnown(name);
}

/** Opening Settings lists only when nothing is stored (Claude's listing is a model call). */
export function needsFirstListing(s: DesignServers): boolean {
  return Object.keys(s).length === 0;
}

/** The first listing's memory: once a listing on open was refused, a later open does not list by
 *  itself again (the refusal is shown once; Refresh still lists and ticks stay usable). */
export function firstListing() {
  let wasRefused = false;
  return {
    wanted: (s: DesignServers) => !wasRefused && needsFirstListing(s),
    refused: () => {
      wasRefused = true;
    },
  };
}

/** The app's one first-listing memory, kept for the whole session across openings of Settings. */
export const appFirstListing = firstListing();

export interface ServerRow {
  name: string;
  ticked: boolean;
  /** False for a kept name the last listing did not show. */
  listedNow: boolean;
}

/** One row per listed name of `engine`, in the stored order. */
export function engineRows(s: DesignServers, engine: string): ServerRow[] {
  const e = s[engine];
  if (!e) return [];
  return e.listed.map((name) => ({ name, ticked: isDesign(s, engine, name), listedNow: e.now.includes(name) }));
}

/** Where Refresh lists: the active project's first component, or null for an empty folder. */
export function listFolder(projectPaths: string[]): string | null {
  return projectPaths[0] ?? null;
}
