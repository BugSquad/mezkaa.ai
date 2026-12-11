import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useAlive } from "./UnderstandingPage";
import { addReady } from "./roadmap";

/** A dialog in the app's modal look (`.modal-backdrop`, `.modal`, `.modal-head`, `.modal-body`,
 *  `.modal-foot`, as NewStoryModal and Settings' confirm draw it; App's shortcuts stay off while a
 *  `.modal-backdrop` is on screen). Escape, Close and a press outside close it, except while `busy`
 *  (its call is in flight), when none does. When it opens, the
 *  focus goes to its first control unless one already took it (`autoFocus`); when it closes, the
 *  focus goes back to where it was. */
export function Dialog({ title, onClose, busy = false, foot, children }: {
  title: string; onClose(): void; busy?: boolean; foot?: ReactNode; children: ReactNode;
}) {
  const titleId = useId();
  const box = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  const busyNow = useRef(busy);
  busyNow.current = busy;
  // A press that started inside the dialog (selecting text) and ended outside does not close it.
  const downOutside = useRef(false);
  // Read while rendering, before a control's `autoFocus` moves the focus into the dialog.
  const [before] = useState(() => (document.activeElement instanceof HTMLElement ? document.activeElement : null));
  useEffect(() => {
    const el = box.current;
    if (el !== null && !el.contains(document.activeElement)) {
      const first = el.querySelector<HTMLElement>(".modal-body input, .modal-body textarea, .modal-body select, .modal-body button");
      (first ?? el).focus();
    }
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.isComposing) {
        e.preventDefault();
        if (!busyNow.current) close.current();
      }
    };
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("keydown", key);
      if (before !== null && before.isConnected) before.focus();
    };
  }, [before]);
  return (
    <div
      className="modal-backdrop"
      onMouseDown={(e) => { downOutside.current = e.target === e.currentTarget; }}
      onClick={(e) => { if (e.target === e.currentTarget && downOutside.current && !busy) onClose(); }}
    >
      <div className="modal rm-dialog" role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1} ref={box}>
        <div className="modal-head">
          <h2 id={titleId}>{title}</h2>
          <button type="button" className="ghost" disabled={busy} onClick={onClose}>Close</button>
        </div>
        <div className="modal-body">{children}</div>
        {foot !== undefined && <div className="modal-foot">{foot}</div>}
      </div>
    </div>
  );
}

interface Props {
  /** `roadmap_add_feature` is in flight. */
  busy: boolean;
  /** Adds the feature: null when added, the refusal's sentence, or undefined when a call is
   *  already in flight (nothing was sent). */
  onAdd(title: string, what: string): Promise<string | null | undefined>;
  onClose(): void;
}

/** "＋ Add feature" (spec §7.5): a title and what it is; the feature is kept, of kind Feature,
 *  with the user as its evidence. A refusal shows under the title and the dialog stays open. */
export default function AddFeature({ busy, onAdd, onClose }: Props) {
  const alive = useAlive();
  const [title, setTitle] = useState("");
  const [what, setWhat] = useState("");
  const [error, setError] = useState<string | null>(null);
  const titleId = useId();
  const whatId = useId();
  const ready = addReady(title) && !busy;

  async function add() {
    if (!ready) return;
    const err = await onAdd(title, what);
    if (err === undefined || !alive.current) return;
    if (err === null) onClose();
    else setError(err);
  }

  return (
    <Dialog
      title="Add feature"
      onClose={onClose}
      busy={busy}
      foot={<button type="button" className="primary" disabled={!ready} onClick={() => void add()}>Add</button>}
    >
      <div className="form-stack">
        <div className="form-field">
          <label className="field-label" htmlFor={titleId}>Title</label>
          <input
            id={titleId}
            className="path-input rm-prose"
            autoFocus
            value={title}
            onChange={(e) => { setTitle(e.currentTarget.value); setError(null); }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void add();
              }
            }}
          />
          {error !== null && <span className="bad" role="alert">{error}</span>}
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor={whatId}>What it is</label>
          <textarea id={whatId} className="path-input rm-prose" rows={4} value={what} onChange={(e) => setWhat(e.currentTarget.value)} />
        </div>
      </div>
    </Dialog>
  );
}
