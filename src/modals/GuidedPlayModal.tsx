import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Story } from "../types";
import { storiesDir } from "../shell/KanbanView";
import { playableChip } from "./guidedPlay";

interface Props {
  projectName: string;
  componentPaths: string[];
  onClose: () => void;
  /** Starts the run for these story ids; resolves true when it started. */
  onPlay: (storyIds: string[]) => Promise<boolean>;
  /** Lines from the last failed start, shown inside the modal. */
  errors: string[];
  /** While the Start runs: its current step (`startingText`), shown in the footer. */
  progress: string | null;
}

/** Same playable rule as Rust's `is_playable`: a story that parsed and whose
 * trimmed, lower-cased status is `ready`, empty or `in_progress` can run. */
function isPlayable(s: Story): boolean {
  const st = (s.status ?? "").trim().toLowerCase();
  return (st === "ready" || st === "" || st === "in_progress") && !s.error;
}

/** Stories a run could still pick up: playable, or blocked/waiting ones shown greyed. */
function isListed(s: Story): boolean {
  const st = (s.status ?? "").trim().toLowerCase();
  return st === "ready" || st === "" || st === "in_progress" || st === "blocked";
}

export default function GuidedPlayModal({ projectName, componentPaths, onClose, onPlay, errors, progress }: Props) {
  const [stories, setStories] = useState<Story[] | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const pathsKey = componentPaths.join("\0");

  useEffect(() => {
    let live = true;
    Promise.all(
      componentPaths.map((p) => invoke<Story[]>("parse_stories", { dir: storiesDir(p) }))
    )
      .then((lists) => {
        if (!live) return;
        const all = lists.flat().filter(isListed);
        setStories(all);
        const ok = new Set(all.filter(isPlayable).map((s) => s.id));
        setPicked((prev) => new Set([...prev].filter((id) => ok.has(id))));
      })
      .catch((e) => { if (live) { setError(String(e)); setStories([]); } });
    return () => { live = false; };
  }, [pathsKey]); // eslint-disable-line react-hooks/exhaustive-deps

  const playable = (stories ?? []).filter(isPlayable);
  const allSelected = playable.length > 0 && playable.every((s) => picked.has(s.id));

  function toggle(id: string, on: boolean) {
    setPicked((prev) => {
      const next = new Set(prev);
      on ? next.add(id) : next.delete(id);
      return next;
    });
  }

  async function play() {
    setBusy(true);
    const ok = await onPlay([...picked]);
    setBusy(false);
    if (ok) onClose();
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" style={{ width: "min(640px, 94vw)" }} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head" style={{ display: "flex", justifyContent: "space-between" }}>
          <h2>Guided Play: {projectName}</h2>
          <button className="ghost" onClick={onClose}>Close</button>
        </div>
        <div className="modal-body">
          {errors.length > 0 && (
            <div className="alert" style={{ marginTop: 0, marginBottom: 12 }}>
              <ul style={{ margin: 0, paddingLeft: 18 }}>
                {errors.map((l, i) => <li key={i}>{l}</li>)}
              </ul>
            </div>
          )}
          {error && <div className="alert" style={{ marginTop: 0, marginBottom: 12 }}>{error}</div>}
          {stories === null && <p className="muted">Loading stories…</p>}
          {stories && stories.length === 0 && !error && <p className="muted">No ready stories in this project.</p>}
          {stories && stories.length > 0 && (
            <>
              <label className="check" style={{ display: "flex", alignItems: "center", gap: 6, marginBottom: 8 }}>
                <input
                  type="checkbox"
                  checked={allSelected}
                  disabled={playable.length === 0}
                  onChange={(e) => setPicked(e.currentTarget.checked ? new Set(playable.map((s) => s.id)) : new Set())}
                />
                Select all ready ({playable.length})
              </label>
              {stories.map((s) => {
                const ok = isPlayable(s);
                return (
                  <div
                    key={s.file || s.id}
                    style={{ display: "flex", alignItems: "center", gap: 8, padding: "4px 0", opacity: ok ? 1 : 0.5 }}
                  >
                    <input
                      type="checkbox"
                      disabled={!ok}
                      checked={picked.has(s.id)}
                      onChange={(e) => toggle(s.id, e.currentTarget.checked)}
                    />
                    <b>{s.id}</b>
                    <span style={{ flex: 1 }}>{s.title}</span>
                    <span className="chip">
                      {ok ? playableChip(s) : s.error ? `error: ${s.error}` : `blocked${s.blocked_reasons?.length ? `: ${s.blocked_reasons.join("; ")}` : ""}`}
                    </span>
                  </div>
                );
              })}
            </>
          )}
        </div>
        <div className="modal-foot" style={{ justifyContent: "space-between" }}>
          {busy ? (
            <span className="muted" role="status" style={{ margin: 0, display: "flex", flexDirection: "column", gap: 4 }}>
              <span style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <span className="strip-spinner" aria-hidden="true" />
                {progress ?? "Starting…"}
              </span>
              {/* Closing only unmounts the picker: the Start goes on in App's `play`. */}
              <span>You can close this window now.</span>
            </span>
          ) : (
            <span className="muted" style={{ margin: 0 }}>Mezkaa groups these into branches and PRs itself.</span>
          )}
          <button className="primary" disabled={picked.size === 0 || busy} onClick={play}>
            {busy ? "Starting…" : picked.size === 0 ? "▶ Play" : `▶ Play these ${picked.size}`}
          </button>
        </div>
      </div>
    </div>
  );
}
