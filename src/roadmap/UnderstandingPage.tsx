import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import type { ListKind, RoadmapLine, RoadmapQuestion, Understanding, UnderstandingEdit } from "../types";

/** False once the component has unmounted: an answer that lands later changes no state. */
export function useAlive() {
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  return alive;
}

/** Carries out one edit: the understanding after it, or a sentence when it was refused. */
type Save = (e: UnderstandingEdit) => Promise<string | null>;

/** A text that is saved when it is left changed. While the control has the focus a new value from
 *  outside does not overwrite what is typed; the same text is never sent twice in a row. Its
 *  refusal line goes when any edit on the page succeeds (`okSeq` counts them). */
function useDraft(value: string, save: (text: string) => Promise<string | null>, okSeq: number) {
  const alive = useAlive();
  const [draft, setDraft] = useState(value);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => { setError(null); }, [okSeq]);
  const focused = useRef(false);
  const sent = useRef<string | null>(null);
  useEffect(() => {
    sent.current = null;
    if (!focused.current) setDraft(value);
  }, [value]);
  async function commit() {
    const text = draft;
    if (text === value || text === sent.current) return;
    sent.current = text;
    const err = await save(text);
    if (!alive.current) return;
    if (err !== null) sent.current = null;
    setError(err);
  }
  return {
    draft,
    error,
    commit,
    bind: {
      value: draft,
      onFocus: () => { focused.current = true; },
      onChange: (e: { currentTarget: { value: string } }) => setDraft(e.currentTarget.value),
      onBlur: () => { focused.current = false; void commit(); },
    },
  };
}

/** "The product" and "Who it is for": a textarea saved on blur. */
function TextSection({ title, value, yours, save, okSeq }: {
  title: string; value: string; yours: boolean; save(text: string): Promise<string | null>; okSeq: number;
}) {
  const d = useDraft(value, save, okSeq);
  const id = useId();
  return (
    <section className="form-field">
      <div className="rm-section-head">
        <h2><label htmlFor={id}>{title}</label></h2>
        {yours && <span className="chip">yours</span>}
      </div>
      <textarea id={id} className="path-input rm-prose" rows={3} {...d.bind} />
      {d.error !== null && <span className="bad" role="alert">{d.error}</span>}
    </section>
  );
}

/** A line being edited or added: saved with Enter or Save, given up with Escape or Cancel. */
function LineEditor({ label, text: text0, why: why0, withWhy, busy, error, onSave, onCancel }: {
  label: string; text: string; why: string; withWhy: boolean; busy: boolean; error: string | null;
  onSave(text: string, why: string): void; onCancel(): void;
}) {
  const [text, setText] = useState(text0);
  const [why, setWhy] = useState(why0);
  const keys = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter" && !e.nativeEvent.isComposing) { e.preventDefault(); if (!busy) onSave(text, why); }
    else if (e.key === "Escape") { e.preventDefault(); onCancel(); }
  };
  return (
    <div className="form-field">
      <input className="path-input rm-prose" aria-label={label} autoFocus value={text} onChange={(e) => setText(e.currentTarget.value)} onKeyDown={keys} />
      {withWhy && (
        <input className="path-input rm-prose" aria-label="Why it matters" placeholder="Why it matters" value={why} onChange={(e) => setWhy(e.currentTarget.value)} onKeyDown={keys} />
      )}
      <div className="form-actions">
        <button type="button" className="primary rm-small" disabled={busy} onClick={() => onSave(text, why)}>Save</button>
        <button type="button" className="ghost rm-small" onClick={onCancel}>Cancel</button>
      </div>
      {error !== null && <span className="bad" role="alert">{error}</span>}
    </div>
  );
}

type Editing = { list: ListKind; id: string | null } | null;
const keyOf = (list: ListKind, id: string | null) => `${list}:${id ?? "+"}`;

/** "What it does today", "What is missing", "Limits": each line with ✎ and ✕, ＋ Add at the head. */
function LineSection({ title, list, lines, editing, setEditing, save, okSeq }: {
  title: string; list: ListKind; lines: RoadmapLine[]; editing: Editing; setEditing(e: Editing): void; save: Save; okSeq: number;
}) {
  const alive = useAlive();
  // The controls whose edit is in flight: the ref answers a second click before the re-render.
  const busyRef = useRef<Set<string>>(new Set());
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [errors, setErrors] = useState<Record<string, string>>({});
  // Any successful edit on the page clears this section's refusal lines.
  useEffect(() => { setErrors({}); }, [okSeq]);
  const withWhy = list === "missing";
  const mark = (key: string, on: boolean) => {
    if (on) busyRef.current.add(key);
    else busyRef.current.delete(key);
    setBusy(new Set(busyRef.current));
  };
  const setError = (key: string, err: string | null) =>
    setErrors((cur) => { const n = { ...cur }; if (err === null) delete n[key]; else n[key] = err; return n; });

  async function carry(key: string, e: UnderstandingEdit, after: () => void) {
    if (busyRef.current.has(key)) return;
    mark(key, true);
    const err = await save(e);
    busyRef.current.delete(key);
    if (!alive.current) return;
    mark(key, false);
    setError(key, err);
    if (err === null) after();
  }

  function saveLine(line: RoadmapLine | null, text: string, why: string) {
    const key = keyOf(list, line?.id ?? null);
    const close = () => setEditing(null);
    if (line !== null && line.text === text && line.why === why) { setError(key, null); close(); return; }
    void carry(key, line === null ? { op: "add_line", list, text, why } : { op: "set_line", list, id: line.id, text, why }, close);
  }

  function cancel(id: string | null) {
    setError(keyOf(list, id), null);
    setEditing(null);
  }

  const adding = editing !== null && editing.list === list && editing.id === null;
  const addKey = keyOf(list, null);
  return (
    <section className="form-group">
      <div className="rm-section-head">
        <h2>{title}</h2>
        <button type="button" className="ghost rm-small" disabled={adding} onClick={() => setEditing({ list, id: null })}>＋ Add</button>
      </div>
      {(lines.length > 0 || adding) && (
        <ul className="rm-lines">
          {lines.map((l) => {
            const key = keyOf(list, l.id);
            const open = editing !== null && editing.list === list && editing.id === l.id;
            return (
              <li className="rm-line" key={l.id}>
                {open ? (
                  <LineEditor label={title} text={l.text} why={l.why} withWhy={withWhy} busy={busy.has(key)} error={errors[key] ?? null}
                    onSave={(t, w) => saveLine(l, t, w)} onCancel={() => cancel(l.id)} />
                ) : (
                  <>
                    <div className="rm-line-main">
                      <span className="rm-line-text">{l.text}</span>
                      {l.yours && <span className="chip">yours</span>}
                      {l.fresh && <span className="chip">New</span>}
                      <span className="rm-line-actions">
                        <button type="button" className="ghost rm-small" title="Edit" aria-label={`Edit: ${l.text}`} onClick={() => { setError(key, null); setEditing({ list, id: l.id }); }}>✎</button>
                        <button type="button" className="ghost rm-small" title="Remove" aria-label={`Remove: ${l.text}`} disabled={busy.has(key)}
                          onClick={() => void carry(key, { op: "remove_line", list, id: l.id }, () => {})}>✕</button>
                      </span>
                    </div>
                    {withWhy && l.why !== "" && <p className="muted rm-line-sub">Why it matters: {l.why}</p>}
                    {errors[key] !== undefined && <span className="bad rm-line-sub" role="alert">{errors[key]}</span>}
                  </>
                )}
              </li>
            );
          })}
          {adding && (
            <li className="rm-line">
              <LineEditor label={title} text="" why="" withWhy={withWhy} busy={busy.has(addKey)} error={errors[addKey] ?? null}
                onSave={(t, w) => saveLine(null, t, w)} onCancel={() => cancel(null)} />
            </li>
          )}
        </ul>
      )}
    </section>
  );
}

/** A question with its assumption and the user's answer, saved on blur or Enter when changed. */
function QuestionItem({ q, save, okSeq }: { q: RoadmapQuestion; save: Save; okSeq: number }) {
  const d = useDraft(q.answer, (text) => save({ op: "answer", id: q.id, text }), okSeq);
  return (
    <li className="rm-line">
      <div className="rm-line-main"><span className="rm-line-text">{q.text}</span></div>
      <div className="rm-answer">
        <span className="muted">Assumed: {q.assumed}</span>
        <textarea
          className="path-input rm-prose"
          rows={2}
          placeholder="Your answer"
          aria-label={`Your answer: ${q.text}`}
          {...d.bind}
          onKeyDown={(e) => { if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); void d.commit(); } }}
        />
      </div>
      {d.error !== null && <span className="bad rm-line-sub" role="alert">{d.error}</span>}
    </li>
  );
}

interface Props {
  understanding: Understanding | null;
  /** `roadmap_edit_understanding`: resolves with the understanding after the edit, rejects with a sentence. */
  edit(e: UnderstandingEdit): Promise<Understanding>;
}

/** The first stop (spec §10.3): what Mezkaa understood, every text editable. */
export default function UnderstandingPage({ understanding, edit }: Props) {
  const alive = useAlive();
  // The answer of the last edit, shown until the reloaded view brings it.
  const [local, setLocal] = useState<Understanding | null>(null);
  useEffect(() => { setLocal(null); }, [understanding]);
  // Which line is being edited (or added, with a null id); one at a time.
  const [editing, setEditing] = useState<Editing>(null);
  // Counts the successful edits: each one clears every refusal line on the page.
  const [okSeq, setOkSeq] = useState(0);
  const u = local ?? understanding;

  const save: Save = async (e) => {
    try {
      const next = await edit(e);
      if (alive.current) {
        setLocal(next);
        setOkSeq((n) => n + 1);
      }
      return null;
    } catch (err) {
      return String(err);
    }
  };

  const lists: { title: string; list: ListKind; lines: RoadmapLine[] }[] = [
    { title: "What it does today", list: "today", lines: u?.today ?? [] },
    { title: "What is missing", list: "missing", lines: u?.missing ?? [] },
    { title: "Limits", list: "limits", lines: u?.limits ?? [] },
  ];
  const questions = u?.questions ?? [];
  return (
    <div className="form-stack">
      <TextSection title="The product" value={u?.product.text ?? ""} yours={u?.product.yours ?? false} save={(text) => save({ op: "product", text })} okSeq={okSeq} />
      <TextSection title="Who it is for" value={u?.users.text ?? ""} yours={u?.users.yours ?? false} save={(text) => save({ op: "users", text })} okSeq={okSeq} />
      {lists.map((s) => (
        <LineSection key={s.list} title={s.title} list={s.list} lines={s.lines} editing={editing} setEditing={setEditing} save={save} okSeq={okSeq} />
      ))}
      {questions.length > 0 && (
        <section className="form-group">
          <h2>Questions Mezkaa could not answer from the code</h2>
          <ul className="rm-lines">
            {questions.map((q) => <QuestionItem key={q.id} q={q} save={save} okSeq={okSeq} />)}
          </ul>
        </section>
      )}
    </div>
  );
}
