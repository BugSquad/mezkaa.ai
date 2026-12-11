import { describe, it, expect } from "vitest";
import { diffLines, changeHunks } from "./diff";

const file = (title: string, req: string, extra = "") =>
  `---\ntitle: ${title}\nstatus: ready\n---\nIntro\n\n## Requirements\n${req}\n\n## Other\nkeep\n${extra}`;

describe("diffLines", () => {
  it("diffLines marks removed and added lines", () => {
    expect(diffLines("a\nb\nc", "a\nx\nc")).toEqual([
      { op: "same", text: "a" },
      { op: "del", text: "b" },
      { op: "add", text: "x" },
      { op: "same", text: "c" },
    ]);
  });
  it("diffLines treats CRLF like LF", () => {
    expect(diffLines("a\r\nb\r\n", "a\nb\n").every((l) => l.op === "same")).toBe(true);
  });
});

describe("changeHunks", () => {
  it("changeHunks labels by the section heading above", () => {
    const h = changeHunks(file("T", "old"), file("T", "new"));
    expect(h).toEqual([
      { label: "Requirements", lines: [{ op: "del", text: "old" }, { op: "add", text: "new" }] },
    ]);
  });
  it("changeHunks labels a frontmatter change Title", () => {
    const h = changeHunks(file("A", "r"), file("B", "r"));
    expect(h.map((x) => x.label)).toEqual(["Title"]);
    expect(h[0].lines).toEqual([{ op: "del", text: "title: A" }, { op: "add", text: "title: B" }]);
  });
  it("changeHunks labels the preamble Top", () => {
    const h = changeHunks(file("T", "r"), file("T", "r").replace("Intro", "Hello"));
    expect(h.map((x) => x.label)).toEqual(["Top"]);
  });
  it("changeHunks gives an added section its own hunk", () => {
    const h = changeHunks(file("T", "r"), file("T", "r", "\n## Notes\nnew text\n"));
    const notes = h.find((x) => x.label === "Notes");
    expect(notes?.lines.map((l) => l.text)).toContain("## Notes");
    expect(notes?.lines.every((l) => l.op === "add")).toBe(true);
  });
  it("changeHunks is empty for equal texts", () => {
    expect(changeHunks(file("T", "r"), file("T", "r"))).toEqual([]);
  });
});

describe("diff details", () => {
  it("adding a section shows no stray empty add line", () => {
    const before = "---\nid: X\ntitle: T\n---\n\nx\n";
    const after = before + "\n## AC\n\ny\n";
    const h = changeHunks(before, after);
    const last = h[h.length - 1].lines;
    expect(last[last.length - 1]).toEqual({ op: "add", text: "y" });
  });
  it("a large input with one change is fast", () => {
    const shared = Array.from({ length: 3000 }, (_, i) => `line ${i}`);
    const a = [...shared, "old", ...shared].join("\n");
    const b = [...shared, "new", ...shared].join("\n");
    const t = Date.now();
    const d = diffLines(a, b);
    expect(Date.now() - t).toBeLessThan(1000);
    expect(d.filter((l) => l.op !== "same")).toEqual([
      { op: "del", text: "old" },
      { op: "add", text: "new" },
    ]);
  });
});

describe("changeHunks blank edges", () => {
  it("an appended section is one hunk labelled by its heading", () => {
    const before = "---\nid: X\ntitle: T\n---\n\nx\n";
    const h = changeHunks(before, before + "\n## AC\n\ny\n");
    expect(h.length).toBe(1);
    expect(h[0].label).toBe("AC");
    expect(h[0].lines[0]).toEqual({ op: "add", text: "## AC" });
  });
  it("a blank line between two changed lines stays", () => {
    const h = changeHunks("## R\nkeep\n", "## R\nkeep\na\n\nb\n");
    expect(h.length).toBe(1);
    expect(h[0].lines.map((l) => l.text)).toEqual(["a", "", "b"]);
  });
});
