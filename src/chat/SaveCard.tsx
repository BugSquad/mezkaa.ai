import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { folderPreview, type SaveCardView } from "./idea";

export type SaveInput = { pick: "new" | "existing"; folder: string; name: string; checks: string[]; github: string | null };

// "Save this idea as a project": shown above the composer while a brief is held.
// An error from the save shows under the buttons; the card stays.
// In the UI test copy (`testFolder` set) the native picker cannot be driven: "Create a new folder"
// takes the test folder as the parent, and "Use a folder I already have" is not offered.
// The Rust side (`idea_save`) uses that folder whatever the card sends.
export default function SaveCard({ card, testFolder, onSave, onNotYet }: { card: SaveCardView; testFolder: string | null; onSave(i: SaveInput): Promise<string | null>; onNotYet(): void }) {
  const [name, setName] = useState(card.name);
  const [checks, setChecks] = useState(card.checks.join("\n"));
  const [github, setGithub] = useState("");
  const [parent, setParent] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  // The save itself (not a folder pick): it may wait up to about a minute for the first push.
  const [saving, setSaving] = useState(false);

  const pickFolder = (pick: "new" | "existing") =>
    open({
      directory: true,
      title: pick === "new" ? "Choose the folder to create the project in" : "Choose the project's folder",
    });

  async function save(pick: "new" | "existing", folder: string) {
    setError(null);
    setWorking(true);
    setSaving(true);
    let err: string | null;
    try {
      err = await onSave({
        pick,
        folder,
        name: name.trim(),
        checks: checks.split("\n").map((l) => l.trim()).filter((l) => l !== ""),
        github: github.trim() === "" ? null : github.trim(),
      });
    } catch (e) {
      err = String(e);
    } finally {
      setSaving(false);
      setWorking(false);
    }
    if (err !== null) setError(err);
  }

  // A new folder: the pick only chooses the parent; "Create" saves.
  async function chooseParent() {
    setError(null);
    if (testFolder !== null) {
      setParent(testFolder);
      return;
    }
    setWorking(true);
    try {
      const picked = await pickFolder("new");
      if (typeof picked === "string") setParent(picked);
    } catch (err) {
      setError(String(err));
    } finally {
      setWorking(false);
    }
  }

  // An existing folder: saved right after the pick.
  async function useExisting() {
    setError(null);
    setWorking(true);
    let picked: string | string[] | null;
    try {
      picked = await pickFolder("existing");
    } catch (err) {
      setError(String(err));
      setWorking(false);
      return;
    }
    setWorking(false);
    if (typeof picked === "string") await save("existing", picked);
  }

  return (
    <div className="idea-card">
      <div className="form-stack">
        <div className="form-group">
          <h3 className="idea-card-title">Save this idea as a project</h3>
          <div className="field-hint">Where should it live?</div>
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor="idea-name">Project name</label>
          <input id="idea-name" className="path-input" value={name} onChange={(e) => setName(e.target.value)} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor="idea-checks">Check commands (one per line)</label>
          <textarea id="idea-checks" className="path-input mono" rows={3} value={checks} onChange={(e) => setChecks(e.target.value)} />
        </div>
        <div className="form-field">
          <label className="field-label" htmlFor="idea-github">GitHub repository (optional)</label>
          <input id="idea-github" className="path-input" value={github} placeholder="https://github.com/owner/repo" onChange={(e) => setGithub(e.target.value)} />
        </div>
        {parent !== null && <div className="field-hint idea-path">Will create: {folderPreview(parent, name)}</div>}
        <div className="form-actions">
          {parent === null ? (
            <button type="button" className="primary" disabled={working || name.trim() === ""} onClick={() => void chooseParent()}>Create a new folder</button>
          ) : (
            <>
              <button type="button" className="primary" disabled={working || name.trim() === ""} onClick={() => void save("new", parent)}>Create</button>
              {testFolder === null && <button type="button" className="link" disabled={working} onClick={() => void chooseParent()}>Change folder</button>}
            </>
          )}
          {testFolder === null && <button type="button" className="link" disabled={working || name.trim() === ""} onClick={() => void useExisting()}>Use a folder I already have</button>}
          <button type="button" className="ghost" disabled={working} onClick={onNotYet}>Not yet</button>
          {saving && <span className="field-hint" role="status">Saving…</span>}
        </div>
        {error && <div className="alert" role="alert">{error}</div>}
      </div>
    </div>
  );
}
