// Idea mode in the chat: the track of stops, the look of each, and the save
// card's folder line. Plain functions; the components only draw them.

export const STOPS: { key: string; label: string }[] = [
  { key: "problem", label: "Problem" },
  { key: "must_haves", label: "Must-haves" },
  { key: "out_of_scope", label: "Out of scope" },
  { key: "flows", label: "Flows" },
  { key: "platform", label: "Platform" },
  { key: "stack", label: "Stack" },
  { key: "storage", label: "Storage" },
  { key: "services", label: "Services" },
  { key: "components", label: "Components" },
  { key: "testing", label: "Testing" },
  { key: "constraints", label: "Constraints" },
];

export type StopState = "open" | "settled" | "agreed_call";
export type IdeaState = { stops: Record<string, StopState>; now: string | null };
/** The save card as the Rust side sends it. */
export type SaveCardView = { name: string; checks: string[] };
/** `idea_get`'s result, and what the chat keeps per chat from `idea-event`. `active` is false
 *  when the session ended or is paused; `paused` says `$project-start` picks up where it stopped.
 *  `test_folder` is set only in the UI test copy: there the save card uses it instead of the
 *  native folder picker. */
export type IdeaView = {
  active: boolean;
  paused: boolean;
  state: IdeaState;
  card: SaveCardView | null;
  created_group: number | null;
  test_folder: string | null;
};
/** The payload of `idea-event`. */
export type IdeaEvent = IdeaView & { chat_id: number };

const stateOf = (s: IdeaState, key: string): StopState => s.stops[key] ?? "open";

/** A stop's look: `now` wins over `open` only. */
export function stopLook(s: IdeaState, key: string): "settled" | "call" | "now" | "open" {
  const v = stateOf(s, key);
  if (v === "settled") return "settled";
  if (v === "agreed_call") return "call";
  return s.now === key ? "now" : "open";
}

export function settledCount(s: IdeaState): number {
  return STOPS.filter((st) => stateOf(s, st.key) !== "open").length;
}

/** The green line's length: 0 at the first stop to 100 at the last, up to the last settled stop. */
export function fillPercent(s: IdeaState): number {
  let last = -1;
  STOPS.forEach((st, i) => {
    if (stateOf(s, st.key) !== "open") last = i;
  });
  return last <= 0 ? 0 : (last / (STOPS.length - 1)) * 100;
}

export function prefill(label: string): string {
  return `Let's talk about ${label.toLowerCase()}.`;
}

/** Mirror of Rust's `idea_project::folder_name`. */
function folderName(name: string): string {
  let out = "";
  let gap = false;
  for (const c of name) {
    if (/\s/u.test(c)) {
      gap = true;
      continue;
    }
    if (/[\p{Alphabetic}\p{N}]/u.test(c) || c === "-" || c === "_" || c === ".") {
      if (gap && out !== "") out += "-";
      gap = false;
      out += c;
    }
  }
  out = out.replace(/^[-.]+|[-.]+$/g, "");
  return out === "" ? "new-project" : out;
}

/** The path a "new folder" save would make, for the card's path line. */
export function folderPreview(parent: string, name: string): string {
  const base = parent.replace(/\/+$/, "");
  return `${base}/${folderName(name)}`;
}

/** The three shortcut buttons above the composer (start, pause, end), shown only in a General chat.
 *  Outside idea mode (no session, or paused) only start is on; in idea mode pause and end are; all
 *  are off while a reply streams. */
export function shortcutState(o: { isGeneral: boolean; ideaActive: boolean; replying: boolean }): {
  show: boolean;
  start: boolean;
  pause: boolean;
  end: boolean;
} {
  if (!o.isGeneral) return { show: false, start: false, pause: false, end: false };
  if (o.replying) return { show: true, start: false, pause: false, end: false };
  return { show: true, start: !o.ideaActive, pause: o.ideaActive, end: o.ideaActive };
}
