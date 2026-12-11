import type { EditDraft, RmSelection } from "./roadmap";
import type { BoardTicket, TicketEditDraft, Writing } from "../types";

/** The screen's own state: the kind select, the selection, the Dropped column's fold and the edits
 *  under way, by feature id. RoadmapScreen holds it, so a reload of the view (and a visit to the
 *  understanding) keeps it. */
export interface ListUi {
  kind: string;
  selection: RmSelection | null;
  droppedOpen: boolean;
  drafts: Record<string, EditDraft>;
  errors: Record<string, string>;
  /** Ticket edit forms and their refusals, by `<feature id>:<ticket key>`. */
  ticketDrafts: Record<string, TicketEditDraft>;
  ticketErrors: Record<string, string>;
  /** The line of a feature's last approval, by feature id: `bad` is the red one. */
  notes: Record<string, { text: string; bad: boolean }>;
}

export const EMPTY_UI: ListUi = {
  kind: "all", selection: null, droppedOpen: false, drafts: {}, errors: {}, ticketDrafts: {}, ticketErrors: {}, notes: {},
};

export type FeatureCommand =
  | "roadmap_decide" | "roadmap_edit_feature" | "roadmap_add_feature" | "roadmap_add_from_finding"
  | "roadmap_edit_ticket" | "roadmap_delete_ticket";

/** What the screen does for the ticket parts (writing, approval). */
export interface TicketsApi {
  board: BoardTicket[];
  writing: Writing;
  /** A write, a write again or an approval is in flight anywhere. */
  busy: boolean;
  /** Writes one feature again: null when started, else the refusal's sentence. */
  writeAgain(feature: string, note: string): Promise<string | null>;
  approve(feature: string): void;
}

/** Carries out a command: null when done, the refusal's sentence, or undefined when a call under
 *  the same key is in flight (nothing sent). Unless `inline`, a refusal also shows under the header. */
export type Act = (key: string, cmd: FeatureCommand, args: Record<string, unknown>, inline: boolean) => Promise<string | null | undefined>;
