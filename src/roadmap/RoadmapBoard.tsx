import { useEffect } from "react";
import { useCardDrag } from "../shell/useCardDrag";
import { FeatureIcon, StoryIcon } from "./icons";
import {
  APPROVE_HELD, COLUMN_HEADS, approveAllState, boardColumns, canApprove, canDecide, columnCount, draftPosition, draftsKeptLine,
  dropDecision, editingDrafts, featureKeyLabel, featureStep, HORIZONS, kindLabel, notWrittenLine, rivalChip, showWriteAll, ticketTag, warnLine,
  type RmColumn, type RmSelection,
} from "./roadmap";
import type { BoardTicket, Decision, Feature, Roadmap, Writing } from "../types";

interface Props {
  roadmap: Roadmap; board: BoardTicket[]; writing: Writing; kind: string | "all";
  selection: RmSelection | null; onSelect(s: RmSelection): void;
  droppedOpen: boolean; onDroppedOpen(open: boolean): void;
  /** Keep/Drop buttons and drags: resolves to true when a reload follows (as the hook's drop). */
  onDecide(f: Feature, d: Decision): Promise<boolean>;
  busy: ReadonlySet<string>;          // RoadmapScreen's acting keys (`f:<id>`, `a:<id>`, `a:all`)
  commandBusy: boolean;               // RoadmapScreen's `busy !== null`
  forms: Record<string, unknown>;     // ui.ticketDrafts, for held Approve
  notes: Record<string, { text: string; bad: boolean }>;  // approval lines by feature id
  onWriteAll(): void; onApproveAll(): void; onApprove(featureId: string): void;
  onOpenTicket(id: string): void;
  /** RoadmapScreen calls this after each view reload, for the ghost to land. */
  settleRef: React.MutableRefObject<(() => void) | null>;
}

const columnOf = (k: string): RmColumn | undefined => (COLUMN_HEADS.some((h) => h.col === k) ? (k as RmColumn) : undefined);
const capital = (s: string): string => s.charAt(0).toUpperCase() + s.slice(1);

function HorizonChip({ f }: { f: Feature }) {
  const label = HORIZONS.find((h) => h.horizon === f.horizon)?.label ?? f.horizon;
  return <span className={`chip rm-chip-${f.horizon}`}>{label}</span>;
}

/** The roadmap as a five-column board (spec §5). Proposed, Kept and Dropped hold feature cards;
 *  Tickets written and On the Board hold story cards in a box per feature. */
export default function RoadmapBoard(p: Props) {
  const cols = boardColumns(p.roadmap, p.board, p.kind);
  const sel = p.selection;
  const headsBusy = p.commandBusy || p.busy.size > 0;

  const drag = useCardDrag<RmColumn>({
    columnOf,
    drop: async (cardKey, col) => {
      const f = p.roadmap.features.find((x) => "f:" + x.id === cardKey);
      if (f === undefined) return false;
      const d = dropDecision(f, col);
      return d === null ? false : p.onDecide(f, d);
    },
  });
  const { settleRef } = p;
  useEffect(() => {
    settleRef.current = drag.settle;
    return () => { settleRef.current = null; };
  });

  function featureCard(f: Feature, col: RmColumn) {
    const key = "f:" + f.id;
    const active = sel !== null && sel.kind === "feature" && sel.id === f.id;
    const dragging = drag.dragKey === key;
    const warn = warnLine(f);
    const chip = rivalChip(f);
    const step = col === "kept" ? featureStep(f, p.writing) : null;
    const notWritten = col === "kept" ? notWrittenLine(f) : null;
    const kept = draftsKeptLine(f);
    const keyLabel = featureKeyLabel(f);
    const decide = (d: Decision) => (e: React.MouseEvent) => { e.stopPropagation(); void p.onDecide(f, d); };
    return (
      <div
        key={key}
        className={`kanban-card${active ? " active" : ""}${dragging ? " dragging" : ""}`}
        data-card-key={key}
        onPointerDown={(e) => drag.onPress(e, key, canDecide(f))}
        onClick={() => { if (!drag.clickSuppressed()) p.onSelect({ kind: "feature", id: f.id }); }}
      >
        {keyLabel !== null && <div className="kanban-card-head"><span className="story-id">{keyLabel}</span></div>}
        <p className="kanban-card-title rm-tline"><FeatureIcon /><span>{f.title}</span></p>
        <div className="rm-chips">
          <HorizonChip f={f} />
          <span className="chip">{kindLabel(f.kind)}</span>
          {chip !== null && <span className="chip" title={chip.title}>{chip.text}</span>}
          <span className="chip">{capital(f.priority)} · {f.size}</span>
          {f.fresh && <span className="chip">New</span>}
          {f.by_user && <span className="chip">yours</span>}
        </div>
        {warn !== null && <div className="rm-card-warn">{warn}</div>}
        {step !== null && <div className="rm-card-line" role="status">{step}</div>}
        {notWritten !== null && <div className="rm-card-warn">{notWritten}</div>}
        {kept !== null && <div className="rm-card-line">{kept}</div>}
        {col === "proposed" && canDecide(f) && (
          <div className="rm-card-acts">
            <button type="button" className="ghost rm-small" disabled={p.busy.has(key)} onClick={decide("kept")}>Keep</button>
            <button type="button" className="ghost rm-small" disabled={p.busy.has(key)} onClick={decide("dropped")}>Drop</button>
          </div>
        )}
      </div>
    );
  }

  function groupHead(f: Feature, approve: boolean) {
    const note = p.notes[f.id];
    const active = sel !== null && sel.kind === "feature" && sel.id === f.id;
    const keyLabel = featureKeyLabel(f);
    return (
      <>
        <div className={`rm-group-head${active ? " active" : ""}`}>
          <FeatureIcon />
          <button type="button" className="rm-group-title" onClick={() => p.onSelect({ kind: "feature", id: f.id })}>
            {keyLabel !== null && <><span className="story-id">{keyLabel}</span>{" "}</>}{f.title}
          </button>
          <HorizonChip f={f} />
          {approve && canApprove(f, p.writing) && (
            <button
              type="button" className="primary rm-small"
              disabled={p.busy.has("a:" + f.id) || p.busy.has("a:all") || p.commandBusy || editingDrafts(f.id, p.forms)}
              onClick={() => p.onApprove(f.id)}
            >Approve</button>
          )}
        </div>
        {note !== undefined && note.text !== "" && <div className={note.bad ? "bad rm-group-note" : "rm-ok rm-group-note"}>{note.text}</div>}
      </>
    );
  }

  function body(col: RmColumn) {
    if (col === "written") {
      return cols.written.map(({ feature: f, drafts }) => (
        <div key={f.id} className="rm-group">
          {groupHead(f, true)}
          {drafts.map((t) => {
            const active = sel !== null && sel.kind === "draft" && sel.feature === f.id && sel.key === t.key;
            const n = draftPosition(f, t.key)?.n;
            return (
              <div
                key={t.key} className={`rm-story${active ? " active" : ""}`}
                onClick={() => p.onSelect({ kind: "draft", feature: f.id, key: t.key })}
              >
                <p className="rm-tline"><StoryIcon /><span>{n !== undefined ? `${n} · ` : ""}{t.title}</span></p>
                <div className="rm-chips">
                  <span className="chip">{ticketTag(t)}</span>
                  {t.edited && <span className="chip">edited</span>}
                </div>
              </div>
            );
          })}
        </div>
      ));
    }
    if (col === "board") {
      return cols.board.map(({ feature: f, tickets }) => (
        <div key={f.id} className="rm-group">
          {groupHead(f, false)}
          {tickets.map((t) =>
            t.removed ? (
              <div key={t.id} className="rm-story rm-story-removed">
                <p className="rm-tline"><StoryIcon /><span><span className="story-id">{t.id}</span> {t.title}</span></p>
                <div className="rm-status">Removed from the Board</div>
              </div>
            ) : (
              <div key={t.id} className="rm-story" onClick={() => p.onOpenTicket(t.id)}>
                <p className="rm-tline"><StoryIcon /><span><span className="story-id">{t.id}</span> {t.title}</span></p>
                <div className="rm-status">{t.stateLabel}</div>
              </div>
            ),
          )}
        </div>
      ));
    }
    return cols[col].map((f) => featureCard(f, col));
  }

  function column(h: (typeof COLUMN_HEADS)[number]) {
    const col = h.col;
    const n = columnCount(cols, col);
    const over = drag.overKey === col;
    const approveAll = col === "written" ? approveAllState(p.roadmap, p.writing, p.forms) : null;
    if (col === "dropped" && !p.droppedOpen) {
      return (
        <div
          key={col} className={`kanban-col rm-board-folded${over ? " drop-target" : ""}`} data-col-key={col}
          role="button" tabIndex={0} onClick={() => p.onDroppedOpen(true)}
          onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); p.onDroppedOpen(true); } }}
        >
          <span className="rm-board-folded-text">Dropped ({n}) ▸</span>
        </div>
      );
    }
    const wide = col === "written" || col === "board";
    return (
      <div key={col} className={`kanban-col${wide ? " rm-board-wide" : ""}${over ? " drop-target" : ""}`} data-col-key={col}>
        <div className="kanban-col-head">
          <span>{h.label}</span>
          <span className="count-pill">{n}</span>
          {col === "dropped" && (
            <button type="button" className="ghost rm-small rm-fold" aria-label="Fold Dropped" onClick={() => p.onDroppedOpen(false)}>◂</button>
          )}
          {col === "kept" && showWriteAll(p.roadmap, p.writing) && (
            <button type="button" className="primary rm-small rm-head-btn" disabled={headsBusy} onClick={p.onWriteAll}>Write tickets</button>
          )}
          {approveAll !== null && (
            <button
              type="button" className="primary rm-small rm-head-btn" disabled={headsBusy || approveAll.held}
              title={approveAll.held ? APPROVE_HELD : undefined} onClick={p.onApproveAll}
            >Approve all</button>
          )}
        </div>
        {h.hint !== null && <div className="rm-hint">{h.hint}</div>}
        <div className="kanban-col-body">
          {n === 0 ? <div className="rm-empty">{h.empty}</div> : body(col)}
        </div>
      </div>
    );
  }

  return <div className="kanban rm-board">{COLUMN_HEADS.map(column)}</div>;
}
