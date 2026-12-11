import { describe, it, expect } from "vitest";
import {
  NAV_ITEMS,
  carryOver,
  effectiveComponent,
  effectiveNav,
  effectiveSettingsPart,
  navDisabledReason,
  parseBoardComponent,
  parseTimelineTab,
} from "./nav";

describe("navDisabledReason", () => {
  it("explains disabled screens", () => {
    expect(navDisabledReason("roadmap", "all")).toBe("Pick a project tab");
    expect(navDisabledReason("pulls", "all")).toBe("Pick a project tab");
    expect(navDisabledReason("board", "all")).toBe("Pick a project tab");
    expect(navDisabledReason("timeline", "all")).toBe("Pick a project tab");
  });
  it("returns null for enabled screens", () => {
    expect(navDisabledReason("board", 1)).toBeNull();
    expect(navDisabledReason("chat", "all")).toBeNull();
    expect(navDisabledReason("settings", "all")).toBeNull();
  });
});

describe("pulls", () => {
  it("pulls and roadmap need a project tab", () => {
    expect(navDisabledReason("pulls", 1)).toBeNull();
    expect(navDisabledReason("pulls", "all")).toBe("Pick a project tab");
    expect(navDisabledReason("roadmap", 1)).toBeNull();
    expect(navDisabledReason("roadmap", "all")).toBe("Pick a project tab");
  });
});

describe("effectiveNav", () => {
  it("falls back to chat when the screen is disabled", () => {
    expect(effectiveNav("board", "all")).toBe("chat");
    expect(effectiveNav("board", 3)).toBe("board");
    expect(effectiveNav("roadmap", 3)).toBe("roadmap");
    expect(effectiveNav("roadmap", "all")).toBe("chat");
    expect(effectiveNav("settings", "all")).toBe("settings");
  });
});

describe("effectiveSettingsPart", () => {
  it("uses mezkaa on All", () => {
    expect(effectiveSettingsPart("project", "all")).toBe("mezkaa");
    expect(effectiveSettingsPart("project", 3)).toBe("project");
  });
});

describe("parsers", () => {
  it("parseTimelineTab", () => {
    expect(parseTimelineTab("agents")).toBe("agents");
    expect(parseTimelineTab(null)).toBe("events");
  });
  it("parseBoardComponent", () => {
    expect(parseBoardComponent('{"1":"/a","x":"/b","2":5}')).toEqual({ 1: "/a" });
    expect(parseBoardComponent("nope")).toEqual({});
  });
});

describe("effectiveComponent", () => {
  it("needs a pick unless there is a single component", () => {
    expect(effectiveComponent(["/a"], null)).toBe("/a");
    expect(effectiveComponent(["/a", "/b"], null)).toBeNull();
    expect(effectiveComponent(["/a", "/b"], "/b")).toBe("/b");
    expect(effectiveComponent(["/a", "/b"], "/zz")).toBeNull();
    expect(effectiveComponent([], "/a")).toBeNull();
  });
});

describe("NAV_ITEMS", () => {
  it("has the shortcut keys in order", () => {
    expect(NAV_ITEMS.map((i) => i.key).join("")).toBe("HBRTP");
    expect(NAV_ITEMS.map((i) => i.nav)).toEqual(["chat", "board", "roadmap", "timeline", "pulls"]);
  });
});

describe("carryOver", () => {
  it("maps the old keys to the new state", () => {
    expect(carryOver({ viewMode: "terminal", activeGroupId: "2", activeComponentPath: "/b" }, [1, 2], ["/b", "/c"]))
      .toEqual({ open: [1, 2], active: 2, nav: "timeline", timelineTab: "agents", boardComponent: { 2: "/b" } });
    expect(carryOver({ viewMode: "decisions", activeGroupId: "9", activeComponentPath: "/b" }, [1, 2], []))
      .toEqual({ open: [1, 2], active: "all", nav: "timeline", timelineTab: "events", boardComponent: {} });
    expect(carryOver({ viewMode: null, activeGroupId: null, activeComponentPath: null }, [], []))
      .toEqual({ open: [], active: "all", nav: "board", timelineTab: "events", boardComponent: {} });
    expect(carryOver({ viewMode: "kanban", activeGroupId: "1", activeComponentPath: "/zz" }, [1], ["/a"]).boardComponent).toEqual({});
    expect(carryOver({ viewMode: "settings", activeGroupId: "1", activeComponentPath: null }, [1], []).nav).toBe("board");
  });
});
