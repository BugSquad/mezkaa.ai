import { useId, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { Dialog } from "./AddFeature";
import { useAlive } from "./UnderstandingPage";

const NOTE_MAX = 500;

interface Props {
  /** The feature's drafts include one the user edited. */
  edited: boolean;
  /** The feature's drafts include one with design links. */
  linked: boolean;
  busy: boolean;
  /** Starts the writing: null when started, else the refusal's sentence. */
  onWrite(note: string): Promise<string | null>;
  onClose(): void;
}

/** "Write again" for one feature: an optional note to the writer; asks first when the user's
 *  edits would be lost. A refusal shows in the dialog, which stays open. */
export default function WriteAgain({ edited, linked, busy, onWrite, onClose }: Props) {
  const alive = useAlive();
  const [note, setNote] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const noteId = useId();

  async function submit() {
    if (sending || busy) return;
    setSending(true);
    try {
      if (edited || linked) {
        const parts: string[] = [];
        if (edited) parts.push("Some of these tickets were edited. Write them again and lose the edits?");
        if (linked) parts.push("Links on drafts that aren't written again will be lost.");
        const ok = await ask(parts.join(" "), {
          title: "Write again", kind: "warning", okLabel: "Write again", cancelLabel: "Cancel",
        });
        if (!ok) return;
      }
      const err = await onWrite(note.trim());
      if (!alive.current) return;
      if (err === null) onClose();
      else setError(err);
    } finally {
      if (alive.current) setSending(false);
    }
  }

  return (
    <Dialog
      title="Write again"
      onClose={onClose}
      busy={sending}
      foot={<button type="button" className="primary" disabled={sending || busy} onClick={() => void submit()}>Write again</button>}
    >
      <div className="form-stack">
        {error !== null && <p className="alert" role="alert">{error}</p>}
        <div className="form-field">
          <label className="field-label" htmlFor={noteId}>Note to the writer (optional)</label>
          <textarea id={noteId} className="path-input rm-prose" rows={4} maxLength={NOTE_MAX} autoFocus value={note}
            onChange={(e) => { setNote(e.currentTarget.value); setError(null); }} />
        </div>
      </div>
    </Dialog>
  );
}
