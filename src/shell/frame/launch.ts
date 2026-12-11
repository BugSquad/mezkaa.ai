// What the frame restores on launch and what it stores. Pure; App.tsx reads
// and writes the keys with get_app_state / set_app_state.
import { parseActiveTab, parseOpenTabs, prune, type TabId, type TabsState } from "./tabs";
import { parseBoardComponent, parseTimelineTab, type CarriedOver, type Nav, type TimelineTab } from "./nav";

/** The raw stored values (null when a key was never written). `nav` is still
 *  stored and read, but the frame no longer restores it: every launch opens
 *  on Chat. */
export interface SavedFrame {
  openTabs: string | null;
  activeTab: string | null;
  nav: string | null;
  timelineTab: string | null;
  boardComponent: string | null;
}

export interface Frame {
  tabs: TabsState;
  /** Always Chat at launch (spec: "Chat is the screen the app opens on at every launch"). */
  nav: "chat" | "board" | "timeline";
  timelineTab: TimelineTab;
  boardComponent: Record<number, string>;
}

/** The stored frame, or null when `open_tabs` is missing or unreadable: the
 *  old keys are then carried over (see `carryOver`). */
export function restoreFrame(saved: SavedFrame, existing: number[]): Frame | null {
  const open = parseOpenTabs(saved.openTabs, existing);
  if (open === null) return null;
  return {
    tabs: prune({ open, active: parseActiveTab(saved.activeTab, open) }, existing),
    nav: "chat",
    timelineTab: parseTimelineTab(saved.timelineTab),
    boardComponent: parseBoardComponent(saved.boardComponent),
  };
}

/** One stored key as the launch read it: its value (null when the key was
 *  never written), or `failed` when the read itself failed. */
export type KeyRead = { failed: false; value: string | null } | { failed: true };

/** The launch's reads: the frame keys and `sidebar_collapsed`. */
export type LaunchReads = { [K in keyof SavedFrame]: KeyRead } & { sidebarCollapsed: KeyRead };

/** What the launch does with the saved frame: `restored` uses it; `carry`
 *  (every read succeeded and `open_tabs` is missing or unreadable) carries
 *  the old keys over and stores the result; `failed` (a read failed) uses
 *  `defaultFrame`, stores nothing at launch, and leaves the frame unsaved
 *  for the rest of the app session, so the saved state survives to the next
 *  launch. */
export type LaunchPlan =
  | { kind: "restored"; frame: Frame; collapsed: boolean }
  | { kind: "carry"; collapsed: boolean }
  | { kind: "failed"; frame: Frame };

/** The frame used when the saved one could not be read: every project a
 *  tab, All active, Chat. */
export function defaultFrame(existing: number[]): Frame {
  return { tabs: { open: [...existing], active: "all" }, nav: "chat", timelineTab: parseTimelineTab(null), boardComponent: {} };
}

export function planLaunch(r: LaunchReads, existing: number[]): LaunchPlan {
  const reads = [r.openTabs, r.activeTab, r.nav, r.timelineTab, r.boardComponent, r.sidebarCollapsed];
  const values = reads.map((x) => (x.failed ? undefined : x.value));
  if (values.some((v) => v === undefined)) return { kind: "failed", frame: defaultFrame(existing) };
  const [openTabs, activeTab, nav, timelineTab, boardComponent, collapsed] = values as (string | null)[];
  const frame = restoreFrame({ openTabs, activeTab, nav, timelineTab, boardComponent }, existing);
  const isCollapsed = collapsed === "1";
  return frame === null ? { kind: "carry", collapsed: isCollapsed } : { kind: "restored", frame, collapsed: isCollapsed };
}

/** The old keys' values for the carry-over, or null when any of them could
 *  not be read (the launch then falls back as `planLaunch`'s `failed`). */
export function carriedValues(r: { viewMode: KeyRead; activeGroupId: KeyRead; activeComponentPath: KeyRead }): { viewMode: string | null; activeGroupId: string | null; activeComponentPath: string | null } | null {
  if (r.viewMode.failed || r.activeGroupId.failed || r.activeComponentPath.failed) return null;
  return { viewMode: r.viewMode.value, activeGroupId: r.activeGroupId.value, activeComponentPath: r.activeComponentPath.value };
}

/** The carried-over frame. Its screen is Chat too, as at every launch; the
 *  old view still picks the Timeline sub-tab. */
export function frameFromCarry(c: CarriedOver): Frame {
  return { tabs: { open: c.open, active: c.active }, nav: "chat", timelineTab: c.timelineTab, boardComponent: c.boardComponent };
}

/** The key/value pairs that store `f` (`sidebar_collapsed` is stored on its own). */
export function frameKeys(f: Frame): [string, string][] {
  return [
    ["open_tabs", JSON.stringify(f.tabs.open)],
    ["active_tab", String(f.tabs.active)],
    ["nav", f.nav],
    ["timeline_tab", f.timelineTab],
    ["board_component", JSON.stringify(f.boardComponent)],
  ];
}

/** The value stored under `nav`, or null for a screen that is never restored. */
export function navToSave(nav: Nav): "chat" | "roadmap" | "board" | "timeline" | null {
  return nav === "chat" || nav === "roadmap" || nav === "board" || nav === "timeline" ? nav : null;
}

/** The old `active_group_id` as a project that still exists, else null. */
export function oldActiveId(raw: string | null, existing: number[]): number | null {
  if (raw === null) return null;
  const n = Number(raw);
  return Number.isInteger(n) && existing.includes(n) ? n : null;
}

/** The project whose previous session the launch replays: the active one,
 *  else the first open tab's, else the first project's; null with none. */
export function replayTarget(active: TabId, open: number[], projects: number[]): number | null {
  if (active !== "all") return active;
  return open[0] ?? projects[0] ?? null;
}

/** The Agents terminal is visible only on Timeline → Agents (it stays mounted everywhere). */
export function agentsShown(screen: Nav, timelineTab: TimelineTab): boolean {
  return screen === "timeline" && timelineTab === "agents";
}
