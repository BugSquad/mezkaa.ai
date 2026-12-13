import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { revealItemInDir } from "@tauri-apps/plugin-opener";

interface Props {
  groupId: number;
  componentPath: string;
  onClose: () => void;
  onCreated: () => void;
}

export default function NewStoryModal({ groupId, componentPath, onClose, onCreated }: Props) {
  const [id, setId] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The project's next key, reserved once per opening (StrictMode runs effects twice).
  const asked = useRef(false);

  useEffect(() => {
    if (asked.current) return;
    asked.current = true;
    invoke<string>("next_ticket_id", { groupId })
      .then((next) => setId((cur) => cur || next))
      .catch((e) => setError(String(e)));
  }, [groupId]);

  async function create() {
    setError(null);
    setBusy(true);
    try {
      const dir = `${componentPath}/.mezkaa/stories`;
      const path = await invoke<string>("scaffold_story", { groupId, dir, id });
      await revealItemInDir(path).catch(() => { /* reveal is best-effort */ });
      onCreated();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-head" style={{ display: "flex", justifyContent: "space-between" }}>
          <h2>New Story</h2>
          <button className="ghost" onClick={onClose}>Close</button>
        </div>
        <div className="modal-body">
          {error && <div className="alert">{error}</div>}
          <label className="field" style={{ display: "flex", flexDirection: "column", gap: 4 }}>
            <span>Story ID</span>
            <input className="path-input" value={id} onChange={(e) => setId(e.target.value)} />
          </label>
          <div className="field-hint">It starts in Backlog; move it to Ready when it's written.</div>
        </div>
        <div className="modal-foot">
          <button className="primary" onClick={create} disabled={busy || !id.trim()}>
            {busy ? "Creating…" : "Create"}
          </button>
        </div>
      </div>
    </div>
  );
}
