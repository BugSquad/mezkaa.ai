// A split parent ticket (`status: split`) and its phases `<parent>-P<n>`. No React.
import type { Story } from "../types";

export function isSplitParent(s: Story): boolean {
  return (s.status ?? "").trim().toLowerCase() === "split";
}

export function splitPhases(parentId: string, stories: Story[]): string[] {
  const prefix = `${parentId}-P`;
  const num = (id: string) => (id.startsWith(prefix) && /^\d+$/.test(id.slice(prefix.length)) ? Number(id.slice(prefix.length)) : null);
  return stories
    .map((s) => ({ id: s.id, n: num(s.id) }))
    .filter((x): x is { id: string; n: number } => x.n !== null)
    .sort((a, b) => a.n - b.n)
    .map((x) => x.id);
}

export function splitNote(phases: string[]): string | null {
  return phases.length === 0 ? null : `Split into ${phases.join(", ")}`;
}
