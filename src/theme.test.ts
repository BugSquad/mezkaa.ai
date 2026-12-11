import { describe, it, expect } from "vitest";
import { THEME } from "./theme";

// Every stylesheet as text, through Vite: the repo has no @types/node, and tsc checks tests too.
const sheets = import.meta.glob("./**/*.css", { query: "?raw", import: "default", eager: true }) as Record<
  string,
  string
>;

// The components and plain modules as text, to find every CSS variable they read.
const sources = import.meta.glob(["./**/*.tsx", "./**/*.ts", "!./**/*.test.ts"], {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

// Stylesheets that still hard-code colours; each later restyle task removes its file from here.
const PENDING: string[] = [];

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

function rootBlock(css: string): string {
  const m = /:root\s*\{([^}]*)\}/.exec(stripComments(css));
  return m ? m[1] : "";
}

function tokens(): Map<string, string> {
  const map = new Map<string, string>();
  const re = /(--[\w-]+)\s*:\s*([^;]+);/g;
  const body = rootBlock(sheets["./App.css"]);
  let m: RegExpExecArray | null;
  while ((m = re.exec(body))) map.set(m[1], m[2].trim());
  return map;
}

function token(name: string): string {
  const v = tokens().get(name);
  expect(v, `${name} is defined in :root`).toBeDefined();
  return v!;
}

/** A token's value with `var(--x)` references to other tokens followed to the end. */
function resolved(name: string): string {
  let v = token(name);
  for (let n = 0; n < 5; n++) {
    const m = /^var\(\s*(--[\w-]+)\s*\)$/.exec(v);
    if (!m) break;
    v = token(m[1]);
  }
  return v;
}

/** The colour and alpha of a token written as `rgba(r, g, b, a)`. */
function rgbaToken(name: string): { rgb: Rgb; alpha: number } {
  const m = /rgba\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*([\d.]+)\s*\)/.exec(token(name));
  expect(m, `${name} is an rgba colour`).not.toBeNull();
  return { rgb: [Number(m![1]), Number(m![2]), Number(m![3])], alpha: Number(m![4]) };
}

/** Every rule of a stylesheet as [selector, body], comments removed. */
function rules(css: string): [string, string][] {
  return [...stripComments(css).matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((m) => [m[1].trim(), m[2]]);
}

type Rgb = [number, number, number];

function hex(h: string): Rgb {
  const s = h.replace("#", "");
  return [0, 2, 4].map((i) => parseInt(s.slice(i, i + 2), 16)) as Rgb;
}

/** Hue apart by 30° or saturation apart by 0.25: two colours a reader tells apart. */
function apart(a: Rgb, b: Rgb): { ok: boolean; dh: number; ds: number } {
  const x = hsl(a);
  const y = hsl(b);
  const dh = Math.min(Math.abs(x.h - y.h), 360 - Math.abs(x.h - y.h));
  const ds = Math.abs(x.s - y.s);
  return { ok: dh >= 30 || ds >= 0.25, dh, ds };
}

/** The green glow at its brightest over the base: the lightest ground text sits on. */
function glowGround(): Rgb {
  const g = rgbaToken("--glow-green");
  return over(g.rgb, g.alpha, hex(token("--bg")));
}

function over(fg: Rgb, alpha: number, bg: Rgb): Rgb {
  return fg.map((c, i) => c * alpha + bg[i] * (1 - alpha)) as Rgb;
}

function lum([r, g, b]: Rgb): number {
  const f = (c: number) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
}

function contrast(a: Rgb, b: Rgb): number {
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

function hsl([r, g, b]: Rgb): { h: number; s: number } {
  const [R, G, B] = [r / 255, g / 255, b / 255];
  const max = Math.max(R, G, B);
  const min = Math.min(R, G, B);
  const d = max - min;
  const l = (max + min) / 2;
  const s = d === 0 ? 0 : d / (1 - Math.abs(2 * l - 1));
  let h = 0;
  if (d !== 0) {
    if (max === R) h = ((G - B) / d) % 6;
    else if (max === G) h = (B - R) / d + 2;
    else h = (R - G) / d + 4;
    h *= 60;
    if (h < 0) h += 360;
  }
  return { h, s };
}

describe("theme tokens", () => {
  it("mirrors the CSS tokens", () => {
    expect(THEME.bg).toBe(token("--bg"));
    expect(THEME.text).toBe(token("--text"));
    expect(THEME.text2).toBe(token("--text-2"));
    expect(THEME.termBg).toBe(token("--term-bg"));
  });

  it("blurs no card or column", () => {
    for (const [file, css] of Object.entries(sheets)) {
      const rules = stripComments(css).matchAll(/([^{}]+)\{([^{}]*)\}/g);
      for (const [, selector, body] of rules) {
        if (!/backdrop-filter/.test(body)) continue;
        expect(/\.[\w-]*(card|col)\b/.test(selector), `${file}: ${selector.trim()} blurs`).toBe(false);
      }
    }
  });

  it("keeps the drag ghost fixed and click-through", () => {
    const css = stripComments(sheets["./App.css"]);
    const m = /\.kanban-card\.kanban-ghost\s*\{([^}]*)\}/.exec(css);
    expect(m, "the ghost rule exists").not.toBeNull();
    expect(m![1]).toMatch(/position:\s*fixed/);
    expect(m![1]).toMatch(/pointer-events:\s*none/);
    expect(m![1]).toMatch(/box-shadow:/);
  });

  it("keeps text readable", () => {
    const bg = hex(token("--bg"));
    const glow = glowGround();
    expect(contrast(hex(token("--text")), bg)).toBeGreaterThanOrEqual(7);
    expect(contrast(hex(token("--text-2")), bg)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(hex(token("--text-2")), glow)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(hex(token("--text-3")), bg)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(hex(token("--text-3")), glow)).toBeGreaterThanOrEqual(3);
    expect(contrast(hex(token("--text-3")), bg)).toBeLessThan(contrast(hex(token("--text-2")), bg));
  });

  it("keeps the status hues apart", () => {
    const names = ["--st-ready", "--st-running", "--st-review", "--st-test", "--st-done", "--st-human", "--st-error"];
    for (let i = 0; i < names.length; i++) {
      for (let j = i + 1; j < names.length; j++) {
        const r = apart(hex(token(names[i])), hex(token(names[j])));
        expect(r.ok, `${names[i]} vs ${names[j]}: hue ${r.dh}, sat ${r.ds}`).toBe(true);
      }
    }
  });

  it("draws a focus ring of at least 3:1, the accent apart from the control", () => {
    // `0 0 0 <inner>px var(--bg), 0 0 0 <outer>px var(--accent)`: a gap in the base, then the full accent.
    const ring = /^0 0 0 (\d+)px var\(--bg\),\s*0 0 0 (\d+)px var\(--accent\)$/.exec(token("--focus-ring"));
    expect(ring, "--focus-ring is a base gap and a full accent ring").not.toBeNull();
    expect(Number(ring![2]) - Number(ring![1])).toBeGreaterThanOrEqual(2);
    // Where an outer ring would be clipped by a scrolling row, the ring is drawn inside the control.
    expect(token("--focus-ring-inset")).toMatch(/^inset 0 0 0 [2-9]px var\(--accent\)$/);
    const accent = hex(token("--accent"));
    expect(contrast(accent, hex(token("--bg")))).toBeGreaterThanOrEqual(3);
    expect(contrast(accent, glowGround())).toBeGreaterThanOrEqual(3);
  });

  it("shows the focus ring wherever a control drops its outline", () => {
    for (const [file, css] of Object.entries(sheets)) {
      const all = rules(css);
      for (const [selector, body] of all) {
        if (!/outline:\s*(none|0)\b/.test(body)) continue;
        for (const part of selector.split(",").map((s) => s.trim())) {
          const base = part.replace(/:focus(-visible)?/g, "");
          const ringed = all.some(
            ([sel, b]) =>
              sel.split(",").some((s) => s.trim() === `${base}:focus-visible` || s.trim() === `${base}:focus`) &&
              /var\(--focus-ring(-inset)?\)/.test(b),
          );
          expect(ringed, `${file}: ${part} drops its outline with no focus ring`).toBe(true);
        }
      }
    }
  });

  it("keeps a modal's text legible without the backdrop's blur", () => {
    // A snapshot of the webview draws no backdrop blur, and text behind an 0.86 fill showed through.
    const m = /rgba\(\s*\d+\s*,\s*\d+\s*,\s*\d+\s*,\s*([\d.]+)\s*\)/.exec(token("--modal-fill"));
    expect(m, "--modal-fill is an rgba colour").not.toBeNull();
    expect(Number(m![1])).toBeGreaterThanOrEqual(0.93);
  });

  it("sets text inputs in the UI typeface; monospace only through .mono", () => {
    const css = stripComments(sheets["./App.css"]);
    const base = /(?:^|\})\s*\.path-input\s*\{([^}]*)\}/.exec(css);
    expect(base, "the .path-input rule exists").not.toBeNull();
    expect(base![1]).not.toMatch(/monospace/);
    const mono = /(?:^|\})\s*\.mono\s*\{([^}]*)\}/.exec(css);
    expect(mono, "the .mono rule exists").not.toBeNull();
    expect(mono![1]).toMatch(/monospace/);
    // .mono must come after .path-input to win at the same specificity.
    expect(css.indexOf(mono![0])).toBeGreaterThan(css.indexOf(base![0]));
  });

  it("draws its own check box (the macOS webview ignores accent-color)", () => {
    const css = stripComments(sheets["./App.css"]);
    const box = /input\[type="checkbox"\]\s*\{([^}]*)\}/.exec(css);
    expect(box, "the check box rule exists").not.toBeNull();
    expect(box![1]).toMatch(/(?:^|[;\s])appearance:\s*none/);
    expect(css).toMatch(/input\[type="checkbox"\]:checked\s*\{[^}]*var\(--accent-grad\)/);
    expect(css).toMatch(/input\[type="checkbox"\]:focus-visible\s*\{[^}]*var\(--focus-ring\)/);
    expect(css).toMatch(/:root\s*\{[^}]*color-scheme:\s*dark/);
  });

  it("draws an unticked check box that can be seen, and leaves a ticked one alone on hover", () => {
    const css = stripComments(sheets["./App.css"]);
    const box = /input\[type="checkbox"\]\s*\{([^}]*)\}/.exec(css)![1];
    const m = /border:\s*1px solid color-mix\(in srgb, var\(--text-3\) (\d+)%, transparent\)/.exec(box);
    expect(m, "the unticked border is --text-3, mixed").not.toBeNull();
    const bg = hex(token("--bg"));
    const edge = over(hex(token("--text-3")), Number(m![1]) / 100, bg);
    expect(contrast(edge, bg)).toBeGreaterThanOrEqual(3);
    expect(css).toMatch(/input\[type="checkbox"\]:hover:not\(:checked\):not\(:disabled\)\s*\{/);
    expect(css).not.toMatch(/input\[type="checkbox"\]:hover:not\(:disabled\)\s*\{/);
    // A read-only Markdown checklist is disabled but must stay as visible as any text.
    expect(css).toMatch(/\.md-check input:disabled\s*\{[^}]*opacity:\s*1\b/);
    // The app draws its own box: accent-color does nothing, and there is no radio button.
    for (const [file, sheet] of Object.entries(sheets)) {
      expect(stripComments(sheet), `${file} sets accent-color`).not.toMatch(/accent-color/);
      expect(stripComments(sheet), `${file} styles a radio`).not.toMatch(/type="radio"/);
    }
  });

  it("blurs a modal's backdrop, not the modal on it", () => {
    const all = rules(sheets["./App.css"]);
    const body = (sel: string) => all.find(([s]) => s === sel)?.[1];
    expect(body(".modal-backdrop"), "the backdrop rule exists").toMatch(/backdrop-filter/);
    expect(body(".modal"), "the modal rule exists").toBeDefined();
    expect(body(".modal")).not.toMatch(/backdrop-filter/);
  });

  it("keeps the chart series in the theme's colours, each apart from the next", () => {
    expect(token("--chart-1"), "the first series is the accent").toBe("var(--accent)");
    const series = [1, 2, 3, 4, 5, 6, 7, 8].map((n) => resolved(`--chart-${n}`));
    for (const v of series) expect(v).toMatch(/^#[0-9a-fA-F]{6}$/);
    // A pie's last slice touches its first, so the pair 8 → 1 counts too.
    for (let i = 0; i < series.length; i++) {
      const j = (i + 1) % series.length;
      const r = apart(hex(series[i]), hex(series[j]));
      expect(r.ok, `--chart-${i + 1} vs --chart-${j + 1}: hue ${r.dh}, sat ${r.ds}`).toBe(true);
    }
    expect(new Set(series).size).toBe(series.length);
  });

  it("underlines a link at rest, so it is not told by colour alone", () => {
    for (const [file, css] of Object.entries(sheets)) {
      for (const [selector, body] of rules(css)) {
        const accentText = /(?:^|[;\s])color:\s*var\(--accent\)/.test(body);
        expect(accentText && /text-decoration:\s*none/.test(body), `${file}: ${selector} is a link with no underline`).toBe(
          false,
        );
      }
    }
    expect(token("--link-line")).toMatch(/var\(--accent\)/);
  });

  it("keeps a band off the floating sidebar: the chat list and the config header are inset panels", () => {
    const find = (file: string, sel: string) => rules(sheets[file]).find(([s]) => s === sel)?.[1] ?? "";
    // The strip sits 10px off the sidebar; these start where it does, rounded as a panel.
    const left = find("./notices/notices.css", ".chat-left");
    expect(left).toMatch(/margin:\s*\d+px 0 10px 10px/);
    expect(left).toMatch(/border-radius:\s*var\(--r-panel\)/);
    expect(left).toMatch(/border:\s*1px solid var\(--glass-line\)/);
    const head = find("./App.css", ".settings-header");
    expect(head).toMatch(/margin:\s*\d+px 10px 0/);
    expect(head).toMatch(/border-radius:\s*var\(--r-panel\)/);
    expect(head).toMatch(/border:\s*1px solid var\(--glass-line\)/);
  });

  it("defines its tokens only in App.css's :root, and reads only defined ones", () => {
    for (const [file, css] of Object.entries(sheets)) {
      if (file === "./App.css") continue;
      expect(stripComments(css), `${file} has a :root block`).not.toMatch(/:root\s*\{/);
    }
    const defined = new Set<string>();
    const texts = [...Object.values(sheets), ...Object.values(sources)].map(stripComments);
    for (const t of texts) {
      for (const m of t.matchAll(/(--[\w-]+)\s*:/g)) defined.add(m[1]);
      for (const m of t.matchAll(/["'](--[\w-]+)["']\s*:/g)) defined.add(m[1]);
    }
    for (const [file, text] of [...Object.entries(sheets), ...Object.entries(sources)]) {
      for (const m of stripComments(text).matchAll(/var\(\s*(--[\w-]*[\w])/g)) {
        // `var(--chart-${n})`: a name built at run time, its prefix ends in "-".
        if (text.slice(m.index! + m[0].length).startsWith("-$")) continue;
        expect(defined.has(m[1]), `${file} reads ${m[1]}, which nothing defines`).toBe(true);
      }
    }
  });

  it("lists only stylesheets that exist", () => {
    for (const file of PENDING) expect(sheets[file], `${file} is not a stylesheet`).toBeDefined();
  });

  it("hard-codes no theme colour outside :root", () => {
    const colour = /#[0-9a-fA-F]{3,8}\b|(?:rgba?|hsla?)\(\s*\d/;
    for (const [file, css] of Object.entries(sheets)) {
      const rest = stripComments(css).replace(/:root\s*\{[^}]*\}/g, "");
      const dirty = colour.test(rest);
      if (PENDING.includes(file)) {
        expect(dirty, `${file} is clean: remove it from PENDING`).toBe(true);
      } else {
        expect(dirty, `${file} hard-codes a colour`).toBe(false);
      }
    }
  });
});
