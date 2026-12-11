// The strip's activity icon (I6): which icon and label stand for the run
// snapshot's `activity` (`orchestrator::activity` in Rust). Pure.

export type ActivityKind = "planning" | "coding" | "reviewing" | "working";

const LABELS: Record<ActivityKind, string> = {
  planning: "Planning",
  coding: "Writing code",
  reviewing: "Reviewing",
  working: "Working",
};

/** The icon and label for `a`, or null when there is no activity or `a` is not one we know. */
export function activityView(a: string | null | undefined): { kind: ActivityKind; label: string } | null {
  if (a == null || !Object.prototype.hasOwnProperty.call(LABELS, a)) return null;
  const kind = a as ActivityKind;
  return { kind, label: LABELS[kind] };
}
