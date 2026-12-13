import { describe, it, expect } from "vitest";
import { isSplitParent, splitPhases, splitNote } from "./splitParent";
import type { Story } from "../types";

const st = (id: string, status?: string) => ({ id, status } as unknown as Story);

describe("splitParent", () => {
  it("isSplitParent is true only for status split", () => {
    expect(isSplitParent(st("TIDE-1", "split"))).toBe(true);
    expect(isSplitParent(st("TIDE-1", " Split "))).toBe(true);
    expect(isSplitParent(st("TIDE-1", "ready"))).toBe(false);
    expect(isSplitParent(st("TIDE-1"))).toBe(false);
  });
  it("splitPhases lists the phases in numeric order", () => {
    const all = ["TIDE-19", "TIDE-19-P2", "TIDE-19-P1", "TIDE-190", "TIDE-19-PX"].map((i) => st(i));
    expect(splitPhases("TIDE-19", all)).toEqual(["TIDE-19-P1", "TIDE-19-P2"]);
  });
  it("splitNote", () => {
    expect(splitNote([])).toBeNull();
    expect(splitNote(["TIDE-19-P1", "TIDE-19-P2"])).toBe("Split into TIDE-19-P1, TIDE-19-P2");
  });
});
