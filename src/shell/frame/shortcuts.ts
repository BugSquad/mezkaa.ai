// Keyboard shortcuts as data. Pure; the App wires them to key events.
import type { Nav } from "./nav";

export type ShortcutAction = { type: "nav"; nav: Nav } | { type: "tab"; n: number } | { type: "cycle"; dir: 1 | -1 } | { type: "settings" } | { type: "notifications" };
export interface KeyInfo {
  key: string;
  meta: boolean;
  ctrl: boolean;
  shift: boolean;
  alt: boolean;
}

const LETTERS: Record<string, Nav> = { h: "chat", r: "roadmap", b: "board", t: "timeline", p: "pulls" };

export function matchShortcut(k: KeyInfo, ctx: { modalOpen: boolean; typing: boolean }): ShortcutAction | null {
  if (ctx.modalOpen) return null;
  if (k.meta && !k.ctrl && !k.alt) {
    if (/^[1-9]$/.test(k.key)) return { type: "tab", n: Number(k.key) };
    if (k.key === "," && !k.shift) return { type: "settings" };
    return null;
  }
  if (k.ctrl && !k.meta && !k.alt && k.key === "Tab") return { type: "cycle", dir: k.shift ? -1 : 1 };
  if (!k.meta && !k.ctrl && !k.shift && !k.alt && !ctx.typing) {
    const key = k.key.toLowerCase();
    const nav = LETTERS[key];
    if (nav) return { type: "nav", nav };
    if (key === "n") return { type: "notifications" };
  }
  return null;
}

/** True when keys typed here are text, not shortcuts. */
export function isTypingTarget(el: { tagName?: string; isContentEditable?: boolean } | null): boolean {
  if (!el) return false;
  return el.isContentEditable === true || ["INPUT", "TEXTAREA", "SELECT"].includes((el.tagName ?? "").toUpperCase());
}
