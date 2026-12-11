import { useState } from "react";
import { rowKey, rowTitle, shownEarlier, showMarkAll, timeText, type NoticeRow } from "./notices";

export type NotificationsListProps = {
  rows: { needs: NoticeRow[]; earlier: NoticeRow[] };
  chosen: string | null;
  onChoose(key: string): void;
  onMarkAllRead(): void;
};

export default function NotificationsList({ rows, chosen, onChoose, onMarkAllRead }: NotificationsListProps) {
  const [showAll, setShowAll] = useState(false);
  const now = Date.now();
  const earlier = shownEarlier(rows.earlier, showAll);
  const item = (r: NoticeRow, mark: string, markClass: string) => (
    <button
      type="button"
      key={rowKey(r)}
      className={`notice-item${chosen === rowKey(r) ? " notice-item-open" : ""}`}
      onClick={() => onChoose(rowKey(r))}
    >
      <span className={`notice-mark ${markClass}`} aria-hidden="true">{mark}</span>
      <span className="notice-text">
        <span className="notice-title">{rowTitle(r)}</span>
        <span className="notice-time muted">{timeText(r.notice.ts_ms, now)}</span>
      </span>
    </button>
  );
  if (rows.needs.length === 0 && rows.earlier.length === 0) {
    return (
      <div className="chat-list notices-list">
        <p className="chat-empty">Nothing needs you, and no news yet.</p>
      </div>
    );
  }
  return (
    <div className="chat-list notices-list">
      <div className="notice-scroll">
        {showMarkAll(rows) && (
          <div className="notice-heading-row notice-markall">
            <button type="button" className="link" onClick={onMarkAllRead}>Mark all read</button>
          </div>
        )}
        {rows.needs.length > 0 && (
          <>
            <h3 className="notice-heading">Needs you</h3>
            {rows.needs.map((r) => item(r, "●", "notice-mark-red"))}
          </>
        )}
        {rows.earlier.length > 0 && (
          <>
            <h3 className="notice-heading">Earlier</h3>
            {earlier.map((r) =>
              item(r, r.notice.settled ? "✓" : r.notice.unread ? "●" : "○", r.notice.settled ? "notice-mark-done" : "notice-mark-dot"),
            )}
            {earlier.length < rows.earlier.length && (
              <button type="button" className="link" onClick={() => setShowAll(true)}>Show older</button>
            )}
          </>
        )}
      </div>
    </div>
  );
}
