import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import type { BoardView, QcEvent, QcVerdict, Story, ProjectGroupDetail, ViewColumn } from "../types";
import { normalizeStory } from "../types";
import StoryDetailsPanel from "./StoryDetailsPanel";
import { nothingToLoadKey, storyFileToOpen } from "./openStory";
import { parkHead } from "../shell/runScreen";
import { useCardDrag } from "./useCardDrag";
import { useColumnDrag } from "./useColumnDrag";
import { applyOrder, moveColumn } from "./columnOrder";
import { isSplitParent, splitNote, splitPhases } from "./splitParent";

interface Props {
  activeGroupDetail: ProjectGroupDetail | null;
  activeComponentPath: string | null;
  onNewStory: () => void;
  /** Picks one component of the project; null = All components. */
  onPickComponent: (path: string | null) => void;
  /** Why + New Story is disabled, or null. */
  newStoryBlocked: string | null;
  reloadKey?: number;
  /** A story to show in the panel once the stories are loaded (then onStoryOpened). */
  storyToOpen?: { story_file: string; story_id: string } | null;
  onStoryOpened?: () => void;
  onRunStory: (story: Story) => void;
  /** An autopilot run is preparing, running or stopping: cards offer no manual Run. */
  autopilotActive: boolean;
  // Fired when the selected story changes (a different card is clicked), so
  // the caller can drop any QC state left over from the previously selected
  // story before it's shown under the newly selected one.
  runningStoryPaths: string[];
  onVerifyStory?: (story: Story) => void;
  /** Story currently being verified, if any. */
  verifyingStoryPath?: string | null;
  /** Story that qcPhases/qcVerdict describe; they render only on that card. */
  qcStoryPath?: string | null;
  qcPhases?: QcEvent[];
  qcVerdict?: QcVerdict | null;
  /** Each story's latest phrase ("Claude coding"), shown on Working cards. */
  phrases?: Record<string, string>;
}

export function storiesDir(componentPath: string) {
  // Trim whitespace and trailing slashes so file paths match the ones Rust builds.
  return `${componentPath.trim().replace(/\/+$/, "")}/.mezkaa/stories`;
}

// A story file lives at `<componentRoot>/.mezkaa/stories/…/<id>.md` (parse_stories
// walks storiesDir(componentPath) recursively). The decision log for that story
// lives under `<componentRoot>/.mezkaa/decisions/`. Derive the root from the
// file path so the decision-log card reads the STORY's own component, not the
// currently-selected one (works in group view, where activeComponentPath is
// null, and when a story is filed under a different component than selected).
export function componentRootOfStoryFile(file: string): string | undefined {
  const norm = file.replace(/\\/g, "/");
  const m = norm.match(/^(.*)\/\.mezkaa\/stories\/.+$/);
  return m ? m[1] : undefined;
}

export default function KanbanView({ activeGroupDetail, activeComponentPath, onNewStory, onPickComponent, newStoryBlocked, reloadKey, storyToOpen, onStoryOpened, onRunStory, autopilotActive, runningStoryPaths, onVerifyStory, verifyingStoryPath, qcStoryPath, qcPhases, qcVerdict, phrases }: Props) {
  const [stories, setStories] = useState<Story[]>([]);
  const [view, setView] = useState<BoardView | null>(null);
  const [error, setError] = useState<string | null>(null);
  // A refused move: kept apart from `error` so a reload does not wipe it.
  const [moveError, setMoveError] = useState<string | null>(null);
  // Bumped by the Refresh button to re-scan the stories folder(s) on demand,
  // picking up stories added or deleted on disk outside the app.
  const [refreshTick, setRefreshTick] = useState(0);
  // Selected story is stored by file path and looked up from the live list each
  // render: a Refresh re-parse keeps the open panel fresh, and if the story is
  // deleted / filtered away the lookup returns undefined and the panel closes.
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  // The paths the shown stories were loaded for: an "open story" request waits for its own load.
  const [loadedKey, setLoadedKey] = useState<string | null>(null);
  // The order just dropped, shown until the reload brings the saved one (or put back on a failure).
  const [pendingIds, setPendingIds] = useState<string[] | null>(null);
  const selected = stories.find((s) => s.file === selectedFile) ?? null;

  // Which component paths to load: the selected one, or all in the group.
  const paths: string[] = activeComponentPath
    ? [activeComponentPath]
    : (activeGroupDetail?.components.map((c) => c.path) ?? []);

  const pathsKey = paths.join("|");
  const detailLoaded = activeGroupDetail != null;

  useEffect(() => {
    let cancelled = false;
    (async () => {
      setError(null);
      // Nothing to load is also "loaded" (a pending "open story" request then
      // clears), but only once the project's detail is there: right after a
      // switch to the project the list is empty because it has not arrived.
      if (paths.length === 0) { setStories([]); setView(null); setLoadedKey(nothingToLoadKey(detailLoaded)); drag.settle(); return; }
      // Stories and board view load together so they describe the same moment.
      const [results, viewResult] = await Promise.all([
        Promise.allSettled(
          paths.map((p) => invoke<Story[]>("parse_stories", { dir: storiesDir(p) }))
        ),
        invoke<BoardView>("board_view", { paths }).then(
          (v) => ({ ok: true as const, v }),
          (e) => ({ ok: false as const, e: String(e) }),
        ),
      ]);
      if (cancelled) return;
      setView(viewResult.ok ? viewResult.v : null);
      setPendingIds(null);
      const fulfilled = results.filter(
        (r): r is PromiseFulfilledResult<Story[]> => r.status === "fulfilled"
      );
      const rejectedCount = results.length - fulfilled.length;
      const all: Story[] = fulfilled.flatMap((r) => r.value).map(normalizeStory);
      setStories(all);
      setLoadedKey(paths.join("|"));
      drag.settle();
      setError(
        !viewResult.ok
          ? viewResult.e
          : rejectedCount > 0
            ? `Some components could not be read (${rejectedCount} of ${results.length}).`
            : null
      );
    })();
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pathsKey, reloadKey, refreshTick, detailLoaded]);

  useEffect(() => {
    if (!storyToOpen || loadedKey !== pathsKey) return;
    const file = storyFileToOpen(stories, storyToOpen);
    if (file) setSelectedFile(file);
    onStoryOpened?.();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [storyToOpen, loadedKey, pathsKey, stories]);

  async function openFolder() {
    if (paths.length === 0) return;
    try { await revealItemInDir(storiesDir(paths[0])); } catch (e) { setError(String(e)); }
  }

  const viewColumns: ViewColumn[] = view?.columns ?? [];
  const columns: ViewColumn[] = pendingIds ? applyOrder(viewColumns, pendingIds) : viewColumns;
  const columnKeyOf = (s: Story): string | undefined =>
    view?.placement[s.file] ?? columns[0]?.key;

  // A card can be moved by hand unless a run is active, the story is running,
  // it is an error card, or it is a split parent.
  function canMove(s: Story): boolean {
    return !autopilotActive && !runningStoryPaths.includes(s.file) && !s.error
      && (s.status ?? "").trim().toLowerCase() !== "split";
  }

  // Resolves to whether a reload of the stories follows (false: nothing was moved).
  async function moveStory(s: Story, col: ViewColumn): Promise<boolean> {
    if (col.kind === "needs_you") return false;
    // Dropping on its own column is no move (it would rewrite the status).
    if (col.key === columnKeyOf(s)) return false;
    setMoveError(null);
    const componentPath = componentRootOfStoryFile(s.file);
    if (!componentPath) { setMoveError("Cannot tell which component this story belongs to."); return false; }
    try {
      if (col.kind === "board") {
        await invoke("move_story", { storyFile: s.file, componentPath, column: col.key });
      } else {
        await invoke("move_story", { storyFile: s.file, componentPath, state: col.state });
      }
    } catch (e) {
      setMoveError(String(e));
    }
    setRefreshTick((t) => t + 1);
    return true;
  }

  const drag = useCardDrag<ViewColumn>({
    columnOf: (key) => {
      const col = columns.find((c) => c.key === key);
      return col && col.kind !== "needs_you" ? col : undefined;
    },
    drop: (file, col) => {
      const s = stories.find((x) => x.file === file);
      return s ? moveStory(s, col) : Promise.resolve(false);
    },
  });

  const boardIds = columns.filter((c) => c.kind === "board").map((c) => c.key);
  // Board columns exist only with one component loaded, so paths[0] is that component.
  const colDrag = useColumnDrag({
    drop: (key, slot) => {
      // The shown view may belong to another component than `paths[0]` until its load arrives.
      if (loadedKey !== pathsKey) return;
      const next = moveColumn(boardIds, key, slot);
      if (!next) return;
      setMoveError(null);
      const before = pendingIds;
      setPendingIds(next);
      invoke("board_reorder_columns", { componentPath: paths[0], ids: next }).then(
        () => setRefreshTick((t) => t + 1),
        (e) => { setPendingIds(before); setMoveError(String(e)); },
      );
    },
  });

  return (
    <div style={{ flex: 1, display: "flex", flexDirection: "column", minHeight: 0, minWidth: 0 }}>
      <div className="kanban-head">
        {(activeGroupDetail?.components.length ?? 0) > 1 && (
          <select
            title="Component"
            value={activeComponentPath ?? ""}
            onChange={(e) => onPickComponent(e.target.value || null)}
          >
            <option value="">All components</option>
            {activeGroupDetail!.components.map((c) => (
              <option key={c.path} value={c.path}>{c.label ?? (c.path.split(/[\\/]/).filter(Boolean).pop() ?? c.path)}</option>
            ))}
          </select>
        )}
        <button className="ghost" onClick={() => { setMoveError(null); setRefreshTick((t) => t + 1); }} disabled={paths.length === 0} title="Reload stories from disk">↻ Refresh</button>
        <button className="ghost" onClick={openFolder} disabled={paths.length === 0}>Open Folder</button>
        <button className="primary" onClick={onNewStory} disabled={newStoryBlocked != null} title={newStoryBlocked ?? undefined}>+ New Story</button>
      </div>
      {error && <div className="alert">{error}</div>}
      {moveError && <div className="alert">{moveError}</div>}
      <div className="kanban-split">
      <div className="kanban">
        {columns.map((col) => {
          const cards = stories.filter((s) => columnKeyOf(s) === col.key);
          const isBoard = col.kind === "board";
          const bi = isBoard ? boardIds.indexOf(col.key) : -1;
          const marker = colDrag.slot == null || !isBoard ? ""
            : colDrag.slot === bi ? "drop-before"
            : colDrag.slot === boardIds.length && bi === boardIds.length - 1 ? "drop-after" : "";
          return (
            <div
              key={col.key}
              data-col-key={col.key}
              data-board-col={isBoard ? "" : undefined}
              className={`kanban-col ${drag.dragKey && drag.overKey === col.key ? "drop-target" : ""} ${marker} ${colDrag.dragKey === col.key ? "col-dragging" : ""}`}
            >
              <div className="kanban-col-head">
                <span>{col.label}</span>
                {isBoard && col.state && <span className="col-state-tag">{col.state}</span>}
                <span className="count-pill">{cards.length}</span>
                {isBoard && (
                  <span className="col-handle" title="Drag to reorder" onPointerDown={(e) => colDrag.onHandlePress(e, col.key)}>
                    <svg width="12" height="14" viewBox="0 0 12 14" aria-hidden="true">
                      {[2, 6, 10].flatMap((x) => [2, 7, 12].map((y) => <circle key={`${x}-${y}`} cx={x} cy={y} r="1.3" />))}
                    </svg>
                  </span>
                )}
              </div>
              <div className="kanban-col-body">
                {cards.map((s) => {
                  const running = runningStoryPaths.includes(s.file);
                  const blocked = (s.status ?? "").trim() === "blocked";
                  const needsHuman = (s.status ?? "").trim() === "needs_human";
                  // Only a card in an In progress column shows a phrase.
                  const phrase = col.state === "in_progress" ? phrases?.[s.id] : undefined;
                  const split = isSplitParent(s);
                  const note = split ? splitNote(splitPhases(s.id, stories)) : null;
                  const runnable = !split && (col.state === "ready" || col.state === "in_progress");
                  return (
                    <div
                      key={s.file}
                      className={`kanban-card ${s.file === selectedFile ? "active" : ""} ${drag.dragKey === s.file ? "dragging" : ""} ${split ? "split" : ""}`}
                      data-card-key={s.file}
                      onPointerDown={(e) => drag.onPress(e, s.file, canMove(s))}
                      onClick={() => { if (!drag.clickSuppressed()) setSelectedFile(s.file); }}
                    >
                      <div className="kanban-card-head">
                        <span className="story-id">{s.id || "—"}</span>
                        {!s.error && !autopilotActive && runnable && (
                          <button
                            className="ghost run-btn"
                            title={blocked ? `Blocked: ${(s.blocked_reasons ?? []).join(", ") || "needs input"}` : (running ? "Already running" : "Run with agent")}
                            disabled={running || blocked}
                            onClick={(e) => { e.stopPropagation(); if (!blocked) onRunStory(s); }}
                          >
                            ▶ Run
                          </button>
                        )}
                      </div>
                      <div className="kanban-card-title">{s.title || "(untitled)"}</div>
                      {note && <div className="muted">{note}</div>}
                      {phrase && <div className="card-phrase">{phrase}</div>}
                      <div>
                        {(s.component ?? []).map((c) => (
                          <span key={c} className="chip">{c}</span>
                        ))}{" "}
                        {s.priority && <span className="chip">{s.priority}</span>}{" "}
                        {running && <span className="status status-running">▶ running</span>}
                        {blocked && (
                          <span className="status status-blocked" title={(s.blocked_reasons ?? []).join(", ") || "needs input"}>
                            🚩 blocked
                          </span>
                        )}
                        {needsHuman && (
                          <span className="status status-needs_human" title={`Parked: ${parkHead(s.parked_reason || "needs human input")}`}>
                            ⚠ needs human
                          </span>
                        )}
                        {s.error && <span className="status status-error" title={s.error}>parse error</span>}
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          );
        })}
      </div>
      {selected && (
        <StoryDetailsPanel
          story={selected}
          onClose={() => setSelectedFile(null)}
          onVerify={onVerifyStory}
          verifying={verifyingStoryPath === selected.file}
          qcPhases={qcStoryPath === selected.file ? qcPhases : []}
          qcVerdict={qcStoryPath === selected.file ? qcVerdict : null}
          componentPath={componentRootOfStoryFile(selected.file) ?? activeComponentPath ?? undefined}
          moveColumns={columns.filter((c) => c.kind !== "needs_you" && c.key !== columnKeyOf(selected))}
          moveDisabled={!canMove(selected)}
          onMove={(col) => { void moveStory(selected, col); }}
          cardRunning={runningStoryPaths.includes(selected.file)}
          onLinksChanged={() => setRefreshTick((t) => t + 1)}
        />
      )}
      </div>
    </div>
  );
}
