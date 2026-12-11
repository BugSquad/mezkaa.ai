import { useState } from "react";
import { answerButtons, answerNote, type AnswerKind, type NoticeRow } from "./notices";

export type AnswerBlockProps = {
  row: NoticeRow;
  /** The result lines of this notice's answers, oldest first. */
  lines: string[];
  /** An answer is being carried out: every button waits. */
  busy: boolean;
  onAnswer(row: NoticeRow, kind: AnswerKind, note: string | null): void;
  /** The link of "Answer S-1 first.": choose that ticket's need. */
  onGoTo(row: NoticeRow, storyId: string): void;
  /** Whether that ticket has a need in the list (else its id is plain text). */
  canGoTo(row: NoticeRow, storyId: string): boolean;
};

/** True when the detail shows this block (or the "Answer ... first." line) for the row. */
export const showsAnswers = (row: NoticeRow): boolean =>
  !row.notice.settled && row.notice.answered === null && (row.notice.waits_for.length > 0 || row.notice.offer_kinds.length > 0);

/** The "Your answer" block of a parked ticket's detail (spec §10). */
export default function AnswerBlock({ row, lines, busy, onAnswer, onGoTo, canGoTo }: AnswerBlockProps) {
  const [text, setText] = useState("");
  const [noteError, setNoteError] = useState<string | null>(null);
  const n = row.notice;
  if (n.waits_for.length > 0) {
    return (
      <section className="notice-section notice-answer">
        <div className="form-stack">
        <p>
          Answer{" "}
          {n.waits_for.map((id, i) => (
            <span key={id}>
              {i > 0 && ", "}
              {canGoTo(row, id)
                ? <button type="button" className="link" onClick={() => onGoTo(row, id)}>{id}</button>
                : <code>{id}</code>}
            </span>
          ))}{" "}
          first.
        </p>
        <Lines lines={lines} />
        </div>
      </section>
    );
  }
  const buttons = answerButtons(n);
  const press = (kind: AnswerKind) => {
    const r = answerNote(text);
    setNoteError(r.error);
    if (r.error === null) onAnswer(row, kind, r.note);
  };
  const button = (b: { kind: AnswerKind; label: string }, primary: boolean) => (
    <button type="button" key={b.label} className={primary ? "primary" : "ghost"} disabled={busy} onClick={() => press(b.kind)}>
      {b.label}
    </button>
  );
  const allow = n.allow_path ? buttons.find((b) => b.kind.kind === "allow") : undefined;
  const inRow = buttons.filter((b) => b !== allow);
  return (
    <section className="notice-section notice-answer">
      <h4>Your answer</h4>
      <div className="form-stack">
      <div className="form-field">
        <textarea
          className="notice-note"
          rows={3}
          value={text}
          placeholder="A note for the worker (optional)"
          aria-label="A note for the worker"
          onChange={(e) => { setText(e.currentTarget.value); setNoteError(null); }}
        />
        {noteError && <span className="notice-error" role="alert">{noteError}</span>}
      </div>
      <div className="form-group">
        <div className="form-actions">{inRow.map((b) => button(b, b.kind.kind === "retry"))}</div>
        {allow && (
          <div className="form-actions">
            <span className="notice-allow-text">Allow writing to <code>{n.allow_path}</code> once</span>
            {button(allow, false)}
          </div>
        )}
      </div>
      <Lines lines={lines} />
      </div>
    </section>
  );
}

/** The result lines under the buttons, newest last. */
export function Lines({ lines }: { lines: string[] }) {
  if (lines.length === 0) return null;
  return (
    <div className="form-group">
      {lines.map((l, i) => (
        <span key={i} className="notice-line">{l}</span>
      ))}
    </div>
  );
}
