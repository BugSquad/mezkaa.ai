import AnswerBlock, { Lines, showsAnswers } from "./AnswerBlock";
import { answeredLine, buttonsFor, hhmm, timeText, canDismiss, type AnswerKind, type ButtonId, type NoticeRow } from "./notices";

export type NotificationDetailProps = {
  row: NoticeRow | null;
  /** The result lines of this notice's answers (oldest first). */
  lines: string[];
  /** An answer or a Start again is being carried out. */
  busy: boolean;
  onAction(row: NoticeRow, id: ButtonId): void;
  onDismiss(row: NoticeRow): void;
  onAnswer(row: NoticeRow, kind: AnswerKind, note: string | null): void;
  onGoTo(row: NoticeRow, storyId: string): void;
  canGoTo(row: NoticeRow, storyId: string): boolean;
};

function Section({ head, lines }: { head: string; lines: string[] }) {
  if (lines.length === 0) return null;
  return (
    <section className="notice-section">
      <h4>{head}</h4>
      {lines.map((l, i) => (
        <p key={i}>{l}</p>
      ))}
    </section>
  );
}

export default function NotificationDetail({ row, lines, busy, onAction, onDismiss, onAnswer, onGoTo, canGoTo }: NotificationDetailProps) {
  if (!row) {
    return (
      <section className="chat-main notice-detail">
        <p className="muted">Nothing needs you.</p>
      </section>
    );
  }
  const n = row.notice;
  const when = timeText(n.ts_ms, Date.now());
  const answered = answeredLine(n, hhmm);
  const block = showsAnswers(row);
  return (
    <section className="chat-main notice-detail">
      <h2>{n.title}</h2>
      <p className="muted">{[when, row.projectName].filter(Boolean).join(" · ")}</p>
      <Section head="What happened" lines={[n.reason, answered].filter((l): l is string => !!l)} />
      <Section head="What was tried" lines={n.tried} />
      <Section head="What to do" lines={n.what_to_do} />
      {block && <AnswerBlock key={`${row.projectId}:${n.id}`} row={row} lines={lines} busy={busy} onAnswer={onAnswer} onGoTo={onGoTo} canGoTo={canGoTo} />}
      <div className="notice-buttons">
        {buttonsFor(n).map((b) => (
          <button
            type="button"
            key={b.id}
            disabled={b.disabled !== null || (b.id === "again" && busy)}
            title={b.disabled ?? undefined}
            onClick={() => onAction(row, b.id)}
          >
            {b.label}
          </button>
        ))}
        {canDismiss(n) && (
          <button type="button" onClick={() => onDismiss(row)}>Dismiss</button>
        )}
      </div>
      {!block && <Lines lines={lines} />}
    </section>
  );
}
