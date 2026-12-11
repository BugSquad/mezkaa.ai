import { useEffect, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { QcEvent, QcVerdict, Story, ViewColumn } from "../types";
import { renderMarkdown } from "./markdown";
import QcPanel from "../views/QcPanel";
import DesignLinksEditor from "./DesignLinksEditor";
import { boardLinksLock, linkRows } from "./designLinks";

interface Props {
  story: Story;
  onClose: () => void;
  onVerify?: (story: Story) => void;
  verifying?: boolean;
  qcPhases?: QcEvent[];
  qcVerdict?: QcVerdict | null;
  componentPath?: string;
  /** Columns the card can move to (no "Needs you", not the current one). */
  moveColumns?: ViewColumn[];
  moveDisabled?: boolean;
  onMove?: (col: ViewColumn) => void;
  /** The ticket's card run is going: the design links show without Add or × (with the status, `boardLinksLock`). */
  cardRunning?: boolean;
  /** Called after the design links were saved, so the Board reloads. */
  onLinksChanged?: () => void;
}

function Chip({ children }: { children: ReactNode }) {
  return <span className="chip">{children}</span>;
}

export default function StoryDetailsPanel({ story, onClose, onVerify, verifying, qcPhases, qcVerdict, componentPath, moveColumns, moveDisabled, onMove, cardRunning, onLinksChanged }: Props) {
  const d = story.design;
  const q = story.qc;
  const r = story.references;
  const refCount = r ? r.api.length + r.db.length + r.assets.length + r.conventions.length : 0;
  const hasFrame = !!(d && d.frames.length > 0);

  const [decisions, setDecisions] = useState<string[]>([]);
  useEffect(() => {
    let ignore = false;
    if (!componentPath || !story.id) { setDecisions([]); return; }
    invoke<string[]>("read_story_decisions", { componentPath, storyId: story.id })
      .then((lines) => { if (!ignore) setDecisions(lines); })
      .catch(() => { if (!ignore) setDecisions([]); });
    return () => { ignore = true; };
  }, [componentPath, story.id]);

  return (
    <aside className="story-details">
      <div className="story-details-head">
        <span className="story-id">{story.id || "—"}</span>
        <button className="ghost sd-close" title="Close" onClick={onClose}>✕</button>
      </div>
      <h2 className="sd-title">{story.title || "(untitled)"}</h2>
      {onMove && moveColumns && (
        <div className="sd-row">
          <label>
            Move to{" "}
            <select
              value=""
              disabled={moveDisabled || moveColumns.length === 0}
              onChange={(e) => {
                const col = moveColumns.find((c) => c.key === e.target.value);
                if (col) onMove(col);
              }}
            >
              <option value="" disabled>Move to…</option>
              {moveColumns.map((c) => <option key={c.key} value={c.key}>{c.label}</option>)}
            </select>
          </label>
        </div>
      )}
      {onVerify && (
        <div className="sd-row">
          <button
            className="ghost"
            disabled={!hasFrame || !!verifying}
            title={hasFrame ? "Run visual QC against the story's first design frame" : "No design frame on this story"}
            onClick={() => onVerify(story)}
          >
            {verifying ? "Verifying…" : "Verify visually"}
          </button>
        </div>
      )}

      {story.error ? (
        <div className="alert">Parse error: {story.error}</div>
      ) : (
        <div className="sd-scroll">
          <div className="sd-chips">
            {story.type && <Chip>{story.type}</Chip>}
            {story.priority && <Chip>{story.priority}</Chip>}
            {story.status && <Chip>{story.status}</Chip>}
            {story.estimate && <Chip>est {story.estimate}</Chip>}
            {story.platform && <Chip>{story.platform}</Chip>}
            {(story.component ?? []).map((c) => <Chip key={c}>{c}</Chip>)}
            {story.labels.map((l) => <Chip key={l}>#{l}</Chip>)}
          </div>

          {story.depends_on.length > 0 && (
            <section className="sd-section">
              <div className="sd-label">Depends on</div>
              <div className="sd-chips">{story.depends_on.map((x) => <Chip key={x}>{x}</Chip>)}</div>
            </section>
          )}

          {(d || (onLinksChanged && componentPath && !story.error)) && (
            <section className="sd-section">
              <div className="sd-label">Design</div>
              <DesignLinksEditor
                links={d?.links ?? []}
                rows={linkRows(d ?? undefined)}
                lock={boardLinksLock({ cardRunning: !!cardRunning, status: story.status, canSave: !!componentPath && !!onLinksChanged })}
                onSave={async (links) => {
                  try {
                    await invoke("story_set_design_links", { storyFile: story.file, componentPath, links });
                  } catch (e) {
                    return String(e);
                  }
                  onLinksChanged?.();
                  return null;
                }}
                note={d?.theme_ref ? <div className="sd-row sd-dim">theme: {d.theme_ref}</div> : null}
              />
            </section>
          )}

          {q && (q.route || q.nav_flow || q.test_env || q.states_to_capture.length > 0) && (
            <section className="sd-section">
              <div className="sd-label">QC</div>
              {q.route && <div className="sd-row">route: <span className="mono small">{q.route}</span></div>}
              {q.nav_flow && <div className="sd-row">nav_flow: <span className="mono small">{q.nav_flow}</span></div>}
              {q.test_env && <div className="sd-row">test_env: {q.test_env}</div>}
              {q.states_to_capture.length > 0 && (
                <div className="sd-chips">{q.states_to_capture.map((s) => <Chip key={s}>{s}</Chip>)}</div>
              )}
            </section>
          )}

          {r && refCount > 0 && (
            <section className="sd-section">
              <div className="sd-label">References</div>
              {(["api", "db", "assets", "conventions"] as const).map((k) =>
                r[k].length > 0 ? (
                  <div className="sd-row" key={k}>
                    <span className="sd-dim">{k}:</span> {r[k].join(", ")}
                  </div>
                ) : null
              )}
            </section>
          )}

          {story.deliverables.length > 0 && (
            <section className="sd-section">
              <div className="sd-label">Deliverables</div>
              <div className="sd-chips">{story.deliverables.map((x) => <Chip key={x}>{x}</Chip>)}</div>
            </section>
          )}

          {decisions.length > 0 && (
            <section className="sd-section">
              <details>
                <summary className="sd-label">Decisions ({decisions.length})</summary>
                {decisions.map((line, idx) => (
                  <div className="sd-row" key={idx}>{line}</div>
                ))}
              </details>
            </section>
          )}

          {((qcPhases && qcPhases.length > 0) || qcVerdict) && (
            <section className="sd-section">
              <div className="sd-label">Visual QC</div>
              <QcPanel phases={qcPhases ?? []} verdict={qcVerdict ?? null} />
            </section>
          )}

          <section className="sd-section sd-markdown">
            {renderMarkdown(story.body)}
          </section>
        </div>
      )}
    </aside>
  );
}
