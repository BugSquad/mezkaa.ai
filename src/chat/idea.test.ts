import { describe, expect, it } from "vitest";
import { STOPS, fillPercent, folderPreview, prefill, settledCount, shortcutState, stopLook, type IdeaState } from "./idea";

const st = (stops: IdeaState["stops"], now: string | null = null): IdeaState => ({ stops, now });

describe("stopLook", () => {
  const s = st({ problem: "settled", stack: "agreed_call", storage: "settled" }, "storage");
  it("gives the four looks", () => {
    expect(stopLook(s, "problem")).toBe("settled");
    expect(stopLook(s, "stack")).toBe("call");
    expect(stopLook(st({}, "services"), "services")).toBe("now");
    expect(stopLook(s, "testing")).toBe("open");
  });
  it("keeps a settled stop settled when it is also the current one", () => {
    expect(stopLook(s, "storage")).toBe("settled");
  });
});

describe("counts", () => {
  it("has the eleven stops in order", () => {
    expect(STOPS).toHaveLength(11);
    expect(STOPS[0]).toEqual({ key: "problem", label: "Problem" });
    expect(STOPS[10].key).toBe("constraints");
  });
  it("settledCount counts agreed calls", () => {
    expect(settledCount(st({ problem: "settled", stack: "agreed_call", flows: "open" }))).toBe(2);
  });
  it("fillPercent runs to the last settled stop", () => {
    expect(fillPercent(st({}))).toBe(0);
    expect(fillPercent(st({ problem: "settled", must_haves: "settled", out_of_scope: "settled", storage: "settled" }))).toBe(60);
    expect(fillPercent(st({ constraints: "agreed_call" }))).toBe(100);
  });
});

describe("prefill", () => {
  it("lowercases the label", () => {
    expect(prefill("Out of scope")).toBe("Let's talk about out of scope.");
  });
});

describe("folderPreview", () => {
  it("mirrors the Rust folder_name", () => {
    expect(folderPreview("/a", "منارة Pro")).toBe("/a/منارة-Pro");
    expect(folderPreview("/a", "!!!")).toBe("/a/new-project");
    expect(folderPreview("/a", "  My   App: v2/beta ")).toBe("/a/My-App-v2beta");
    expect(folderPreview("/a", "..hidden.")).toBe("/a/hidden");
    expect(folderPreview("/a", "..")).toBe("/a/new-project");
    expect(folderPreview("/a", "a_b.c-d")).toBe("/a/a_b.c-d");
    expect(folderPreview("/a", "tab\there\u0007")).toBe("/a/tab-here");
  });
  it("does not double the slash", () => {
    expect(folderPreview("/a/", "X")).toBe("/a/X");
  });
});

describe("shortcutState", () => {
  it("a general idle chat can start, not pause or end", () => {
    expect(shortcutState({ isGeneral: true, ideaActive: false, replying: false })).toEqual({ show: true, start: true, pause: false, end: false });
  });
  it("an active idea can pause and end, not start", () => {
    expect(shortcutState({ isGeneral: true, ideaActive: true, replying: false })).toEqual({ show: true, start: false, pause: true, end: true });
  });
  it("a paused idea is outside idea mode: start (to resume) is on, pause and end are off", () => {
    // A paused session arrives as `active: false` (`paused: true`).
    expect(shortcutState({ isGeneral: true, ideaActive: false, replying: false })).toEqual({ show: true, start: true, pause: false, end: false });
  });
  it("a reply in progress disables all three", () => {
    const off = { show: true, start: false, pause: false, end: false };
    expect(shortcutState({ isGeneral: true, ideaActive: false, replying: true })).toEqual(off);
    expect(shortcutState({ isGeneral: true, ideaActive: true, replying: true })).toEqual(off);
  });
  it("a project chat hides them", () => {
    expect(shortcutState({ isGeneral: false, ideaActive: false, replying: false })).toEqual({ show: false, start: false, pause: false, end: false });
    expect(shortcutState({ isGeneral: false, ideaActive: true, replying: false })).toEqual({ show: false, start: false, pause: false, end: false });
  });
});
