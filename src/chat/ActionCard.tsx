import { useMemo, useState } from "react";
import { canLookUp, canOpen, canShowChanges, canUndo, showUndone } from "./cards";
import { changeHunks } from "./diff";
import type { ActionResult } from "./types";

export default function ActionCard({ action, onUndo, onOpen, onLookUp }: { action: ActionResult; onUndo(): void; onOpen(): void; onLookUp(): void }) {
  const [open, setOpen] = useState(false);
  const edit = canShowChanges(action) ? (action.undo as { before: string; after: string }) : null;
  const hunks = useMemo(() => (edit ? changeHunks(edit.before, edit.after) : []), [edit?.before, edit?.after]); // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <div className={`chat-action${action.ok ? "" : " chat-action-warn"}`}>
      <div className="chat-action-row">
        <span className="chat-action-line">{action.line}</span>
        {canUndo(action) && (
          <button type="button" className="ghost" title="Undo this change" onClick={onUndo}>
            Undo
          </button>
        )}
        {canOpen(action) && (
          <button type="button" className="ghost" title="Open this story" onClick={onOpen}>
            Open
          </button>
        )}
        {canLookUp(action) && (
          <button type="button" className="ghost" title="Search the web for this question" onClick={onLookUp}>
            Look it up
          </button>
        )}
        {edit && (
          <button type="button" className="ghost" title="Show what this edit changed" onClick={() => setOpen(!open)}>
            {open ? "Hide changes" : "Show changes"}
          </button>
        )}
        {showUndone(action) && <span className="chat-action-undone">Undone</span>}
      </div>
      {action.kind === "unreadable" && action.note ? (
        <details className="chat-action-details">
          <summary>Details</summary>
          <pre>{action.note}</pre>
        </details>
      ) : (
        action.note && <div className="chat-action-note">{action.note}</div>
      )}
      {edit && open && (
        <div className="chat-action-diff">
          {hunks.map((h, i) => (
            <div key={i} className="chat-action-hunk">
              <div className="chat-action-hunk-label">{h.label}</div>
              <div className="chat-action-hunk-lines">
                {h.lines.map((l, k) => (
                  <div key={k} className={`chat-diff-line chat-diff-${l.op}`}>
                    {l.op === "del" ? "\u2212 " : "+ "}
                    {l.text}
                  </div>
                ))}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
