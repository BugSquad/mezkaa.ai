import { useId, type ReactNode } from "react";
import { dependsOnWords, ticketEdit } from "./roadmap";
import DesignLinksEditor from "../shell/DesignLinksEditor";
import { linkRows, shortUrl } from "../shell/designLinks";
import type { BoardTicket, DesignLink, Design, Feature, TicketDraft, TicketEditDraft } from "../types";

export function ticketDraftOf(t: TicketDraft): TicketEditDraft {
  return {
    title: t.title, user_story: t.user_story, context: t.context, requirements: [...t.requirements],
    acceptance: [...t.acceptance], ui_notes: t.ui_notes, data_contract: t.data_contract,
  };
}

interface Props {
  feature: Feature;
  ticket: TicketDraft;
  board: BoardTicket[];
  /** A command on this ticket is in flight. */
  busy: boolean;
  /** The edit form's values while the ticket is being edited, else null. */
  draft: TicketEditDraft | null;
  /** Why the last Save was refused, shown under the title. */
  error: string | null;
  onDraft(d: TicketEditDraft): void;
  onSave(): void;
  onCancel(): void;
  /** The draft is already on the Board (or being written): its links show as read-only rows. */
  placed: boolean;
  /** The links can be changed now (no writing is running). */
  canLink: boolean;
  /** Saves the whole list of links: null = saved, else the refusal. */
  onSaveLinks(links: DesignLink[]): Promise<string | null>;
}

function Part({ label, children }: { label: string; children: ReactNode }) {
  return (
    <section className="rm-detail-part">
      <div className="sd-label">{label}</div>
      {children}
    </section>
  );
}

function Text({ label, text }: { label: string; text: string }) {
  if (text.trim() === "") return null;
  return <Part label={label}><p className="rm-detail-text">{text}</p></Part>;
}

function Items({ label, items, numbered = false }: { label: string; items: string[]; numbered?: boolean }) {
  if (items.length === 0) return null;
  const lis = items.map((x, i) => <li key={i}>{x}</li>);
  return (
    <Part label={label}>
      {numbered ? <ol className="rm-detail-list">{lis}</ol> : <ul className="rm-detail-list">{lis}</ul>}
    </Part>
  );
}

const lines = (text: string): string[] => text.split("\n");

/** One ticket draft, read, or as fields while edited (lists as one entry per line). Everything is
 *  rendered as text. */
export default function TicketDraftView(p: Props) {
  const t = p.ticket;
  const ids = [useId(), useId(), useId(), useId(), useId(), useId(), useId()];
  const d = p.draft;

  if (d !== null) {
    const unchanged = ticketEdit(t, d) === null;
    return (
      <div
        className="form-group rm-ticket-edit"
        onKeyDown={(e) => {
          if (e.key === "Escape" && !e.nativeEvent.isComposing) {
            e.preventDefault();
            p.onCancel();
          }
        }}
      >
        <div className="form-field">
          <label className="field-label" htmlFor={ids[0]}>Title</label>
          <input id={ids[0]} className="path-input rm-prose" autoFocus value={d.title}
            onChange={(e) => p.onDraft({ ...d, title: e.currentTarget.value })} />
          {p.error !== null && <span className="bad" role="alert">{p.error}</span>}
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={ids[1]}>User story</label>
          <textarea id={ids[1]} className="path-input rm-prose" rows={3} value={d.user_story}
            onChange={(e) => p.onDraft({ ...d, user_story: e.currentTarget.value })} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={ids[2]}>Context</label>
          <textarea id={ids[2]} className="path-input rm-prose" rows={4} value={d.context}
            onChange={(e) => p.onDraft({ ...d, context: e.currentTarget.value })} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={ids[3]}>Requirements (one per line)</label>
          <textarea id={ids[3]} className="path-input rm-prose" rows={5} value={d.requirements.join("\n")}
            onChange={(e) => p.onDraft({ ...d, requirements: lines(e.currentTarget.value) })} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={ids[4]}>UI / Design notes</label>
          <textarea id={ids[4]} className="path-input rm-prose" rows={3} value={d.ui_notes}
            onChange={(e) => p.onDraft({ ...d, ui_notes: e.currentTarget.value })} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={ids[5]}>Data / API contract</label>
          <textarea id={ids[5]} className="path-input rm-prose" rows={3} value={d.data_contract}
            onChange={(e) => p.onDraft({ ...d, data_contract: e.currentTarget.value })} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={ids[6]}>Acceptance criteria (one per line)</label>
          <textarea id={ids[6]} className="path-input rm-prose" rows={5} value={d.acceptance.join("\n")}
            onChange={(e) => p.onDraft({ ...d, acceptance: lines(e.currentTarget.value) })} />
        </div>
        <div className="form-actions">
          <button type="button" className="primary rm-small" disabled={p.busy || unchanged} onClick={p.onSave}>Save</button>
          <button type="button" className="ghost rm-small" onClick={p.onCancel}>Cancel</button>
        </div>
      </div>
    );
  }

  const rows = linkRows({ links: t.design_links } as Design);
  const depends = dependsOnWords(t, p.feature, p.board);
  return (
    <div className="rm-ticket-body">
      <Text label="User story" text={t.user_story} />
      <Text label="Context" text={t.context} />
      <Items label="Requirements" items={t.requirements} numbered />
      <Text label="UI / Design notes" text={t.ui_notes} />
      <Text label="Data / API contract" text={t.data_contract} />
      <Items label="Acceptance criteria" items={t.acceptance} />
      <Items label="References" items={t.references} />
      <Items label="Depends on" items={depends} />
      <Part label="Design links">
        {p.placed || !p.canLink ? (
          <div className="form-group">
            {rows.length === 0 && <div className="sd-row sd-dim">No design links.</div>}
            {rows.map((r, i) => (
              <div className="sd-row" key={i}>
                <span>{r.tool}{r.label ? ` · ${r.label}` : ""}</span>
                <span className="sd-dim"> {shortUrl(r.url)}</span>
              </div>
            ))}
          </div>
        ) : (
          <DesignLinksEditor links={t.design_links} rows={rows} lock={null} onSave={p.onSaveLinks} />
        )}
      </Part>
    </div>
  );
}
