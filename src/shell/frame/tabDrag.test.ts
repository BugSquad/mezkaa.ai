import { describe, it, expect } from "vitest";
import { dropIndex, shiftFor } from "./tabDrag";

const centers = [50, 150, 250, 350];

describe("dropIndex", () => {
  it("stays put for a small move", () => expect(dropIndex(centers, 1, 30)).toBe(1));
  it("first tab past the last is the last index", () => expect(dropIndex(centers, 0, 400)).toBe(3));
  it("last tab past the first is index 0", () => expect(dropIndex(centers, 3, -400)).toBe(0));
  it("moves one step when passing a neighbour's centre", () => expect(dropIndex(centers, 1, 101)).toBe(2));
});

describe("shiftFor", () => {
  it("others make room moving right", () => {
    expect(shiftFor(1, 0, 2, 100)).toBe(-100);
    expect(shiftFor(2, 0, 2, 100)).toBe(-100);
    expect(shiftFor(3, 0, 2, 100)).toBe(0);
  });
  it("others make room moving left", () => {
    expect(shiftFor(0, 2, 0, 100)).toBe(100);
    expect(shiftFor(1, 2, 0, 100)).toBe(100);
    expect(shiftFor(3, 2, 0, 100)).toBe(0);
  });
});
