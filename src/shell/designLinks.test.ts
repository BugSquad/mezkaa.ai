import { describe, it, expect } from "vitest";
import type { Design } from "../types";
import { boardLinksLock, designTool, linkRows, LINKS_RUNNING, linksLockText, shortUrl } from "./designLinks";

describe("designTool", () => {
  it("names the tool from the host", () => {
    expect(designTool("https://www.figma.com/design/AbC/x?node-id=1-2")).toBe("Figma");
    expect(designTool("https://FIGMA.com/file/x")).toBe("Figma");
    expect(designTool("https://penpot.app/#/view/1")).toBe("Penpot");
    expect(designTool("https://design.penpot.app/#/view/1")).toBe("Penpot");
    expect(designTool("https://zeplin.io/p")).toBe("Zeplin");
    expect(designTool("https://app.zeplin.io/p")).toBe("Zeplin");
    expect(designTool("https://sketch.com/s/1")).toBe("Sketch");
    expect(designTool("https://framer.com/x")).toBe("Framer");
    expect(designTool("https://stitch.withgoogle.com/p")).toBe("Stitch");
  });
  it("falls back to Design", () => {
    expect(designTool("https://example.com/x")).toBe("Design");
    expect(designTool("https://notfigma.com/x")).toBe("Design");
    expect(designTool("garbage")).toBe("Design");
  });
});

describe("shortUrl", () => {
  it("keeps host and path and cuts with an ellipsis", () => {
    expect(shortUrl("https://www.figma.com/design/AbC")).toBe("figma.com/design/AbC");
    const s = shortUrl("https://figma.com/" + "a".repeat(100), 20);
    expect(s.length).toBe(20);
    expect(s.endsWith("…")).toBe(true);
  });
  it("keeps the bare path's \"/\" when a query or hash follows (B1)", () => {
    expect(shortUrl("https://penpot.app/#/view/trip-dates")).toBe("penpot.app/#/view/trip-dates");
    expect(shortUrl("https://figma.com/?x=1")).toBe("figma.com/?x=1");
    expect(shortUrl("https://figma.com/")).toBe("figma.com");
  });
});

describe("linkRows", () => {
  it("lists the old file and frames read-only, then the links", () => {
    const d: Design = {
      figma_file: "https://figma.com/file/old",
      frames: [{ name: "Home", node: "https://figma.com/file/old?node-id=1" }],
      links: [
        { url: "https://penpot.app/#/view/1", label: "Empty" },
        { url: "https://example.com/d", label: "" },
      ],
    };
    const rows = linkRows(d);
    expect(rows).toHaveLength(4);
    expect(rows[0]).toEqual({ tool: "Figma", label: "file", url: "https://figma.com/file/old", editable: false });
    expect(rows[1]).toEqual({ tool: "Figma", label: "Home", url: "https://figma.com/file/old?node-id=1", editable: false });
    expect(rows[2]).toEqual({ tool: "Penpot", label: "Empty", url: "https://penpot.app/#/view/1", editable: true });
    expect(rows[3].tool).toBe("Design");
    expect(rows[3].editable).toBe(true);
  });
  // Fix wave item 11: a read-only frame row shows the frame's state when it is not `default`.
  it("shows a frame's state unless it is default", () => {
    const d: Design = {
      frames: [
        { name: "Main list", node: "https://figma.com/file/a?node-id=1", state: "empty" },
        { name: "Main list", node: "https://figma.com/file/a?node-id=2", state: "default" },
        { name: "Detail", node: "https://figma.com/file/a?node-id=3", state: " Default " },
        { name: "Errors", node: null, state: null },
        { name: "", node: "https://figma.com/file/a?node-id=4", state: "loading" },
      ],
      links: [],
    };
    expect(linkRows(d).map((r) => r.label)).toEqual(["Main list (empty)", "Main list", "Detail", "Errors", "frame (loading)"]);
  });
  it("is empty without a design", () => {
    expect(linkRows(undefined)).toEqual([]);
  });
});

// Fix wave item 2 (ruling R5): the Board panel's lock is a hint from the card run and the
// ticket's own status only; the command's refusal is the authority, shown under the fields.
describe("boardLinksLock", () => {
  it("says running only for the card run or a status a run works on", () => {
    expect(boardLinksLock({ cardRunning: true, status: "ready", canSave: true })).toBe("running");
    expect(boardLinksLock({ cardRunning: false, status: "in_progress", canSave: true })).toBe("running");
    expect(boardLinksLock({ cardRunning: false, status: " In_Review ", canSave: true })).toBe("running");
    expect(boardLinksLock({ cardRunning: false, status: "ready", canSave: true })).toBeNull();
    expect(boardLinksLock({ cardRunning: false, status: "done", canSave: true })).toBeNull();
    expect(boardLinksLock({ cardRunning: false, status: null, canSave: true })).toBeNull();
  });
  it("is read-only, with no running claim, when the panel cannot save", () => {
    expect(boardLinksLock({ cardRunning: false, status: "ready", canSave: false })).toBe("readonly");
    expect(boardLinksLock({ cardRunning: true, status: "ready", canSave: false })).toBe("running");
  });
  it("words only the running lock", () => {
    expect(linksLockText("running")).toBe(LINKS_RUNNING);
    expect(LINKS_RUNNING).toBe("Links can't change while this ticket is running.");
    expect(linksLockText("readonly")).toBeNull();
    expect(linksLockText(null)).toBeNull();
  });
});
