import { describe, it, expect } from "vitest";
import type { ActionResult, ChatMessage } from "./types";
import { bubbleLabel, errorText, canUndo, canOpen, canShowChanges, canLookUp, showUndone } from "./cards";

const a = (over: Partial<ActionResult> = {}): ActionResult => ({
  kind: "create", ok: true, line: "", story_id: "", story_file: "", component_path: "", undo: null, undone: false, note: null, ...over,
});
const m = (engine: string): ChatMessage => ({ id: 1, chat_id: 1, role: "mohawer", text: "", engine, state: "complete", error: null, actions: [], created_at: 0 });

describe("labels", () => {
  it("bubbleLabel", () => {
    expect(bubbleLabel(m("claude"))).toBe("Mohawer");
    expect(bubbleLabel(m("codex"))).toBe("Mohawer");
  });
});

describe("errorText", () => {
  const clock = (s: number) => `t${s}`;
  it("errorText adds the reset time for a usage limit", () => {
    expect(errorText({ kind: "usage_limit", message: "Limit reached.", resets_at: 5 }, clock)).toBe("Limit reached until t5.");
  });
  it("errorText leaves others alone", () => {
    expect(errorText({ kind: "usage_limit", message: "Limit reached.", resets_at: null }, clock)).toBe("Limit reached.");
    expect(errorText({ kind: "other", message: "Broke.", resets_at: 5 }, clock)).toBe("Broke.");
  });
});

describe("action buttons", () => {
  it("canUndo", () => {
    expect(canUndo(a({ undo: { x: 1 } }))).toBe(true);
    expect(canUndo(a({ undo: { x: 1 }, undone: true }))).toBe(false);
    expect(canUndo(a({ ok: false, undo: { x: 1 } }))).toBe(false);
    expect(canUndo(a())).toBe(false);
  });
  it("canUndo stays with a note when only a run refused the Undo", () => {
    // The card shows the note and the Undo button together.
    expect(canUndo(a({ undo: { x: 1 }, note: "A run is active. Move the card when it has stopped." }))).toBe(true);
    // A final refusal cleared the Undo: only the note shows.
    expect(canUndo(a({ undo: null, note: "This story has changed since." }))).toBe(false);
  });
  it("canOpen", () => {
    expect(canOpen(a())).toBe(true);
    expect(canOpen(a({ kind: "move" }))).toBe(false);
    expect(canOpen(a({ ok: false }))).toBe(false);
    expect(canOpen(a({ undone: true }))).toBe(false);
  });
});

describe("canShowChanges", () => {
  const edit = { kind: "edit", before: "a", after: "b" };
  it("canShowChanges only for an ok edit with an edit undo", () => {
    expect(canShowChanges(a({ kind: "edit", undo: edit }))).toBe(true);
    expect(canShowChanges(a({ kind: "edit", ok: false, undo: edit }))).toBe(false);
    expect(canShowChanges(a({ kind: "edit", undo: null }))).toBe(false);
    expect(canShowChanges(a({ kind: "edit", undo: { kind: "move" } }))).toBe(false);
    expect(canShowChanges(a({ kind: "edit", undo: { kind: "edit", before: 1, after: "b" } }))).toBe(false);
    expect(canShowChanges(a({ kind: "move", undo: edit }))).toBe(false);
  });
  it("canShowChanges stays true after Undo", () => {
    expect(canShowChanges(a({ kind: "edit", undo: edit, undone: true }))).toBe(true);
  });
  it("canUndo works for an edit as for a move", () => {
    expect(canUndo(a({ kind: "edit", undo: edit }))).toBe(true);
    expect(canUndo(a({ kind: "edit", undo: edit, undone: true }))).toBe(false);
  });
});

describe("canLookUp", () => {
  it("is true for a fresh web_lookup card", () => {
    expect(canLookUp(a({ kind: "web_lookup" }))).toBe(true);
  });
  it("is false when used, when not ok, and for other kinds", () => {
    expect(canLookUp(a({ kind: "web_lookup", undone: true, note: "Looked up" }))).toBe(false);
    expect(canLookUp(a({ kind: "web_lookup", ok: false }))).toBe(false);
    for (const kind of ["create", "move", "edit", "unreadable"]) expect(canLookUp(a({ kind }))).toBe(false);
  });
});

describe("showUndone", () => {
  it("shows for an undone action, but not for a used web lookup (its note says Looked up)", () => {
    expect(showUndone(a({ kind: "move", undone: true }))).toBe(true);
    expect(showUndone(a({ kind: "move" }))).toBe(false);
    expect(showUndone(a({ kind: "web_lookup", undone: true, note: "Looked up" }))).toBe(false);
  });
});
