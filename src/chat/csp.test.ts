import { describe, it, expect } from "vitest";
// Read as text through Vite's ?raw import: the repo has no @types/node, and tsc checks tests too.
import html from "../../index.html?raw";

// The content security policy in index.html is what guarantees that text an engine has read
// (a chat reply, a diagram) cannot make the webview fetch from outside the app.
function policy(): Map<string, string[]> {
  const tag = /<meta\s+http-equiv="Content-Security-Policy"\s+content="([^"]*)"\s*\/?>/i.exec(html);
  expect(tag, "the CSP meta tag is in index.html").not.toBeNull();
  const map = new Map<string, string[]>();
  for (const part of tag![1].split(";")) {
    const [name, ...sources] = part.trim().split(/\s+/);
    if (name) map.set(name.toLowerCase(), sources);
  }
  return map;
}

describe("index.html content security policy", () => {
  it("lets images come only from the app, data, blob and the asset protocol", () => {
    const img = policy().get("img-src");
    expect(img).toBeDefined();
    const remote = img!.filter((s) => /^(https?:|\*)/i.test(s) || s.includes("*"));
    expect(remote).toEqual(["http://asset.localhost"]);
  });
  it("restricts styles, fonts, media and objects", () => {
    const p = policy();
    for (const d of ["style-src", "font-src", "media-src", "object-src"]) expect(p.has(d), d).toBe(true);
    for (const d of ["font-src", "media-src"]) {
      expect(p.get(d)!.filter((s) => /^(https?:|\*)/i.test(s) || s.includes("*")), d).toEqual([]);
    }
    expect(p.get("object-src")).toEqual(["'none'"]);
  });
  it("leaves scripts, connections and the default alone (Vite's hot reload and Tauri's IPC)", () => {
    const p = policy();
    for (const d of ["default-src", "script-src", "connect-src"]) expect(p.has(d), d).toBe(false);
  });
});
