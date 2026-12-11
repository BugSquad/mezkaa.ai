import { describe, it, expect } from "vitest";
import { restoreFrame, frameFromCarry, frameKeys, navToSave, oldActiveId, replayTarget, agentsShown, defaultFrame, planLaunch, carriedValues, type KeyRead } from "./launch";
import { carryOver } from "./nav";

const none = { openTabs: null, activeTab: null, nav: null, timelineTab: null, boardComponent: null };

const ok = (value: string | null): KeyRead => ({ failed: false, value });
const FAILED: KeyRead = { failed: true };
const missing = { openTabs: ok(null), activeTab: ok(null), nav: ok(null), timelineTab: ok(null), boardComponent: ok(null), sidebarCollapsed: ok(null) };

describe("planLaunch", () => {
  it("restores the saved frame when every read succeeded", () => {
    const p = planLaunch({ ...missing, openTabs: ok("[2,1]"), activeTab: ok("1"), nav: ok("timeline"), sidebarCollapsed: ok("1") }, [1, 2]);
    expect(p).toEqual({
      kind: "restored",
      frame: { tabs: { open: [2, 1], active: 1 }, nav: "chat", timelineTab: "events", boardComponent: {} },
      collapsed: true,
    });
  });

  it("asks for the carry-over only when the read succeeded and open_tabs is truly missing", () => {
    expect(planLaunch(missing, [1, 2])).toEqual({ kind: "carry", collapsed: false });
  });

  it("uses the defaults, stores nothing, when any frame read failed", () => {
    // A failed open_tabs read is not "no saved tabs": no carry-over.
    const defaults = { kind: "failed", frame: { tabs: { open: [1, 2], active: "all" }, nav: "chat", timelineTab: "events", boardComponent: {} } };
    expect(planLaunch({ ...missing, openTabs: FAILED }, [1, 2])).toEqual(defaults);
    // Even when the saved tabs themselves were read.
    expect(planLaunch({ ...missing, openTabs: ok("[2]"), activeTab: ok("2"), nav: FAILED }, [1, 2])).toEqual(defaults);
    expect(planLaunch({ ...missing, openTabs: ok("[2]"), sidebarCollapsed: FAILED }, [1, 2])).toEqual(defaults);
  });
});

describe("carriedValues", () => {
  it("gives the old keys' values when every read succeeded", () => {
    expect(carriedValues({ viewMode: ok("terminal"), activeGroupId: ok(null), activeComponentPath: ok("/a") }))
      .toEqual({ viewMode: "terminal", activeGroupId: null, activeComponentPath: "/a" });
  });
  it("is null when any old key could not be read", () => {
    expect(carriedValues({ viewMode: ok("terminal"), activeGroupId: FAILED, activeComponentPath: ok(null) })).toBeNull();
  });
});

describe("defaultFrame", () => {
  it("the default frame opens on Chat", () => {
    expect(defaultFrame([3, 1])).toEqual({ tabs: { open: [3, 1], active: "all" }, nav: "chat", timelineTab: "events", boardComponent: {} });
  });
});

describe("restoreFrame", () => {
  it("asks for the carry-over when open_tabs is missing or unreadable", () => {
    expect(restoreFrame(none, [1, 2])).toBeNull();
    expect(restoreFrame({ ...none, openTabs: "nope" }, [1, 2])).toBeNull();
    expect(restoreFrame({ ...none, openTabs: "{\"a\":1}" }, [1, 2])).toBeNull();
  });

  it("reads the saved keys and drops projects that no longer exist", () => {
    const f = restoreFrame(
      { openTabs: "[3,1,9]", activeTab: "1", nav: "timeline", timelineTab: "agents", boardComponent: "{\"1\":\"/a\"}" },
      [1, 2, 3],
    );
    expect(f).toEqual({ tabs: { open: [3, 1], active: 1 }, nav: "chat", timelineTab: "agents", boardComponent: { 1: "/a" } });
  });

  it("opens on All when the saved active tab is hidden or gone", () => {
    expect(restoreFrame({ ...none, openTabs: "[1]", activeTab: "2" }, [1, 2])!.tabs).toEqual({ open: [1], active: "all" });
    expect(restoreFrame({ ...none, openTabs: "[1]", activeTab: "9" }, [1])!.tabs).toEqual({ open: [1], active: "all" });
  });

  it("a restored frame opens on Chat whatever screen was saved", () => {
    // The saved `nav` key is still written but no longer read into the frame.
    for (const nav of ["board", "timeline", "settings", "garbage", null]) {
      const reads = { ...missing, openTabs: ok("[1]"), activeTab: ok("1"), nav: ok(nav) };
      const p = planLaunch(reads, [1]);
      expect(p.kind).toBe("restored");
      if (p.kind === "restored") expect(p.frame.nav).toBe("chat");
    }
    expect(restoreFrame({ ...none, openTabs: "[1]", activeTab: "1", nav: "timeline" }, [1])!.nav).toBe("chat");
  });
});

describe("frameFromCarry and frameKeys", () => {
  it("writes every new key the carry-over produced, and opens on Chat", () => {
    // The old Terminal view still carries over as Timeline → Agents; the
    // screen itself is Chat, as at every launch.
    const f = frameFromCarry(carryOver({ viewMode: "terminal", activeGroupId: "2", activeComponentPath: "/b" }, [1, 2], ["/b"]));
    expect(f).toEqual({ tabs: { open: [1, 2], active: 2 }, nav: "chat", timelineTab: "agents", boardComponent: { 2: "/b" } });
    expect(frameKeys(f)).toEqual([
      ["open_tabs", "[1,2]"],
      ["active_tab", "2"],
      ["nav", "chat"],
      ["timeline_tab", "agents"],
      ["board_component", "{\"2\":\"/b\"}"],
    ]);
  });

  it("round-trips through restoreFrame", () => {
    const f = frameFromCarry(carryOver({ viewMode: null, activeGroupId: null, activeComponentPath: null }, [4, 5], []));
    const saved = Object.fromEntries(frameKeys(f));
    const back = restoreFrame(
      { openTabs: saved.open_tabs, activeTab: saved.active_tab, nav: saved.nav, timelineTab: saved.timeline_tab, boardComponent: saved.board_component },
      [4, 5],
    );
    expect(back).toEqual(f);
    expect(f.tabs.active).toBe("all");
  });
});

describe("navToSave", () => {
  it("stores only chat, roadmap, board and timeline", () => {
    expect(navToSave("chat")).toBe("chat");
    expect(navToSave("board")).toBe("board");
    expect(navToSave("timeline")).toBe("timeline");
    expect(navToSave("settings")).toBeNull();
    expect(navToSave("roadmap")).toBe("roadmap");
    expect(navToSave("pulls")).toBeNull();
  });
});

describe("oldActiveId", () => {
  it("names the old active project only while it still exists", () => {
    expect(oldActiveId("2", [1, 2])).toBe(2);
    expect(oldActiveId("3", [1, 2])).toBeNull();
    expect(oldActiveId(null, [1, 2])).toBeNull();
    expect(oldActiveId("x", [1, 2])).toBeNull();
  });
});

describe("replayTarget", () => {
  it("is the active project, else the first open tab, else the first project", () => {
    expect(replayTarget(2, [1, 2], [1, 2, 3])).toBe(2);
    expect(replayTarget("all", [3, 1], [1, 2, 3])).toBe(3);
    expect(replayTarget("all", [], [5, 6])).toBe(5);
  });

  it("is nothing with no projects", () => {
    expect(replayTarget("all", [], [])).toBeNull();
  });
});

describe("agentsShown", () => {
  it("shows the terminal only on Timeline → Agents", () => {
    expect(agentsShown("timeline", "agents")).toBe(true);
    expect(agentsShown("timeline", "events")).toBe(false);
    expect(agentsShown("board", "agents")).toBe(false);
    expect(agentsShown("chat", "agents")).toBe(false);
    expect(agentsShown("settings", "agents")).toBe(false);
  });
});
