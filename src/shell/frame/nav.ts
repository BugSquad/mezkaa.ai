// Pure rules for which screen shows. No React; every function returns a new value.
import type { TabId } from "./tabs";

export type Nav = "chat" | "roadmap" | "board" | "timeline" | "pulls" | "settings";
export type TimelineTab = "events" | "agents";
export type SettingsPart = "project" | "mezkaa";

export const NAV_ITEMS: { nav: Exclude<Nav, "settings">; label: string; icon: string; key: string }[] = [
  { nav: "chat", label: "Chat", icon: "💬", key: "H" },
  { nav: "board", label: "Board", icon: "▦", key: "B" },
  { nav: "roadmap", label: "Roadmap", icon: "🗺", key: "R" },
  { nav: "timeline", label: "Timeline", icon: "⏱", key: "T" },
  { nav: "pulls", label: "Pull requests", icon: "⎇", key: "P" },
];

export function navDisabledReason(nav: Nav, tab: TabId): string | null {
  if ((nav === "roadmap" || nav === "board" || nav === "timeline" || nav === "pulls") && tab === "all") return "Pick a project tab";
  return null;
}

export function effectiveNav(nav: Nav, tab: TabId): Nav {
  return navDisabledReason(nav, tab) === null ? nav : "chat";
}

export function effectiveSettingsPart(part: SettingsPart, tab: TabId): SettingsPart {
  return tab === "all" ? "mezkaa" : part;
}

export function parseTimelineTab(raw: string | null): TimelineTab {
  return raw === "agents" ? "agents" : "events";
}

export function parseBoardComponent(raw: string | null): Record<number, string> {
  if (raw === null) return {};
  let v: unknown;
  try {
    v = JSON.parse(raw);
  } catch {
    return {};
  }
  const out: Record<number, string> = {};
  if (typeof v !== "object" || v === null || Array.isArray(v)) return out;
  for (const [k, val] of Object.entries(v)) {
    if (/^\d+$/.test(k) && typeof val === "string") out[Number(k)] = val;
  }
  return out;
}

export function effectiveComponent(components: string[], picked: string | null): string | null {
  if (components.length === 1) return components[0];
  return picked !== null && components.includes(picked) ? picked : null;
}

export interface OldKeys {
  viewMode: string | null;
  activeGroupId: string | null;
  activeComponentPath: string | null;
}
export interface CarriedOver {
  open: number[];
  active: TabId;
  nav: "chat" | "board" | "timeline";
  timelineTab: TimelineTab;
  boardComponent: Record<number, string>;
}

// Maps the pre-shell localStorage keys onto the new state, once.
export function carryOver(old: OldKeys, existing: number[], componentsOfActive: string[]): CarriedOver {
  const id = old.activeGroupId === null ? NaN : Number(old.activeGroupId);
  const active: TabId = Number.isInteger(id) && existing.includes(id) ? id : "all";
  const timeline = old.viewMode === "terminal" || old.viewMode === "decisions";
  const boardComponent: Record<number, string> = {};
  if (active !== "all" && old.activeComponentPath !== null && componentsOfActive.includes(old.activeComponentPath)) {
    boardComponent[active] = old.activeComponentPath;
  }
  return {
    open: [...existing],
    active,
    nav: timeline ? "timeline" : "board",
    timelineTab: old.viewMode === "terminal" ? "agents" : "events",
    boardComponent,
  };
}
