import { Fragment, useEffect, useRef, useState } from "react";
import type { TabId } from "./tabs";
import { runButton, type Chip, type StripPart } from "./strip";
import ActivityIcon from "./ActivityIcon";
import UpdatePill from "../../update/UpdatePill";
import "./frame.css";

interface Props {
  tab: TabId;
  parts: StripPart[];
  chips: Chip[];
  onChip: (id: number) => void;
  onNeeds: () => void;
  run: "idle" | "starting" | "running" | "stopping";
  /** Why ▶ and ☰ are disabled, or null. */
  blocked: string | null;
  onRun: () => void;
  onGuided: () => void;
  onStop: () => void;
  /** The ▾ panel's lines; null disables ▾. */
  detail: string[] | null;
  /** What the run here is doing (the snapshot's `activity`); null shows no icon. */
  activity?: string | null;
  /** A downloaded update is waiting: the "Update ready" pill shows at the right end and opens it. */
  onUpdate?: (() => void) | null;
}

export default function StatusStrip(p: Props) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const panelOpen = open && p.detail !== null && p.tab !== "all";

  // The panel closes for good when the tab changes or the run detail goes
  // away, so it never reopens by itself on the way back.
  const detailGone = p.detail === null;
  useEffect(() => {
    setOpen(false);
  }, [p.tab]);
  useEffect(() => {
    if (detailGone) setOpen(false);
  }, [detailGone]);

  useEffect(() => {
    if (!panelOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    const onDown = (e: MouseEvent) => {
      if (root.current && !root.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("mousedown", onDown);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("mousedown", onDown);
    };
  }, [panelOpen]);

  if (p.tab === "all") {
    return (
      <div className="strip">
        <div className="strip-left">
          {p.chips.length === 0 ? (
            <span className="strip-text">Nothing running</span>
          ) : (
            p.chips.map((c) => (
              <button
                key={c.id}
                className={`strip-chip ${c.tone}`}
                title={`Open ${c.name}`}
                onClick={() => p.onChip(c.id)}
              >● {c.name} · {c.text}</button>
            ))
          )}
        </div>
        {p.onUpdate && (
          <div className="strip-right">
            <UpdatePill onClick={p.onUpdate} />
          </div>
        )}
      </div>
    );
  }

  const guidedDisabled = p.run !== "idle" || p.blocked !== null;
  const btn = runButton(p.run, p.blocked);

  return (
    <div className="strip" ref={root}>
      <div className="strip-left">
        {p.parts.map((part, i) => (
          <Fragment key={i}>
            {i > 0 && <span className="strip-sep"> · </span>}
            {part.kind === "needs" ? (
              <button className="strip-needs" title="Open Notifications" onClick={p.onNeeds}>{part.text}</button>
            ) : (
              <span className={part.kind === "run" ? "strip-text strip-run" : "strip-text"} title={part.title}>
                {part.busy && <span className="strip-spinner" aria-hidden="true" />}
                {part.text}
              </span>
            )}
          </Fragment>
        ))}
      </div>
      <div className="strip-right">
        {p.onUpdate && <UpdatePill onClick={p.onUpdate} />}
        <ActivityIcon activity={p.activity} />
        <button
          className={btn.stop ? "strip-btn stop" : "strip-btn"}
          title={btn.title}
          disabled={btn.disabled}
          onClick={btn.stop ? p.onStop : p.onRun}
        >{btn.label}</button>
        <button
          className="strip-btn"
          title={p.blocked ?? "Guided Play: choose tickets"}
          disabled={guidedDisabled}
          onClick={p.onGuided}
        >☰</button>
        <button
          className="strip-btn"
          title="Run details"
          disabled={p.detail === null}
          onClick={() => setOpen(!open)}
        >{panelOpen ? "▴" : "▾"}</button>
      </div>
      {panelOpen && p.detail && (
        <div className="strip-panel">
          {p.detail.map((line, i) => <div key={i}>{line}</div>)}
        </div>
      )}
    </div>
  );
}
