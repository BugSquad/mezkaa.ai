import { describe, it, expect } from "vitest";
import { type KeyInfo, isTypingTarget, matchShortcut } from "./shortcuts";

const k = (key: string, m: Partial<KeyInfo> = {}): KeyInfo => ({ key, meta: false, ctrl: false, shift: false, alt: false, ...m });
const idle = { modalOpen: false, typing: false };

describe("matchShortcut", () => {
  it("maps bare letters to screens, case-insensitively", () => {
    expect(matchShortcut(k("b"), idle)).toEqual({ type: "nav", nav: "board" });
    expect(matchShortcut(k("B"), idle)).toEqual({ type: "nav", nav: "board" });
    expect(matchShortcut(k("h"), idle)).toEqual({ type: "nav", nav: "chat" });
    expect(matchShortcut(k("r"), idle)).toEqual({ type: "nav", nav: "roadmap" });
    expect(matchShortcut(k("t"), idle)).toEqual({ type: "nav", nav: "timeline" });
    expect(matchShortcut(k("p"), idle)).toEqual({ type: "nav", nav: "pulls" });
  });
  it("ignores letters while typing, with a modifier, or unknown", () => {
    expect(matchShortcut(k("b"), { modalOpen: false, typing: true })).toBeNull();
    expect(matchShortcut(k("b", { meta: true }), idle)).toBeNull();
    expect(matchShortcut(k("b", { shift: true }), idle)).toBeNull();
    expect(matchShortcut(k("x"), idle)).toBeNull();
  });
  it("maps Cmd+1..9 to tabs even while typing", () => {
    expect(matchShortcut(k("1", { meta: true }), { modalOpen: false, typing: true })).toEqual({ type: "tab", n: 1 });
    expect(matchShortcut(k("9", { meta: true }), idle)).toEqual({ type: "tab", n: 9 });
    expect(matchShortcut(k("0", { meta: true }), idle)).toBeNull();
  });
  it("maps Ctrl+Tab to cycling", () => {
    expect(matchShortcut(k("Tab", { ctrl: true }), { modalOpen: false, typing: true })).toEqual({ type: "cycle", dir: 1 });
    expect(matchShortcut(k("Tab", { ctrl: true, shift: true }), idle)).toEqual({ type: "cycle", dir: -1 });
    expect(matchShortcut(k("Tab"), idle)).toBeNull();
  });
  it("maps Cmd+, to settings", () => {
    expect(matchShortcut(k(",", { meta: true }), idle)).toEqual({ type: "settings" });
  });
  it("n opens notifications", () => {
    expect(matchShortcut(k("n"), idle)).toEqual({ type: "notifications" });
    expect(matchShortcut(k("N"), idle)).toEqual({ type: "notifications" });
  });
  it("n is text while typing", () => {
    expect(matchShortcut(k("n"), { modalOpen: false, typing: true })).toBeNull();
  });
  it("n does nothing with a modal open", () => {
    expect(matchShortcut(k("n"), { modalOpen: true, typing: false })).toBeNull();
  });
  it("does nothing while a modal is open", () => {
    for (const key of [k("b"), k("1", { meta: true }), k("Tab", { ctrl: true }), k(",", { meta: true })])
      expect(matchShortcut(key, { modalOpen: true, typing: false })).toBeNull();
  });
});

describe("isTypingTarget", () => {
  it("is true for text inputs and editable elements", () => {
    expect(isTypingTarget({ tagName: "INPUT" })).toBe(true);
    expect(isTypingTarget({ tagName: "TEXTAREA" })).toBe(true);
    expect(isTypingTarget({ tagName: "SELECT" })).toBe(true);
    expect(isTypingTarget({ tagName: "DIV", isContentEditable: true })).toBe(true);
    expect(isTypingTarget({ tagName: "BUTTON" })).toBe(false);
    expect(isTypingTarget(null)).toBe(false);
  });
});
