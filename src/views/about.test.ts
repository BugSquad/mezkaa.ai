import { expect, test } from "vitest";
import notice from "../../NOTICE?raw";
import readme from "../../README.md?raw";
import { ATTRIBUTION, SOURCE_URL, aboutTitle } from "./about";
test("NOTICE and README carry the attribution line exactly", () => {
  expect(notice).toContain(ATTRIBUTION);
  expect(readme).toContain(ATTRIBUTION);
  expect(ATTRIBUTION.endsWith(SOURCE_URL)).toBe(true);
});
test("aboutTitle shows the version when known", () => {
  expect(aboutTitle("0.1.0")).toBe("Mezkaa 0.1.0");
  expect(aboutTitle(null)).toBe("Mezkaa");
});
