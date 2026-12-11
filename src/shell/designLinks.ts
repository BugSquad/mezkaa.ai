import type { Design } from "../types";

/** The tool a design link's host names (same table as `stories::design_tool`). */
export function designTool(url: string): string {
  let host: string;
  try {
    host = new URL(url.trim()).hostname.toLowerCase();
  } catch {
    return "Design";
  }
  if (host.startsWith("www.")) host = host.slice(4);
  switch (host) {
    case "figma.com": return "Figma";
    case "penpot.app":
    case "design.penpot.app": return "Penpot";
    case "zeplin.io":
    case "app.zeplin.io": return "Zeplin";
    case "sketch.com": return "Sketch";
    case "framer.com": return "Framer";
    case "stitch.withgoogle.com": return "Stitch";
    default: return "Design";
  }
}

/** Host plus path, cut with an ellipsis at `max` characters. */
export function shortUrl(url: string, max = 48): string {
  let text = url.trim();
  try {
    const u = new URL(text);
    const host = u.hostname.replace(/^www\./i, "");
    // A bare "/" path is dropped only when nothing follows it ("penpot.app/#/view" keeps it).
    const path = u.pathname === "/" && !u.search && !u.hash ? "" : u.pathname;
    text = host + path + u.search + u.hash;
  } catch {
    text = text.replace(/^https?:\/\//i, "");
  }
  return text.length > max ? text.slice(0, Math.max(0, max - 1)) + "…" : text;
}

export interface LinkRow {
  tool: string;
  label: string;
  url: string;
  editable: boolean;
}

/** The old `figma_file` and frames (read-only, a frame's `state` shown unless `default`) first,
 *  then the editable links. */
export function linkRows(d: Design | undefined | null): LinkRow[] {
  if (!d) return [];
  const rows: LinkRow[] = [];
  if (d.figma_file) rows.push({ tool: "Figma", label: "file", url: d.figma_file, editable: false });
  for (const f of d.frames ?? []) {
    const state = (f.state ?? "").trim();
    const label = (f.name || "frame") + (state && state.toLowerCase() !== "default" ? ` (${state})` : "");
    rows.push({ tool: f.node ? designTool(f.node) : "Figma", label, url: f.node ?? "", editable: false });
  }
  for (const l of d.links ?? []) {
    rows.push({ tool: designTool(l.url), label: l.label, url: l.url, editable: true });
  }
  return rows;
}

/** Why the Design section shows no Add or ×: the ticket runs (said in words), the panel cannot save
 *  here (rows only, no claim), or null when the links can be edited. */
export type LinksLock = "running" | "readonly" | null;

/** The running lock's words; the same text `story_set_design_links` refuses with. */
export const LINKS_RUNNING = "Links can't change while this ticket is running.";

/** The Board panel's lock hint (ruling R5): only the ticket's card run and its own status (`in_progress`,
 *  `in_review`) say "running"; a ticket on a going run's board keeps Add and ×, and the command's refusal,
 *  shown under the fields, is the authority. A panel that cannot save is read-only with no claim. */
export function boardLinksLock(o: { cardRunning: boolean; status?: string | null; canSave: boolean }): LinksLock {
  const s = (o.status ?? "").trim().toLowerCase();
  if (o.cardRunning || s === "in_progress" || s === "in_review") return "running";
  return o.canSave ? null : "readonly";
}

/** The line shown in place of the fields for a lock: words only for the running lock. */
export function linksLockText(lock: LinksLock): string | null {
  return lock === "running" ? LINKS_RUNNING : null;
}
