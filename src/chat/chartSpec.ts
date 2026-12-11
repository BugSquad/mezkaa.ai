// Validates the JSON inside a chart fence and shapes it for the chart component.

export type ChartSpec = {
  chart_type: "bar" | "line" | "pie";
  title?: string;
  labels: string[];
  datasets: { label: string; values: number[]; color?: string }[];
};

type Parsed = { ok: true; spec: ChartSpec } | { ok: false; reason: string };
const fail = (reason: string): Parsed => ({ ok: false, reason });

export function parseChart(source: string): Parsed {
  let raw: unknown;
  try {
    raw = JSON.parse(source);
  } catch {
    return fail("not valid JSON");
  }
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return fail("not a JSON object");
  const o = raw as Record<string, unknown>;
  const type = o.chart_type;
  if (type !== "bar" && type !== "line" && type !== "pie") return fail("unknown chart_type");

  if (!Array.isArray(o.labels) || o.labels.length < 1 || o.labels.length > 50) return fail("labels must be 1 to 50 entries");
  if (!o.labels.every((l) => typeof l === "string" || typeof l === "number")) return fail("labels must be strings or numbers");
  const labels = o.labels.map(String);

  if (!Array.isArray(o.datasets) || o.datasets.length < 1 || o.datasets.length > 8) return fail("datasets must be 1 to 8 entries");
  const datasets: ChartSpec["datasets"] = [];
  for (let n = 0; n < o.datasets.length; n++) {
    const d = o.datasets[n];
    if (typeof d !== "object" || d === null || Array.isArray(d)) return fail("a dataset is not an object");
    const ds = d as Record<string, unknown>;
    if (!Array.isArray(ds.values) || !ds.values.every((v) => typeof v === "number" && Number.isFinite(v))) {
      return fail("values must be finite numbers");
    }
    if (ds.values.length !== labels.length) return fail("labels and values differ in length");
    let label = typeof ds.label === "string" ? ds.label : `Series ${n + 1}`;
    if (label === "" || label === "label" || label === "__proto__" || datasets.some((x) => x.label === label)) {
      label = `${label} (${n + 1})`;
    }
    const item: ChartSpec["datasets"][number] = {
      label,
      values: ds.values as number[],
    };
    if (typeof ds.color === "string" && /^#[0-9a-fA-F]{3,8}$/.test(ds.color)) item.color = ds.color;
    datasets.push(item);
  }

  const spec: ChartSpec = { chart_type: type, labels, datasets };
  if (typeof o.title === "string") spec.title = o.title;
  if (type === "pie") {
    spec.datasets = [datasets[0]];
    if (datasets[0].values.some((v) => v < 0)) return fail("pie values must not be negative");
  }
  return { ok: true, spec };
}

export function chartRows(spec: ChartSpec): Record<string, string | number>[] {
  return spec.labels.map((label, i) => {
    const row: Record<string, string | number> = { label };
    for (const d of spec.datasets) row[d.label] = d.values[i];
    return row;
  });
}

// ---- x axis labels: every label stays visible ----

const cps = (s: string) => [...s];
const CHAR_PX = 6.5;
const LINE_PX = 14;

/** Wraps a label on spaces into lines of at most `maxChars` characters, at most `maxLines` lines. */
export function wrapLabel(label: string, maxChars: number, maxLines: number): string[] {
  const words = label.split(/\s+/).filter((w) => w !== "");
  if (words.length === 0) return [""];
  const lines: string[] = [];
  let cur = "";
  for (let w of words) {
    if (cps(w).length > maxChars) w = `${cps(w).slice(0, Math.max(0, maxChars - 1)).join("")}…`;
    if (cur === "") cur = w;
    else if (cps(cur).length + 1 + cps(w).length <= maxChars) cur = `${cur} ${w}`;
    else {
      lines.push(cur);
      cur = w;
    }
  }
  lines.push(cur);
  if (lines.length <= maxLines) return lines;
  const kept = lines.slice(0, maxLines);
  const last = cps(kept[maxLines - 1]);
  kept[maxLines - 1] = last.length + 1 <= maxChars ? `${last.join("")}…` : `${last.slice(0, maxChars - 1).join("")}…`;
  return kept;
}

export type AxisPlan = { mode: "wrap" | "slant" | "thin"; maxChars: number; lines: number; height: number };

/** How the x axis draws its labels: wrapped, slanted on one line, or slanted and thinned. */
export function axisPlan(labels: string[], plotWidth: number): AxisPlan {
  const width = plotWidth > 0 ? plotWidth : 520;
  const slot = width / Math.max(1, labels.length);
  if (slot >= 44) {
    const maxChars = Math.max(4, Math.floor((slot - 8) / CHAR_PX));
    const lines = Math.max(1, ...labels.map((l) => wrapLabel(l, maxChars, 3).length));
    return { mode: "wrap", maxChars, lines, height: 12 + lines * LINE_PX };
  }
  const longest = Math.max(0, ...labels.map((l) => cps(l).length));
  const height = 20 + Math.ceil(Math.min(14, longest) * CHAR_PX * 0.64);
  return { mode: slot >= 16 ? "slant" : "thin", maxChars: 14, lines: 1, height };
}
