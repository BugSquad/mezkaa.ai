import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { COPYRIGHT, SOURCE_URL, aboutTitle } from "./about";
import { readyTitle, restartButton, type UpdateState } from "../update/update";

export interface AboutUpdate extends UpdateState {
  /** Why Restart waits now, or null. */
  blocked: string | null;
  onInstall: () => void;
}

// The About block, last on Settings → General: version, copyright and license, source link.
export default function AboutSection({ update }: { update?: AboutUpdate }) {
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    // No Tauri runtime (Vitest, a browser preview): the title stays "Mezkaa".
    try {
      getVersion().then(setVersion).catch(() => {});
    } catch {
      /* no runtime */
    }
  }, []);
  const restart = update ? restartButton(update, update.blocked) : null;
  return (
    <>
      <h2 className="settings-screen-heading">About</h2>
      <div className="form-stack">
        <strong>{aboutTitle(version)}</strong>
        <span className="muted">{COPYRIGHT}</span>
        {update?.ready && (
          <div className="form-group update-ready">
            <strong>{readyTitle(update.ready)}</strong>
            {update.ready.notes && <span className="muted update-notes">{update.ready.notes}</span>}
            <div className="form-actions">
              <button className="primary" disabled={restart?.disabled} onClick={update.onInstall}>
                {restart?.label}
              </button>
            </div>
            {update.blocked && !update.installing && <span className="muted">{update.blocked}</span>}
            {update.error && <span className="bad" role="alert">{update.error}</span>}
          </div>
        )}
        <div className="form-actions">
          <button className="ghost" onClick={() => void openUrl(SOURCE_URL).catch(() => {})}>
            Source code
          </button>
        </div>
      </div>
    </>
  );
}
