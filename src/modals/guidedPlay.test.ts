import { describe, it, expect } from "vitest";
import type { Story } from "../types";
import { playableChip } from "./guidedPlay";

const s = (status: string | undefined) => ({ status } as unknown as Story);

describe("playableChip", () => {
  it("says ready for ready or empty", () => {
    expect(playableChip(s("ready"))).toBe("ready");
    expect(playableChip(s(""))).toBe("ready");
    expect(playableChip(s(undefined))).toBe("ready");
    expect(playableChip(s(" Ready "))).toBe("ready");
  });
  it("says in progress for in_progress", () => {
    expect(playableChip(s("in_progress"))).toBe("in progress");
    expect(playableChip(s("In_Progress"))).toBe("in progress");
  });
});
