import { useId, useState } from "react";
import { generateBlock, LENSES, usageLine } from "./roadmap";
import type { Lens } from "../types";

/** Spec §6.1: DIRECTION_MAX. */
const DIRECTION_MAX = 2000;

interface Props {
  /** The roadmap's last direction; the box opens with it. */
  direction: string;
  /** A roadmap exists: the button says "Generate again" and the panel says what is kept. */
  again: boolean;
  /** Why no generation can start now (the view's `blocked`), or null. */
  blocked: string | null;
  bahes: string;
  naqed: string;
  orchestrator: string;
  munazir: string;
  /** A command of the screen is in flight. */
  busy: boolean;
  /** Rival research can run: Bahes is Claude or Codex and installed. */
  canResearch: boolean;
  onGenerate(direction: string, lenses: Lens[], research: boolean): void;
}

/** The direction box, the six lens ticks and "Generate roadmap" (spec §6.1, §9). */
export default function GeneratePanel({ direction: initial, again, blocked, bahes, naqed, orchestrator, munazir, busy, canResearch, onGenerate }: Props) {
  const [direction, setDirection] = useState(initial);
  const [ticked, setTicked] = useState<Set<Lens>>(() => new Set(LENSES.map((l) => l.lens)));
  // Ticked by default once research can run; the user's own choice wins.
  const [choice, setChoice] = useState<boolean | null>(null);
  const research = canResearch && (choice ?? true);
  const directionId = useId();
  const rivalsId = useId();
  const lensesId = useId();
  const reason = generateBlock(blocked, ticked.size);

  function toggle(lens: Lens, on: boolean) {
    setTicked((cur) => {
      const next = new Set(cur);
      if (on) next.add(lens);
      else next.delete(lens);
      return next;
    });
  }

  return (
    <section className="form-stack">
      <div className="form-field">
        <label className="field-label" htmlFor={directionId}>Direction (optional)</label>
        <textarea
          id={directionId}
          className="path-input rm-prose"
          rows={3}
          maxLength={DIRECTION_MAX}
          placeholder="e.g. Focus on the command-line tool; keep the web app as it is."
          value={direction}
          onChange={(e) => setDirection(e.currentTarget.value)}
        />
      </div>
      <div className="form-field" role="group" aria-labelledby={lensesId}>
        <span className="field-label" id={lensesId}>Lenses</span>
        <div className="form-group">
          {LENSES.map((l) => (
            <label className="form-check" key={l.lens}>
              <input type="checkbox" checked={ticked.has(l.lens)} onChange={(e) => toggle(l.lens, e.currentTarget.checked)} />
              {l.label}
            </label>
          ))}
        </div>
      </div>
      <div className="form-field" role="group" aria-labelledby={rivalsId}>
        <span className="field-label" id={rivalsId}>Rivals</span>
        <div className="form-group">
          <label className="form-check">
            <input type="checkbox" checked={research} disabled={!canResearch} onChange={(e) => setChoice(e.currentTarget.checked)} />
            Research rivals on the web
          </label>
        </div>
        <p className="muted">
          {canResearch ? `${bahes} searches the web for apps like this one. Your product description is sent to the search.` : "Rival research needs Claude, Codex or Antigravity as Bahes."}
        </p>
      </div>
      <p className="muted">{usageLine(bahes, naqed, orchestrator, munazir)}</p>
      {again && <p className="muted">Kept, edited and dropped features stay as they are. Undecided proposals are replaced.</p>}
      <div className="form-group">
        <div className="form-actions">
          <button
            type="button"
            className="primary"
            disabled={reason !== null || busy}
            title={reason ?? undefined}
            onClick={() => onGenerate(direction, LENSES.map((l) => l.lens).filter((l) => ticked.has(l)), research)}
          >
            {again ? "Generate again" : "Generate roadmap"}
          </button>
        </div>
        {reason !== null && <p className="muted">{reason}</p>}
      </div>
    </section>
  );
}
