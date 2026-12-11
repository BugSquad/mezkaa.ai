import { openUrl } from "@tauri-apps/plugin-opener";
import { useId, type ComponentProps, type ReactNode } from "react";
import TicketList from "./TicketList";
import { dependsOnTitles, evidenceWords, featureEdit, HORIZONS, linkable, objectionPaths, PRIORITIES, SIZES, type EditDraft } from "./roadmap";
import type { Feature, Horizon, Objection, Priority, Size } from "../types";

interface Props {
  feature: Feature;
  /** Every feature of the roadmap, for "Depends on". */
  all: Feature[];
  /** A command on this feature is in flight. */
  busy: boolean;
  /** The edit form's values while the feature is being edited, else null. */
  draft: EditDraft | null;
  /** Why the last Save was refused, shown under the title. */
  editError: string | null;
  onDraft(d: EditDraft): void;
  onSave(): void;
  onCancel(): void;
  onOpenTicket(id: string): void;
  /** The Tickets part's props, but the feature itself. */
  tickets: Omit<ComponentProps<typeof TicketList>, "feature">;
}

/** A rival's link: a button that opens an http(s) url in the system browser (no href, so the
 *  webview never navigates); any other url shows as plain text. */
export function RivalLink({ url, children }: { url: string; children: ReactNode }) {
  if (!linkable(url)) return <>{children}</>;
  return (
    <button type="button" className="rm-web-link" onClick={() => void openUrl(url).catch(() => {})}>
      {children}
    </button>
  );
}

/** One part of the detail: its label and what it shows; nothing when it has nothing to show. */
function Part({ label, children }: { label: string; children: ReactNode }) {
  return (
    <section className="rm-detail-part">
      <div className="sd-label">{label}</div>
      {children}
    </section>
  );
}

function Paths({ paths }: { paths: string[] }) {
  return (
    <ul className="rm-detail-list">
      {paths.map((p, i) => <li className="mono" key={`${i}:${p}`}>{p}</li>)}
    </ul>
  );
}

/** A rejected objection of Naqed's, with both reasons (spec §7.4), and the paths where Naqed
 *  found the feature already done, as text. */
function ObjectionBlock({ o }: { o: Objection }) {
  const found = objectionPaths(o);
  return (
    <section className="rm-objection">
      <h3 className="rm-warn">Naqed disagrees</h3>
      <p>Naqed: {o.munazir}</p>
      {found.length > 0 && (
        <>
          <p>Naqed found it in:</p>
          <Paths paths={found} />
        </>
      )}
      {o.kind === "duplicates" && o.other !== "" && <p>Duplicates: {o.other}</p>}
      {o.answer !== "" && <p>Bahes: {o.answer}</p>}
    </section>
  );
}

/** Title, what, priority, size and horizon as controls. Save sends only what changed; Cancel
 *  and Escape give the edit up. */
function EditForm({ feature, draft, busy, error, onDraft, onSave, onCancel }: {
  feature: Feature; draft: EditDraft; busy: boolean; error: string | null;
  onDraft(d: EditDraft): void; onSave(): void; onCancel(): void;
}) {
  const titleId = useId();
  const whatId = useId();
  const priorityId = useId();
  const sizeId = useId();
  const horizonId = useId();
  const unchanged = featureEdit(feature, draft) === null;
  return (
    <div
      className="form-group"
      onKeyDown={(e) => {
        if (e.key === "Escape" && !e.nativeEvent.isComposing) {
          e.preventDefault();
          onCancel();
        }
      }}
    >
      <div className="form-field">
        <label className="field-label" htmlFor={titleId}>Title</label>
        <input id={titleId} className="path-input rm-prose" autoFocus value={draft.title}
          onChange={(e) => onDraft({ ...draft, title: e.currentTarget.value })} />
        {error !== null && <span className="bad" role="alert">{error}</span>}
      </div>
      <div className="form-field">
        <label className="field-label" htmlFor={whatId}>What</label>
        <textarea id={whatId} className="path-input rm-prose" rows={4} value={draft.what}
          onChange={(e) => onDraft({ ...draft, what: e.currentTarget.value })} />
      </div>
      <div className="rm-choices">
        <div className="form-field">
          <label className="field-label" htmlFor={priorityId}>Priority</label>
          <select id={priorityId} className="path-input rm-prose" value={draft.priority}
            onChange={(e) => onDraft({ ...draft, priority: e.currentTarget.value as Priority })}>
            {PRIORITIES.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
          </select>
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={sizeId}>Size</label>
          <select id={sizeId} className="path-input rm-prose" value={draft.size}
            onChange={(e) => onDraft({ ...draft, size: e.currentTarget.value as Size })}>
            {SIZES.map((s) => <option key={s.value} value={s.value}>{s.label}</option>)}
          </select>
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={horizonId}>Horizon</label>
          <select id={horizonId} className="path-input rm-prose" value={draft.horizon}
            onChange={(e) => onDraft({ ...draft, horizon: e.currentTarget.value as Horizon })}>
            {HORIZONS.map((h) => <option key={h.horizon} value={h.horizon}>{h.label}</option>)}
          </select>
        </div>
      </div>
      <div className="form-actions">
        <button type="button" className="primary rm-small" disabled={busy || unchanged} onClick={onSave}>Save</button>
        <button type="button" className="ghost rm-small" onClick={onCancel}>Cancel</button>
      </div>
    </div>
  );
}

/** A feature opened (spec §10.4): what, why, evidence in words, where the work starts, what comes
 *  first, the Board's tickets that do part of it, Naqed's standing objections, and its buttons. */
export default function FeatureDetail(p: Props) {
  const f = p.feature;
  const depends = dependsOnTitles(f, p.all);
  return (
    <>
      {p.draft !== null ? (
        <EditForm feature={f} draft={p.draft} busy={p.busy} error={p.editError} onDraft={p.onDraft} onSave={p.onSave} onCancel={p.onCancel} />
      ) : (
        f.what.trim() !== "" && <Part label="What"><p className="rm-detail-text">{f.what}</p></Part>
      )}
      {f.why.trim() !== "" && <Part label="Why"><p className="rm-detail-text">{f.why}</p></Part>}
      {f.evidence.length > 0 && (
        <Part label="Evidence">
          <ul className="rm-detail-list">
            {f.evidence.map((e, i) => (
              <li key={i}>
                {e.type === "rival" ? (
                  <>
                    <RivalLink url={e.url}>{e.rival}</RivalLink>: {e.text} <RivalLink url={e.source}>Source ↗</RivalLink>
                  </>
                ) : evidenceWords(e)}
              </li>
            ))}
          </ul>
        </Part>
      )}
      {f.builds_on.length > 0 && <Part label="Builds on"><Paths paths={f.builds_on} /></Part>}
      {depends.length > 0 && (
        <Part label="Depends on">
          <ul className="rm-detail-list">
            {depends.map((t, i) => <li key={i}>{t}</li>)}
          </ul>
        </Part>
      )}
      {f.related_tickets.length > 0 && (
        <Part label="Related tickets on the Board">
          <ul className="rm-detail-list">
            {f.related_tickets.map((id) => (
              <li key={id}>
                <button type="button" className="rm-link" onClick={() => p.onOpenTicket(id)}>{id}</button>
              </li>
            ))}
          </ul>
        </Part>
      )}
      {f.objections.map((o, i) => <ObjectionBlock key={i} o={o} />)}
      <TicketList feature={f} {...p.tickets} />
    </>
  );
}
