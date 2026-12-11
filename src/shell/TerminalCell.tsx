import type { ReactNode } from "react";

interface Props {
  title: string;
  engine?: string;
  status?: string;
  closable: boolean;
  expanded: boolean;
  onClose?: () => void;
  onToggleExpand: () => void;
  children: ReactNode;
}

export default function TerminalCell(p: Props) {
  return (
    <div className={`term-cell ${p.expanded ? "expanded" : ""}`}>
      <div className="term-titlebar">
        <span className="term-title">{p.title}</span>
        {p.engine && <span className="engine-badge">{p.engine}</span>}
        {p.status && <span className="run-status">{p.status}</span>}
        <div className="term-actions">
          <button title={p.expanded ? "Restore" : "Expand"} onClick={p.onToggleExpand}>
            {p.expanded ? "▢" : "⤢"}
          </button>
          {p.closable && <button title="Close" onClick={p.onClose}>✕</button>}
        </div>
      </div>
      <div className="term-body">{p.children}</div>
    </div>
  );
}
