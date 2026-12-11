import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Platform } from "./registry";
import { PlatformIcon } from "./icons";

export default function CredentialIntegration({ platform }: { platform: Platform }) {
  const fields = platform.fields ?? [];
  const [values, setValues] = useState<Record<string, string>>({});
  const [saved, setSaved] = useState<Record<string, boolean>>({});
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);

  const fieldKeys = fields.map((f) => f.key);

  async function refreshStatus() {
    try {
      setSaved(await invoke<Record<string, boolean>>("integration_status", {
        platform: platform.id, fields: fieldKeys,
      }));
    } catch (e) { setMsg(String(e)); }
  }

  useEffect(() => {
    let ignore = false;
    setValues({});
    setMsg(null);
    (async () => {
      try {
        const st = await invoke<Record<string, boolean>>("integration_status", {
          platform: platform.id, fields: fieldKeys,
        });
        if (!ignore) setSaved(st);
      } catch (e) { if (!ignore) setMsg(String(e)); }
    })();
    return () => { ignore = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform.id]);

  async function save() {
    setBusy(true); setMsg(null);
    try {
      const payload: Record<string, string> = {};
      for (const f of fields) {
        const v = (values[f.key] ?? "").trim();
        if (v) payload[f.key] = v;
      }
      await invoke("save_integration_credentials", { platform: platform.id, fields: payload });
      setValues({});
      await refreshStatus();
      setMsg("Saved.");
    } catch (e) { setMsg(String(e)); } finally { setBusy(false); }
  }

  async function clear() {
    setBusy(true); setMsg(null);
    try {
      await invoke("clear_integration_credentials", { platform: platform.id, fields: fieldKeys });
      setValues({});
      await refreshStatus();
      setMsg("Cleared.");
    } catch (e) { setMsg(String(e)); } finally { setBusy(false); }
  }

  const anySaved = Object.values(saved).some(Boolean);
  const anyInput = fieldKeys.some((k) => (values[k] ?? "").trim().length > 0);

  return (
    <div className="integration-screen">
      <div className="integration-head">
        <PlatformIcon id={platform.id} size={24} />
        <h2>{platform.name}</h2>
        {anySaved && <span className="ok small">connected</span>}
      </div>
      <p className="muted">Credentials are stored locally in your OS keychain.</p>
      {fields.map((f) => (
        <div className="field-row" key={f.key} style={{ alignItems: "center", gap: 8 }}>
          <label className="field-label" style={{ width: 130 }}>{f.label}</label>
          <input
            className="path-input"
            type="password"
            autoComplete="off"
            placeholder={saved[f.key] ? "•••••••• (saved — type to replace)" : f.placeholder}
            value={values[f.key] ?? ""}
            onChange={(e) => {
              // Read the value synchronously: `currentTarget` is reset to null
              // once the event finishes dispatching, and the setValues updater
              // below runs later (during render), so reading it there would throw.
              const value = e.currentTarget.value;
              setValues((v) => ({ ...v, [f.key]: value }));
            }}
          />
        </div>
      ))}
      <div className="field-row" style={{ marginTop: 8, gap: 8 }}>
        <button className="primary" onClick={save} disabled={busy || !anyInput}>
          {busy ? "Saving…" : "Save"}
        </button>
        <button className="side-btn" onClick={clear} disabled={busy || !anySaved}>Clear</button>
        {msg && <span className="muted small">{msg}</span>}
      </div>
    </div>
  );
}
