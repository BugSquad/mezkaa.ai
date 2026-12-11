import type { Story } from "../types";

/** The chip text of a story that can run: its real state, not just "ready". */
export function playableChip(s: Story): string {
  return (s.status ?? "").trim().toLowerCase() === "in_progress" ? "in progress" : "ready";
}
