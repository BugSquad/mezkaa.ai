import { describe, expect, it } from "vitest";
import { engineRows, firstListing, isDesign, listFolder, needsFirstListing, type DesignServers } from "./designServerRules";

const store: DesignServers = {
  claude: {
    listed: ["claude.ai Figma", "github", "old-penpot"],
    ticked: ["claude.ai Figma", "old-penpot"],
    unticked: [],
    error: null,
    now: ["claude.ai Figma", "github"],
  },
};

describe("design servers", () => {
  // The Claude listing is a real model call: opening Settings lists only when nothing is stored.
  it("lists on open only when nothing is stored", () => {
    expect(needsFirstListing({})).toBe(true);
    expect(needsFirstListing(store)).toBe(false);
    expect(needsFirstListing({ codex: { listed: [], ticked: [], unticked: [], error: "no answer", now: [] } })).toBe(false);
  });

  // Fix wave item 4: a refused listing (the UI test copy refuses every listing) is shown once;
  // opening Settings again does not list again by itself, Refresh still does.
  it("does not list on open again after a refused listing", () => {
    const first = firstListing();
    expect(first.wanted({})).toBe(true);
    first.refused();
    expect(first.wanted({})).toBe(false);
    expect(first.wanted(store)).toBe(false);
    const other = firstListing();
    expect(other.wanted({})).toBe(true);
    expect(other.wanted(store)).toBe(false);
  });

  it("shows each listed name with its tick, kept names greyed as not listed now", () => {
    expect(engineRows(store, "claude")).toEqual([
      { name: "claude.ai Figma", ticked: true, listedNow: true },
      { name: "github", ticked: false, listedNow: true },
      { name: "old-penpot", ticked: true, listedNow: false },
    ]);
    expect(engineRows(store, "codex")).toEqual([]);
  });

  it("reads a tick as the Rust side does", () => {
    expect(isDesign(store, "claude", "github")).toBe(false);
    const s: DesignServers = { claude: { ...store.claude, ticked: ["github"], unticked: ["claude.ai Figma"] } };
    expect(isDesign(s, "claude", "github")).toBe(true);
    expect(isDesign(s, "claude", "claude.ai Figma")).toBe(false);
    expect(isDesign({}, "codex", "my-Zeplin")).toBe(true);
  });

  it("lists in the active project's first component, else in an empty folder", () => {
    expect(listFolder(["/p/app", "/p/api"])).toBe("/p/app");
    expect(listFolder([])).toBeNull();
  });
});
