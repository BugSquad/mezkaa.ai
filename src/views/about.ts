// What Settings → General's About block says. The attribution line is pinned
// against NOTICE and README.md by about.test.ts.
export const SOURCE_URL = "https://github.com/BugSquad/mezkaa.ai";
export const ATTRIBUTION = "Based on Mezkaa by BugSquad — https://github.com/BugSquad/mezkaa.ai";
export const COPYRIGHT = "© 2026 BugSquad · AGPL-3.0";

export function aboutTitle(version: string | null): string {
  return version ? `Mezkaa ${version}` : "Mezkaa";
}
