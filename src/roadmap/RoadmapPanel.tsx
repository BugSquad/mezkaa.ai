import { ask } from "@tauri-apps/plugin-dialog";
import { type Dispatch, type ReactNode, type SetStateAction } from "react";
import FeatureDetail, { RivalLink } from "./FeatureDetail";
import { FeatureIcon, StoryIcon } from "./icons";
import TicketDraftView, { ticketDraftOf } from "./TicketDraftView";
import type { Act, ListUi, TicketsApi } from "./listUi";
import {
  canApprove, canDecide, canEditDraft, canEditFeature, canWrite, canWriteAgain, draftPosition, editDraft, editingDrafts,
  featureEdit, featureKeyLabel, HORIZONS, kindLabel, leftOutLine, linksSaveResult, resolveSelection, tagLine, ticketEdit, ticketTag, unusedLine,
  type EditDraft, type RmSelection,
} from "./roadmap";
import type { Decision, Feature, Roadmap } from "../types";

export interface Props {
  roadmap: Roadmap;
  selection: RmSelection;
  onSelect(s: RmSelection): void;
  onClose(): void;
  /** RoadmapScreen's list state: the feature and ticket edit forms, their refusals and the
   *  approval lines (`drafts`, `errors`, `ticketDrafts`, `ticketErrors`, `notes`). */
  ui: ListUi;
  setUi: Dispatch<SetStateAction<ListUi>>;
  /** The keys of the commands in flight: `f:<id>`, `a:<id>`, `t:<id>:<key>`, `u:<finding id>`. */
  busy: ReadonlySet<string>;
  act: Act;
  onOpenTicket(id: string): void;
  /** The board, the writing and the writing/approval calls, as the screen gives them. */
  tickets: TicketsApi;
  /** Opens the Write again dialog for a feature (the screen owns the dialog). */
  onWriteAgain(featureId: string): void;
}

const featureKey = (id: string) => `f:${id}`;
const tkey = (f: Feature, key: string) => `t:${f.id}:${key}`;
const dkey = (f: Feature, key: string) => `${f.id}:${key}`;

function without<T>(m: Record<string, T>, key: string): Record<string, T> {
  const n = { ...m };
  delete n[key];
  return n;
}

const DECISION_WORDS: Record<string, string> = { undecided: "Proposed", kept: "Kept", dropped: "Dropped" };

/** The side panel of the roadmap board (spec §6): one feature, one draft, or the Not used lists.
 *  The selection is resolved first (§10.2): a draft that is gone or placed shows its feature,
 *  and nothing shows when the feature is gone. */
export default function RoadmapPanel(p: Props) {
  const sel = resolveSelection(p.roadmap, p.selection);
  if (sel === null) return null;
  if (sel.kind === "notUsed") return <NotUsedPanel {...p} />;
  const f = p.roadmap.features.find((x) => x.id === (sel.kind === "feature" ? sel.id : sel.feature));
  if (f === undefined) return null;
  return sel.kind === "feature" ? <FeaturePanel {...p} f={f} /> : <DraftPanel {...p} f={f} draftKey={sel.key} />;
}

function Head({ onClose, children }: { onClose(): void; children: ReactNode }) {
  return (
    <div className="story-details-head">
      <div className="rm-panel-head">{children}</div>
      <button type="button" className="ghost sd-close" title="Close" aria-label="Close" onClick={onClose}>✕</button>
    </div>
  );
}

function FeaturePanel(p: Props & { f: Feature }) {
  const { f, ui, setUi, busy, act, tickets } = p;
  const isBusy = busy.has(featureKey(f.id));
  const ticketsBusy = tickets.busy || busy.has(`a:${f.id}`);
  const horizon = HORIZONS.find((h) => h.horizon === f.horizon)?.label ?? f.horizon;
  const draft = ui.drafts[f.id] ?? null;
  const editing = draft !== null;
  const heldByForm = editingDrafts(f.id, ui.ticketDrafts);

  const decide = (d: Decision) => void act(featureKey(f.id), "roadmap_decide", { feature: f.id, decision: d }, false);
  const clearNote = () => setUi((u) => ({ ...u, notes: without(u.notes, f.id) }));
  // Editing the title clears its refusal line.
  const setDraft = (d: EditDraft) =>
    setUi((u) => ({
      ...u,
      drafts: { ...u.drafts, [f.id]: d },
      errors: u.drafts[f.id] !== undefined && u.drafts[f.id].title !== d.title ? without(u.errors, f.id) : u.errors,
    }));
  const endEdit = () => setUi((u) => ({ ...u, drafts: without(u.drafts, f.id), errors: without(u.errors, f.id) }));
  const write = () => {
    clearNote();
    void tickets.writeAgain(f.id, "").then((err) => {
      if (err !== null) setUi((u) => ({ ...u, notes: { ...u.notes, [f.id]: { text: err, bad: true } } }));
    });
  };

  async function save() {
    const d = ui.drafts[f.id];
    if (d === undefined) return;
    const edit = featureEdit(f, d);
    if (edit === null) return;
    const err = await act(featureKey(f.id), "roadmap_edit_feature", { feature: f.id, edit }, true);
    if (err === undefined) return;
    setUi((u) => {
      // Given up meanwhile: the answer changes nothing of the form.
      if (u.drafts[f.id] === undefined) return u;
      return err === null
        ? { ...u, drafts: without(u.drafts, f.id), errors: without(u.errors, f.id) }
        : { ...u, errors: { ...u.errors, [f.id]: err } };
    });
  }

  const kept = f.decision === "kept";
  const dropped = f.decision === "dropped";
  const keyLabel = featureKeyLabel(f);
  const mayDecide = canDecide(f);
  const mayWrite = canWrite(f, tickets.writing);
  const again = canWriteAgain(f, tickets.writing);
  const approve = canApprove(f, tickets.writing);

  return (
    <aside className="story-details rm-panel">
      <Head onClose={p.onClose}>
        <h2 className="sd-title rm-tline">
          <FeatureIcon /><span>{keyLabel !== null && <><span className="story-id">{keyLabel}</span>{" "}</>}{f.title}</span>
        </h2>
      </Head>
      <div className="sd-chips">
        <span className={`chip rm-chip-${f.horizon}`}>{horizon}</span>
        <span className="chip">{kindLabel(f.kind)}</span>
        <span className="chip">{tagLine(f)}</span>
        <span className="chip">{DECISION_WORDS[f.decision] ?? "Proposed"}</span>
        {f.fresh && <span className="chip">New</span>}
        {f.by_user && <span className="chip">yours</span>}
      </div>
      {!editing && (
        <div className="form-actions rm-panel-actions">
          {mayDecide && !kept && !dropped && <button type="button" className="ghost rm-small" disabled={isBusy} onClick={() => decide("kept")}>Keep</button>}
          {mayWrite && <button type="button" className="primary rm-small" disabled={ticketsBusy} onClick={write}>Write tickets</button>}
          {approve && <button type="button" className="primary rm-small" disabled={ticketsBusy || heldByForm}
            onClick={() => { clearNote(); tickets.approve(f.id); }}>Approve</button>}
          {again && <button type="button" className="ghost rm-small" disabled={ticketsBusy}
            onClick={() => { clearNote(); p.onWriteAgain(f.id); }}>Write again</button>}
          {mayDecide && kept && <button type="button" className="ghost rm-small" disabled={isBusy} onClick={() => decide("undecided")}>Back to proposed</button>}
          {mayDecide && dropped && <button type="button" className="ghost rm-small" disabled={isBusy} onClick={() => decide("undecided")}>Restore</button>}
          {mayDecide && !dropped && <button type="button" className="ghost rm-small" disabled={isBusy} onClick={() => decide("dropped")}>Drop</button>}
          {canEditFeature(f) && <button type="button" className="ghost rm-small" onClick={() => setDraft(editDraft(f))}>Edit</button>}
        </div>
      )}
      <div className="sd-scroll form-stack rm-panel-body">
        <FeatureDetail
          feature={f}
          all={p.roadmap.features}
          busy={isBusy}
          draft={draft}
          editError={ui.errors[f.id] ?? null}
          onDraft={setDraft}
          onSave={() => void save()}
          onCancel={endEdit}
          onOpenTicket={p.onOpenTicket}
          tickets={{
            board: tickets.board,
            writing: tickets.writing,
            note: ui.notes[f.id] ?? null,
            onOpenTicket: p.onOpenTicket,
            onOpenDraft: (key) => p.onSelect({ kind: "draft", feature: f.id, key }),
          }}
        />
      </div>
    </aside>
  );
}

function DraftPanel(p: Props & { f: Feature; draftKey: string }) {
  const { f, ui, setUi, busy, act, tickets } = p;
  const t = f.tickets.find((x) => x.key === p.draftKey);
  if (t === undefined) return null;
  const pos = draftPosition(f, t.key);
  const dk = dkey(f, t.key);
  const placed = f.placed.some((x) => x.key === t.key);
  const end = () => setUi((u) => ({ ...u, ticketDrafts: without(u.ticketDrafts, dk), ticketErrors: without(u.ticketErrors, dk) }));

  async function remove() {
    const ok = await ask(`Delete the ticket "${t!.title}"?`, { title: "Delete ticket", kind: "warning", okLabel: "Delete", cancelLabel: "Cancel" });
    if (!ok) return;
    setUi((u) => ({ ...u, notes: without(u.notes, f.id) }));
    void act(tkey(f, t!.key), "roadmap_delete_ticket", { feature: f.id, key: t!.key }, false);
  }

  async function save() {
    const d = ui.ticketDrafts[dk];
    if (t === undefined || d === undefined) return;
    const edit = ticketEdit(t, d);
    if (edit === null) return;
    setUi((u) => ({ ...u, notes: without(u.notes, f.id) }));
    const err = await act(tkey(f, t.key), "roadmap_edit_ticket", { feature: f.id, key: t.key, edit }, true);
    if (err === undefined) return;
    setUi((u) => {
      if (u.ticketDrafts[dk] === undefined) return u;
      return err === null
        ? { ...u, ticketDrafts: without(u.ticketDrafts, dk), ticketErrors: without(u.ticketErrors, dk) }
        : { ...u, ticketErrors: { ...u.ticketErrors, [dk]: err } };
    });
  }

  return (
    <aside className="story-details rm-panel">
      <Head onClose={p.onClose}>
        <button type="button" className="rm-link rm-back" onClick={() => p.onSelect({ kind: "feature", id: f.id })}>‹ {f.title}</button>
        <h2 className="sd-title rm-tline"><StoryIcon /><span>{t.title}</span></h2>
      </Head>
      <div className="sd-chips">
        {pos !== null && <span className="chip">Draft {pos.n} of {pos.m}</span>}
        <span className="chip">{ticketTag(t)}</span>
        <span className="chip">{t.component}</span>
        {t.edited && <span className="chip">edited</span>}
        {!placed && <span className="chip">Not on the Board yet</span>}
      </div>
      {ui.ticketDrafts[dk] === undefined && !placed && canEditDraft(f, tickets.writing) && (
        <div className="form-actions rm-panel-actions">
          <button type="button" className="ghost rm-small" disabled={busy.has(tkey(f, t.key))}
            onClick={() => setUi((u) => ({ ...u, ticketDrafts: { ...u.ticketDrafts, [dk]: ticketDraftOf(t) }, ticketErrors: without(u.ticketErrors, dk) }))}>Edit</button>
          <button type="button" className="ghost rm-small" disabled={busy.has(tkey(f, t.key))} onClick={() => void remove()}>Delete</button>
        </div>
      )}
      <div className="sd-scroll form-stack rm-panel-body">
        <TicketDraftView
          feature={f}
          ticket={t}
          board={tickets.board}
          busy={busy.has(tkey(f, t.key))}
          draft={ui.ticketDrafts[dk] ?? null}
          error={ui.ticketErrors[dk] ?? null}
          onDraft={(d) => setUi((u) => ({ ...u, ticketDrafts: { ...u.ticketDrafts, [dk]: d }, ticketErrors: without(u.ticketErrors, dk) }))}
          onSave={() => void save()}
          onCancel={end}
          placed={placed}
          canLink={canEditDraft(f, tickets.writing)}
          onSaveLinks={async (links) => {
            const err = await act(tkey(f, t.key), "roadmap_edit_ticket", { feature: f.id, key: t.key, edit: { design_links: links } }, true);
            return linksSaveResult(err);
          }}
        />
      </div>
    </aside>
  );
}

function NotUsedPanel(p: Props) {
  const r = p.roadmap;
  return (
    <aside className="story-details rm-panel">
      <Head onClose={p.onClose}>
        <h2 className="sd-title">Not used</h2>
      </Head>
      <div className="sd-scroll form-stack rm-panel-body">
        {r.left_out.length > 0 && (
          <section className="rm-detail-part">
            <div className="sd-label">Left out by the checks</div>
            <ul className="rm-detail-list">
              {r.left_out.map((l, i) => <li key={i}>{leftOutLine(l)}</li>)}
            </ul>
          </section>
        )}
        {r.unused.length > 0 && (
          <section className="rm-detail-part">
            <div className="sd-label">Findings not used</div>
            <ul className="rm-detail-list">
              {r.unused.map((u) => {
                const key = `u:${u.finding.id}`;
                return (
                  <li key={u.finding.id}>
                    <div className="rm-unused-main">
                      <span className="rm-line-text">{unusedLine(u)}</span>
                      <button type="button" className="ghost rm-small" disabled={p.busy.has(key)}
                        onClick={() => void p.act(key, "roadmap_add_from_finding", { finding: u.finding.id }, false)}>Add as feature</button>
                    </div>
                    {u.reason !== "" && <p className="muted rm-line-sub">{u.reason}</p>}
                  </li>
                );
              })}
            </ul>
          </section>
        )}
        {r.unused_points.length > 0 && (
          <section className="rm-detail-part">
            <div className="sd-label">Rival points not used</div>
            <ul className="rm-detail-list">
              {r.unused_points.map((u) => (
                <li key={u.id}>
                  <span className="rm-line-text"><RivalLink url={u.source}>{u.rival}</RivalLink>: {u.text}</span>
                  {u.reason !== "" && <p className="muted rm-line-sub">{u.reason}</p>}
                </li>
              ))}
            </ul>
          </section>
        )}
      </div>
    </aside>
  );
}
