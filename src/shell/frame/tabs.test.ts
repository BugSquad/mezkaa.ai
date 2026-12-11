import { describe, it, expect } from "vitest";
import {
  type TabId,
  type TabsState,
  activate,
  cycle,
  hiddenTabs,
  hideTab,
  moveTab,
  openTab,
  parseActiveTab,
  parseOpenTabs,
  prune,
  revealTab,
  tabAtShortcut,
} from "./tabs";

const s = (open: number[], active: TabId): TabsState => ({ open, active });

describe("hideTab", () => {
  it("activates the right neighbour, else the left, else All", () => {
    expect(hideTab(s([1, 2, 3], 2), 2)).toEqual(s([1, 3], 3));
    expect(hideTab(s([1, 2, 3], 3), 3)).toEqual(s([1, 2], 2));
    expect(hideTab(s([1], 1), 1)).toEqual(s([], "all"));
  });
  it("keeps the active tab when another is hidden", () => {
    expect(hideTab(s([1, 2, 3], 1), 2)).toEqual(s([1, 3], 1));
  });
});

describe("openTab and revealTab", () => {
  it("openTab adds at the end and activates", () => {
    expect(openTab(s([1], "all"), 2)).toEqual(s([1, 2], 2));
    expect(openTab(s([1, 2], 1), 2)).toEqual(s([1, 2], 2));
  });
  it("revealTab adds at the end and leaves active unchanged", () => {
    expect(revealTab(s([1], 1), 2)).toEqual(s([1, 2], 1));
    expect(revealTab(s([1, 2], 1), 2)).toEqual(s([1, 2], 1));
  });
});

describe("moveTab", () => {
  it("moves and clamps the index", () => {
    expect(moveTab(s([1, 2, 3], 1), 3, 0).open).toEqual([3, 1, 2]);
    expect(moveTab(s([1, 2, 3], 1), 1, 99).open).toEqual([2, 3, 1]);
    expect(moveTab(s([1, 2, 3], 1), 1, -5).open).toEqual([1, 2, 3]);
  });
  it("ignores an unknown id", () => {
    expect(moveTab(s([1, 2, 3], 1), 9, 0)).toEqual(s([1, 2, 3], 1));
  });
});

describe("activate", () => {
  it("ignores a tab that is not open, accepts All", () => {
    expect(activate(s([1, 2], 1), 5)).toEqual(s([1, 2], 1));
    expect(activate(s([1, 2], 1), "all")).toEqual(s([1, 2], "all"));
  });
});

describe("prune", () => {
  it("drops missing projects and repairs the active tab", () => {
    expect(prune(s([1, 2, 3], 2), [1, 3])).toEqual(s([1, 3], 3));
    expect(prune(s([1, 2], 2), [1])).toEqual(s([1], 1));
    expect(prune(s([2], 2), [])).toEqual(s([], "all"));
    expect(prune(s([1, 2], "all"), [2])).toEqual(s([2], "all"));
  });
});

describe("cycle", () => {
  it("walks All then the open tabs, wrapping", () => {
    expect(cycle(s([1, 2], "all"), 1)).toBe(1);
    expect(cycle(s([1, 2], 2), 1)).toBe("all");
    expect(cycle(s([1, 2], "all"), -1)).toBe(2);
    expect(cycle(s([], "all"), 1)).toBe("all");
  });
});

describe("tabAtShortcut", () => {
  it("maps 1 to All and 2.. to the open tabs", () => {
    expect(tabAtShortcut(s([5, 6], "all"), 1)).toBe("all");
    expect(tabAtShortcut(s([5, 6], "all"), 2)).toBe(5);
    expect(tabAtShortcut(s([5, 6], "all"), 3)).toBe(6);
    expect(tabAtShortcut(s([5, 6], "all"), 4)).toBeNull();
  });
});

describe("parseOpenTabs", () => {
  it("returns null for missing or malformed input", () => {
    expect(parseOpenTabs(null, [1, 2])).toBeNull();
    expect(parseOpenTabs("nope", [1, 2])).toBeNull();
    expect(parseOpenTabs('{"a":1}', [1, 2])).toBeNull();
  });
  it("drops unknown, repeated and non-number entries", () => {
    expect(parseOpenTabs('[2,9,2,"x",1]', [1, 2])).toEqual([2, 1]);
    expect(parseOpenTabs("[]", [1, 2])).toEqual([]);
  });
});

describe("parseActiveTab", () => {
  it("accepts all or an open id, else All", () => {
    expect(parseActiveTab("all", [1])).toBe("all");
    expect(parseActiveTab("1", [1])).toBe(1);
    expect(parseActiveTab("7", [1])).toBe("all");
    expect(parseActiveTab(null, [1])).toBe("all");
  });
});

describe("hiddenTabs", () => {
  it("lists existing projects that are not open", () => {
    expect(hiddenTabs([1], [1, 2, 3])).toEqual([2, 3]);
  });
});
