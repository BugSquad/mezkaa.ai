// Text and button rules for chat bubbles and action cards.
import type { ActionResult, ChatError, ChatMessage } from "./types";

export function bubbleLabel(_m: ChatMessage): string {
  return "Mohawer";
}

export function errorText(e: ChatError, clock: (unixSecs: number) => string): string {
  if (e.kind === "usage_limit" && e.resets_at !== null) {
    return `${e.message.replace(/\.\s*$/, "")} until ${clock(e.resets_at)}.`;
  }
  return e.message;
}

export function canUndo(a: ActionResult): boolean {
  return a.ok && a.undo !== null && !a.undone;
}

/** A fresh web lookup card: the "Look it up" button shows until it is used. */
export function canLookUp(a: ActionResult): boolean {
  return a.kind === "web_lookup" && a.ok && !a.undone;
}

/** The "Undone" label; a used web lookup is also `undone`, but its note says "Looked up". */
export function showUndone(a: ActionResult): boolean {
  return a.undone && a.kind !== "web_lookup";
}

export function canOpen(a: ActionResult): boolean {
  return a.kind === "create" && a.ok && !a.undone;
}

function isEditUndo(u: unknown): u is { kind: "edit"; before: string; after: string } {
  if (typeof u !== "object" || u === null) return false;
  const o = u as Record<string, unknown>;
  return o.kind === "edit" && typeof o.before === "string" && typeof o.after === "string";
}

// Stays true after Undo, so the user can still see what had changed.
export function canShowChanges(a: ActionResult): boolean {
  return a.kind === "edit" && a.ok && isEditUndo(a.undo);
}
