// Plain rules for the Pull requests screen's text. No React.
import type { PrTicket, PullCard, PullRow, PullState } from "../types";

export type StateTone = "open" | "draft" | "merged" | "closed" | "muted";

export function stateLabel(state: string | undefined): { text: string; tone: StateTone } {
  switch (state) {
    case "open": return { text: "Open", tone: "open" };
    case "draft": return { text: "Draft", tone: "draft" };
    case "merged": return { text: "Merged", tone: "merged" };
    case "closed": return { text: "Closed", tone: "closed" };
    case "unknown": return { text: "state unknown", tone: "muted" };
    case "not_asked": return { text: "not asked in the test copy", tone: "muted" };
    default: return { text: "…", tone: "muted" };
  }
}

export function stateOf(states: PullState[], url: string | null): PullState | undefined {
  if (url === null) return undefined;
  const want = url.toLowerCase();
  return states.find((s) => s.url.toLowerCase() === want);
}

export function allFailed(states: PullState[]): boolean {
  return states.length > 0 && states.every((s) => s.state === "unknown");
}

/** The states to show when the `pull_states` call itself failed: every row the
 *  core would ask about (a link and a repo) reads "state unknown", with the
 *  error as its tooltip, so `allFailed` is true for them. */
export function failedStates(cards: PullCard[], error: string): PullState[] {
  return cards
    .flatMap((c) => c.rows)
    .filter((r) => r.url !== null && r.repo !== null)
    .map((r) => ({ url: r.url!, state: "unknown", error }));
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

export function openedText(card: PullCard): string {
  if (card.opened_ms === null) return "";
  const d = new Date(card.opened_ms);
  const two = (n: number) => String(n).padStart(2, "0");
  return `opened ${d.getDate()} ${MONTHS[d.getMonth()]} ${two(d.getHours())}:${two(d.getMinutes())}`;
}

/** A failed delivery's line on the card: a feature whose PR exists was not updated; one with none did not open. */
export function failedLine(card: PullCard): string | null {
  if (!card.failed) return null;
  const exists = card.rows.some((r) => r.url !== null);
  return `${exists ? "The PR wasn't updated" : "The PR didn't open"}: ${card.failed.reason}`;
}

export function ticketMark(t: PrTicket): string {
  return t.parked ? `⏸ ${t.id} parked: ${t.parked}` : `✓ ${t.id}`;
}

export function rowBits(row: PullRow): string[] {
  const out: string[] = [];
  if (row.base) out.push(`into ${row.base}`);
  if (row.merge_after) out.push(`merge after ${row.merge_after}`);
  return out;
}
