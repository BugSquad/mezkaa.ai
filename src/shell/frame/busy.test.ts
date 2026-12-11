import { describe, expect, it } from "vitest";
import { applySnapshot, hoverText, isBusy, progressLabel } from "./busy";
import type { BusyJob, BusySnapshot } from "../../types";

const job = (id: number, text: string): BusyJob => ({ id, kind: "k", text, progress: null });
const snap = (seq: number, ...texts: string[]): BusySnapshot => ({
  seq,
  jobs: texts.map((t, i) => job(i, t)),
});

describe("isBusy", () => {
  it("is false for no jobs and true for one", () => {
    expect(isBusy([])).toBe(false);
    expect(isBusy([job(1, "Writing tickets · Tidepool")])).toBe(true);
  });
});

describe("hoverText", () => {
  it("merges equal texts in first-seen order", () => {
    const jobs = [
      job(1, "Mohawer is replying · Tidepool"),
      job(2, "Writing tickets · Tidepool"),
      job(3, "Mohawer is replying · Tidepool"),
    ];
    expect(hoverText(jobs)).toBe("Mohawer is replying · Tidepool ×2\nWriting tickets · Tidepool");
  });
  it("is empty for no jobs", () => {
    expect(hoverText([])).toBe("");
  });
  it("adds the features written to a ticket writing with progress", () => {
    const w: BusyJob = { id: 1, kind: "tickets", text: "Writing tickets · Tidepool", progress: [5, 12] };
    expect(hoverText([w])).toBe("Writing tickets · Tidepool · 5 of 12 features written");
    expect(hoverText([w, job(2, "Mohawer is replying · Tidepool")])).toBe(
      "Writing tickets · Tidepool · 5 of 12 features written\nMohawer is replying · Tidepool",
    );
  });
  it("shows a web lookup job as its text", () => {
    expect(hoverText([{ id: 1, kind: "web_lookup", text: "Looking it up on the web · Tidepool", progress: null }])).toBe("Looking it up on the web · Tidepool");
  });
  it("adds the count to the PR descriptions job, and none without progress", () => {
    const w: BusyJob = { id: 1, kind: "pr_summary", text: "Writing PR descriptions", progress: [2, 10] };
    expect(hoverText([w])).toBe("Writing PR descriptions (2 of 10)");
    expect(hoverText([{ ...w, progress: null }])).toBe("Writing PR descriptions");
  });
  it("leaves a ticket writing without progress, and other kinds, as their text", () => {
    expect(hoverText([{ id: 1, kind: "tickets", text: "Writing tickets · M", progress: null }])).toBe("Writing tickets · M");
    expect(hoverText([{ id: 1, kind: "chat", text: "Mohawer is replying", progress: [1, 2] }])).toBe("Mohawer is replying");
  });
});

describe("progressLabel", () => {
  const t = (id: number, p: [number, number] | null): BusyJob => ({ id, kind: "tickets", text: "Writing tickets · M", progress: p });
  it("is null with no job, or none with progress", () => {
    expect(progressLabel([])).toBeNull();
    expect(progressLabel([t(1, null), job(2, "x")])).toBeNull();
  });
  it("reads Tickets done / total", () => {
    expect(progressLabel([t(1, [5, 12])])).toBe("Tickets 5 / 12");
    expect(progressLabel([t(1, [0, 3])])).toBe("Tickets 0 / 3");
  });
  it("shows the first of two", () => {
    expect(progressLabel([t(1, null), t(2, [1, 4]), t(3, [2, 9])])).toBe("Tickets 1 / 4");
  });
  it("ignores progress on another kind", () => {
    expect(progressLabel([{ id: 1, kind: "roadmap", text: "r", progress: [1, 2] }])).toBeNull();
  });
});

describe("applySnapshot", () => {
  it("takes anything when there is none yet", () => {
    const n = snap(0, "a");
    expect(applySnapshot(null, n)).toBe(n);
  });
  it("replaces with a newer snapshot", () => {
    const n = snap(5, "b");
    expect(applySnapshot(snap(4, "a"), n)).toBe(n);
  });
  it("drops an older snapshot", () => {
    const c = snap(5, "a");
    expect(applySnapshot(c, snap(4, "b"))).toBe(c);
  });
  it("drops an equal snapshot", () => {
    const c = snap(5, "a");
    expect(applySnapshot(c, snap(5, "b"))).toBe(c);
  });
});
