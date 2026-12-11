import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { COPYRIGHT, SOURCE_URL, aboutTitle } from "./about";

// The About block, last on Settings → General: version, copyright and license, source link.
export default function AboutSection() {
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    // No Tauri runtime (Vitest, a browser preview): the title stays "Mezkaa".
    try {
      getVersion().then(setVersion).catch(() => {});
    } catch {
      /* no runtime */
    }
  }, []);
  return (
    <>
      <h2 className="settings-screen-heading">About</h2>
      <div className="form-stack">
        <strong>{aboutTitle(version)}</strong>
        <span className="muted">{COPYRIGHT}</span>
        <div className="form-actions">
          <button className="ghost" onClick={() => void openUrl(SOURCE_URL).catch(() => {})}>
            Source code
          </button>
        </div>
      </div>
    </>
  );
}
