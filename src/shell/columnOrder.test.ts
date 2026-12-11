import { describe, expect, it } from "vitest";
import type { ViewColumn } from "../types";
import { applyOrder, clampScroll, edgeScroll, moveColumn, slotAt } from "./columnOrder";

describe("moveColumn", () => {
  it("moves a column to a gap", () => {
    expect(moveColumn(["a", "b", "c"], "a", 3)).toEqual(["b", "c", "a"]);
    expect(moveColumn(["a", "b", "c"], "c", 0)).toEqual(["c", "a", "b"]);
    expect(moveColumn(["a", "b", "c"], "a", 2)).toEqual(["b", "a", "c"]);
  });
  it("returns null when nothing changes", () => {
    expect(moveColumn(["a", "b", "c"], "b", 1)).toBeNull();
    expect(moveColumn(["a", "b", "c"], "b", 2)).toBeNull();
    expect(moveColumn(["a"], "a", 0)).toBeNull();
    expect(moveColumn(["a"], "a", 1)).toBeNull();
    expect(moveColumn(["a", "b"], "x", 0)).toBeNull();
  });
});

describe("slotAt", () => {
  it("counts the centers left of x", () => {
    expect(slotAt([150, 460, 770], 100)).toBe(0);
    expect(slotAt([150, 460, 770], 300)).toBe(1);
    expect(slotAt([150, 460, 770], 900)).toBe(3);
  });
});

describe("edgeScroll", () => {
  it("scrolls near an edge only", () => {
    expect(edgeScroll(15, 0, 1000)).toBe(-12);
    expect(edgeScroll(990, 0, 1000)).toBe(12);
    expect(edgeScroll(500, 0, 1000)).toBe(0);
  });
});

describe("applyOrder", () => {
  const col = (key: string, kind: ViewColumn["kind"]): ViewColumn => ({ key, label: key, state: null, kind });
  it("reorders board columns and keeps the others in place", () => {
    const cols = [col("a", "board"), col("s", "state"), col("b", "board"), col("c", "board"), col("n", "needs_you")];
    expect(applyOrder(cols, ["c", "a", "b"]).map((c) => c.key)).toEqual(["c", "s", "a", "b", "n"]);
  });
  it("ignores unknown ids", () => {
    const cols = [col("a", "board"), col("b", "board")];
    expect(applyOrder(cols, ["x", "b", "a"]).map((c) => c.key)).toEqual(["b", "a"]);
  });
});

describe("clampScroll", () => {
  it("steps within the range", () => {
    expect(clampScroll(10, 12, 100)).toBe(22);
    expect(clampScroll(10, -12, 100)).toBe(0);
  });
  it("never passes the maximum", () => {
    expect(clampScroll(95, 12, 100)).toBe(100);
    expect(clampScroll(100, 12, 100)).toBe(100);
    expect(clampScroll(0, 12, 0)).toBe(0);
    expect(clampScroll(0, 12, -5)).toBe(0);
  });
});
