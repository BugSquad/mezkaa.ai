import { describe, it, expect } from "vitest";
import { MESSAGE_MAX, sendKey, canSend, overLimit } from "./composer";

describe("sendKey", () => {
  it("Enter sends", () => expect(sendKey({ key: "Enter", shiftKey: false, isComposing: false })).toBe("send"));
  it("Shift+Enter makes a newline", () => expect(sendKey({ key: "Enter", shiftKey: true, isComposing: false })).toBe("newline"));
  it("other keys are null", () => expect(sendKey({ key: "a", shiftKey: false, isComposing: false })).toBeNull());
  it("Enter while composing is null", () => expect(sendKey({ key: "Enter", shiftKey: false, isComposing: true })).toBeNull());
});

describe("canSend", () => {
  it("accepts text", () => expect(canSend("hi", false)).toBe(true));
  it("refuses empty and spaces", () => {
    expect(canSend("", false)).toBe(false);
    expect(canSend("  \n ", false)).toBe(false);
  });
  it("refuses while replying", () => expect(canSend("hi", true)).toBe(false));
  it("refuses over the limit", () => {
    expect(canSend("a".repeat(MESSAGE_MAX), false)).toBe(true);
    expect(canSend("a".repeat(MESSAGE_MAX + 1), false)).toBe(false);
  });
});

describe("code points", () => {
  it("16,000 emoji are within the limit", () => {
    const t = "😀".repeat(16000);
    expect(canSend(t, false)).toBe(true);
    expect(overLimit(t)).toBeNull();
    expect(overLimit(t + "😀")).toBe("16,001 of 16,000 characters");
  });
});

describe("overLimit", () => {
  it("is null at 16000", () => expect(overLimit("a".repeat(16000))).toBeNull());
  it("counts at 16001", () => expect(overLimit("a".repeat(16001))).toBe("16,001 of 16,000 characters"));
});
