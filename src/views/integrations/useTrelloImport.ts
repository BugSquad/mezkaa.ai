import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { BoardColumn, ImportStarted, TrelloImportEvent } from "../../types";

export interface ImportArgs {
  boardId: string;
  boardName: string;
  columns: BoardColumn[];
  listIds: string[];
  componentPath: string;
  component: string;
  enhance: boolean;
}

// Who started the import the events belong to. Module-level so it survives
// the Config screen unmounting and another component's Config mounting.
// Null when the import was not started in this window session (a re-sync after a reload).
let importOwner: { importId: string | null; componentPath: string; label: string } | null = null;

// The Trello import's progress state: the mount re-sync, the live listener and
// the start / cancel calls. Moved from TrelloIntegration.tsx.
export function useTrelloImport(componentPath: string): {
  imp: TrelloImportEvent | null;
  busy: boolean;
  cancelling: boolean;
  error: string | null;
  owner: "mine" | "other" | "unknown" | null;
  ownerLabel: string | null;
  clearError: () => void;
  start: (args: ImportArgs) => Promise<void>;
  cancel: () => Promise<void>;
} {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [imp, setImp] = useState<TrelloImportEvent | null>(null);
  const [cancelling, setCancelling] = useState(false);
  // The import whose events the listener should accept. A ref (not closure-local
  // state) so a fresh runImport can thread the new import_id into the always-on
  // listener without re-subscribing — otherwise events for a 2nd import in the
  // same mount would be filtered out against the previous import's id.
  const activeIdRef = useRef<string | null>(null);

  // Re-sync the progress bar on mount (an import may be running from before we
  // navigated here), then stream live updates. Filtered by the active import_id.
  useEffect(() => {
    void invoke<TrelloImportEvent | null>("get_import_status").then((snap) => {
      if (snap) {
        // A known owner of a different import is stale.
        if (importOwner?.importId && importOwner.importId !== snap.import_id) importOwner = null;
        setImp(snap); activeIdRef.current = snap.import_id;
      }
    });
    const un = listen<TrelloImportEvent>("trello-import-progress", (e) => {
      const p = e.payload;
      // Accept events for the active import. If no id is known yet (mount
      // re-sync before the snapshot resolves), adopt the first one we see.
      if (activeIdRef.current && p.import_id !== activeIdRef.current) return;
      activeIdRef.current = p.import_id;
      if (importOwner) {
        if (importOwner.importId === null) importOwner = { ...importOwner, importId: p.import_id };
        else if (importOwner.importId !== p.import_id) importOwner = null;
      }
      setImp(p);
      if (p.kind === "done" || p.kind === "cancelled" || p.kind === "error") {
        setCancelling(false);
      }
    });
    return () => { void un.then((f) => f()); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function start(args: ImportArgs) {
    setBusy(true);
    setError(null);
    setImp(null);
    setCancelling(false);
    // Clear the active-import filter BEFORE invoking: the backend spawns the
    // emitting thread before this invoke resolves, so a fast import can emit
    // progress/done while we're still awaiting. With the ref null, the listener
    // adopts the first event it sees rather than filtering it against the prior
    // import's id and wedging at the seeded 0/0. Safe because a 2nd import can
    // only start once the prior one reached a terminal state (UI + backend
    // guards), so any event arriving in this window is necessarily ours.
    activeIdRef.current = null;
    importOwner = { importId: null, componentPath: args.componentPath, label: args.component };
    try {
      const started = await invoke<ImportStarted>("trello_import", {
        boardId: args.boardId,
        boardName: args.boardName,
        columns: args.columns,
        listIds: args.listIds,
        componentPath: args.componentPath,
        component: args.component,
        enhance: args.enhance,
      });
      // The listener has likely already adopted this id from the first event;
      // set it explicitly too in case no event has arrived yet (idempotent).
      activeIdRef.current = started.import_id;
      if (importOwner && importOwner.componentPath === args.componentPath) {
        importOwner = { ...importOwner, importId: started.import_id };
      }
      // Seed a zero-progress bar until the first event arrives. A fast import
      // can send every event, the final one included, before this call
      // returns; the seed must never replace one of them, or the screen stays
      // at "0 / 0" with the result hidden and Import disabled.
      setImp((cur) => (cur && cur.import_id === started.import_id ? cur : {
        import_id: started.import_id,
        kind: "progress",
        total: 0, processed: 0, current_card: null,
        imported: 0, skipped: 0, enhanced: 0, flagged: 0, fell_back: 0,
        errors: [], error: null,
      }));
    } catch (e) {
      importOwner = null;
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function cancel() {
    if (!imp) return;
    setCancelling(true);
    try { await invoke("cancel_trello_import", { importId: imp.import_id }); }
    catch (e) { setError(String(e)); }
  }

  const owner: "mine" | "other" | "unknown" | null = !imp
    ? null
    : importOwner
      ? (importOwner.componentPath === componentPath ? "mine" : "other")
      : "unknown";
  const ownerLabel = owner === "other" && importOwner ? importOwner.label : null;

  return { imp, busy, cancelling, error, owner, ownerLabel, clearError: () => setError(null), start, cancel };
}
