import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ask } from "@tauri-apps/plugin-dialog";
import AddFeature, { Dialog } from "./AddFeature";
import GeneratePanel from "./GeneratePanel";
import Progress from "./Progress";
import RoadmapBoard from "./RoadmapBoard";
import RoadmapPanel from "./RoadmapPanel";
import WriteAgain from "./WriteAgain";
import { EMPTY_UI, type Act, type ListUi, type TicketsApi } from "./listUi";
import UnderstandingPage, { useAlive } from "./UnderstandingPage";
import { approvalError, approvableIds, boardLine, canResearch, canShowList, withoutFeatureForms, KINDS, lastDirection, listBanner, logLines, noteLines, notUsedCount, NO_MATCH, resolveSelection, screenOf, stoppedText, withoutEditsBeingWritten, writingBanner, writeAgainLosesLinks } from "./roadmap";
import type { Approved, ApproveResult, Lens, Roadmap, RoadmapView, Understanding, UnderstandingEdit } from "../types";
import "./roadmap.css";

interface Props {
  groupId: number;
  /** The project's name, for the header. */
  name: string;
  /** The project's roadmap as App last loaded it (null before the first load). */
  view: RoadmapView | null;
  /** Why the last load failed, or null. */
  loadError: string | null;
  /** Load the view again (App also does on `roadmap-changed`). */
  reload(): void;
  /** Opens a Board ticket by its id, as the Pull requests screen does. */
  onOpenTicket(id: string): void;
  /** The installed engines as App holds them; null while App has not loaded them. */
  engines: string[] | null;
  /** Hands App the list this screen loaded while App had none. */
  onEngines(engines: string[]): void;
}

type Command =
  | "roadmap_generate" | "roadmap_continue" | "roadmap_stop" | "roadmap_start_over"
  | "roadmap_write_tickets" | "roadmap_write_again" | "roadmap_approve_all"
  | "roadmap_writing_dismiss";

/** The Roadmap screen of one project (spec §10). App mounts it per project (keyed by its id), so
 *  nothing here outlives a project switch. */
export default function RoadmapScreen({ groupId, name, view, loadError, reload, onOpenTicket, engines, onEngines }: Props) {
  const alive = useAlive();
  const [error, setError] = useState<string | null>(null);
  // The command in flight; the ref answers a second click before the re-render.
  const [busy, setBusy] = useState<Command | null>(null);
  const busyRef = useRef<Command | null>(null);
  // Edits of the understanding go one after another, and a command waits for them: the
  // blur that saves a text comes before the click on "Continue ▸".
  const edits = useRef<Promise<unknown>>(Promise.resolve());
  // The roadmap a feature command answered with, shown at once; the next view replaces it.
  const [local, setLocal] = useState<Roadmap | null>(null);
  useEffect(() => { setLocal(null); }, [view]);
  // The feature commands in flight, by key (`f:<feature id>`, `u:<finding id>`, `add`); the ref
  // answers a second click before the re-render. They go one after another, so their answers
  // arrive in the order they were sent.
  const actingRef = useRef<Set<string>>(new Set());
  const [acting, setActing] = useState<ReadonlySet<string>>(() => new Set());
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  // The list's selects, opened features and edits; kept across reloads and the understanding.
  const [ui, setUi] = useState<ListUi>(EMPTY_UI);
  const [showUnderstanding, setShowUnderstanding] = useState(false);
  // The roadmap list shown from the stopped view or the understanding page ("Show the roadmap").
  const [showList, setShowList] = useState(false);
  const [generating, setGenerating] = useState(false);
  // Rival research needs Bahes to be Claude or Codex, installed. App's list when it has one; else asked once, and App
  // keeps the answer for the next mount.
  useEffect(() => {
    if (engines !== null) return;
    invoke<string[]>("available_engines").then(onEngines, () => {});
  }, [engines, onEngines]);
  const [adding, setAdding] = useState(false);
  const [again, setAgain] = useState<string | null>(null);
  const settleRef = useRef<(() => void) | null>(null);
  // A dragged card lands where the reload (or the answered roadmap) put it.
  useLayoutEffect(() => { settleRef.current?.(); }, [view, local]);
  // The panel shows the resolved selection; a placed or deleted draft falls back to its feature,
  // a gone feature closes the panel.
  const currentRoadmap = local ?? view?.roadmap ?? null;
  const resolved = currentRoadmap === null ? ui.selection : resolveSelection(currentRoadmap, ui.selection);
  useEffect(() => {
    if (resolved !== ui.selection) setUi((u) => ({ ...u, selection: resolved }));
  }, [resolved, ui.selection]);
  // A writing that starts for a feature (Write again on it, or Write tickets covering it) takes
  // its draft edit forms and their refusals with it: the drafts they edit are being replaced.
  const writingNow = view?.writing;
  useEffect(() => {
    if (writingNow === undefined) return;
    setUi((u) => {
      const ticketDrafts = withoutEditsBeingWritten(u.ticketDrafts, writingNow);
      const ticketErrors = withoutEditsBeingWritten(u.ticketErrors, writingNow);
      return ticketDrafts === u.ticketDrafts && ticketErrors === u.ticketErrors ? u : { ...u, ticketDrafts, ticketErrors };
    });
  }, [writingNow]);
  // A closed dialog takes its refusal with it.
  useEffect(() => { if (!generating) setError(null); }, [generating]);

  /** True when the command was carried out. */
  async function run(cmd: Command, args: Record<string, unknown> = {}, confirm?: string): Promise<boolean> {
    if (busyRef.current !== null) return false;
    busyRef.current = cmd;
    setBusy(cmd);
    try {
      if (confirm !== undefined) {
        const ok = await ask(confirm, { title: "Start over", kind: "warning", okLabel: "Start over", cancelLabel: "Cancel" });
        if (!ok) return false;
      }
      await edits.current;
      await invoke(cmd, { groupId, ...args });
      if (!alive.current) return true;
      setError(null);
      reload();
      return true;
    } catch (e) {
      if (alive.current) setError(String(e));
      return false;
    } finally {
      busyRef.current = null;
      if (alive.current) setBusy(null);
    }
  }

  const markActing = () => { if (alive.current) setActing(new Set(actingRef.current)); };
  const act: Act = (key, cmd, args, inline) => {
    if (actingRef.current.has(key)) return Promise.resolve(undefined);
    actingRef.current.add(key);
    markActing();
    const p = queue.current.then(async () => {
      try {
        const r = await invoke<Roadmap>(cmd, { groupId, ...args });
        if (alive.current) {
          setLocal(r);
          setError(null);
          reload();
        }
        return null;
      } catch (e) {
        const msg = String(e);
        if (alive.current && !inline) setError(msg);
        return msg;
      } finally {
        actingRef.current.delete(key);
        markActing();
      }
    });
    queue.current = p.catch(() => {});
    return p;
  };

  /** Sets or clears a feature's approval line. */
  const setNote = (id: string, note: { text: string; bad: boolean } | null) =>
    setUi((u) => {
      const notes = { ...u.notes };
      if (note === null) delete notes[id];
      else notes[id] = note;
      return { ...u, notes };
    });
  const approvedNote = (a: Approved) => {
    const err = approvalError(a);
    if (err !== null) return { text: err, bad: true };
    const n = a.written.length;
    if (n === 0) return null;
    return { text: n === 1 ? "1 ticket is in Ready on the Board." : `${n} tickets are in Ready on the Board.`, bad: false };
  };

  /** One approval call at a time, after the commands before it; `key` holds the feature's buttons. */
  function queued(key: string, job: () => Promise<void>) {
    if (actingRef.current.has(key)) return;
    actingRef.current.add(key);
    markActing();
    const p = queue.current.then(async () => {
      try {
        await edits.current;
        await job();
      } finally {
        actingRef.current.delete(key);
        markActing();
      }
    });
    queue.current = p.catch(() => {});
  }

  function approve(feature: string) {
    queued(`a:${feature}`, async () => {
      try {
        const a = await invoke<Approved>("roadmap_approve", { groupId, feature });
        if (!alive.current) return;
        setError(null);
        setNote(feature, approvedNote(a));
        reload();
      } catch (e) {
        if (alive.current) setNote(feature, { text: String(e), bad: true });
      }
    });
  }

  function approveAll(r: Roadmap) {
    // `roadmap_approve_all` answers one entry per feature it found approvable on disk. An Ok
    // names its feature; an Err does not, so it is attributed by index only when the answer
    // matches the view's list in length and in every Ok's feature.
    const ids = approvableIds(r);
    queued("a:all", async () => {
      try {
        const res = await invoke<ApproveResult[]>("roadmap_approve_all", { groupId });
        if (!alive.current) return;
        const matches = res.length === ids.length && res.every((x, i) => !("Ok" in x) || x.Ok.feature === ids[i]);
        const lost: string[] = [];
        res.forEach((x, i) => {
          if ("Ok" in x) setNote(x.Ok.feature, approvedNote(x.Ok));
          else if (matches) setNote(ids[i], { text: x.Err, bad: true });
          else lost.push(x.Err);
        });
        setError(lost.length > 0 ? lost.join("\n") : null);
        reload();
      } catch (e) {
        if (alive.current) setError(String(e));
      }
    });
  }

  /** "Write again" for one feature: null when started, else the refusal for its dialog. */
  async function writeAgain(feature: string, note: string): Promise<string | null> {
    if (busyRef.current !== null) return "Another command is running. Try again in a moment.";
    busyRef.current = "roadmap_write_again";
    setBusy("roadmap_write_again");
    try {
      await edits.current;
      await invoke("roadmap_write_again", { groupId, feature, note });
      if (alive.current) {
        // The feature's drafts are being replaced: its edit forms close now, not at the next progress event.
        setUi((u) => ({ ...u, ticketDrafts: withoutFeatureForms(u.ticketDrafts, feature), ticketErrors: withoutFeatureForms(u.ticketErrors, feature) }));
        setError(null);
        reload();
      }
      return null;
    } catch (e) {
      return String(e);
    } finally {
      busyRef.current = null;
      if (alive.current) setBusy(null);
    }
  }

  function edit(e: UnderstandingEdit): Promise<Understanding> {
    const p = edits.current.then(() => invoke<Understanding>("roadmap_edit_understanding", { groupId, edit: e }));
    edits.current = p.catch(() => {});
    return p.then((u) => {
      if (alive.current) {
        setError(null);
        reload();
      }
      return u;
    });
  }

  const startOver = () => void run("roadmap_start_over", {}, "Forget this generation's results? The roadmap stays.");
  const screen = view !== null ? screenOf(view) : null;
  // The understanding page belongs to the roadmap view, the Generate dialog to it and the stopped
  // view, the list behind "Show the roadmap" to the view it was opened from; leaving one closes
  // what belongs to it.
  useEffect(() => {
    if (screen !== "roadmap") setShowUnderstanding(false);
    if (screen !== "roadmap" && screen !== "stopped") setGenerating(false);
    setShowList(false);
  }, [screen]);
  const project = `Roadmap · ${name}`;
  // The dialog shows the command's refusal itself; the banner behind it does not repeat it.
  const shownError = (generating ? null : error) ?? loadError;

  function frame(title: string, actions: ReactNode, body: ReactNode, fill = false) {
    return (
      <div className="settings-component roadmap">
        <header className="settings-header">
          <h1 className="settings-title">{title}</h1>
          {actions !== null && <div className="rm-head-actions">{actions}</div>}
        </header>
        {shownError !== null && (
          <div className="rm-error"><p className="alert" role="alert">{shownError}</p></div>
        )}
        {fill ? <div className="rm-fill">{body}</div> : <div className="settings-scroll">{body}</div>}
      </div>
    );
  }

  if (view === null || screen === null) return frame(project, null, null);
  const g = view.generation;
  const listable = canShowList(view);

  /** "Generate again": the dialog over the roadmap view or the stopped view. */
  function generateDialog(r: Roadmap | null | undefined) {
    if (!generating || view === null) return null;
    return (
      <Dialog title="Generate again" onClose={() => setGenerating(false)} busy={busy !== null}>
        <div className="form-stack">
          {error !== null && <p className="alert" role="alert">{error}</p>}
          <GeneratePanel
            direction={lastDirection(g, r)}
            again
            blocked={view.blocked ?? null}
            bahes={view.bahes}
            naqed={view.naqed}
            orchestrator={view.orchestrator}
            munazir={view.munazir}
            busy={busy !== null}
            canResearch={canResearch(view.bahes, engines ?? [])}
            onGenerate={(direction: string, lenses: Lens[], research: boolean) => {
              void run("roadmap_generate", { direction, lenses, research }).then((ok) => { if (ok && alive.current) setGenerating(false); });
            }}
          />
        </div>
      </Dialog>
    );
  }

  const ticketsApi: TicketsApi = {
    board: view.board ?? [],
    writing: view.writing,
    busy: busy !== null || acting.has("a:all"),
    writeAgain,
    approve,
  };
  /** The writing's banner above the list, with Stop while it runs. */
  const banner = writingBanner(view.writing);
  const writingBox = banner === null ? null : (
    <div className="form-group rm-banner" role="status">
      <p className="rm-banner-text">{banner}</p>
      {view.writing.status.state === "running" && (
        <div className="form-actions">
          <button type="button" className="ghost" disabled={busy !== null} onClick={() => void run("roadmap_stop")}>■ Stop</button>
        </div>
      )}
      {view.writing.status.state === "stopped" && (
        <div className="form-actions">
          <button type="button" className="ghost" disabled={busy !== null} onClick={() => void run("roadmap_writing_dismiss")}>Dismiss</button>
        </div>
      )}
    </div>
  );
  /** The board and its panel, with the lines above them (spec §10.4). `top` is what the view adds
   *  above the writing box (the stopped view's banner). */
  function boardBody(r: Roadmap, top: ReactNode = null) {
    const notes = noteLines(r.notes);
    const line = boardLine(r, ui.kind);
    return (
      <>
        <div className="rm-board-top">
          {notes.length > 0 && (
            <ul className="rm-notes">
              {notes.map((n, i) => <li key={i}>{n}</li>)}
            </ul>
          )}
          {line !== null && <p className={line === NO_MATCH ? "muted" : undefined}>{line}</p>}
          {top}
          {writingBox}
        </div>
        <div className="kanban-split">
          <RoadmapBoard
            roadmap={r} board={view!.board ?? []} writing={view!.writing} kind={ui.kind}
            selection={resolved} onSelect={(s) => setUi((u) => ({ ...u, selection: s }))}
            droppedOpen={ui.droppedOpen} onDroppedOpen={(droppedOpen) => setUi((u) => ({ ...u, droppedOpen }))}
            onDecide={(f, decision) => act("f:" + f.id, "roadmap_decide", { feature: f.id, decision }, false).then((x) => x === null)}
            busy={acting} commandBusy={busy !== null} forms={ui.ticketDrafts} notes={ui.notes}
            onWriteAll={() => void run("roadmap_write_tickets")} onApproveAll={() => approveAll(r)}
            onApprove={approve} onOpenTicket={onOpenTicket} settleRef={settleRef}
          />
          {resolved !== null && (
            <RoadmapPanel
              roadmap={r} selection={resolved}
              onSelect={(s) => setUi((u) => ({ ...u, selection: s }))}
              onClose={() => setUi((u) => ({ ...u, selection: null }))}
              ui={ui} setUi={setUi} busy={acting} act={act} onOpenTicket={onOpenTicket}
              tickets={ticketsApi} onWriteAgain={setAgain}
            />
          )}
        </div>
        {again !== null && (
          <WriteAgain
            edited={(r.features.find((f) => f.id === again) ?? { tickets: [] }).tickets.some((t) => t.edited)}
            linked={writeAgainLosesLinks((r.features.find((f) => f.id === again) ?? { tickets: [] }).tickets)}
            busy={ticketsApi.busy}
            onWrite={(note) => ticketsApi.writeAgain(again, note)}
            onClose={() => setAgain(null)}
          />
        )}
        {adding && (
          <AddFeature
            busy={acting.has("add")}
            onAdd={(title, what) => act("add", "roadmap_add_feature", { title, what }, true)}
            onClose={() => setAdding(false)}
          />
        )}
        {generateDialog(r)}
      </>
    );
  }

  /** The header's actions (spec §5.6): the kind select, ＋ Add feature, Not used (n), and what the view adds. */
  function boardActions(r: Roadmap, understanding: boolean, generate: boolean, back: ReactNode = null) {
    const n = notUsedCount(r);
    return (
      <>
        <select className="path-input rm-prose" aria-label="Kind" value={ui.kind}
          onChange={(e) => { const kind = e.currentTarget.value; setUi((u) => ({ ...u, kind })); }}>
          <option value="all">All kinds</option>
          {KINDS.map((k) => <option key={k.kind} value={k.kind}>{k.label}</option>)}
        </select>
        <button type="button" className="ghost" onClick={() => setAdding(true)}>＋ Add feature</button>
        {understanding && <button type="button" className="ghost" onClick={() => { setError(null); setShowUnderstanding(true); }}>Understanding</button>}
        {n > 0 && <button type="button" className="ghost" onClick={() => setUi((u) => ({ ...u, selection: { kind: "notUsed" } }))}>Not used ({n})</button>}
        {generate && (
          <button type="button" className="ghost" disabled={busy !== null} onClick={() => { setError(null); setGenerating(true); }}><span className="rm-glyph" aria-hidden="true">↻</span> Generate again</button>
        )}
        {back}
      </>
    );
  }

  const showRoadmapButton = (
    <button type="button" className="ghost" onClick={() => { setError(null); setShowList(true); }}>Show the roadmap</button>
  );

  // The user's roadmap under a banner that keeps the way back to the new generation.
  if (showList && listable && (screen === "stopped" || screen === "understanding")) {
    const r = local ?? view.roadmap;
    if (r !== null && r !== undefined) {
      return frame(project, boardActions(r, false, false, (
        <button type="button" className="ghost" onClick={() => { setError(null); setShowList(false); }}>Back</button>
      )), boardBody(r, (
        <div className="form-group rm-banner" role="status">
          <p className="rm-banner-text">{listBanner(g.status)}</p>
          <div className="form-actions">
            {screen === "stopped" ? (
              <>
                <button type="button" className="primary" disabled={busy !== null} onClick={() => void run("roadmap_continue")}>Continue</button>
                <button type="button" className="ghost" disabled={busy !== null} onClick={startOver}>Start over</button>
              </>
            ) : (
              <button type="button" className="primary" onClick={() => { setError(null); setShowList(false); }}>Open the understanding</button>
            )}
          </div>
        </div>
      )), true);
    }
  }

  switch (screen) {
    case "empty":
      return frame("Roadmap", null, (
        <div className="form-stack">
          <p>Mezkaa studies this project, shows you what it understood, and proposes features. You keep the ones you want.</p>
          <GeneratePanel
            direction={lastDirection(g, view.roadmap)}
            again={(view.roadmap ?? null) !== null}
            blocked={view.blocked ?? null}
            bahes={view.bahes}
            naqed={view.naqed}
            orchestrator={view.orchestrator}
            munazir={view.munazir}
            busy={busy !== null}
            canResearch={canResearch(view.bahes, engines ?? [])}
            onGenerate={(direction: string, lenses: Lens[], research: boolean) => void run("roadmap_generate", { direction, lenses, research })}
          />
        </div>
      ));
    case "running":
      return frame(project, (
        <button type="button" className="ghost" disabled={busy !== null} onClick={() => void run("roadmap_stop")}>■ Stop</button>
      ), (
        <div className="form-stack">
          <Progress generation={g} lines={view.lines} />
          <p className="muted">You can leave this screen. Mezkaa tells you when it needs you.</p>
          <details className="rm-log">
            <summary>Log</summary>
            <ol className="rm-log-list">
              {logLines(g).map((l, i) => <li key={i}>{l}</li>)}
            </ol>
          </details>
        </div>
      ));
    case "stopped":
      return frame(project, listable ? (
        <>
          {showRoadmapButton}
          <button type="button" className="ghost" disabled={busy !== null} onClick={() => { setError(null); setGenerating(true); }}><span className="rm-glyph" aria-hidden="true">↻</span> Generate again</button>
        </>
      ) : null, (
        <div className="form-stack">
          <div className="form-group rm-banner" role="status">
            <p className="rm-banner-text">{stoppedText(g.status)}</p>
            <div className="form-actions">
              <button type="button" className="primary" disabled={busy !== null} onClick={() => void run("roadmap_continue")}>Continue</button>
              <button type="button" className="ghost" disabled={busy !== null} onClick={startOver}>Start over</button>
            </div>
          </div>
          <Progress generation={g} lines={view.lines} />
          {generateDialog(local ?? view.roadmap)}
        </div>
      ));
    case "broken":
      return frame(project, null, (
        <div className="form-stack">
          <div className="form-group">
            <p>The roadmap's file could not be read.</p>
            <p className="alert">{view.store_error}</p>
          </div>
          <div className="form-actions">
            <button type="button" className="ghost" disabled={busy !== null}
              onClick={() => void run("roadmap_start_over", {}, "Set the unreadable file aside and start fresh? It is kept, renamed, in the data folder.")}>Start over</button>
          </div>
        </div>
      ));
    case "understanding":
      return frame(`${project} · What Mezkaa understood`, (
        <>
          {listable && showRoadmapButton}
          <button type="button" className="primary" disabled={busy !== null} onClick={() => void run("roadmap_continue")}>Continue ▸</button>
        </>
      ), (
        <UnderstandingPage understanding={view.roadmap?.understanding ?? null} edit={edit} />
      ));
    case "roadmap": {
      const r = local ?? view.roadmap;
      if (r === null || r === undefined) return frame(project, null, null);
      if (showUnderstanding) {
        return frame(`${project} · What Mezkaa understood`, (
          <button type="button" className="ghost" onClick={() => { setError(null); setShowUnderstanding(false); }}>Back to the roadmap</button>
        ), (
          <UnderstandingPage understanding={r.understanding ?? null} edit={edit} />
        ));
      }
      return frame(project, boardActions(r, true, true), boardBody(r), true);
    }
  }
}
