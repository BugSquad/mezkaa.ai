import { describe, it, expect } from "vitest";
import { runGroup, sessionActive, startBlock } from "./run";

describe("runGroup", () => {
  it("names the group of an active run, else the group being started", () => {
    expect(runGroup({ mode: "running", group_id: 4 }, null)).toBe(4);
    expect(runGroup({ mode: "preparing", group_id: 4 }, 7)).toBe(4);
    expect(runGroup({ mode: "stopped", group_id: null }, 7)).toBe(7);
    expect(runGroup({ mode: "stopped", group_id: 4 }, null)).toBeNull();
    expect(runGroup({ mode: "stopped" }, null)).toBeNull();
    expect(runGroup(null, null)).toBeNull();
  });
});

describe("sessionActive", () => {
  it("is true for preparing, running and halting", () => {
    expect(sessionActive("halting")).toBe(true);
    expect(sessionActive("stopped")).toBe(false);
    expect(sessionActive(null)).toBe(false);
  });
});

describe("startBlock", () => {
  const names = { 2: "Tidepool" };
  it("explains why Start is blocked", () => {
    expect(startBlock({ here: 1, runGroup: 2, liveOwner: null, names })).toBe("Tidepool is running. One project runs at a time.");
    expect(startBlock({ here: 1, runGroup: null, liveOwner: 2, names })).toBe("Tidepool has a run in progress.");
    expect(startBlock({ here: 1, runGroup: 3, liveOwner: null, names })).toBe("Another project is running. One project runs at a time.");
  });
  it("allows Start here or when nothing runs", () => {
    expect(startBlock({ here: 1, runGroup: 1, liveOwner: 1, names })).toBeNull();
    expect(startBlock({ here: 1, runGroup: null, liveOwner: null, names })).toBeNull();
  });
});
