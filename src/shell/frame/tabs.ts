// Pure rules for the project tab list. No React; every function returns a new value.

export type TabId = "all" | number;
export interface TabsState {
  open: number[];
  active: TabId;
}

export function parseOpenTabs(raw: string | null, existing: number[]): number[] | null {
  if (raw === null) return null;
  let v: unknown;
  try {
    v = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!Array.isArray(v)) return null;
  const out: number[] = [];
  for (const x of v) {
    if (typeof x === "number" && existing.includes(x) && !out.includes(x)) out.push(x);
  }
  return out;
}

export function parseActiveTab(raw: string | null, open: number[]): TabId {
  if (raw === null || raw === "all") return "all";
  const n = Number(raw);
  return Number.isInteger(n) && open.includes(n) ? n : "all";
}

export function openTab(s: TabsState, id: number): TabsState {
  return { open: s.open.includes(id) ? [...s.open] : [...s.open, id], active: id };
}

export function revealTab(s: TabsState, id: number): TabsState {
  return { open: s.open.includes(id) ? [...s.open] : [...s.open, id], active: s.active };
}

// The active tab after the entry at `removedAt` left (`after` is the list without it): right neighbour, else left, else All.
function neighbour(after: number[], removedAt: number): TabId {
  if (after.length === 0) return "all";
  return after[Math.min(removedAt, after.length - 1)];
}

export function hideTab(s: TabsState, id: number): TabsState {
  const at = s.open.indexOf(id);
  if (at < 0) return { open: [...s.open], active: s.active };
  const open = s.open.filter((x) => x !== id);
  return { open, active: s.active === id ? neighbour(open, at) : s.active };
}

export function moveTab(s: TabsState, id: number, toIndex: number): TabsState {
  const from = s.open.indexOf(id);
  if (from < 0) return { open: [...s.open], active: s.active };
  const to = Math.max(0, Math.min(toIndex, s.open.length - 1));
  const open = s.open.filter((x) => x !== id);
  open.splice(to, 0, id);
  return { open, active: s.active };
}

export function activate(s: TabsState, id: TabId): TabsState {
  if (id === "all" || s.open.includes(id)) return { open: [...s.open], active: id };
  return { open: [...s.open], active: s.active };
}

export function prune(s: TabsState, existing: number[]): TabsState {
  const open = s.open.filter((x) => existing.includes(x));
  if (s.active === "all" || open.includes(s.active)) return { open, active: s.active };
  // The active tab vanished: take the neighbour it had in the old list.
  const at = s.open.indexOf(s.active);
  const right = s.open.slice(at + 1).find((x) => open.includes(x));
  if (right !== undefined) return { open, active: right };
  const left = s.open.slice(0, Math.max(at, 0)).reverse().find((x) => open.includes(x));
  return { open, active: left ?? "all" };
}

export function cycle(s: TabsState, dir: 1 | -1): TabId {
  const ring: TabId[] = ["all", ...s.open];
  const i = ring.indexOf(s.active);
  const from = i < 0 ? 0 : i;
  return ring[(from + dir + ring.length) % ring.length];
}

// Shortcut 1 is All, 2.. are the open tabs left to right.
export function tabAtShortcut(s: TabsState, n: number): TabId | null {
  if (!Number.isInteger(n) || n < 1) return null;
  if (n === 1) return "all";
  return s.open[n - 2] ?? null;
}

export function hiddenTabs(open: number[], existing: number[]): number[] {
  return existing.filter((x) => !open.includes(x));
}
