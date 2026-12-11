import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { TrelloStatus, TrelloBoard, TrelloListState, BoardConfig, BoardStateKey } from "../types";
import { useTrelloImport } from "./integrations/useTrelloImport";

interface Props {
  componentPath: string;
  componentLabel: string;
}

const STATES: { key: BoardStateKey; label: string }[] = [
  { key: "backlog", label: "Backlog" },
  { key: "ready", label: "Ready" },
  { key: "in_progress", label: "In progress" },
  { key: "in_review", label: "In Review" },
  { key: "testing", label: "Testing" },
  { key: "done", label: "Done" },
];

function knownState(s: string | undefined): BoardStateKey {
  const k = (s ?? "").trim().toLowerCase();
  return STATES.some((x) => x.key === k) ? (k as BoardStateKey) : "backlog";
}

// A component's board, imported once from Trello: pick a board, tick its lists,
// set each list's state, Import. Nothing here is part of the config draft.
export default function TrelloSources(p: Props) {
  const [status, setStatus] = useState<TrelloStatus | null>(null);
  const [boards, setBoards] = useState<TrelloBoard[]>([]);
  const [board, setBoard] = useState<BoardConfig | null>(null);
  // The saved board as of a lists response, without re-running the lists load.
  const boardRef = useRef(board);
  boardRef.current = board;
  const [lists, setLists] = useState<TrelloListState[]>([]);
  const [listsLoaded, setListsLoaded] = useState(false);
  const [ticked, setTicked] = useState<Set<string>>(new Set());
  const [boardId, setBoardId] = useState("");
  const [enhance, setEnhance] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { imp, busy, cancelling, error: importError, owner, ownerLabel, clearError, start, cancel } = useTrelloImport(p.componentPath);

  function loadBoard() {
    invoke<BoardConfig | null>("component_board", { componentPath: p.componentPath })
      .then((b) => setBoard(b && b.columns.length > 0 ? b : null))
      .catch((e) => setError(String(e)));
  }

  useEffect(() => {
    invoke<TrelloStatus>("trello_status").then(setStatus).catch((e) => setError(String(e)));
    loadBoard();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!status?.connected) { setBoards([]); return; }
    invoke<TrelloBoard[]>("trello_boards").then(setBoards).catch((e) => setError(String(e)));
  }, [status?.connected]);

  useEffect(() => {
    setLists([]);
    setListsLoaded(false);
    setTicked(new Set());
    if (!boardId) return;
    // Ignore a superseded response so it can't overwrite the newer board's lists.
    let cancelled = false;
    invoke<TrelloListState[]>("trello_lists", { boardId })
      .then((ls) => {
        if (cancelled) return;
        // Re-importing the same board keeps the states the user chose: a list
        // with a saved column takes that column's state; only a new list
        // takes the guess. A different board uses the guess throughout.
        const saved = boardRef.current;
        const same = !!saved && boardId === saved.source_board_id;
        const savedState = (id: string) => (same ? saved!.columns.find((c) => c.id === id)?.state : undefined);
        setLists(ls.map((l) => ({ id: l.id, name: l.name, state: knownState(savedState(l.id) ?? l.state) })));
        setListsLoaded(true);
      })
      .catch((e) => { if (!cancelled) setError(String(e)); });
    return () => { cancelled = true; };
  }, [boardId]);

  const running = busy || imp?.kind === "progress";
  // Only an import this component started shows its progress, result and errors here.
  const mine = owner === "mine";
  const foreignRunning = !mine && imp?.kind === "progress";
  // A failed start leaves imp (and so owner) null; that error is ours. Another component's import state is not.
  const shownImportError = owner === "other" || owner === "unknown" ? null : importError;
  const clearErrors = () => { setError(null); clearError(); };

  // Read the saved board again when this component's own import ends.
  const endedKind = mine && imp && (imp.kind === "done" || imp.kind === "cancelled") ? imp.kind : null;
  useEffect(() => {
    if (endedKind) loadBoard();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [endedKind, imp?.import_id]);

  const picked = boards.find((b) => b.id === boardId);
  const allTicked = lists.length > 0 && lists.every((l) => ticked.has(l.id));
  const replaces = !!board && !!boardId && boardId !== board.source_board_id;

  function toggle(id: string) {
    setTicked((t) => { const n = new Set(t); if (n.has(id)) n.delete(id); else n.add(id); return n; });
  }
  function setState(id: string, state: string) {
    setLists((ls) => ls.map((l) => (l.id === id ? { ...l, state } : l)));
  }

  function runImport() {
    if (!boardId) return;
    clearErrors();
    void start({
      boardId,
      boardName: picked?.name ?? "",
      columns: lists.map((l) => ({ id: l.id, name: l.name, state: l.state })),
      listIds: lists.filter((l) => ticked.has(l.id)).map((l) => l.id),
      componentPath: p.componentPath,
      component: p.componentLabel,
      enhance,
    });
  }

  if (!status) {
    return error ? <div className="alert">{error}</div> : null;
  }

  return (
    <div className="trello-section">
      <h2>Stories from Trello</h2>
      {!status.connected ? (
        <p className="muted">Trello is not connected. Connect it under Integrations.</p>
      ) : (
        <>
          {(error || shownImportError) && <div className="alert">{error || shownImportError}</div>}

          {board && <p className="import-current">Board: {board.source_board}, imported from Trello</p>}

          <label className="field-label" htmlFor="trello-board">Board</label>
          <select id="trello-board" className="import-select import-board" value={boardId} onChange={(e) => { clearErrors(); setBoardId(e.currentTarget.value); }}>
            <option value="">Select a board…</option>
            {/* Group boards under their Trello workspace so same-named boards
                (e.g. two "Backlog"s) are distinguishable. */}
            {Array.from(
              boards.reduce((m, b) => m.set(b.workspace, [...(m.get(b.workspace) ?? []), b]), new Map<string, TrelloBoard[]>())
            ).map(([ws, bs]) => (
              <optgroup key={ws} label={ws}>
                {bs.map((b) => <option key={b.id} value={b.id}>{b.name}</option>)}
              </optgroup>
            ))}
          </select>

          {lists.length > 0 && (
            <>
              {/* One panel for the board's lists: a header row with "Select
                  all" and the column label, then a row per list. A tick means
                  the list's cards are imported; every list becomes a column. */}
              <div className="import-lists">
                <div className="import-lists-row import-lists-head">
                  <label className="import-list-name">
                    <input
                      type="checkbox"
                      checked={allTicked}
                      onChange={(e) => setTicked(e.currentTarget.checked ? new Set(lists.map((l) => l.id)) : new Set())}
                    />
                    <span>Select all</span>
                    <span className="import-count">{ticked.size} of {lists.length}</span>
                  </label>
                  <span>State in Mezkaa</span>
                </div>
                {lists.map((l) => (
                  <div key={l.id} className={`import-lists-row${ticked.has(l.id) ? "" : " unticked"}`}>
                    <label className="import-list-name">
                      <input type="checkbox" checked={ticked.has(l.id)} onChange={() => toggle(l.id)} />
                      <span>{l.name}</span>
                    </label>
                    <select
                      className="import-select"
                      aria-label={`State of ${l.name}`}
                      value={l.state}
                      onChange={(e) => setState(l.id, e.currentTarget.value)}
                    >
                      {STATES.map((s) => <option key={s.key} value={s.key}>{s.label}</option>)}
                    </select>
                  </div>
                ))}
              </div>
              <span className="field-hint">Every list becomes a column on the Board. Only the ticked lists' cards are imported.</span>
            </>
          )}

          {replaces && (
            <p className="import-note">
              This replaces the component's columns with {picked?.name ?? "the picked board"}'s. Stories keep their state.
            </p>
          )}

          <div className="import-actions">
          <label className="import-option">
            <input type="checkbox" checked={enhance} onChange={(e) => setEnhance(e.currentTarget.checked)} />
            Enhance stories with AI (clarify to template; may take longer)
          </label>

          <div className="field-row" style={{ marginTop: 14 }}>
            <button className="primary" onClick={runImport} disabled={!boardId || !listsLoaded || running}>
              {busy ? "Starting…" : ticked.size === 0 ? "Import columns only" : "Import"}
            </button>
            {mine && imp?.kind === "progress" && (
              <button className="ghost" onClick={() => void cancel()} disabled={cancelling} style={{ marginLeft: 8 }}>
                {cancelling ? "Cancelling…" : "Cancel"}
              </button>
            )}
          </div>
          </div>

          {foreignRunning && (
            <div className="muted" style={{ marginTop: 12 }}>
              {owner === "other" ? `An import into ${ownerLabel} is running.` : "A Trello import is running."}
            </div>
          )}

          {mine && imp?.kind === "progress" && (
            <div className="integration-result" style={{ marginTop: 12 }}>
              <div className="progress-track" style={{ background: "var(--glass-panel)", borderRadius: "var(--r-pill)", height: 8, overflow: "hidden" }}>
                <div
                  className="progress-fill"
                  style={{
                    height: "100%",
                    width: imp.total > 0 ? `${Math.round((imp.processed / imp.total) * 100)}%` : "0%",
                    background: "var(--accent, #4a9)",
                    transition: "width 120ms linear",
                  }}
                />
              </div>
              <div className="muted" style={{ marginTop: 6 }}>
                {imp.current_card ? `Enhancing ${imp.processed} / ${imp.total} — ${imp.current_card}` : `Importing ${imp.processed} / ${imp.total}…`}
              </div>
              <div className="muted" style={{ marginTop: 4 }}>
                {imp.imported} imported
                {imp.enhanced > 0 && ` · ${imp.enhanced} AI-enhanced`}
                {imp.fell_back > 0 && ` · ${imp.fell_back} not enhanced`}
                {imp.flagged > 0 && ` · ${imp.flagged} flagged`}
                {`, ${imp.skipped} skipped`}
                {imp.errors.length > 0 && ` · ${imp.errors.length} error(s)`}
              </div>
            </div>
          )}

          {mine && imp && (imp.kind === "done" || imp.kind === "cancelled") && (
            <div className="integration-result" style={{ marginTop: 12 }}>
              {imp.kind === "cancelled" && <div className="muted">Cancelled — {imp.imported} of {imp.total} imported.</div>}
              <div>
                {imp.imported} imported
                {imp.enhanced > 0 && ` · ${imp.enhanced} AI-enhanced`}
                {imp.fell_back > 0 && ` · ${imp.fell_back} not enhanced`}
                {imp.flagged > 0 && ` · ${imp.flagged} flagged`}
                {`, ${imp.skipped} skipped`}
                {imp.errors.length > 0 && ` · ${imp.errors.length} error(s)`}
                {imp.errors.map((er, i) => <div key={i} className="alert" style={{ marginTop: 8 }}>{er}</div>)}
              </div>
            </div>
          )}

          {mine && imp?.kind === "error" && (
            <div className="integration-result" style={{ marginTop: 12 }}>
              <div className="alert">{imp.error || "Import failed."}</div>
              {imp.errors.map((er, i) => <div key={i} className="alert" style={{ marginTop: 8 }}>{er}</div>)}
            </div>
          )}

        </>
      )}
    </div>
  );
}
