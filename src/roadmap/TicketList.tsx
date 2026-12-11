import { boardView, featureStep, ticketTag, unplacedDrafts } from "./roadmap";
import type { BoardTicket, Feature, Writing } from "../types";

interface Props {
  feature: Feature;
  board: BoardTicket[];
  writing: Writing;
  /** The red or green line of the feature's last approval. */
  note: { text: string; bad: boolean } | null;
  onOpenTicket(id: string): void;
  /** Each draft is a link that calls it: the side panel opens the draft. */
  onOpenDraft(key: string): void;
}

/** A feature's `Tickets` part (spec §8.4, §8.5): its drafts, what was left out, its tickets on
 *  the Board. Nothing when it has nothing to show. */
export default function TicketList(p: Props) {
  const f = p.feature;
  const view = boardView(f, p.board);
  const rest = unplacedDrafts(f);
  const step = featureStep(f, p.writing);
  const has = f.tickets.length > 0 || f.tickets_left_out.length > 0 || f.tickets_note.trim() !== "" || view !== null;
  if (!has && step === null && p.note === null) return null;
  return (
    <section className="rm-detail-part rm-tickets">
      <div className="sd-label">Tickets</div>
      {step !== null && <p className="rm-tag" role="status">{step}</p>}
      {view !== null && (
        <ul className="rm-detail-list">
          {view.tickets.map((t) => (
            <li key={t.id}>
              {t.removed ? <span>{t.title}</span> : (
                <button type="button" className="rm-link" onClick={() => p.onOpenTicket(t.id)}>{t.title}</button>
              )}
              <span className="rm-tag"> · {t.stateLabel}</span>
            </li>
          ))}
        </ul>
      )}
      {rest.length > 0 && rest.length < f.tickets.length && <p className="rm-detail-text">Not on the Board yet:</p>}
      {rest.length > 0 && (
        <ul className="rm-ticket-list">
          {rest.map((t) => {
            return (
              <li className="rm-ticket" key={t.key}>
                <button type="button" className="rm-ticket-open" onClick={() => p.onOpenDraft(t.key)}>
                  <span className="rm-ticket-title">{t.title}</span>
                  <span className="rm-tag">{ticketTag(t)}</span>
                  <span className="rm-tag">{t.component}</span>
                  {t.edited && <span className="chip">edited</span>}
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {f.tickets_unchallenged && <p className="rm-warn">Not challenged: Munazir's run did not finish</p>}
      {f.tickets_note.trim() !== "" && <p className="rm-detail-text">Note to the writer: {f.tickets_note}</p>}
      {f.tickets_left_out.length > 0 && <p className="rm-detail-text">Left out by the checks:</p>}
      {f.tickets_left_out.length > 0 && (
        <ul className="rm-detail-list">
          {f.tickets_left_out.map((l, i) => <li key={i}>{l.title}: {l.check}</li>)}
        </ul>
      )}
      {p.note !== null && <p className={p.note.bad ? "bad" : "rm-ok"} role={p.note.bad ? "alert" : "status"}>{p.note.text}</p>}
    </section>
  );
}
