import { describe, it, expect } from "vitest";
import { parseChart, chartRows, wrapLabel, axisPlan } from "./chartSpec";

const ok = (o: unknown) => {
  const r = parseChart(JSON.stringify(o));
  if (!r.ok) throw new Error(r.reason);
  return r.spec;
};
const bad = (o: unknown) => {
  const r = parseChart(typeof o === "string" ? o : JSON.stringify(o));
  if (r.ok) throw new Error("expected failure");
  return r.reason;
};
const base = { chart_type: "bar", labels: ["a", "b"], datasets: [{ label: "S", values: [1, 2] }] };

describe("parseChart", () => {
  it("accepts a valid bar, line and pie", () => {
    for (const t of ["bar", "line", "pie"]) expect(ok({ ...base, chart_type: t }).chart_type).toBe(t);
  });
  it("not JSON", () => expect(bad("{nope")).toMatch(/json/i));
  it("an array", () => expect(bad([1])).toMatch(/object/i));
  it("unknown chart_type", () => expect(bad({ ...base, chart_type: "radar" })).toMatch(/chart_type/));
  it("empty labels", () => expect(bad({ ...base, labels: [] })).toMatch(/labels/));
  it("51 labels", () => {
    const labels = Array.from({ length: 51 }, (_, i) => `l${i}`);
    expect(bad({ ...base, labels, datasets: [{ values: labels.map(() => 1) }] })).toMatch(/labels/);
  });
  it("values length differs", () => {
    expect(bad({ ...base, datasets: [{ values: [1] }] })).toBe("labels and values differ in length");
  });
  it("a NaN or string value", () => {
    expect(bad({ ...base, datasets: [{ values: [1, "2"] }] })).toMatch(/values/);
    expect(bad('{"chart_type":"bar","labels":["a"],"datasets":[{"values":[null]}]}')).toMatch(/values/);
  });
  it("9 datasets", () => {
    const datasets = Array.from({ length: 9 }, () => ({ values: [1, 2] }));
    expect(bad({ ...base, datasets })).toMatch(/datasets/);
  });
  it("negative pie value", () => {
    expect(bad({ ...base, chart_type: "pie", datasets: [{ values: [1, -2] }] })).toMatch(/negative/);
  });
  it("numeric labels become strings", () => {
    expect(ok({ ...base, labels: [2020, 2021] }).labels).toEqual(["2020", "2021"]);
  });
  it("a bad color is dropped", () => {
    const s = ok({ ...base, datasets: [{ values: [1, 2], color: "red" }, { values: [1, 2], color: "#abc" }] });
    expect(s.datasets[0].color).toBeUndefined();
    expect(s.datasets[1].color).toBe("#abc");
  });
  it("defaults the dataset label", () => {
    expect(ok({ ...base, datasets: [{ values: [1, 2] }] }).datasets[0].label).toBe("Series 1");
  });
  it("a duplicate dataset name gets its position appended", () => {
    const s = ok({ ...base, datasets: [{ label: "Sales", values: [1, 2] }, { label: "Sales", values: [3, 4] }] });
    expect(s.datasets.map((d) => d.label)).toEqual(["Sales", "Sales (2)"]);
  });
  it("a dataset named label does not overwrite the category label", () => {
    const s = ok({ ...base, datasets: [{ label: "label", values: [1, 2] }] });
    expect(s.datasets[0].label).toBe("label (1)");
    expect(chartRows(s)[0]).toEqual({ label: "a", "label (1)": 1 });
  });
  it("empty and __proto__ dataset names are made safe", () => {
    const s = ok({ ...base, datasets: [{ label: "", values: [1, 2] }, { label: "__proto__", values: [1, 2] }] });
    expect(s.datasets.map((d) => d.label)).toEqual([" (1)", "__proto__ (2)"]);
  });
  it("pie keeps the first dataset", () => {
    const s = ok({ ...base, chart_type: "pie", datasets: [{ values: [1, 2] }, { values: [3, 4] }] });
    expect(s.datasets).toHaveLength(1);
  });
});

describe("chartRows", () => {
  it("chartRows builds one row per label", () => {
    const s = ok({ ...base, datasets: [{ label: "X", values: [1, 2] }, { label: "Y", values: [3, 4] }] });
    expect(chartRows(s)).toEqual([{ label: "a", X: 1, Y: 3 }, { label: "b", X: 2, Y: 4 }]);
  });
});

describe("wrapLabel", () => {
  it("wraps on spaces", () => {
    expect(wrapLabel("Waiting on Owner", 10, 3)).toEqual(["Waiting on", "Owner"]);
  });
  it("cuts a long single word", () => {
    expect(wrapLabel("Supercalifragilistic", 8, 3)).toEqual(["Superca…"]);
  });
  it("ends with an ellipsis when it needs more lines than allowed", () => {
    expect(wrapLabel("aaaa bbbb cccc dddd", 4, 3)).toEqual(["aaaa", "bbbb", "ccc…"]);
    expect(wrapLabel("aa bb cc dd", 5, 3)).toEqual(["aa bb", "cc dd"]);
    expect(wrapLabel("aa bb cc dd ee", 5, 2)).toEqual(["aa bb", "cc d…"]);
  });
  it("gives one empty line for an empty label", () => {
    expect(wrapLabel("", 10, 3)).toEqual([""]);
  });
});

describe("axisPlan", () => {
  const six = ["Backlog", "Ready", "Waiting on Owner", "In Progress", "In Review", "Done"];
  it("wraps the screenshot's labels so every one shows", () => {
    const p = axisPlan(six, 470);
    expect(p.mode).toBe("wrap");
    expect(p.lines).toBe(2);
    expect(p.height).toBe(12 + 2 * 14);
  });
  it("slants 20 labels and thins 60", () => {
    const twenty = Array.from({ length: 20 }, (_, i) => `Label number ${i}`);
    const p = axisPlan(twenty, 470);
    expect(p).toMatchObject({ mode: "slant", maxChars: 14, lines: 1 });
    expect(p.height).toBe(20 + Math.ceil(14 * 6.5 * 0.64));
    expect(axisPlan(Array.from({ length: 60 }, (_, i) => `L${i}`), 470).mode).toBe("thin");
  });
  it("treats an unmeasured width as 520", () => {
    expect(axisPlan(six, 0)).toEqual(axisPlan(six, 520));
    expect(axisPlan(six, -5)).toEqual(axisPlan(six, 520));
  });
});
